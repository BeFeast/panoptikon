//! The engine: revisions, replay protection, plans and request dispatch.
//!
//! The write path is in [`commit`].

pub mod commit;
pub mod import;
pub mod report;

use std::collections::VecDeque;
use std::time::Duration;

use routerd_protocol::capabilities::{Access, CapabilityReport, RevertSurvives};
use routerd_protocol::common::{Generation, ResourceKind, Revision, Sha256, Text, Uuid};
use routerd_protocol::desired_state::{DesiredState, Resources};
use routerd_protocol::frame::{GenerationListParams, ObserveParams, Response};
use routerd_protocol::handshake::{AuthContext, Grant, Principal};
use routerd_protocol::telemetry::{Drift, DriftItem, DriftState, Status};
use routerd_protocol::transaction::{
    AffectedResource, ConfigPlan, ConfigRevert, ConfigStage, DesiredSource, DeviceSignature,
    EndReason, ExternalEffect, Phase, PlanReport, RiskClass, StageResult, TransactionState,
    TransactionStatus,
};
use routerd_protocol::{ErrorCode, Operation, ProtocolError, Request, Wire};
use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::adapter::{Adapter, Context};
use crate::canonical::{digest, to_canonical};
use crate::check;
use crate::confirm::Session;
use crate::diff::ResourcePlan;
use crate::history::{Entry, History, Ledger};
use crate::policy::LocalPolicy;
use crate::results::{GenerationList, GenerationRecord, GenerationSummary, ObservedState};
use crate::sections::{capability, copy, hand_back, is_managed, to_map};
use crate::state_diff;
use crate::store::Decision;
use report::Reporting;

/// Operations in the capability report. `tx.get` is answered and not listed, because
/// the contract reserves the `tx.` names for a device that can write.
const OPERATIONS: [&str; 6] = [
    "capabilities.get",
    "status.get",
    "state.observe",
    "generation.get",
    "generation.list",
    "config.plan",
];

/// Added when the engine has commit-confirm and the device can write. `exposure.reset` is not in
/// the report, because no Core can use it.
const WRITE_OPERATIONS: [&str; 5] = ["tx.stage", "tx.apply", "tx.get", "tx.confirm", "tx.revert"];

/// Added when the engine has telemetry.
const SUBSCRIBE: &str = "telemetry.subscribe";

/// A candidate that is not applied in this time is given up.
pub const STAGE_TIMEOUT: Duration = Duration::from_secs(300);

/// Findings reported for one document. It bounds the size of a report.
const MAX_FINDINGS: usize = 100;

/// The device key. Its private half stays with the implementation.
pub trait DeviceSigner {
    /// Sign canonical JSON without its `device_signature`, for this purpose only.
    fn sign(&self, purpose: DevicePurpose, text: &str) -> Result<DeviceSignature, ProtocolError>;
}

/// What the device signs. Each has a domain string of its own, so a signature for one is worth
/// nothing for another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevicePurpose {
    Plan,
    /// A record of what was confirmed, see [`provenance`](crate::provenance).
    Provenance,
    /// A backup as a whole.
    Backup,
}

impl DevicePurpose {
    pub fn domain(self) -> &'static str {
        match self {
            Self::Plan => "panoptikon-routerd/plan/v1",
            Self::Provenance => "panoptikon-routerd/provenance/v1",
            Self::Backup => "panoptikon-routerd/backup/v1",
        }
    }
}

/// How long finished transactions are remembered.
///
/// A record stays while it is one of the newest `min_records` or younger than
/// `min_age`, but never beyond `max_records`. Forgetting one is safe: its number was
/// allocated, so a late copy of the request carries an old `head_generation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayLimits {
    pub min_records: usize,
    pub min_age: Duration,
    /// Bound on memory. It ends the 24 hours early for a Core that stages without
    /// pause.
    pub max_records: usize,
}

impl Default for ReplayLimits {
    fn default() -> Self {
        Self {
            min_records: 64,
            min_age: Duration::from_secs(24 * 60 * 60),
            max_records: 1024,
        }
    }
}

pub struct EngineConfig {
    pub store_epoch: Uuid,
    pub boot_id: Uuid,
    pub policy: LocalPolicy,
    pub history: History,
    pub replay: ReplayLimits,
    pub signer: Box<dyn DeviceSigner + Send + Sync>,
}

