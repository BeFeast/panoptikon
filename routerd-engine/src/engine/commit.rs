//! The write path: stage, apply, confirm and revert under commit-confirm.
//!
//! routerd makes the change and accepts the confirm. It never restores anything: a
//! revert is a request to the [guard](crate::guard), so there is one way back, and it
//! works without routerd.
//!
//! An apply does not wait. `tx.apply` records the transaction, and [`RouterdEngine::poll`]
//! then does one step per call.

use std::time::Duration;

use routerd_protocol::common::{Challenge, Generation, ResourceKind, Revision, Sha256, Uuid};
use routerd_protocol::desired_state::{DesiredState, Resources};
use routerd_protocol::handshake::{AuthContext, Grant, Principal};
use routerd_protocol::telemetry::WriteBlock;
use routerd_protocol::transaction::{
    Approval, ApprovalPurpose, ApprovalStatement, ConfigApply, ConfigConfirm, ConfigRevert,
    EndReason, EvidenceType, Phase, RiskClass, TransactionState, TransactionStatus,
};
use routerd_protocol::{ErrorCode, ProtocolError, Wire};

use super::{check_local, refuse, EngineConfig, Record, RouterdEngine};
use crate::adapter::{Adapter, WriteAdapter, STEP_LIMIT};
use crate::canonical::digest;
use crate::confirm::{check_path, signed_message, CommitConfirm, Session};
use crate::host::{CrashPoint, File, StoreFault};
use crate::provenance::{Provenance, SignedProvenance};
use crate::sections::is_managed;
use crate::store::{millis, Decision, Event, GuardAck, Image, RevertRequest, Store, TxRecord};

/// Time the guard has to acknowledge a transaction.
pub const ARM_TIMEOUT: Duration = Duration::from_secs(5);

/// What the caller of [`RouterdEngine::poll`] has to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// Nothing is being applied.
    Idle,
    /// Call again soon.
    Applying,
    /// The apply has just finished. Close **every** control session with `post_apply`.
    /// Only a session opened after this shows the challenge.
    CloseSessions,
    /// The change waits for a confirm, or for the guard to revert it.
    Pending,
    /// This process was fenced or its store hangs. It must not do anything any more.
    Halted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Waiting for the guard since this time.
    Arming(Duration),
    /// The next step, one more than there are for the comparison at the end.
    Applying(usize),
    Applied,
    Reverting,
}

impl Step {
    /// Whether this process holds the lock in between two calls.
    fn is_running(self) -> bool {
        matches!(self, Self::Arming(_) | Self::Applying(_))
    }
}

/// The applied transaction.
struct Run {
    tx: TxRecord,
    image: Image,
    steps: Vec<ResourceKind>,
    step: Step,
    challenge: Option<Challenge>,
}

type ApplyStep<A> = fn(&mut A, &Image, ResourceKind, Duration, &Uuid) -> Result<(), ProtocolError>;

/// Everything a writing engine has in addition. The two functions come from
/// [`WriteAdapter`], so an engine without one cannot have this.
pub(super) struct Writes<A> {
    commit: CommitConfirm,
    apply_step: ApplyStep<A>,
    verify: fn(&A, &Image) -> bool,
    transaction_committed: fn(&mut A, &Uuid),
    run: Option<Run>,
    apply_challenge: Option<Challenge>,
    /// The commit point is passed and `tx.json` is still there.
    untidy: bool,
    halted: bool,
    /// The engine lock stays taken between two steps, see [`hold`](Self::hold).
    keeps_lock: bool,
}

impl<A> Writes<A> {
    /// Use the store. A fault that ends the process ends this engine.
    fn store<T>(
        &mut self,
        f: impl FnOnce(&mut Store) -> Result<T, StoreFault>,
    ) -> Result<T, StoreFault> {
        if self.halted {
            return Err(StoreFault::Dead);
        }
        let result = f(&mut self.commit.store);
        if let Err(fault) = &result {
            self.halted |= fault.is_fatal();
        }
        result
    }

    fn lock(&mut self) -> Result<(), ProtocolError> {
        if self.commit.store.host_mut().try_lock() {
            Ok(())
        } else {
            refuse(ErrorCode::Busy, "the guard is working on the device")
        }
    }

    /// A process that hangs in the kernel does not get here.
    fn unlock(&mut self) {
        if !self.halted && !self.keeps_lock {
            self.commit.store.host_mut().unlock();
        }
    }

    /// Take the lock for several steps, so that nobody else decides between them. Returns what
    /// [`release`](Self::release) needs. Not while a change is being applied, which has the lock
    /// already.
    pub(super) fn hold(&mut self) -> Result<bool, ProtocolError> {
        self.lock()?;
        Ok(std::mem::replace(&mut self.keeps_lock, true))
    }

    pub(super) fn release(&mut self, before: bool) {
        self.keeps_lock = before;
        self.unlock();
    }
}

fn not_armed<T>() -> Result<T, ProtocolError> {
    refuse(ErrorCode::WriteBlocked, "commit-confirm is not armed")
}

impl<A: WriteAdapter> RouterdEngine<A> {
    /// An engine that can change the device.
    ///
    /// `config` has to describe the store: take `history` from [`Store::history`]. The
    /// engine continues or closes what the process before it left open. It never
    /// continues an interrupted apply.
    pub fn with_commit_confirm(
        adapter: A,
        config: EngineConfig,
        commit: CommitConfirm,
    ) -> Result<Self, ProtocolError> {
        Self::start(adapter, config, commit, false)
    }

    /// The same for a process that has the engine lock and keeps it for as long as it has this
    /// engine. For a tool that makes one decision, never for routerd: the guard could not work.
    pub fn with_lock_kept(
        adapter: A,
        config: EngineConfig,
        commit: CommitConfirm,
    ) -> Result<Self, ProtocolError> {
        if !commit.store.host().holds_lock() {
            return refuse(
                ErrorCode::Busy,
                "this process does not have the engine lock",
            );
        }
        Self::start(adapter, config, commit, true)
    }

