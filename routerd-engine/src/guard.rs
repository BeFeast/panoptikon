//! The guard: the only code that reverts an applied change on a running device.
//!
//! It is a process of its own. It needs neither routerd nor Core, loads what it has to
//! restore before the first change is made, and decides with the boot-scoped clock.
//!
//! [`Guard::poll`] does what is due and returns when to call it again. It never waits.
//!
//! # Reset
//!
//! A revert that is due needs the way back: from memory, or else from the store. If neither
//! gives a live state that verifies, only a boot leads to a safe state. The guard then writes
//! [`ResetRequest`] to tmpfs. That record is the whole interface. The guard resets nothing,
//! and something with the privilege to do it has to follow the record. **Planned:** nothing in
//! this repository does.
//!
//! It asks only if all of this holds:
//!
//! - The store has not given the way back for [`RESET_PATIENCE`] and [`RESET_ATTEMPTS`]. The
//!   wait between two attempts starts again at 1 s when the store fails, so they fit in.
//! - No guard has restored and verified the live state. See [`Taint`].
//! - The change was acknowledged in this boot. The settle step removes the acknowledgement,
//!   so after a reset nothing asks again until somebody applies another change. This is the
//!   protection against a loop. It needs no counter on the disk that has just failed.

use std::time::Duration;

use routerd_protocol::common::{Generation, Uuid};
use routerd_protocol::transaction::{EndReason, Phase};

use crate::adapter::WriteAdapter;
use crate::host::{CrashPoint, File, Host, StoreFault, Target};
use crate::store::{
    Active, BootOk, Decision, GuardAck, Image, Lkg, ResetRequest, RevertRequest, Store, Taint,
    TxRecord,
};

/// How long the lock may stay busy after a revert is due.
pub const LOCK_PATIENCE: Duration = Duration::from_secs(2);
/// How long the guard tries to get the lock after it has killed routerd.
pub const FENCE_GRACE: Duration = Duration::from_secs(2);
/// Time between two attempts to get the lock.
pub const LOCK_RETRY: Duration = Duration::from_millis(50);
/// Time between two looks at the store.
pub const IDLE_POLL: Duration = Duration::from_secs(1);
/// Longest time between two attempts to restore.
pub const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// How long reads may fail with an error before the guard goes on without the store. An error
/// comes back at once, and the next read can work. It fits between a deadline and the end of
/// [`FENCE_GRACE`], also after routerd had to be killed.
pub const READ_PATIENCE: Duration = Duration::from_secs(1);
/// Least number of looks at the store that fail before that. Errors can be slow too, so the
/// end of [`FENCE_GRACE`] counts without this number.
pub const READ_ATTEMPTS: u32 = 3;
/// The same without a clock.
const READ_ATTEMPTS_UNTIMED: u32 = 20;

/// How long a due revert must have been impossible before the guard asks for a reset. A disk
/// command that times out, 30 s by default on Linux, and the recovery after it fit in.
pub const RESET_PATIENCE: Duration = Duration::from_secs(60);
/// Least number of attempts in that time. After a pause of the whole machine the clock alone
/// proves nothing.
pub const RESET_ATTEMPTS: u32 = 5;

/// Attempts that make up [`FENCE_GRACE`] when there is no clock to measure it.
const FENCE_ATTEMPTS: u32 = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardState {
    /// Nothing is pending.
    Idle,
    /// A transaction is pending and the way back is in memory.
    Armed,
    /// A transaction is pending and there is no usable way back, so it is not
    /// acknowledged and routerd will not start.
    Unready,
    /// A revert is due and routerd still has the lock.
    Fencing,
    /// The live state is the LKG, and the store does not know it yet.
    RestoredLive,
    /// The live state is not the LKG. The guard keeps trying.
    Restoring,
    /// The recovery profile is active.
    Recovery,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub state: GuardState,
    /// Call [`Guard::poll`] again after this time at the latest.
    pub next: Duration,
    /// The guard has asked for a [reset](self#reset), and nothing has made it needless yet.
    pub reset: bool,
    /// Outcome that this call recorded.
    pub decided: Option<Decision>,
}

/// Everything a revert needs without the disk. It is the way back of one transaction to
/// one LKG and must not be used for any other.
struct Armed {
    transaction_id: Uuid,
    lkg: Generation,
    image: Image,
}