/// A remembered `transaction_id`.
struct Record {
    id: Uuid,
    fingerprint: Sha256,
    /// `None` if the document changed nothing, so that there is no transaction.
    transaction: Option<TransactionStatus>,
    /// The drift that was accepted with the stage.
    drift: Option<Sha256>,
    /// Uptime when it was staged, and when it was decided.
    staged: Duration,
    finished: Option<Duration>,
    /// What the last `tx.state` event said.
    reported: Option<(TransactionState, Option<Phase>)>,
}

/// What the device runs compared with what it should run.
struct Observation {
    /// Sections the platform owns are `Unmanaged`.
    current: Resources,
    drift: Drift,
}

struct Evaluation {
    capabilities: CapabilityReport,
    /// Findings that refuse a document before it gets a number.
    contract: Vec<ProtocolError>,
    /// Findings that make a candidate fail.
    findings: Vec<ProtocolError>,
    /// Its risk is `high` if there is a finding.
    plan: ResourcePlan,
    state_diff: Option<Text<262_144>>,
    plan_digest: Sha256,
    no_change: bool,
    drift: Drift,
}

/// Decides about requests for one device. See the [crate documentation](crate).
///
/// Every `now` is the uptime of the device. A smaller value than before counts as no
/// time passed.
pub struct RouterdEngine<A> {
    adapter: A,
    store_epoch: Uuid,
    boot_id: Uuid,
    policy: LocalPolicy,
    ledger: Ledger,
    replay: ReplayLimits,
    signer: Box<dyn DeviceSigner + Send + Sync>,
    /// Oldest first. Only the last one can be open.
    records: VecDeque<Record>,
    now: Duration,
    /// `None` in an engine without commit-confirm, which refuses every change.
    writes: Option<commit::Writes<A>>,
    /// `None` in an engine without telemetry, which refuses `telemetry.subscribe`.
    telemetry: Option<Reporting>,
}

fn refuse<T>(code: ErrorCode, message: impl Into<String>) -> Result<T, ProtocolError> {
    Err(ProtocolError::new(code, message))
}

/// Whether this is a person at the device itself.
fn check_local(auth: &AuthContext) -> Result<(), ProtocolError> {
    if auth.principal == Principal::LocalAdmin {
        return Ok(());
    }
    refuse(
        ErrorCode::GrantMissing,
        "only possible on the device itself",
    )
}

/// Prefix the paths of a finding inside the document of a request.
fn in_request(mut error: ProtocolError) -> ProtocolError {
    for path in error.details.iter_mut().filter_map(|d| d.path.as_mut()) {
        path.insert_str(0, "/desired/state");
    }
    error
}

impl<A: Adapter> RouterdEngine<A> {
    /// Refuses a history that contradicts itself and an adapter whose capabilities
    /// break the contract.
    pub fn new(adapter: A, config: EngineConfig) -> Result<Self, ProtocolError> {
        let engine = Self {
            adapter,
            store_epoch: config.store_epoch,
            boot_id: config.boot_id,
            policy: config.policy,
            ledger: Ledger::load(config.history)?,
            replay: config.replay,
            signer: config.signer,
            records: VecDeque::new(),
            now: Duration::ZERO,
            writes: None,
            telemetry: None,
        };
        engine.capabilities()?;
        Ok(engine)
    }

    pub fn adapter(&self) -> &A {
        &self.adapter
    }

    /// The platform. Its state may change at any time, so every request reads it again.
    pub fn adapter_mut(&mut self) -> &mut A {
        &mut self.adapter
    }

    /// What a store has to keep. Transaction records are not part of it: after a
    /// restart their `tx.stage` fails, because `head_generation` moved.
    pub fn history(&self) -> History {
        self.ledger.export()
    }

    pub fn revision(&self) -> Revision {
        Revision {
            store_epoch: self.store_epoch.clone(),
            confirmed_generation: self.ledger.confirmed(),
            confirmed_digest: self.ledger.lkg().map(|entry| entry.digest.clone()),
            head_generation: self.ledger.head(),
        }
    }