    fn start(
        adapter: A,
        config: EngineConfig,
        commit: CommitConfirm,
        keeps_lock: bool,
    ) -> Result<Self, ProtocolError> {
        let store = &commit.store;
        if config.store_epoch != store.epoch()?
            || config.history != store.history()?
            || config.boot_id != store.host().boot_id()
        {
            return refuse(
                ErrorCode::StoreUnavailable,
                "the configuration does not describe the store",
            );
        }
        let mut engine = Self::new(adapter, config)?;
        engine.writes = Some(Writes {
            commit,
            apply_step: A::apply_transaction_step,
            verify: A::verify,
            transaction_committed: A::transaction_committed,
            run: None,
            apply_challenge: None,
            untidy: false,
            halted: false,
            keeps_lock,
        });
        engine.recover()?;
        Ok(engine)
    }
}

impl<A: Adapter> RouterdEngine<A> {
    pub(super) fn writes(&mut self) -> Result<&mut Writes<A>, ProtocolError> {
        match &mut self.writes {
            Some(writes) => Ok(writes),
            None => not_armed(),
        }
    }

    pub(super) fn check_running(&self) -> Result<(), ProtocolError> {
        match &self.writes {
            Some(writes) if writes.halted => Err(StoreFault::Dead.into()),
            _ => Ok(()),
        }
    }

    /// Bring the engine in line with the store after a start.
    fn recover(&mut self) -> Result<(), ProtocolError> {
        self.writes()?.lock()?;
        let result = self.recover_locked();
        self.writes()?.unlock();
        result
    }

    fn recover_locked(&mut self) -> Result<(), ProtocolError> {
        let writes = self.writes()?;
        let boottime = writes.commit.store.host().boottime();
        let boot_id = writes.commit.store.host().boot_id();
        let lkg = writes
            .store(|store| store.lkg())?
            .ok_or(StoreFault::Corrupt)?;
        // `Some(None)` is a transaction that nobody can read.
        let mut tx = match writes.store(|store| store.tx()) {
            Ok(tx) => tx.map(Some),
            Err(StoreFault::Corrupt) => Some(None),
            Err(fault) => return Err(fault.into()),
        };
        let committed = matches!(&tx, Some(Some(tx)) if tx.generation == lkg.record.generation);
        if committed {
            let open = tx.take().flatten();
            let closed =
                writes.store(|store| store.close(open.as_ref(), &lkg, EndReason::ApplyError));
            writes.untidy = closed.is_err();
        }
        let journal = writes.store(|store| store.journal())?;
        if let Some(left) = journal.undecided().filter(|_| tx.is_none() && !committed) {
            // It was validated and never applied.
            let same_boot = journal
                .entries
                .iter()
                .rev()
                .find(|entry| matches!(entry.event, Event::Staged { .. }))
                .is_some_and(|entry| entry.boot_id == boot_id);
            let decision = Decision {
                transaction_id: left.transaction_id.clone(),
                generation: left.generation,
                state: TransactionState::Reverted,
                reason: Some(if same_boot {
                    EndReason::StageExpired
                } else {
                    EndReason::Reboot
                }),
                evidence: None,
                exposure_ms: None,
            };
            writes.store(|store| store.decide(decision))?;
        }
        let journal = writes.store(|store| store.journal())?;

        self.now = boottime.unwrap_or_default();
        for entry in &journal.entries {
            let Event::Staged {
                transaction,
                fingerprint,
                ..
            } = &entry.event
            else {
                continue;
            };
            let mut transaction = transaction.as_ref().clone();
            if let Some(decision) = journal.decision(&transaction.transaction_id) {
                transaction.state = decision.state;
                transaction.reason = decision.reason;
            } else if !transaction.state.is_decided() {
                transaction.state = if transaction.generation == lkg.record.generation {
                    TransactionState::Confirmed
                } else {
                    TransactionState::AppliedPending
                };
            }
            let finished = transaction.state.is_decided().then_some(self.now);
            self.records.push_back(Record {
                id: transaction.transaction_id.clone(),
                fingerprint: fingerprint.clone(),
                transaction: Some(transaction),
                drift: None,
                staged: self.now,
                finished,
                reported: None,
            });
        }
        self.prune();

        let Some(open) = self.open().cloned() else {
            return Ok(());
        };
        self.ledger.resume(open.generation)?;
        let Some(tx) = tx.flatten().filter(|tx| {
            tx.transaction_id == open.transaction_id && tx.generation == open.generation
        }) else {
            return Ok(());
        };
        let image = self.candidate_image(tx.generation)?;
        let writes = self.writes()?;
        let in_time = boottime.is_some_and(|now| millis(now) < tx.deadline_ms);
        let waits = tx.phase == Phase::Applied
            && tx.boot_id == boot_id
            && in_time
            && !writes.commit.store.exists(File::RevertRequest)
            && !writes.commit.store.exists(File::Taint);
        let mut run = Run {
            tx,
            image,
            steps: Vec::new(),
            step: Step::Reverting,
            challenge: None,
        };
        if waits {
            // The old challenge was only in memory. The deadline does not move.
            let challenge = writes.commit.challenges.next()?;
            run.tx.challenge = Some(digest(&challenge)?);
            if writes.store(|store| store.write_tx(&run.tx)).is_ok() {
                run.challenge = Some(challenge);
            }
            run.step = Step::Applied;
        }
        writes.run = Some(run);
        Ok(())
    }

    fn candidate(&self, generation: Generation) -> Result<&DesiredState, ProtocolError> {
        match self.ledger.get(generation) {
            Some(entry) => Ok(&entry.stored.document),
            None => refuse(ErrorCode::Internal, "the candidate is not stored"),
        }
    }