struct Fence {
    reason: EndReason,
    since: Option<Duration>,
    killed: Option<Duration>,
    attempts: u32,
    /// The store does not answer. It is not asked again before the lock is free.
    hung: bool,
}

/// The store answers reads with errors.
struct Failing {
    /// `None` without a clock.
    since: Option<Duration>,
    /// Looks at the store that have failed.
    attempts: u32,
    /// No read starts after this. Known once the revert is due.
    limit: Option<Duration>,
}

pub struct Guard<A> {
    adapter: A,
    store: Store,
    armed: Option<Armed>,
    fence: Option<Fence>,
    /// The transaction whose LKG was restored from memory.
    restored_live: Option<Uuid>,
    /// Time of the next attempt and the wait after it.
    backoff: Option<(Duration, Duration)>,
    /// Since when the due revert has been impossible, and the attempts since.
    stuck: Option<(Duration, u32)>,
    /// The request for a reset is written.
    asked: bool,
    failing: Option<Failing>,
    /// A read has failed with an error in this look.
    unread: bool,
}

/// The end of [`LOCK_PATIENCE`] and [`FENCE_GRACE`] for a revert.
fn end_of(due: Option<Duration>) -> Option<Duration> {
    due.map(|due| due + LOCK_PATIENCE + FENCE_GRACE)
}

fn report(state: GuardState, next: Duration) -> Report {
    Report {
        state,
        next,
        reset: false,
        decided: None,
    }
}

impl<A: WriteAdapter> Guard<A> {
    pub fn new(adapter: A, host: Box<dyn Host + Send>) -> Self {
        Self {
            adapter,
            store: Store::for_recovery(host),
            armed: None,
            fence: None,
            restored_live: None,
            backoff: None,
            stuck: None,
            asked: false,
            failing: None,
            unread: false,
        }
    }

    pub fn poll(&mut self) -> Report {
        self.unread = false;
        let result = self.look();
        Report {
            reset: self.asked,
            ..result
        }
    }

    fn look(&mut self) -> Report {
        if matches!(self.store.read(File::Active), Ok(Some(Active::Recovery))) {
            self.forget();
            return report(GuardState::Recovery, IDLE_POLL);
        }
        if self.fence.as_ref().is_some_and(|fence| fence.hung) {
            return self.poll_hung();
        }
        if let Some((reason, due)) = self.fencing() {
            // What the store says counts only with the lock, and to ask it can take a second.
            return self.revert(reason, due);
        }
        if self.is_over() && self.stuck.is_none() && self.has_copy() {
            self.unread = true;
            return self.revert(EndReason::Deadline, None);
        }
        let tx = match self.store.tx() {
            Ok(None) => return self.idle(),
            Ok(Some(tx)) => tx,
            // Undecided, and nobody knows until when. The LKG wins.
            Err(StoreFault::Corrupt) => {
                let ack = self.store.read::<GuardAck>(File::GuardAck).ok().flatten();
                self.keep_only(ack.map(|ack| ack.transaction_id).as_ref());
                return self.revert(EndReason::ApplyError, None);
            }
            Err(StoreFault::Dead) => return report(GuardState::Idle, IDLE_POLL),
            Err(fault) => {
                self.read_error(fault);
                return self.poll_hung();
            }
        };
        self.keep_only(Some(&tx.transaction_id));
        if let Some((reason, due)) = self.trigger(&tx) {
            // With the lock, the revert reads what it needs and has more time for it.
            if self.wait().is_some() || !self.store.host_mut().try_lock() {
                // Fencing may end without the disk. If this fails, so does the revert.
                let _ = self.prepare(&tx);
            }
            return self.revert(reason, due);
        }
        // routerd holds the lock from before it writes this phase until it leaves it. If
        // the lock is free, it died on the way.
        if tx.phase == Phase::Applying && self.store.host_mut().try_lock() {
            let still = self
                .store
                .tx()
                .is_ok_and(|now| now.is_some_and(|now| now.phase == Phase::Applying));
            if still {
                return self.revert_locked(EndReason::ApplyError, None);
            }
            self.store.host_mut().unlock();
            // It has moved on. Look again.
            return report(GuardState::Idle, Duration::ZERO);
        }
        self.arm(tx)
    }