    /// Capability report with its digest, checked against the contract.
    pub fn capabilities(&self) -> Result<CapabilityReport, ProtocolError> {
        let probe = self.adapter.probe();
        let mut report = CapabilityReport {
            digest: Sha256::new("0".repeat(64))?,
            backend: probe.backend,
            desired_state_schemas: probe.desired_state_schemas,
            operations: OPERATIONS.map(str::to_owned).to_vec(),
            resources: probe.resources,
            recovery: probe.recovery,
            limits: probe.limits,
        };
        if self.writes.is_some() && can_write(&report) {
            report
                .operations
                .extend(WRITE_OPERATIONS.map(str::to_owned));
        }
        if self.telemetry.is_some() {
            report.operations.push(SUBSCRIBE.to_owned());
        }
        report.validate()?;
        report.digest = digest_without(&report, "digest")?;
        Ok(report)
    }

    pub fn status(&mut self, now: Duration) -> Result<Status, ProtocolError> {
        self.advance(now);
        self.report_transactions();
        Ok(self.status_at(Duration::ZERO))
    }

    /// Status for a session that was opened at this time.
    fn status_at(&self, opened: Duration) -> Status {
        let open = self.open().map(|t| self.present(t, opened));
        let pending = open
            .as_ref()
            .filter(|t| t.state == TransactionState::AppliedPending);
        let applied_generation = pending.map_or(self.ledger.confirmed(), |t| t.generation);
        // In the middle of a change there is nothing to compare with.
        let settled = pending.is_none_or(|t| t.phase == Some(Phase::Applied));
        let drift = settled
            .then(|| self.observe(self.ledger.get(applied_generation)).ok())
            .flatten()
            .map_or(
                Drift {
                    state: DriftState::Unknown,
                    digest: None,
                    items: Vec::new(),
                },
                |observation| observation.drift,
            );
        Status {
            revision: self.revision(),
            applied_generation,
            open_transaction: open,
            write_block: self.write_block(),
            drift,
            boot_id: self.boot_id.clone(),
            uptime_ms: u64::try_from(self.now.as_millis()).unwrap_or(u64::MAX),
        }
    }

    /// Answer a request from a session of which nobody knows the age. It counts as
    /// opened before every apply, so it never sees a confirm challenge.
    ///
    /// Without commit-confirm nothing here changes the device, the generations or a
    /// transaction.
    pub fn handle(&mut self, auth: &AuthContext, request: &Request, now: Duration) -> Response {
        let session = Session {
            auth,
            opened: Duration::ZERO,
        };
        self.handle_session(session, request, now)
    }

    /// Answer a request from a session.
    pub fn handle_session(
        &mut self,
        session: Session<'_>,
        request: &Request,
        now: Duration,
    ) -> Response {
        let result = self.dispatch(session, &request.operation, now);
        self.report_transactions();
        result
            .map(|result| Response {
                id: request.id,
                result: Some(result),
                error: None,
            })
            .unwrap_or_else(|error| Response::failed(request.id, error))
    }

    fn dispatch(
        &mut self,
        session: Session<'_>,
        operation: &Operation,
        now: Duration,
    ) -> Result<Map<String, Value>, ProtocolError> {
        let auth = session.auth;
        auth.authorize(operation.required_grant())?;
        if operation.is_local_only() {
            check_local(auth)?;
        }
        self.advance(now);
        self.check_running()?;
        match operation {
            Operation::CapabilitiesGet(_) => object(&self.capabilities()?),
            Operation::StatusGet(_) => object(&self.status_at(session.opened)),
            Operation::StateObserve(params) => object(&self.observed_state(params)?),
            Operation::GenerationGet(params) => object(&self.generation(params.generation)?),
            Operation::GenerationList(params) => object(&self.generations(params)),
            Operation::ConfigPlan(params) => object(&self.plan(auth, params, now)?),
            Operation::TxGet(params) => {
                let transaction = self.find(&params.transaction_id)?;
                object(&self.present(transaction, session.opened))
            }
            Operation::TxStage(params) if self.writes.is_some() => {
                object(&self.stage(auth, params, now)?)
            }
            Operation::TxApply(params) if self.writes.is_some() => {
                object(&self.apply(auth, params, now)?)
            }
            Operation::TxConfirm(params) if self.writes.is_some() => {
                object(&self.confirm(session, params, now)?)
            }
            Operation::TxRevert(params) if self.writes.is_some() => {
                object(&self.revert(auth, params, now)?)
            }
            Operation::ExposureReset(_) => {
                self.reset_exposure(auth, now)?;
                object(&self.status_at(session.opened))
            }
            Operation::TxStage(_)
            | Operation::TxApply(_)
            | Operation::TxConfirm(_)
            | Operation::TxRevert(_) => refuse(
                ErrorCode::WriteBlocked,
                "changes need commit-confirm, which is not armed on this device",
            ),
            Operation::TelemetrySubscribe(params) if self.telemetry.is_some() => {
                object(&self.subscribe(auth, params)?)
            }
            Operation::LogsRead(_)
            | Operation::ActionRun(_)
            | Operation::TelemetrySubscribe(_)
            | Operation::IdentityCorePin(_) => refuse(
                ErrorCode::OperationUnsupported,
                "this build does not have the operation",
            ),
        }
    }