    fn candidate_image(&self, generation: Generation) -> Result<Image, ProtocolError> {
        Ok(Image::managed(&self.candidate(generation)?.resources))
    }

    /// Why no change can start now.
    pub(super) fn write_block(&self) -> Option<WriteBlock> {
        if !self.ledger.is_adopted() {
            return Some(WriteBlock::NotAdopted);
        }
        let writes = self.writes.as_ref()?;
        let store = &writes.commit.store;
        if writes.halted {
            return Some(WriteBlock::StoreUnavailable);
        }
        store.write_block(writes.run.is_some(), &writes.commit.rules)
    }

    /// Refuse a new change while the device is not in a known state. A used-up exposure
    /// limit is no reason: the approval for the apply needs a staged transaction.
    pub(super) fn check_writable(&self) -> Result<(), ProtocolError> {
        self.check_running()?;
        match self.write_block() {
            None | Some(WriteBlock::UnconfirmedBudget) => Ok(()),
            Some(WriteBlock::StoreUnavailable) => refuse(
                ErrorCode::StoreUnavailable,
                "the store and the live state are not known to agree",
            ),
            Some(WriteBlock::RestoreFailed) => refuse(
                ErrorCode::WriteBlocked,
                "the last-known-good configuration is not verified",
            ),
            Some(_) => refuse(
                ErrorCode::WriteBlocked,
                "the device does not accept changes",
            ),
        }
    }

    /// Refuse a plan while the device can run a configuration that nobody has confirmed: from the
    /// apply to the decision, and after it if the guard could not go back.
    pub(super) fn check_settled(&self) -> Result<(), ProtocolError> {
        let pending = |t: &&TransactionStatus| t.state == TransactionState::AppliedPending;
        if let Some(open) = self.open().filter(pending) {
            return refuse(
                ErrorCode::TransactionOpen,
                format!("transaction {} is applied", open.transaction_id),
            );
        }
        match self.write_block() {
            // These say nothing about what the device runs.
            None | Some(WriteBlock::NotAdopted | WriteBlock::UnconfirmedBudget) => Ok(()),
            Some(_) => self.check_writable(),
        }
    }

    pub(super) fn accepted_evidence(&self, low_risk: bool) -> Vec<EvidenceType> {
        let mut accepted = vec![EvidenceType::Local, EvidenceType::OperatorSigned];
        let trusts = |writes: &Writes<A>| writes.commit.rules.trust_core_for_low_risk;
        if low_risk && self.writes.as_ref().is_some_and(trusts) {
            accepted.push(EvidenceType::Operator);
        }
        accepted
    }

    /// Take the next number and store the candidate: K1 and K2. The number is durable
    /// before anything uses it.
    pub(super) fn allocate(
        &mut self,
        document: DesiredState,
        document_digest: Sha256,
        kept: usize,
    ) -> Result<Generation, ProtocolError> {
        let base = self.ledger.confirmed();
        let next = self.ledger.head().successor();
        if let (Some(writes), Some(next)) = (&mut self.writes, next) {
            let ledger = &self.ledger;
            writes.lock()?;
            let stored = writes.store(|store| {
                store.ensure_reserve()?;
                store.prune(|number| ledger.get(number).is_some())?;
                store.allocate(next)?;
                store.host_mut().reached(CrashPoint::K1)
            });
            if let Err(fault) = stored {
                writes.unlock();
                return Err(fault.into());
            }
        }
        let resources = document.clone();
        let generation = self.ledger.allocate(document, document_digest, kept)?;
        if let Some(writes) = &mut self.writes {
            let stored = writes.store(|store| {
                store.write_generation(generation, base, &resources)?;
                store.host_mut().reached(CrashPoint::K2)
            });
            if let Err(fault) = stored {
                writes.unlock();
                self.ledger.forget(generation);
                return Err(fault.into());
            }
        }
        Ok(generation)
    }

    /// Journal the result of the validation: K3. Ends what [`allocate`](Self::allocate)
    /// began.
    pub(super) fn store_staged(&mut self, record: &Record) -> Result<(), ProtocolError> {
        let (Some(writes), Some(transaction)) = (&mut self.writes, &record.transaction) else {
            return Ok(());
        };
        let event = Event::Staged {
            transaction: Box::new(transaction.clone()),
            fingerprint: record.fingerprint.clone(),
            staged_ms: millis(record.staged),
        };
        let stored = writes.store(|store| {
            store.append(event)?;
            store.host_mut().reached(CrashPoint::K3)
        });
        writes.unlock();
        if let Err(fault) = stored {
            self.ledger.forget(transaction.generation);
            return Err(fault.into());
        }
        let challenge = writes.commit.challenges.next()?;
        writes.apply_challenge = Some(challenge);
        Ok(())
    }

    /// Journal the end of a candidate that was never applied. After an error nothing is
    /// recorded, and the next start comes to the same outcome.
    pub(super) fn store_abandoned(&mut self, decision: Decision) -> Result<(), ProtocolError> {
        let Some(writes) = &mut self.writes else {
            return Ok(());
        };
        writes.lock()?;
        let stored = writes.store(|store| store.decide(decision));
        writes.unlock();
        stored?;
        Ok(())
    }

    /// Fill in what depends on the time and on the session.
    pub(super) fn present(
        &self,
        transaction: &TransactionStatus,
        opened: Duration,
    ) -> TransactionStatus {
        let mut shown = transaction.clone();
        let Some(writes) = &self.writes else {
            return shown;
        };
        match shown.state {
            TransactionState::Validated => {
                shown.apply_challenge.clone_from(&writes.apply_challenge);
            }
            TransactionState::AppliedPending => {
                let run = writes.run.as_ref();
                let (phase, applied) = match run.map(|run| run.step) {
                    Some(Step::Arming(_) | Step::Applying(_)) => (Phase::Applying, false),
                    Some(Step::Applied) => (Phase::Applied, true),
                    Some(Step::Reverting) => (
                        Phase::Reverting,
                        run.is_some_and(|run| run.tx.applied_ms.is_some()),
                    ),
                    None => (Phase::Reverting, false),
                };
                shown.phase = Some(phase);
                shown.applied = applied;
                let left = |run: &Run| run.tx.deadline_ms.saturating_sub(millis(self.now));
                shown.remaining_ms = Some(run.map_or(0, left));
                shown.confirm_challenge = run
                    .filter(|run| phase == Phase::Applied && is_after_apply(&run.tx, opened))
                    .and_then(|run| run.challenge.clone());
            }
            _ => {}
        }
        shown
    }