    /// A read of the store has failed. If that is an error and no hang, it is worth another
    /// try. Counted once in a look.
    fn read_error(&mut self, fault: StoreFault) -> StoreFault {
        if !fault.is_fatal() && !self.unread {
            self.unread = true;
            let since = self.store.host().boottime();
            let failing = self.failing.get_or_insert(Failing {
                since,
                attempts: 0,
                limit: None,
            });
            failing.attempts = failing.attempts.saturating_add(1);
        }
        fault
    }

    /// Whether the store answers with errors and the time for the revert is over.
    fn is_over(&self) -> bool {
        let limit = self.failing.as_ref().and_then(|failing| failing.limit);
        let now = self.store.host().boottime();
        now.zip(limit).is_some_and(|(now, limit)| now >= limit)
    }

    /// Whether the copy in memory is for the acknowledged transaction. routerd removes the
    /// acknowledgement when it closes that one and before it starts another.
    fn has_copy(&self) -> bool {
        let ack = self.store.read::<GuardAck>(File::GuardAck).ok().flatten();
        let armed = self.armed.as_ref().map(|armed| &armed.transaction_id);
        armed.is_some() && armed == ack.as_ref().map(|ack| &ack.transaction_id)
    }

    /// The revert that waits for the lock, if nothing has to be read for it now. Without a copy
    /// in memory that is so until routerd is killed.
    fn fencing(&self) -> Option<(EndReason, Option<Duration>)> {
        let fence = self.fence.as_ref()?;
        let waits = if self.armed.is_some() {
            self.has_copy()
        } else {
            fence.attempts == 0 && self.store.exists(File::GuardAck)
        };
        waits.then_some((fence.reason, fence.since))
    }

    /// Whether the store has answered with errors for so long that it counts as one that
    /// hangs. At the end of a fencing one error is enough, because there is no more time.
    fn has_failed(&mut self, due: Option<Duration>) -> bool {
        let now = self.store.host().boottime();
        let Some(failing) = &mut self.failing else {
            return false;
        };
        let (Some(now), Some(since)) = (now, failing.since) else {
            return failing.attempts >= READ_ATTEMPTS_UNTIMED;
        };
        let limit = *failing
            .limit
            .get_or_insert(end_of(due).unwrap_or(since + FENCE_GRACE));
        let is_enough = failing.attempts >= READ_ATTEMPTS;
        now >= limit || is_enough && now.saturating_sub(since) >= READ_PATIENCE
    }

    /// The next regular look, and at the deadline at the latest.
    fn until(&self, deadline_ms: u64) -> Duration {
        let left = self.store.host().boottime().map(|now| {
            let deadline = Duration::from_millis(deadline_ms);
            deadline.saturating_sub(now)
        });
        IDLE_POLL.min(left.unwrap_or(IDLE_POLL))
    }

    /// The store hangs or answers with an error. The acknowledgement on tmpfs still tells which
    /// transaction is open and until when, also to a guard that has just started.
    fn poll_hung(&mut self) -> Report {
        let mut next = IDLE_POLL;
        let due = match self.store.read::<GuardAck>(File::GuardAck) {
            // routerd changes nothing without it, and it goes last when a transaction ends.
            Ok(None) => {
                self.forget();
                return report(GuardState::Idle, IDLE_POLL);
            }
            Ok(Some(ack)) => {
                self.keep_only(Some(&ack.transaction_id));
                if self.restored_live.is_some() {
                    Some((EndReason::Deadline, None))
                } else {
                    next = self.until(ack.deadline_ms);
                    self.overdue(&ack.transaction_id, ack.deadline_ms)
                }
            }
            // Something is open, and nobody knows until when.
            Err(_) => {
                self.keep_only(None);
                Some((EndReason::Deadline, None))
            }
        };
        let Some((reason, due)) = due else {
            let state = if self.armed.is_some() {
                GuardState::Armed
            } else {
                GuardState::Unready
            };
            return report(state, next);
        };
        if self.stuck.is_none() && self.restored_live.is_none() {
            // The waits so far were for a device that refuses the restore.
            self.backoff = None;
        }
        let result = self.revert(reason, due);
        if let Some(fence) = &mut self.fence {
            // An error comes back at once, so that is no reason to stop asking.
            fence.hung |= !self.unread;
        }
        result
    }