    /// `config.plan`: check a document and compare it with the running state.
    ///
    /// Allocates nothing. A problem of the request, such as a stale revision, is an
    /// error. A problem of the document gives a report with `valid: false`, the reasons
    /// in `diagnostics` with paths relative to the document, and `high` risk.
    ///
    /// The report compares the document with what the device runs. While that can be a
    /// configuration that nobody has confirmed there is no plan: Core could apply the harmful
    /// part of a document, and get a signed plan for all of it that does not show this part.
    pub fn plan(
        &mut self,
        auth: &AuthContext,
        params: &ConfigPlan,
        now: Duration,
    ) -> Result<PlanReport, ProtocolError> {
        auth.authorize(Grant::Plan)?;
        self.advance(now);
        params.validate()?;
        let base = self.revision();
        base.check_expected(&params.expected)?;
        self.check_settled()?;
        let (document, document_digest) = self.resolve(&params.desired)?;
        let mut evaluation = self.evaluate(&document, &document_digest, &base)?;

        let mut diagnostics = evaluation.contract;
        diagnostics.append(&mut evaluation.findings);
        let valid = diagnostics.is_empty();
        let unsigned = DeviceSignature {
            key_id: Sha256::new("0".repeat(64))?,
            signature: routerd_protocol::transaction::Signature::new("-")?,
        };
        let mut report = PlanReport {
            plan_digest: evaluation.plan_digest,
            capability_digest: evaluation.capabilities.digest,
            base,
            valid,
            no_change: evaluation.no_change,
            affected: evaluation.plan.affected,
            diagnostics,
            state_diff: evaluation.state_diff,
            risk: evaluation.plan.risk,
            management_touched: evaluation.plan.management_touched,
            external_effects: evaluation.plan.external_effects,
            device_signature: unsigned,
        };
        report.device_signature = self
            .signer
            .sign(DevicePurpose::Plan, &signed_text(&report)?)?;
        Ok(report)
    }