    /// Learn what the guard decided.
    pub(super) fn refresh(&mut self) {
        let Some(writes) = &mut self.writes else {
            return;
        };
        if let Some(now) = writes.commit.store.host().boottime() {
            self.now = self.now.max(now);
        }
        if writes.halted {
            return;
        }
        if writes.untidy && writes.lock().is_ok() {
            let closed = writes.store(|store| {
                if let (Some(tx), Some(lkg)) = (store.tx()?, store.lkg()?) {
                    store.close(Some(&tx), &lkg, EndReason::ApplyError)?;
                }
                Ok(())
            });
            writes.untidy = closed.is_err();
            writes.unlock();
        }
        if writes.run.as_ref().is_some_and(|run| run.step.is_running()) {
            return;
        }
        let Some(open) = self
            .open()
            .filter(|t| t.state == TransactionState::AppliedPending)
        else {
            return;
        };
        let id = open.transaction_id.clone();
        let Some(writes) = &mut self.writes else {
            return;
        };
        let found = writes.store(|store| {
            match store.tx() {
                // Without a failure nothing is decided while the record exists.
                Ok(Some(tx)) if tx.transaction_id == id && !tx.failed => {
                    let reverting =
                        tx.phase == Phase::Reverting || store.exists(File::RevertRequest);
                    return Ok(Err(reverting || store.exists(File::Taint)));
                }
                Err(StoreFault::Corrupt) => return Ok(Err(true)),
                Err(fault) => return Err(fault),
                Ok(_) => {}
            }
            Ok(store.journal()?.decision(&id).cloned().ok_or(true))
        });
        match found {
            Ok(Ok(decision)) => self.finish(&decision),
            Ok(Err(reverting)) => {
                if let Some(run) = writes.run.as_mut().filter(|_| reverting) {
                    run.step = Step::Reverting;
                }
            }
            Err(_) => {}
        }
    }

    /// Take over the outcome of the open transaction.
    fn finish(&mut self, decision: &Decision) {
        let now = self.now;
        if let Some(writes) = &mut self.writes {
            writes.run = None;
        }
        let Some(record) = self
            .records
            .back_mut()
            .filter(|r| r.finished.is_none() && r.id == decision.transaction_id)
        else {
            return;
        };
        record.finished = Some(now);
        if let Some(transaction) = &mut record.transaction {
            transaction.state = decision.state;
            transaction.reason = decision.reason;
        }
        let moved = if decision.state == TransactionState::Confirmed {
            self.ledger.confirm(decision.generation)
        } else {
            self.ledger.advance(decision.generation, decision.state)
        };
        debug_assert!(moved.is_ok(), "{moved:?}");
    }

    /// The revision a transaction was planned against. Nothing else was allocated since.
    fn planned_base(&self, transaction: &TransactionStatus) -> Result<Revision, ProtocolError> {
        Ok(Revision {
            head_generation: Generation::new(transaction.generation.get() - 1)?,
            ..self.revision()
        })
    }

    fn statement(
        &self,
        purpose: ApprovalPurpose,
        transaction: &TransactionStatus,
        challenge: Challenge,
    ) -> Result<ApprovalStatement, ProtocolError> {
        let (Some(writes), Some(plan_digest)) = (&self.writes, &transaction.plan_digest) else {
            return refuse(ErrorCode::Internal, "the transaction has no plan");
        };
        Ok(ApprovalStatement {
            purpose,
            device_id: writes.commit.device_id.clone(),
            store_epoch: self.store_epoch.clone(),
            boot_id: self.boot_id.clone(),
            transaction_id: transaction.transaction_id.clone(),
            generation: transaction.generation,
            base_generation: transaction.base_generation,
            document_digest: transaction.document_digest.clone(),
            plan_digest: plan_digest.clone(),
            challenge,
        })
    }

    /// Check a signature against a statement built from the state of the device.
    fn check_approval(
        &self,
        purpose: ApprovalPurpose,
        transaction: &TransactionStatus,
        challenge: Option<&Challenge>,
        approval: &Approval,
    ) -> Result<(), ProtocolError> {
        let (Some(writes), Some(challenge)) = (&self.writes, challenge) else {
            return refuse(ErrorCode::ApprovalInvalid, "no challenge was issued");
        };
        let statement = self.statement(purpose, transaction, challenge.clone())?;
        writes
            .commit
            .approvals
            .verify(&signed_message(&statement)?, approval)
    }

    /// `tx.apply`: check everything again, record the transaction and wait for the
    /// guard. [`poll`](Self::poll) makes the change.
    ///
    /// Repeating it returns the transaction as it is and never restarts the window.
    pub fn apply(
        &mut self,
        auth: &AuthContext,
        params: &ConfigApply,
        now: Duration,
    ) -> Result<TransactionStatus, ProtocolError> {
        auth.authorize(Grant::Change)?;
        self.writes()?;
        self.advance(now);
        self.check_running()?;
        params.validate()?;
        let transaction = self.find(&params.transaction_id)?.clone();
        if transaction.generation != params.generation {
            return refuse(
                ErrorCode::StaleGeneration,
                "the transaction has another generation",
            );
        }
        if transaction.state != TransactionState::Validated {
            return Ok(self.present(&transaction, Duration::ZERO));
        }
        if transaction.plan_digest.as_ref() != Some(&params.plan_digest) {
            return refuse(ErrorCode::PlanChanged, "not the plan of this transaction");
        }
        self.check_writable()?;
        self.check_plan_again(&transaction, params)?;
        let approved = self.check_exposure(auth, &transaction, params)?;
        self.arm(&transaction, params, approved)?;
        self.transaction(&params.transaction_id)
    }