    /// Drop what belongs to another transaction than the open one.
    fn keep_only(&mut self, open: Option<&Uuid>) {
        let armed = self.armed.as_ref().map(|armed| &armed.transaction_id);
        let mut known = armed.into_iter().chain(&self.restored_live);
        if known.any(|id| Some(id) != open) {
            self.forget();
        }
    }

    /// Why the transaction has to go back now, and since when.
    fn trigger(&self, tx: &TxRecord) -> Option<(EndReason, Option<Duration>)> {
        if tx.boot_id != self.store.host().boot_id() {
            return Some((EndReason::Reboot, None));
        }
        if tx.phase == Phase::Reverting {
            return Some((tx.reason.unwrap_or(EndReason::ApplyError), None));
        }
        self.overdue(&tx.transaction_id, tx.deadline_ms)
    }

    /// The part of [`trigger`](Self::trigger) that needs no disk.
    fn overdue(&self, id: &Uuid, deadline_ms: u64) -> Option<(EndReason, Option<Duration>)> {
        let Some(now) = self.store.host().boottime() else {
            return Some((EndReason::Deadline, None));
        };
        if let Ok(Some(request)) = self.store.read::<RevertRequest>(File::RevertRequest) {
            if request.transaction_id == *id {
                return Some((request.reason, None));
            }
        }
        let deadline = Duration::from_millis(deadline_ms);
        (now >= deadline).then_some((EndReason::Deadline, Some(deadline)))
    }

    fn forget(&mut self) {
        self.armed = None;
        self.fence = None;
        self.backoff = None;
        self.restored_live = None;
        self.withdraw();
    }

    /// No reset is needed, or not any more.
    fn withdraw(&mut self) {
        self.stuck = None;
        self.asked = false;
        self.failing = None;
        if self.store.exists(File::ResetRequest) {
            let _ = self.store.remove(File::ResetRequest);
        }
    }

    /// The revert is due and impossible now. Ask for a [reset](self#reset) if that has lasted.
    fn ask_for_reset(&mut self) {
        // There is no other clock, and without one nobody knows how long it has lasted.
        let Some(now) = self.store.host().boottime().filter(|_| !self.asked) else {
            return;
        };
        let (since, before) = self.stuck.unwrap_or((now, 0));
        let attempts = before.saturating_add(1);
        self.stuck = Some((since, attempts));
        if attempts < RESET_ATTEMPTS || now.saturating_sub(since) < RESET_PATIENCE {
            return;
        }
        let Ok(Some(ack)) = self.store.read::<GuardAck>(File::GuardAck) else {
            // Not a change of this boot. The boot has loaded the LKG already.
            return;
        };
        let request = ResetRequest {
            transaction_id: ack.transaction_id,
        };
        // A guard before this one can have asked.
        self.asked = self.store.read(File::ResetRequest) == Ok(Some(request.clone()))
            || self.store.replace(File::ResetRequest, &request).is_ok();
    }

    /// Load the way back of the open transaction, unless it is in memory. The LKG can
    /// change only by confirming this transaction, so nothing is read again for that.
    fn prepare(&mut self, tx: &TxRecord) -> Result<(), StoreFault> {
        if self.armed.is_none() {
            let lkg = self.store.lkg()?.ok_or(StoreFault::Corrupt)?;
            self.load(Some(tx), &lkg)?;
        }
        Ok(())
    }

    /// Read the way back, and keep it if the transaction is known.
    fn load(&mut self, tx: Option<&TxRecord>, lkg: &Lkg) -> Result<Image, StoreFault> {
        self.armed = None;
        let image = self.store.revert_image(tx, lkg)?;
        self.armed = tx.map(|tx| Armed {
            transaction_id: tx.transaction_id.clone(),
            lkg: lkg.record.generation,
            image: image.clone(),
        });
        Ok(image)
    }