    /// Allocate a generation for a document, keep it as the candidate and validate it.
    ///
    /// The `transaction_id` is the idempotency key. The same request returns the
    /// transaction as it is now, and another request under the same ID is refused.
    /// Without commit-confirm this is **not** reachable through [`handle`](Self::handle),
    /// and the candidate exists in memory only.
    pub fn stage(
        &mut self,
        auth: &AuthContext,
        params: &ConfigStage,
        now: Duration,
    ) -> Result<StageResult, ProtocolError> {
        auth.authorize(Grant::Change)?;
        self.advance(now);
        self.check_running()?;
        params.validate()?;
        let fingerprint = digest(&json!({
            "principal": auth.principal.to_string(),
            "operation": "tx.stage",
            "params": to_canonical(params)?,
        }))?;
        if let Some(record) = self.record(&params.transaction_id) {
            if record.fingerprint != fingerprint {
                return refuse(
                    ErrorCode::IdempotencyConflict,
                    "the transaction ID was used for another request",
                );
            }
            return Ok(self.stage_result(record));
        }
        if !self.ledger.is_adopted() {
            return refuse(
                ErrorCode::WriteBlocked,
                "the platform configuration was not adopted",
            );
        }
        self.revision().check_expected(&params.expected)?;
        if let Some(open) = self.open() {
            return refuse(
                ErrorCode::TransactionOpen,
                format!("transaction {} is open", open.transaction_id),
            );
        }
        self.check_writable()?;
        let (document, document_digest) = self.resolve(&params.desired)?;
        let evaluation = self.evaluate(&document, &document_digest, &self.revision())?;
        if !can_write(&evaluation.capabilities) {
            return refuse(ErrorCode::WriteBlocked, "the device is read-only");
        }
        if let Some(finding) = evaluation.contract.into_iter().next() {
            return Err(in_request(finding));
        }
        if evaluation.drift.state != DriftState::None
            && (evaluation.drift.digest.is_none() || evaluation.drift.digest != params.drift_digest)
        {
            return refuse(
                ErrorCode::DriftDetected,
                "the device was changed outside of routerd, see its status",
            );
        }

        let mut transaction = None;
        if !evaluation.no_change {
            let base_generation = self.ledger.confirmed();
            let kept = usize::try_from(evaluation.capabilities.limits.generations_kept)
                .unwrap_or(usize::MAX);
            let generation = self.allocate(document, document_digest.clone(), kept)?;
            let valid = evaluation.findings.is_empty();
            let state = if valid {
                TransactionState::Validated
            } else {
                TransactionState::Failed
            };
            self.ledger.advance(generation, state)?;
            transaction = Some(TransactionStatus {
                transaction_id: params.transaction_id.clone(),
                generation,
                base_generation,
                state,
                phase: None,
                applied: false,
                principal: auth.principal.to_string(),
                actor: params.actor.clone(),
                document_digest,
                plan_digest: valid.then_some(evaluation.plan_digest),
                affected: evaluation
                    .plan
                    .affected
                    .into_iter()
                    .map(|a| a.resource)
                    .collect(),
                risk: Some(evaluation.plan.risk),
                management_touched: evaluation.plan.management_touched,
                external_effects: evaluation.plan.external_effects,
                checks: Vec::new(),
                remaining_ms: None,
                // Issued together with the apply that it approves.
                apply_challenge: None,
                confirm_challenge: None,
                required_evidence: self
                    .accepted_evidence(valid && evaluation.plan.risk == RiskClass::Low),
                reason: (!valid).then_some(EndReason::Validation),
                error: evaluation.findings.into_iter().next().map(in_request),
            });
        }
        let is_open = transaction
            .as_ref()
            .is_some_and(|t: &TransactionStatus| !t.state.is_decided());
        let record = Record {
            id: params.transaction_id.clone(),
            fingerprint,
            transaction,
            drift: evaluation.drift.digest,
            staged: self.now,
            finished: (!is_open).then_some(self.now),
            reported: None,
        };
        self.store_staged(&record)?;
        let result = self.stage_result(&record);
        self.records.push_back(record);
        self.prune();
        Ok(result)
    }

    fn stage_result(&self, record: &Record) -> StageResult {
        StageResult {
            no_change: record.transaction.is_none(),
            transaction: record
                .transaction
                .as_ref()
                .map(|t| self.present(t, Duration::ZERO)),
        }
    }

    /// Give up a candidate that was never applied. Repeating it returns the reverted
    /// transaction. Use [`revert`](Self::revert) if the engine has commit-confirm.
    pub fn abandon(
        &mut self,
        auth: &AuthContext,
        params: &ConfigRevert,
        now: Duration,
    ) -> Result<TransactionStatus, ProtocolError> {
        auth.authorize(Grant::Decide)?;
        self.advance(now);
        let transaction = self.find(&params.transaction_id)?;
        if transaction.generation != params.generation {
            return refuse(
                ErrorCode::StaleGeneration,
                "the transaction has another generation",
            );
        }
        if transaction.state == TransactionState::Reverted {
            return Ok(transaction.clone());
        }
        transaction
            .state
            .transition_to(TransactionState::Reverted)?;
        if transaction.state == TransactionState::AppliedPending {
            return refuse(ErrorCode::Internal, "an applied change needs a revert");
        }
        // First, so that a repeated request tries it again after an error.
        self.record_end(EndReason::Requested)?;
        self.end_open(EndReason::Requested)?;
        self.find(&params.transaction_id).cloned()
    }