    /// Time has passed since the stage: a package may be gone, or the device edited.
    fn check_plan_again(
        &self,
        transaction: &TransactionStatus,
        params: &ConfigApply,
    ) -> Result<(), ProtocolError> {
        let document = self.candidate(transaction.generation)?;
        let base = self.planned_base(transaction)?;
        let evaluation = self.evaluate(document, &transaction.document_digest, &base)?;
        evaluation
            .capabilities
            .check_confirm_window(params.confirm_window_seconds.get())?;
        if !super::can_write(&evaluation.capabilities) || !evaluation.contract.is_empty() {
            return refuse(
                ErrorCode::CapabilityChanged,
                "the device lost a capability since the plan",
            );
        }
        // A finding and a drift change the digest too, and their errors say more.
        if let Some(finding) = evaluation.findings.into_iter().next() {
            return Err(finding);
        }
        let accepted = self.record(&transaction.transaction_id);
        if evaluation.drift.digest != accepted.and_then(|record| record.drift.clone()) {
            return refuse(
                ErrorCode::DriftDetected,
                "the device was changed outside of routerd since the stage",
            );
        }
        if evaluation.plan_digest != params.plan_digest {
            return refuse(ErrorCode::PlanChanged, "the device changed since the plan");
        }
        Ok(())
    }

    /// Whether an operator stands behind this apply. Refuses it if one has to.
    fn check_exposure(
        &mut self,
        auth: &AuthContext,
        transaction: &TransactionStatus,
        params: &ConfigApply,
    ) -> Result<bool, ProtocolError> {
        if let Some(approval) = &params.approval {
            let challenge = self
                .writes
                .as_ref()
                .and_then(|writes| writes.apply_challenge.as_ref());
            self.check_approval(ApprovalPurpose::Apply, transaction, challenge, approval)?;
            return Ok(true);
        }
        if auth.principal == Principal::LocalAdmin {
            return Ok(true);
        }
        let writes = self.writes()?;
        let exposure = writes.store(|store| store.journal())?.exposure();
        if writes.commit.rules.is_used_up(exposure) {
            return refuse(
                ErrorCode::UnconfirmedBudget,
                "too many unconfirmed changes, this apply needs a signed approval",
            );
        }
        if writes.commit.rules.approve_every_apply {
            return refuse(
                ErrorCode::ApprovalInvalid,
                "this device needs a signed approval for every apply",
            );
        }
        Ok(false)
    }

    /// Make the way back ready and write `tx.json`: K4. From here on the guard reverts
    /// whatever happens, and the lock stays taken until the apply has ended.
    fn arm(
        &mut self,
        transaction: &TransactionStatus,
        params: &ConfigApply,
        approved: bool,
    ) -> Result<(), ProtocolError> {
        let running = self.adapter.observe()?;
        let candidate = self.candidate(transaction.generation)?.resources.clone();
        let image = Image::managed(&candidate);
        let base = self
            .ledger
            .lkg()
            .map(|entry| entry.stored.document.resources.clone())
            .unwrap_or_default();
        // Sections that the platform owns now and that a revert has to give back.
        let prior = Image::of(&running, |kind| {
            is_managed(&candidate, kind) && !is_managed(&base, kind)
        });
        let window = Duration::from_secs(params.confirm_window_seconds.get().into());

        let writes = self.writes()?;
        let Some(armed) = writes.commit.store.host().boottime() else {
            // There is no other clock to fall back to.
            self.close_unarmed(transaction, false);
            return Ok(());
        };
        let tx = TxRecord {
            transaction_id: transaction.transaction_id.clone(),
            generation: transaction.generation,
            base_generation: transaction.base_generation,
            boot_id: writes.commit.store.host().boot_id(),
            armed_ms: millis(armed),
            deadline_ms: millis(armed.saturating_add(window)),
            touched: image.kinds.clone(),
            phase: Phase::Applying,
            applied_ms: None,
            challenge: None,
            approved,
            reason: None,
            failed: false,
        };
        writes.lock()?;
        let stored = writes.store(|store| {
            let lkg = store.lkg()?.ok_or(StoreFault::Corrupt)?;
            store.write_copy(&lkg, prior)?;
            // A crash in the last cleanup can leave these for another transaction.
            store.remove(File::RevertRequest)?;
            store.remove(File::GuardAck)?;
            store.write_tx(&tx)?;
            store.host_mut().reached(CrashPoint::K4)
        });
        if let Err(fault) = stored {
            // The write may have reached the disk. Then the guard closes it.
            writes.unlock();
            return Err(fault.into());
        }
        let affected = |kind: &ResourceKind| {
            let mut ids = transaction.affected.iter();
            ids.any(|id| id.as_str() == kind.as_str())
        };
        writes.apply_challenge = None;
        writes.run = Some(Run {
            tx,
            steps: image.kinds.iter().copied().filter(affected).collect(),
            image,
            step: Step::Arming(armed),
            challenge: None,
        });
        self.ledger
            .advance(transaction.generation, TransactionState::AppliedPending)?;
        if let Some(open) = self.records.back_mut().and_then(|r| r.transaction.as_mut()) {
            open.state = open.state.transition_to(TransactionState::AppliedPending)?;
        }
        Ok(())
    }