    /// The way back under the lock. The copy in memory counts only if it was made for
    /// this transaction and for the LKG that the slot names now.
    fn way_back(&mut self, tx: Option<&TxRecord>, lkg: Option<&Lkg>) -> Result<Image, StoreFault> {
        let fits = |armed: &&Armed| {
            tx.is_none_or(|tx| tx.transaction_id == armed.transaction_id)
                && lkg.is_none_or(|lkg| lkg.record.generation == armed.lkg)
        };
        if let Some(armed) = self.armed.as_ref().filter(fits) {
            return Ok(armed.image.clone());
        }
        self.armed = None;
        self.load(tx, lkg.ok_or(StoreFault::Corrupt)?)
    }

    /// Load the way back and tell routerd.
    fn arm(&mut self, tx: TxRecord) -> Report {
        self.fence = None;
        self.withdraw();
        if self.prepare(&tx).is_err() {
            return report(GuardState::Unready, LOCK_RETRY);
        }
        let ack = GuardAck {
            transaction_id: tx.transaction_id.clone(),
            deadline_ms: tx.deadline_ms,
        };
        if self.store.read(File::GuardAck) != Ok(Some(ack.clone())) {
            // In this order, see `settle`: from the first change on, the device runs.
            let written = self
                .store
                .replace(File::Running, &true)
                .and_then(|()| self.store.replace(File::GuardAck, &ack))
                .and_then(|()| self.store.host_mut().reached(CrashPoint::K5));
            if written.is_err() {
                return report(GuardState::Unready, LOCK_RETRY);
            }
        }
        let next = if tx.phase == Phase::Applying {
            LOCK_RETRY
        } else {
            self.until(tx.deadline_ms)
        };
        report(GuardState::Armed, next)
    }

    /// No transaction is open. After a boot, compare the live state with the LKG once. The
    /// same follows when an operator has [decided](crate::taint) about a marker.
    pub(crate) fn idle(&mut self) -> Report {
        self.armed = None;
        self.fence = None;
        self.restored_live = None;
        self.withdraw();
        let Ok(Some(boot)) = self.store.read::<BootOk>(File::BootOk) else {
            return report(GuardState::Idle, IDLE_POLL);
        };
        if !boot.verify {
            self.backoff = None;
            // On OpenWrt this can be before the network step, because nothing had to be
            // verified there.
            if self.store.host().target() == Target::Linux {
                self.mark_running();
            }
            return report(GuardState::Idle, IDLE_POLL);
        }
        if let Some(wait) = self.wait() {
            return report(GuardState::Restoring, wait);
        }
        if !self.store.host_mut().try_lock() {
            return report(GuardState::Restoring, LOCK_RETRY);
        }
        // This process may have waited a long time since it read that. Another guard or an
        // operator can have finished the comparison, and routerd can be in a change.
        let boot = match (self.store.read::<BootOk>(File::BootOk), self.store.tx()) {
            (Ok(Some(boot)), Ok(None)) if boot.verify => boot,
            (Ok(Some(boot)), Err(fault)) if boot.verify && fault != StoreFault::Corrupt => {
                self.store.host_mut().unlock();
                return report(GuardState::Restoring, self.back_off());
            }
            _ => {
                self.store.host_mut().unlock();
                return report(GuardState::Idle, Duration::ZERO);
            }
        };
        self.store.host_mut().needs_time();
        let found = match self.store.lkg() {
            Ok(Some(lkg)) => self
                .store
                .restore_image(&lkg, &boot.taken)
                .map(|image| (lkg, image)),
            Ok(None) => Err(StoreFault::Corrupt),
            Err(fault) => Err(fault),
        };
        // Compare first. After a normal boot there is nothing to do.
        let done = match &found {
            Ok((lkg, image)) => {
                let restored = match &boot.transition {
                    Some(crate::store::BootTransition::Revert(transaction)) => self
                        .adapter
                        .restore_transaction(image, transaction.as_ref()),
                    Some(crate::store::BootTransition::Confirm(transaction)) => {
                        self.adapter.transaction_committed(transaction);
                        self.adapter.verify(image) || self.adapter.restore(image)
                    }
                    None => self.adapter.verify(image) || self.adapter.restore(image),
                };
                restored && self.clear_taint(lkg).is_ok()
            }
            Err(StoreFault::Corrupt) => return self.enter_recovery(),
            Err(_) => false,
        };
        let verified = BootOk {
            verify: false,
            transition: None,
            ..boot
        };
        if done {
            self.mark_running();
        }
        let done = done && self.store.replace(File::BootOk, &verified).is_ok();
        self.store.host_mut().unlock();
        if done {
            self.backoff = None;
            report(GuardState::Idle, IDLE_POLL)
        } else {
            report(GuardState::Restoring, self.back_off())
        }
    }

