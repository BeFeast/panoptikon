//! The guard: the only code that reverts an applied change on a running device.
//!
//! It is a process of its own. It needs neither routerd nor Core, loads what it has to
//! restore before the first change is made, and decides with the boot-scoped clock.
//!
//! [`Guard::poll`] does what is due and returns when to call it again. It never waits.

use std::time::Duration;

use routerd_protocol::common::Uuid;
use routerd_protocol::transaction::{EndReason, Phase};

use crate::adapter::WriteAdapter;
use crate::host::{CrashPoint, File, Host, StoreFault};
use crate::store::{
    Active, BootOk, Decision, GuardAck, Image, Lkg, RevertRequest, Store, Taint, TxRecord,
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
    /// The live state could not be restored and the store does not answer. Let the
    /// watchdog reset the machine: the boot selects the LKG.
    pub reset: bool,
    /// Outcome that this call recorded.
    pub decided: Option<Decision>,
}

/// Everything a revert needs without the disk.
struct Armed {
    tx: TxRecord,
    image: Image,
}

struct Fence {
    since: Option<Duration>,
    killed: Option<Duration>,
    attempts: u32,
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
        }
    }

    pub fn poll(&mut self) -> Report {
        if matches!(self.store.read(File::Active), Ok(Some(Active::Recovery))) {
            self.forget();
            return report(GuardState::Recovery, IDLE_POLL);
        }
        let tx = match self.store.tx() {
            Ok(None) => return self.idle(),
            Ok(Some(tx)) => Some(tx),
            // Undecided, and nobody knows until when. The LKG wins.
            Err(StoreFault::Corrupt) => return self.revert(EndReason::ApplyError, None),
            // The copy in memory still has the deadline.
            Err(_) => self.armed.as_ref().map(|armed| armed.tx.clone()),
        };
        let Some(tx) = tx else {
            return report(GuardState::Idle, IDLE_POLL);
        };
        if let Some((reason, due)) = self.trigger(&tx) {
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
                return self.revert_locked(EndReason::ApplyError);
            }
            self.store.host_mut().unlock();
            // It has moved on. Look again.
            return report(GuardState::Idle, Duration::ZERO);
        }
        self.arm(tx)
    }

    /// Why the transaction has to go back now, and since when.
    fn trigger(&self, tx: &TxRecord) -> Option<(EndReason, Option<Duration>)> {
        let host = self.store.host();
        if tx.boot_id != host.boot_id() {
            return Some((EndReason::Reboot, None));
        }
        let Some(now) = host.boottime() else {
            return Some((EndReason::Deadline, None));
        };
        if tx.phase == Phase::Reverting {
            return Some((tx.reason.unwrap_or(EndReason::ApplyError), None));
        }
        if let Ok(Some(request)) = self.store.read::<RevertRequest>(File::RevertRequest) {
            if request.transaction_id == tx.transaction_id {
                return Some((request.reason, None));
            }
        }
        let deadline = Duration::from_millis(tx.deadline_ms);
        (now >= deadline).then_some((EndReason::Deadline, Some(deadline)))
    }

    fn forget(&mut self) {
        self.armed = None;
        self.fence = None;
        self.backoff = None;
        self.restored_live = None;
    }

    /// Load the way back and tell routerd.
    fn arm(&mut self, tx: TxRecord) -> Report {
        self.fence = None;
        let known = |armed: &Armed| armed.tx.transaction_id == tx.transaction_id;
        if !self.armed.as_ref().is_some_and(known) {
            self.armed = None;
            let image = self
                .store
                .lkg()
                .and_then(|lkg| lkg.ok_or(StoreFault::Corrupt))
                .and_then(|lkg| self.store.restore_image(&lkg));
            let Ok(image) = image else {
                return report(GuardState::Unready, LOCK_RETRY);
            };
            self.armed = Some(Armed {
                tx: tx.clone(),
                image,
            });
        }
        let ack = GuardAck {
            transaction_id: tx.transaction_id.clone(),
            deadline_ms: tx.deadline_ms,
        };
        if self.store.read(File::GuardAck) != Ok(Some(ack.clone())) {
            let written = self
                .store
                .replace(File::GuardAck, &ack)
                .and_then(|()| self.store.host_mut().reached(CrashPoint::K5));
            if written.is_err() {
                return report(GuardState::Unready, LOCK_RETRY);
            }
        }
        let applying = tx.phase == Phase::Applying;
        if let Some(armed) = &mut self.armed {
            armed.tx = tx;
        }
        let next = if applying { LOCK_RETRY } else { IDLE_POLL };
        report(GuardState::Armed, next)
    }

    /// No transaction is open. After a boot, compare the live state with the LKG once.
    fn idle(&mut self) -> Report {
        self.armed = None;
        self.fence = None;
        self.restored_live = None;
        let Ok(Some(boot)) = self.store.read::<BootOk>(File::BootOk) else {
            return report(GuardState::Idle, IDLE_POLL);
        };
        if !boot.verify {
            self.backoff = None;
            return report(GuardState::Idle, IDLE_POLL);
        }
        if let Some(wait) = self.wait() {
            return report(GuardState::Restoring, wait);
        }
        if !self.store.host_mut().try_lock() {
            return report(GuardState::Restoring, LOCK_RETRY);
        }
        let image = match self.store.lkg() {
            Ok(Some(lkg)) if boot.reverted => self.store.restore_image(&lkg),
            Ok(Some(lkg)) => self.store.artifact(&lkg),
            Ok(None) => Err(StoreFault::Corrupt),
            Err(fault) => Err(fault),
        };
        // Compare first. After a normal boot there is nothing to do.
        let done = match &image {
            Ok(image) => self.adapter.verify(image) || self.adapter.restore(image),
            Err(StoreFault::Corrupt) => return self.enter_recovery(),
            Err(_) => false,
        };
        let verified = BootOk {
            verify: false,
            ..boot
        };
        let done = done && self.store.replace(File::BootOk, &verified).is_ok();
        self.store.host_mut().unlock();
        if done {
            self.backoff = None;
            report(GuardState::Idle, IDLE_POLL)
        } else {
            report(GuardState::Restoring, self.back_off())
        }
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
            return self.revert_locked(reason);
        }
        if self.restored_live.is_some() {
            return report(GuardState::RestoredLive, IDLE_POLL);
        }
        self.fence(due)
    }

    /// routerd has the lock although a revert is due: wait, kill it, wait again, and
    /// then go on without the lock and without the disk.
    fn fence(&mut self, due: Option<Duration>) -> Report {
        let now = self.store.host().boottime();
        let fence = self.fence.get_or_insert(Fence {
            since: due.or(now),
            killed: None,
            attempts: 0,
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
            // This guard started when the store hung already.
            result.reset = true;
            return result;
        };
        let taint = Taint {
            transaction_id: armed.tx.transaction_id.clone(),
        };
        // tmpfs. If even that fails, `tx.json` still blocks every new transaction.
        let _ = self.store.replace(File::Taint, &taint);
        if self.adapter.restore(&armed.image) {
            self.restored_live = Some(taint.transaction_id);
            self.backoff = None;
            result.state = GuardState::RestoredLive;
        } else {
            result.reset = true;
            result.next = self.back_off();
        }
        result
    }

    /// Revert under the lock. A confirm that got the lock first wins.
    fn revert_locked(&mut self, reason: EndReason) -> Report {
        let result = self.decide(reason);
        self.store.host_mut().unlock();
        match result {
            Ok(result) => result,
            // The lock was free and the disk hangs. The live state cannot wait for it.
            Err(StoreFault::Hung) if self.restored_live.is_none() => self.restore_from_memory(),
            Err(_) if self.restored_live.is_some() => report(GuardState::RestoredLive, IDLE_POLL),
            Err(_) => {
                let next = self.back_off();
                report(GuardState::Restoring, next)
            }
        }
    }

    fn decide(&mut self, reason: EndReason) -> Result<Report, StoreFault> {
        self.fence = None;
        let tx = match self.store.tx() {
            // routerd finished it in the meantime.
            Ok(None) => {
                self.forget();
                return Ok(report(GuardState::Idle, IDLE_POLL));
            }
            Ok(tx) => tx,
            Err(StoreFault::Corrupt) => None,
            Err(fault) => return Err(fault),
        };
        let lkg = self.store.lkg()?;
        let candidate = match &tx {
            Some(tx) => Some(tx.generation),
            None => self.store.journal()?.undecided().map(|t| t.generation),
        };
        if let Some(lkg) = lkg
            .as_ref()
            .filter(|lkg| candidate == Some(lkg.record.generation))
        {
            return self.finish_confirmed(tx.as_ref(), lkg, reason);
        }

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
        let image = match (&self.armed, &lkg) {
            (Some(armed), _) => Ok(armed.image.clone()),
            (None, Some(lkg)) => self.store.restore_image(lkg),
            (None, None) => Err(StoreFault::Corrupt),
        };
        let image = match image {
            Ok(image) => image,
            Err(StoreFault::Corrupt) => {
                let failed = self.restore_failed(tx);
                return Ok(Report {
                    decided: failed.decided,
                    ..self.enter_recovery()
                });
            }
            Err(fault) => return Err(fault),
        };
        if !self.adapter.restore(&image) {
            return Ok(self.restore_failed(tx));
        }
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
                    Some(armed.tx.transaction_id.clone())
                });
                if let Some(transaction_id) = id {
                    let taint = Taint {
                        transaction_id: transaction_id.clone(),
                    };
                    self.store.replace(File::Taint, &taint)?;
                    self.restored_live = Some(transaction_id);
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
    ) -> Result<Report, StoreFault> {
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
        self.adapter.enter_recovery();
        self.store.host_mut().unlock();
        self.forget();
        report(GuardState::Recovery, IDLE_POLL)
    }
}