    /// Arming failed and nothing was changed.
    fn close_unarmed(&mut self, transaction: &TransactionStatus, recorded: bool) {
        let decision = Decision {
            transaction_id: transaction.transaction_id.clone(),
            generation: transaction.generation,
            state: TransactionState::Failed,
            reason: Some(EndReason::ArmFailed),
            evidence: None,
            exposure_ms: None,
        };
        let Some(writes) = &mut self.writes else {
            return;
        };
        let locked = recorded || writes.lock().is_ok();
        let closed = writes.store(|store| {
            store.decide(decision.clone())?;
            store.remove(File::Tx)
        });
        if locked {
            writes.unlock();
        }
        if closed.is_ok() || !recorded {
            self.finish(&decision);
        } else {
            // The guard finds the record and closes it.
            self.request_revert(EndReason::ArmFailed);
        }
    }

    /// Continue an apply. Call it after `tx.apply` until it returns something other than
    /// [`Progress::Applying`], and from time to time otherwise.
    pub fn poll(&mut self, now: Duration) -> Progress {
        self.advance(now);
        // The guard may have decided. Its outcome comes before what follows.
        self.report_transactions();
        let progress = self.poll_apply();
        self.report_transactions();
        progress
    }

    fn poll_apply(&mut self) -> Progress {
        let Some(writes) = &mut self.writes else {
            return Progress::Idle;
        };
        if writes.halted {
            return Progress::Halted;
        }
        let Some(run) = &writes.run else {
            return Progress::Idle;
        };
        if !run.step.is_running() {
            return Progress::Pending;
        }
        // The guard has fenced this process. Nothing may be written any more.
        if !writes.commit.store.host().holds_lock() {
            writes.halted = true;
            return Progress::Halted;
        }
        match self.step() {
            Ok(progress) => progress,
            Err(_) if self.check_running().is_err() => Progress::Halted,
            Err(error) => {
                let reason = if error.code == ErrorCode::TransactionExpired {
                    EndReason::Deadline
                } else {
                    EndReason::ApplyError
                };
                if let Some(open) = self.records.back_mut().and_then(|r| r.transaction.as_mut()) {
                    open.error = Some(error);
                }
                self.request_revert(reason);
                Progress::Pending
            }
        }
    }

    fn step(&mut self) -> Result<Progress, ProtocolError> {
        let Some(writes) = &mut self.writes else {
            return not_armed();
        };
        let Some(run) = &mut writes.run else {
            return Ok(Progress::Idle);
        };
        let store = &mut writes.commit.store;
        let Some(now) = store.host().boottime() else {
            return refuse(
                ErrorCode::ApplyFailed,
                "the boot-scoped clock is unreadable",
            );
        };
        let ack = GuardAck {
            transaction_id: run.tx.transaction_id.clone(),
            deadline_ms: run.tx.deadline_ms,
        };
        let acknowledged = store.read(File::GuardAck) == Ok(Some(ack));
        let left = Duration::from_millis(run.tx.deadline_ms).saturating_sub(now);

        let index = match run.step {
            Step::Arming(since) => {
                if now.saturating_sub(since) > ARM_TIMEOUT {
                    let transaction = self.open().cloned();
                    if let Some(transaction) = transaction {
                        self.close_unarmed(&transaction, true);
                    }
                    return Ok(Progress::Idle);
                }
                if acknowledged {
                    run.step = Step::Applying(0);
                }
                return Ok(Progress::Applying);
            }
            Step::Applying(index) => index,
            Step::Applied | Step::Reverting => return Ok(Progress::Pending),
        };
        if left.is_zero() {
            return refuse(
                ErrorCode::TransactionExpired,
                "the window ended in the apply",
            );
        }
        if !acknowledged {
            return refuse(ErrorCode::ApplyFailed, "the guard is not armed any more");
        }

        if let Some(kind) = run.steps.get(index).copied() {
            let section = Image::of(&run.image.resources, |k| k == kind);
            let written = store.write_boot_config(&section);
            if let Err(fault) = written {
                writes.halted |= fault.is_fatal();
                return Err(fault.into());
            }
            (writes.apply_step)(
                &mut self.adapter,
                &run.image,
                kind,
                left.min(STEP_LIMIT),
                &run.tx.transaction_id,
            )?;
            run.step = Step::Applying(index + 1);
            writes.store(|store| store.host_mut().reached(CrashPoint::K6(index)))?;
            return Ok(Progress::Applying);
        }

        if !(writes.verify)(&self.adapter, &run.image) {
            return refuse(
                ErrorCode::ApplyFailed,
                "the live state is not the candidate after the last step",
            );
        }
        let challenge = writes.commit.challenges.next()?;
        let applied = TxRecord {
            phase: Phase::Applied,
            applied_ms: Some(millis(now)),
            challenge: Some(digest(&challenge)?),
            ..run.tx.clone()
        };
        writes.store(|store| {
            store.write_tx(&applied)?;
            store.host_mut().reached(CrashPoint::K7)
        })?;
        if let Some(run) = &mut writes.run {
            run.tx = applied;
            run.challenge = Some(challenge);
            run.step = Step::Applied;
        }
        writes.unlock();
        Ok(Progress::CloseSessions)
    }

    /// Hand the open transaction to the guard. The request goes to tmpfs too, so that a
    /// disk that refuses it does not delay the revert.
    fn request_revert(&mut self, reason: EndReason) {
        let Some(writes) = &mut self.writes else {
            return;
        };
        let Some(run) = &mut writes.run else {
            return;
        };
        run.step = Step::Reverting;
        run.challenge = None;
        let id = run.tx.transaction_id.clone();
        let request = RevertRequest {
            transaction_id: id.clone(),
            reason,
        };
        // Either write is enough, and without both the deadline still holds.
        let _ = writes.store(|store| store.replace(File::RevertRequest, &request));
        if writes.lock().is_ok() {
            let _ = writes.store(|store| match store.tx()? {
                Some(tx) if tx.transaction_id == id && tx.phase != Phase::Reverting => store
                    .write_tx(&TxRecord {
                        phase: Phase::Reverting,
                        reason: Some(reason),
                        ..tx
                    }),
                _ => Ok(()),
            });
            writes.unlock();
        }
    }