    /// The LKG runs. The network step can have failed to say so, or an older version did not.
    fn mark_running(&mut self) {
        if !self.store.exists(File::Running) {
            let _ = self.store.replace(File::Running, &true);
        }
    }

    /// [`idle`](Self::idle) once, for an operator who waits for the result. `true` only if
    /// the comparison is recorded and no marker is left.
    pub(crate) fn finish(&mut self) -> bool {
        self.idle();
        let verified = matches!(
            self.store.read::<BootOk>(File::BootOk),
            Ok(Some(BootOk { verify: false, .. }))
        );
        verified && !self.store.exists(File::Taint)
    }

    /// The live state is the LKG, so the marker has no meaning any more.
    fn clear_taint(&mut self, lkg: &Lkg) -> Result<(), StoreFault> {
        if self.store.exists(File::Taint) {
            let active = Active::Generation(lkg.record.generation);
            self.store.replace(File::Active, &active)?;
            self.store.finish_decision(lkg)?;
            self.store.remove(File::Taint)?;
        }
        Ok(())
    }

    /// Time left until the next attempt, if it is not due.
    fn wait(&self) -> Option<Duration> {
        let (at, _) = self.backoff?;
        let now = self.store.host().boottime()?;
        at.checked_sub(now).filter(|left| !left.is_zero())
    }

    fn back_off(&mut self) -> Duration {
        let wait = self
            .backoff
            .map_or(IDLE_POLL, |(_, last)| (last * 2).min(MAX_BACKOFF));
        let now = self.store.host().boottime().unwrap_or_default();
        self.backoff = Some((now + wait, wait));
        wait
    }

    fn revert(&mut self, reason: EndReason, due: Option<Duration>) -> Report {
        if let Some(wait) = self.wait() {
            let state = if self.restored_live.is_some() {
                GuardState::RestoredLive
            } else {
                GuardState::Restoring
            };
            return report(state, wait);
        }
        if self.store.host_mut().try_lock() {
            return self.revert_locked(reason, due);
        }
        if self.restored_live.is_some() {
            return report(GuardState::RestoredLive, IDLE_POLL);
        }
        self.fence(reason, due)
    }

    /// routerd has the lock although a revert is due: wait, kill it, wait again, and
    /// then go on without the lock and without the disk.
    fn fence(&mut self, reason: EndReason, due: Option<Duration>) -> Report {
        let now = self.store.host().boottime();
        let fence = self.fence.get_or_insert(Fence {
            reason,
            since: due.or(now),
            killed: None,
            attempts: 0,
            hung: false,
        });
        let passed = |since: Option<Duration>, limit: Duration| match (now, since) {
            (Some(now), Some(since)) => now.saturating_sub(since) >= limit,
            // Without a clock the patience is over at once.
            _ => true,
        };
        if fence.killed.is_none() && fence.attempts == 0 {
            if !passed(fence.since, LOCK_PATIENCE) {
                return report(GuardState::Fencing, LOCK_RETRY);
            }
            fence.killed = now;
            fence.attempts = 1;
            self.store.host_mut().kill_routerd();
            return report(GuardState::Fencing, Duration::ZERO);
        }
        fence.attempts += 1;
        let over = if now.is_some() && fence.killed.is_some() {
            passed(fence.killed, FENCE_GRACE)
        } else {
            fence.attempts > FENCE_ATTEMPTS
        };
        if over {
            self.restore_from_memory()
        } else {
            report(GuardState::Fencing, LOCK_RETRY)
        }
    }