    /// Transaction by its ID, as `tx.get` shows it to a session from before the apply.
    pub fn transaction(&self, id: &Uuid) -> Result<TransactionStatus, ProtocolError> {
        self.find(id)
            .map(|transaction| self.present(transaction, Duration::ZERO))
    }

    fn find(&self, id: &Uuid) -> Result<&TransactionStatus, ProtocolError> {
        self.record(id)
            .and_then(|record| record.transaction.as_ref())
            .ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::TransactionUnknown,
                    "the device does not know the transaction",
                )
            })
    }

    fn record(&self, id: &Uuid) -> Option<&Record> {
        self.records.iter().rev().find(|record| record.id == *id)
    }

    fn open(&self) -> Option<&TransactionStatus> {
        let last = self.records.back().filter(|r| r.finished.is_none())?;
        last.transaction.as_ref()
    }

    /// Move the clock and give up a candidate that waited too long.
    fn advance(&mut self, now: Duration) {
        self.now = self.now.max(now);
        self.refresh();
        let expired = self.records.back().is_some_and(|record| {
            let waits = record
                .transaction
                .as_ref()
                .is_some_and(|t| t.state == TransactionState::Validated);
            waits
                && record.finished.is_none()
                && self.now.saturating_sub(record.staged) >= STAGE_TIMEOUT
        });
        if expired {
            // If the disk refuses, the next start comes to the same outcome. The candidate does not
            // wait for that.
            let _ = self.record_end(EndReason::StageExpired);
            // Cannot fail: an open record always has a validated candidate.
            let ended = self.end_open(EndReason::StageExpired);
            debug_assert!(ended.is_ok(), "{ended:?}");
        }
        self.prune();
    }

    /// Journal that the open candidate is given up.
    fn record_end(&mut self, reason: EndReason) -> Result<(), ProtocolError> {
        let Some(open) = self.open() else {
            return refuse(ErrorCode::Internal, "no transaction is open");
        };
        let decision = Decision {
            transaction_id: open.transaction_id.clone(),
            generation: open.generation,
            state: TransactionState::Reverted,
            reason: Some(reason),
            evidence: None,
            exposure_ms: None,
        };
        self.store_abandoned(decision)
    }

    fn end_open(&mut self, reason: EndReason) -> Result<(), ProtocolError> {
        let Some(record) = self.records.back_mut().filter(|r| r.finished.is_none()) else {
            return refuse(ErrorCode::Internal, "no transaction is open");
        };
        record.finished = Some(self.now);
        if let Some(transaction) = &mut record.transaction {
            transaction.state = transaction
                .state
                .transition_to(TransactionState::Reverted)?;
            transaction.reason = Some(reason);
            self.ledger
                .advance(transaction.generation, TransactionState::Reverted)?;
        }
        Ok(())
    }

    fn prune(&mut self) {
        while let Some(finished) = self.records.front().and_then(|record| record.finished) {
            let old = self.records.len() > self.replay.min_records
                && self.now.saturating_sub(finished) >= self.replay.min_age;
            if !old && self.records.len() <= self.replay.max_records {
                break;
            }
            self.records.pop_front();
        }
    }

    /// Document and verified digest of a request.
    fn resolve(&self, desired: &DesiredSource) -> Result<(DesiredState, Sha256), ProtocolError> {
        match desired {
            DesiredSource::Document {
                state,
                digest: claimed,
            } => {
                let actual = digest(state)?;
                if actual != *claimed {
                    return Err(ProtocolError::at(
                        ErrorCode::SchemaInvalid,
                        "/desired/digest",
                        "not the digest of the document",
                    ));
                }
                Ok((state.as_ref().clone(), actual))
            }
            DesiredSource::Restore(generation) => match self.ledger.get(*generation) {
                Some(entry) => Ok((entry.stored.document.clone(), entry.digest.clone())),
                None => Err(not_stored("/desired/restore_generation")),
            },
        }
    }

    /// Read the device and compare it with a generation. Without one, everything
    /// belongs to the platform.
    fn observe(&self, expected: Option<&Entry>) -> Result<Observation, ProtocolError> {
        let running = self.adapter.observe()?;
        let expected = expected.map(|entry| &entry.stored.document.resources);
        let mut current = Resources::default();
        let mut items = Vec::new();
        let mut differences = Map::new();
        let running_map = to_map(&running)?;
        let expected_map = expected.map(to_map).transpose()?.unwrap_or_default();
        for kind in ResourceKind::ALL {
            if !expected.is_some_and(|resources| is_managed(resources, kind)) {
                hand_back(&mut current, kind);
                continue;
            }
            copy(&running, &mut current, kind);
            let id = kind.as_str();
            if running_map.get(id) != expected_map.get(id) {
                items.push(DriftItem {
                    resource: capability(kind),
                    message: "differs from the applied generation".to_owned(),
                });
                let found = running_map.get(id).cloned().unwrap_or(Value::Null);
                differences.insert(id.to_owned(), found);
            }
        }
        let drift = Drift {
            state: if items.is_empty() {
                DriftState::None
            } else {
                DriftState::Detected
            },
            digest: (!items.is_empty())
                .then(|| digest(&differences))
                .transpose()?,
            items,
        };
        Ok(Observation { current, drift })
    }

    fn evaluate(
        &self,
        document: &DesiredState,
        document_digest: &Sha256,
        base: &Revision,
    ) -> Result<Evaluation, ProtocolError> {
        let capabilities = self.capabilities()?;
        let context = Context {
            capabilities: &capabilities,
            policy: &self.policy,
        };
        let resources = &document.resources;
        let Observation { current, drift } = self.observe(self.ledger.lkg())?;

        let contract: Vec<ProtocolError> = capabilities
            .check_desired_state(document)
            .err()
            .into_iter()
            .collect();
        let floor = ResourcePlan::between(context, &current, resources)?;
        let mut findings = self.policy.check(resources);
        if !self.policy.management.is_empty() {
            match self.adapter.links() {
                Ok(links) => findings.extend(self.policy.check_ports(resources, &links)),
                // Without the ports nobody knows where management is.
                Err(error) => findings.push(error),
            }
        }
        findings.extend(check::check(resources));
        if contract.is_empty() {
            // An adapter only sees documents that it claims to support.
            for finding in self.adapter.validate(context, document) {
                if !findings.contains(&finding) {
                    findings.push(finding);
                }
            }
            let checkers = self.adapter.checkers();
            let changed = |kind: &ResourceKind| {
                let id = kind.as_str();
                floor.affected.iter().any(|a| a.resource.as_str() == id)
            };
            findings.extend(
                ResourceKind::ALL
                    .into_iter()
                    .filter(|kind| is_managed(resources, *kind) && changed(kind))
                    .filter(|kind| !checkers.contains(kind))
                    .map(|kind| {
                        ProtocolError::at(
                            ErrorCode::AdapterCheckFailed,
                            format!("/resources/{}", kind.as_str()),
                            "the device has no working checker for this resource",
                        )
                    }),
            );
        }

        findings.truncate(MAX_FINDINGS);

        let mut plan = self
            .adapter
            .plan(context, &current, resources)?
            .at_least(floor);
        if !contract.is_empty() || !findings.is_empty() {
            plan.risk = RiskClass::High;
        }
        // Nobody can approve an invalid document, and its findings need the space in the frame.
        let state_diff = if contract.is_empty() && findings.is_empty() {
            state_diff::between(&current, resources, capabilities.limits.max_frame_bytes)?
        } else {
            None
        };
        let plan_digest = PlanContent {
            base,
            document_digest,
            capability_digest: &capabilities.digest,
            affected: &plan.affected,
            risk: plan.risk,
            management_touched: plan.management_touched,
            external_effects: &plan.external_effects,
            state_diff: state_diff.as_ref(),
        }
        .digest()?;
        // The same document on a drifted device is a change, because it would undo
        // the drift.
        let same = self
            .ledger
            .lkg()
            .is_some_and(|entry| entry.digest == *document_digest);
        Ok(Evaluation {
            contract,
            findings,
            no_change: same && drift.state == DriftState::None,
            plan,
            state_diff,
            plan_digest,
            capabilities,
            drift,
        })
    }

    fn observed_state(&self, params: &ObserveParams) -> Result<ObservedState, ProtocolError> {
        let capabilities = self.capabilities()?;
        let readable = |kind: ResourceKind| {
            capabilities
                .resource(kind.as_str())
                .is_some_and(|r| r.access != Access::None)
        };
        let running = self.adapter.observe()?;
        let mut resources = Resources::default();
        let wanted = if params.resources.is_empty() {
            ResourceKind::ALL
                .into_iter()
                .filter(|k| readable(*k))
                .collect()
        } else {
            params.resources.clone()
        };
        for kind in wanted {
            if !readable(kind) {
                return refuse(
                    ErrorCode::CapabilityMissing,
                    format!("{} cannot be read on this device", kind.as_str()),
                );
            }
            copy(&running, &mut resources, kind);
        }
        Ok(ObservedState {
            resources,
            drift: self.observe(self.ledger.lkg())?.drift,
        })
    }

    fn generation(&self, generation: Generation) -> Result<GenerationRecord, ProtocolError> {
        let entry = self
            .ledger
            .get(generation)
            .ok_or_else(|| not_stored("/generation"))?;
        Ok(GenerationRecord {
            summary: summary(entry),
            document: entry.stored.document.clone(),
        })
    }

    fn generations(&self, params: &GenerationListParams) -> GenerationList {
        GenerationList {
            items: self
                .ledger
                .newest()
                .filter(|entry| {
                    params
                        .before
                        .is_none_or(|before| entry.stored.generation < before)
                })
                .take(params.limit.get().into())
                .map(summary)
                .collect(),
        }
    }
}