    /// `tx.revert`: give up a candidate, or ask the guard to restore. It needs no
    /// approval. The answer shows phase `reverting` until the guard has finished.
    pub fn revert(
        &mut self,
        auth: &AuthContext,
        params: &ConfigRevert,
        now: Duration,
    ) -> Result<TransactionStatus, ProtocolError> {
        auth.authorize(Grant::Decide)?;
        self.writes()?;
        self.advance(now);
        self.check_running()?;
        let transaction = self.find(&params.transaction_id)?;
        if transaction.state != TransactionState::AppliedPending {
            return self.abandon(auth, params, now);
        }
        if transaction.generation != params.generation {
            return refuse(
                ErrorCode::StaleGeneration,
                "the transaction has another generation",
            );
        }
        self.request_revert(EndReason::Requested);
        self.check_running()?;
        self.transaction(&params.transaction_id)
    }

    /// `tx.confirm`: make the applied candidate the LKG.
    ///
    /// Repeating it after a lost answer returns the confirmed transaction.
    pub fn confirm(
        &mut self,
        session: Session<'_>,
        params: &ConfigConfirm,
        now: Duration,
    ) -> Result<TransactionStatus, ProtocolError> {
        session.auth.authorize(Grant::Decide)?;
        self.writes()?;
        self.advance(now);
        self.check_running()?;
        params.validate()?;
        let known = self.find(&params.transaction_id)?;
        if known.state == TransactionState::Confirmed && known.generation == params.generation {
            return Ok(known.clone());
        }
        let transaction = self.present(known, session.opened);
        if transaction.state != TransactionState::AppliedPending {
            transaction
                .state
                .transition_to(TransactionState::Confirmed)?;
        }
        let run = self.writes()?.run.as_ref();
        let Some(challenge) = run.and_then(|run| run.challenge.clone()) else {
            return refuse(ErrorCode::ConfirmNotReady, "the change is not applied");
        };
        if !run.is_some_and(|run| is_after_apply(&run.tx, session.opened)) {
            return refuse(
                ErrorCode::ConfirmNotReady,
                "a confirm needs a session opened after the apply",
            );
        }
        params.check_preconditions(&transaction, &challenge, &session.auth.principal)?;
        self.writes()?.lock()?;
        let result = self.confirm_locked(session, params, &transaction, &challenge);
        self.writes()?.unlock();
        result?;
        self.transaction(&params.transaction_id)
    }

    /// The part under the lock that the guard uses too, so that a confirm and a revert
    /// cannot both win.
    fn confirm_locked(
        &mut self,
        session: Session<'_>,
        params: &ConfigConfirm,
        transaction: &TransactionStatus,
        challenge: &Challenge,
    ) -> Result<(), ProtocolError> {
        let writes = self.writes()?;
        let found = writes.store(|store| store.tx())?;
        let expected = digest(challenge)?;
        let Some(tx) = found.filter(|tx| {
            tx.transaction_id == params.transaction_id
                && tx.phase == Phase::Applied
                && tx.challenge.as_ref() == Some(&expected)
        }) else {
            return refuse(ErrorCode::ConfirmNotReady, "the change is being reverted");
        };
        let store = &writes.commit.store;
        if store.exists(File::RevertRequest) || store.exists(File::Taint) {
            return refuse(ErrorCode::ConfirmNotReady, "the change is being reverted");
        }
        // Read after the lock was taken. The time of the request can be older.
        if !store.in_window(&tx) {
            return refuse(ErrorCode::TransactionExpired, "the confirm window is over");
        }

        let (evidence, approval) =
            self.check_evidence(session, params, transaction, challenge, &tx)?;
        let provenance = self.provenance(transaction, challenge, evidence, approval)?;

        let Some(writes) = &mut self.writes else {
            return not_armed();
        };
        let matches = writes
            .run
            .as_ref()
            .is_some_and(|run| (writes.verify)(&self.adapter, &run.image));
        if !matches {
            return refuse(
                ErrorCode::DriftDetected,
                "the live state is not the candidate any more",
            );
        }

        // The checks above can take longer than the window. The guard cannot step in while
        // this process has the lock, so the store looks at the clock once more.
        if !writes.store(|store| store.commit(&tx, evidence, provenance))? {
            return refuse(ErrorCode::TransactionExpired, "the confirm window is over");
        }
        let survived = writes.store(|store| store.host_mut().reached(CrashPoint::K8));
        self.finish(&Decision {
            transaction_id: tx.transaction_id.clone(),
            generation: tx.generation,
            state: TransactionState::Confirmed,
            reason: None,
            evidence: Some(evidence),
            exposure_ms: None,
        });
        survived?;
        if let Some(writes) = &self.writes {
            (writes.transaction_committed)(&mut self.adapter, &tx.transaction_id);
        }
        // The change is confirmed. If the cleanup fails, it is repeated later.
        let writes = self.writes()?;
        let cleaned = writes.store(|store| {
            let lkg = store.lkg()?.ok_or(StoreFault::Corrupt)?;
            store.close(Some(&tx), &lkg, EndReason::ApplyError)?;
            store.host_mut().reached(CrashPoint::K9)
        });
        writes.untidy = cleaned.is_err();
        if writes.halted {
            return Err(StoreFault::Dead.into());
        }
        Ok(())
    }