    /// The store hangs. Bring back the live LKG from memory and leave a marker, so that
    /// nothing writes until store and live state are compared.
    fn restore_from_memory(&mut self) -> Report {
        let mut result = report(GuardState::Restoring, IDLE_POLL);
        let Some(armed) = &self.armed else {
            // This guard started when the store hung already, so it has nothing to restore.
            // The one before it may have done it.
            self.restored_live = self.restored_before();
            if self.restored_live.is_some() {
                self.withdraw();
                result.state = GuardState::RestoredLive;
            } else {
                self.ask_for_reset();
            }
            return result;
        };
        let taint = Taint {
            transaction_id: armed.transaction_id.clone(),
            restored: false,
        };
        // tmpfs. If even that fails, `tx.json` still blocks every new transaction.
        let _ = self.store.replace(File::Taint, &taint);
        if self
            .adapter
            .restore_transaction(&armed.image, Some(&armed.transaction_id))
        {
            self.mark_restored(taint.transaction_id);
            self.backoff = None;
            self.withdraw();
            result.state = GuardState::RestoredLive;
        } else {
            if self.stuck.is_none() {
                // So that enough attempts fit into the time before the request.
                self.backoff = None;
            }
            self.ask_for_reset();
            result.next = self.back_off();
        }
        result
    }

    /// The live state is the LKG. Say so on tmpfs, for a guard that starts after this one.
    fn mark_restored(&mut self, transaction_id: Uuid) {
        let taint = Taint {
            transaction_id: transaction_id.clone(),
            restored: true,
        };
        let _ = self.store.replace(File::Taint, &taint);
        self.restored_live = Some(transaction_id);
    }

    /// The open transaction, if a guard has restored the live state from memory. Nothing can
    /// have changed it since, because the marker blocks every write.
    fn restored_before(&self) -> Option<Uuid> {
        let taint = self.store.read::<Taint>(File::Taint).ok()??;
        let ack = self.store.read::<GuardAck>(File::GuardAck).ok()??;
        (taint.restored && taint.transaction_id == ack.transaction_id)
            .then_some(taint.transaction_id)
    }

    /// Revert under the lock. A confirm that got the lock first wins.
    fn revert_locked(&mut self, reason: EndReason, due: Option<Duration>) -> Report {
        if self.armed.is_none() {
            // A slow store is the only way back, and it is not one that hangs.
            self.store.host_mut().needs_time();
        }
        self.fence = None;
        let result = if self.unread {
            // This look has asked the store already.
            Err(StoreFault::ReadOnly)
        } else {
            self.decide(reason, due)
        };
        self.store.host_mut().unlock();
        match result {
            Ok(result) => result,
            // The lock was free and the disk hangs. The live state cannot wait for it.
            Err(StoreFault::Hung) if self.restored_live.is_none() => self.restore_from_memory(),
            Err(_) if self.restored_live.is_some() => report(GuardState::RestoredLive, IDLE_POLL),
            // One error says nothing. The slot can name the candidate already, and then the
            // copy in memory would undo a confirmed change.
            Err(_) if self.unread => {
                if self.has_failed(due) {
                    self.restore_from_memory()
                } else {
                    report(GuardState::Restoring, LOCK_RETRY)
                }
            }
            Err(_) => {
                let next = self.back_off();
                report(GuardState::Restoring, next)
            }
        }
    }