fn summary(entry: &Entry) -> GenerationSummary {
    GenerationSummary {
        generation: entry.stored.generation,
        base_generation: entry.stored.base_generation,
        state: entry.stored.state,
        document_digest: entry.digest.clone(),
    }
}

fn not_stored(path: &str) -> ProtocolError {
    ProtocolError::at(
        ErrorCode::SchemaInvalid,
        path,
        "the device has no document for this generation",
    )
}

/// A device can write only if a revert survives everything the contract lists.
fn can_write(capabilities: &CapabilityReport) -> bool {
    capabilities
        .resources
        .iter()
        .any(|r| r.access == Access::Write)
        && RevertSurvives::ALL
            .iter()
            .all(|event| capabilities.recovery.revert_survives.contains(event))
}

fn object(value: &impl serde::Serialize) -> Result<Map<String, Value>, ProtocolError> {
    match serde_json::to_value(value) {
        Ok(Value::Object(map)) => Ok(map),
        _ => refuse(ErrorCode::Internal, "the result does not encode"),
    }
}

fn digest_without(value: &impl serde::Serialize, field: &str) -> Result<Sha256, ProtocolError> {
    let mut map = object(value)?;
    map.remove(field);
    digest(&map)
}

/// What `plan_digest` names: the document, what it was compared with, and everything that an
/// operator is told about the change.
///
/// The transaction gets its digest from the stage and not from Core. So a signed plan that
/// tells something else about the same document has another digest than the transaction.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct PlanContent<'a> {
    pub base: &'a Revision,
    pub document_digest: &'a Sha256,
    pub capability_digest: &'a Sha256,
    pub affected: &'a [AffectedResource],
    pub risk: RiskClass,
    pub management_touched: bool,
    pub external_effects: &'a [ExternalEffect],
    pub state_diff: Option<&'a Text<262_144>>,
}

impl<'a> PlanContent<'a> {
    /// What a report says about the document with this digest, which is not in the report.
    pub fn of(report: &'a PlanReport, document_digest: &'a Sha256) -> Self {
        // Every field is named, so that a new one cannot be forgotten here.
        let PlanReport {
            plan_digest: _,
            capability_digest,
            base,
            // A transaction with a digest is valid and changes something.
            valid: _,
            no_change: _,
            diagnostics: _,
            affected,
            state_diff,
            risk,
            management_touched,
            external_effects,
            device_signature: _,
        } = report;
        Self {
            base,
            document_digest,
            capability_digest,
            affected,
            risk: *risk,
            management_touched: *management_touched,
            external_effects,
            state_diff: state_diff.as_ref(),
        }
    }

    pub fn digest(&self) -> Result<Sha256, ProtocolError> {
        digest(self)
    }
}

/// What the device signs: the canonical plan without `device_signature`.
pub fn signed_text(report: &PlanReport) -> Result<String, ProtocolError> {
    let mut map = object(report)?;
    map.remove("device_signature");
    to_canonical(&map)
}