    /// The signed record of this confirm. It is stored only by the commit point.
    fn provenance(
        &mut self,
        transaction: &TransactionStatus,
        challenge: &Challenge,
        evidence_type: EvidenceType,
        approval: Option<Approval>,
    ) -> Result<SignedProvenance, ProtocolError> {
        let generation = transaction.generation;
        let schema = self.candidate(generation)?.schema;
        let adapter_version = self.adapter.probe().backend.adapter_version;
        let statement = self.statement(ApprovalPurpose::Confirm, transaction, challenge.clone())?;
        let (manifest_digest, journal_hash) = self
            .writes()?
            .store(|store| store.provenance_facts(generation, &transaction.document_digest))?;
        let record = Provenance {
            device_id: statement.device_id,
            store_epoch: statement.store_epoch,
            boot_id: statement.boot_id,
            transaction_id: statement.transaction_id,
            generation,
            base_generation: statement.base_generation,
            document_digest: statement.document_digest,
            manifest_digest,
            plan_digest: statement.plan_digest,
            challenge: statement.challenge,
            schema,
            routerd_version: env!("CARGO_PKG_VERSION").to_owned(),
            adapter_version,
            evidence_type,
            approval,
            journal_hash,
        };
        record.sign(self.signer.as_ref())
    }

    /// Find one piece of evidence that holds, with the approval that was checked for it.
    /// Otherwise return why the first did not.
    fn check_evidence(
        &self,
        session: Session<'_>,
        params: &ConfigConfirm,
        transaction: &TransactionStatus,
        challenge: &Challenge,
        tx: &TxRecord,
    ) -> Result<(EvidenceType, Option<Approval>), ProtocolError> {
        let Some(writes) = &self.writes else {
            return not_armed();
        };
        let local = session.auth.principal == Principal::LocalAdmin;
        let empty = Resources::default();
        let base = self
            .ledger
            .lkg()
            .map_or(&empty, |entry| &entry.stored.document.resources);
        let candidate = &self.candidate(tx.generation)?.resources;

        let mut first = None;
        for evidence in &params.evidence {
            let accepted = transaction.required_evidence.contains(&evidence.kind);
            let checked = match (evidence.kind, &evidence.approval) {
                (EvidenceType::Local, _) if accepted && local => Ok(()),
                (EvidenceType::OperatorSigned, Some(approval)) if accepted => self.check_approval(
                    ApprovalPurpose::Confirm,
                    transaction,
                    Some(challenge),
                    approval,
                ),
                (EvidenceType::Operator, _)
                    if accepted && transaction.risk == Some(RiskClass::Low) =>
                {
                    Ok(())
                }
                _ => refuse(
                    ErrorCode::EvidenceInsufficient,
                    "this evidence is not accepted for the transaction",
                ),
            };
            let checked = checked.and_then(|()| {
                if local || !writes.commit.rules.co_located {
                    return Ok(());
                }
                check_path(
                    evidence.path.as_ref(),
                    writes.commit.sockets.as_ref(),
                    &self.policy,
                    tx.applied_ms.unwrap_or(u64::MAX),
                    millis(self.now),
                    base,
                    candidate,
                )
            });
            match checked {
                Ok(()) => {
                    let signed = evidence.kind == EvidenceType::OperatorSigned;
                    let approval = evidence.approval.clone().filter(|_| signed);
                    return Ok((evidence.kind, approval));
                }
                Err(error) => first = first.or(Some(error)),
            }
        }
        Err(first.unwrap_or_else(|| {
            ProtocolError::new(ErrorCode::EvidenceInsufficient, "a confirm needs evidence")
        }))
    }

    /// What an approver has to sign for the open transaction. For tests with
    /// a signer in the same process. No request returns it, and routerd believes none that it is sent.
    pub fn approval_statement(
        &self,
        purpose: ApprovalPurpose,
    ) -> Result<ApprovalStatement, ProtocolError> {
        let (Some(writes), Some(open)) = (&self.writes, self.open()) else {
            return refuse(ErrorCode::TransactionUnknown, "no transaction is open");
        };
        let challenge = match purpose {
            ApprovalPurpose::Apply => writes.apply_challenge.clone(),
            ApprovalPurpose::Confirm => writes.run.as_ref().and_then(|r| r.challenge.clone()),
        };
        let Some(challenge) = challenge else {
            return refuse(ErrorCode::ConfirmNotReady, "no challenge was issued");
        };
        self.statement(purpose, open, challenge)
    }

    /// Record a decision that only a person at the device can make.
    pub(super) fn local_decision(
        &mut self,
        auth: &AuthContext,
        event: Event,
    ) -> Result<(), ProtocolError> {
        check_local(auth)?;
        let writes = self.writes()?;
        writes.lock()?;
        let result = writes.store(|store| {
            // The guard has to finish first.
            if store.tx()?.is_some() {
                return Ok(false);
            }
            let clears = matches!(event, Event::TaintCleared);
            store.append(event)?;
            if clears {
                store.remove(File::Taint)?;
            }
            Ok(true)
        });
        writes.unlock();
        if result? {
            Ok(())
        } else {
            refuse(
                ErrorCode::TransactionOpen,
                "a transaction is not decided yet",
            )
        }
    }

    /// Accept changes again after the store and the live state came apart. The
    /// difference stays visible as drift, and the next stage has to accept it.
    pub fn clear_taint(&mut self, auth: &AuthContext, now: Duration) -> Result<(), ProtocolError> {
        auth.authorize(Grant::Decide)?;
        self.writes()?;
        self.advance(now);
        self.local_decision(auth, Event::TaintCleared)
    }

    /// `exposure.reset`: count the unconfirmed changes from zero again. The journal records it.
    /// Core cannot do this on any device.
    pub fn reset_exposure(
        &mut self,
        auth: &AuthContext,
        now: Duration,
    ) -> Result<(), ProtocolError> {
        auth.authorize(Grant::Decide)?;
        self.writes()?;
        self.advance(now);
        self.local_decision(auth, Event::ExposureReset)
    }
}

/// Whether a session was opened after the apply had finished.
fn is_after_apply(tx: &TxRecord, opened: Duration) -> bool {
    tx.applied_ms
        .is_some_and(|applied| millis(opened) > applied)
}