    fn decide(&mut self, reason: EndReason, due: Option<Duration>) -> Result<Report, StoreFault> {
        let tx = match self.store.tx() {
            // routerd finished it in the meantime.
            Ok(None) => {
                self.forget();
                return Ok(report(GuardState::Idle, IDLE_POLL));
            }
            Ok(tx) => tx,
            Err(StoreFault::Corrupt) => None,
            Err(fault) => return Err(self.read_error(fault)),
        };
        if self.is_over() {
            // This read has worked. There is no time for the others.
            return Err(self.read_error(StoreFault::ReadOnly));
        }
        // Without a copy in memory nothing can be restored sooner.
        let limit = end_of(due).filter(|_| self.armed.is_some());
        let lkg = self.store.lkg_until(limit);
        let lkg = lkg.map_err(|fault| self.read_error(fault))?;
        let (candidate, transaction_id) = match &tx {
            Some(tx) => (Some(tx.generation), Some(tx.transaction_id.clone())),
            None => {
                let journal = self.store.journal();
                let journal = journal.map_err(|fault| self.read_error(fault))?;
                match journal.undecided() {
                    Some(t) => (Some(t.generation), Some(t.transaction_id.clone())),
                    None => (
                        None,
                        self.armed
                            .as_ref()
                            .map(|armed| armed.transaction_id.clone()),
                    ),
                }
            }
        };
        // Before anything else, because from here on a hang falls back to this copy.
        let image = match self.way_back(tx.as_ref(), lkg.as_ref()) {
            Err(fault) if fault.is_fatal() => return Err(fault),
            image => image,
        };
        if image.is_ok() {
            self.stuck = None;
        }
        if let Some(lkg) = lkg
            .as_ref()
            .filter(|lkg| candidate == Some(lkg.record.generation))
        {
            return self.finish_confirmed(tx.as_ref(), lkg, reason, transaction_id.as_ref());
        }
        let image = match image {
            Ok(image) => Some(image),
            Err(StoreFault::Corrupt) => None,
            Err(fault) => return Err(self.read_error(fault)),
        };
        self.failing = None;

        // The disk may refuse this. The next boot selects the LKG without it.
        let tx = tx.map(|tx| TxRecord {
            phase: Phase::Reverting,
            reason: Some(tx.reason.unwrap_or(reason)),
            ..tx
        });
        if let Some(tx) = &tx {
            match self.store.write_tx(tx) {
                Err(fault) if fault.is_fatal() => return Err(fault),
                _ => {}
            }
        }
        let Some(image) = image else {
            let failed = self.restore_failed(tx);
            return Ok(Report {
                decided: failed.decided,
                ..self.enter_recovery()
            });
        };
        if !self
            .adapter
            .restore_transaction(&image, transaction_id.as_ref())
        {
            return Ok(self.restore_failed(tx));
        }
        self.withdraw();
        let reason = tx.as_ref().and_then(|tx| tx.reason).unwrap_or(reason);
        let closed = match &lkg {
            Some(lkg) => self.store.close(tx.as_ref(), lkg, reason),
            None => Err(StoreFault::Corrupt),
        };
        match closed {
            Ok(decided) => {
                self.forget();
                // The live state is the LKG and the store says so too.
                self.store.remove(File::Taint)?;
                Ok(Report {
                    decided,
                    ..report(GuardState::Idle, IDLE_POLL)
                })
            }
            // The device is safe now and after a boot. Only the record is missing.
            Err(_) => {
                let id = tx.map(|tx| tx.transaction_id).or_else(|| {
                    let armed = self.armed.as_ref()?;
                    Some(armed.transaction_id.clone())
                });
                if let Some(transaction_id) = id {
                    self.mark_restored(transaction_id);
                }
                self.back_off();
                Ok(report(GuardState::RestoredLive, IDLE_POLL))
            }
        }
    }

    /// routerd passed the commit point before it ended. Only the cleanup is missing.
    ///
    /// If the live state was restored from memory in the meantime, the marker stays:
    /// the device runs the old LKG and an operator has to decide what is right.
    fn finish_confirmed(
        &mut self,
        tx: Option<&TxRecord>,
        lkg: &Lkg,
        reason: EndReason,
        transaction: Option<&Uuid>,
    ) -> Result<Report, StoreFault> {
        if let Some(transaction) = transaction {
            self.adapter.transaction_committed(transaction);
        }
        let decided = self.store.close(tx, lkg, reason)?;
        self.forget();
        Ok(Report {
            decided,
            ..report(GuardState::Idle, IDLE_POLL)
        })
    }

    /// The transaction has failed, whatever later attempts bring. They go on.
    fn restore_failed(&mut self, tx: Option<TxRecord>) -> Report {
        let mut decided = None;
        if let Some(tx) = tx.filter(|tx| !tx.failed) {
            // If the disk refuses, the next attempt records it.
            decided = self.store.fail(&tx).ok();
            if decided.is_some() {
                let _ = self.store.write_tx(&TxRecord { failed: true, ..tx });
            }
        }
        let next = self.back_off();
        Report {
            decided,
            ..report(GuardState::Restoring, next)
        }
    }

    /// There is no LKG to go back to. An older generation could open what was closed
    /// since, so the device stops forwarding instead.
    fn enter_recovery(&mut self) -> Report {
        let _ = self.store.remove(File::BootOk);
        let _ = self.store.replace(File::Active, &Active::Recovery);
        // The adapter reports an error. There is nothing else that could be loaded here.
        let _ = self.adapter.enter_recovery();
        self.store.host_mut().unlock();
        self.forget();
        report(GuardState::Recovery, IDLE_POLL)
    }
}
