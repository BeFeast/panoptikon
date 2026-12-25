//! The guard, the settle step and the network step as processes of their own.
//!
//! The names are those of the planned units: `settle` and `net` run once at boot, `run`
//! stays, and `check` is the backstop of a timer. None of them needs routerd, Core or a
//! network. All of them work on the [simulated device](crate::shared_device) only.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Result};
use routerd_engine::guard::{GuardState, Report, FENCE_GRACE, IDLE_POLL, LOCK_RETRY};
use routerd_engine::settle::{network_step, RecoveryReason, SafeState};
use routerd_engine::Guard;
use rustix::mm::{mlockall, MlockAllFlags};

use crate::device::simulated_adapter;
use crate::files::Directory;
use crate::process_host::{open_runtime, ProcessHost};
use crate::shared_device::SharedDevice;
use crate::state::{open_store, StateDir};
use crate::store_io::{Budget, OpenStore, Patience, StoreFiles};

/// The guard must not wait longer for a store that hangs than for a routerd that it has
/// killed. One second for one operation leaves room to notice a hang before the deadline.
pub const GUARD_PATIENCE: Patience = Patience {
    operation: Duration::from_secs(1),
    total: FENCE_GRACE,
};

/// Nothing runs yet at boot, and to give up means the recovery profile. The planned unit
/// gives the settle step 60 s.
pub const BOOT_PATIENCE: Patience = Patience {
    operation: Duration::from_secs(20),
    total: Duration::from_secs(45),
};

const GUARD_LOCK: &str = "guard.lock";
/// How long a new guard waits for the one before it.
const TAKEOVER: Duration = Duration::from_secs(5);
/// How long the settle step and the network step wait for the engine lock.
const BOOT_LOCK: Duration = Duration::from_secs(5);
/// Longest check. The planned unit allows two minutes.
const CHECK_LIMIT: Duration = Duration::from_secs(60);

/// The store in a state directory, for a process that is not routerd.
pub fn existing_store(state: PathBuf) -> OpenStore {
    Box::new(move || Ok(Box::new(open_store(&state)?) as Box<dyn StoreFiles>))
}

/// The same for the settle step. The simulated device is adopted by creating its store. It
/// is an error if a routerd uses the state directory.
pub fn new_or_existing_store(state: PathBuf) -> OpenStore {
    Box::new(move || {
        let store = StateDir::open(&state)
            .and_then(|state| state.store())
            .map_err(|error| {
                tracing::error!("{error:#}");
                io::Error::other("the store cannot be opened")
            })?;
        Ok(Box::new(store) as Box<dyn StoreFiles>)
    })
}

/// Be the only guard. `None` if there is another one.
fn only_guard(runtime: &Directory, patience: Duration) -> Result<Option<fs::File>> {
    let file = runtime.lock_file(GUARD_LOCK)?;
    let begin = Instant::now();
    while file.try_lock().is_err() {
        if begin.elapsed() >= patience {
            return Ok(None);
        }
        sleep(LOCK_RETRY);
    }
    Ok(Some(file))
}

fn guard(host: ProcessHost, runtime: &Path) -> Result<Guard<SharedDevice>> {
    let device = SharedDevice::open(simulated_adapter()?, runtime)?;
    Ok(Guard::new(device, Box::new(host)))
}

/// Says what has changed. A journal on the storage that hangs must not fill up and stop the
/// guard, so it says nothing twice.
#[derive(Default)]
struct Log {
    state: Option<GuardState>,
    reset: bool,
}

impl Log {
    fn write(&mut self, report: &Report) {
        if self.state.replace(report.state) != Some(report.state) {
            tracing::info!(state = ?report.state, "guard");
        }
        if let Some(decision) = &report.decided {
            tracing::warn!(
                transaction = %decision.transaction_id,
                state = ?decision.state,
                reason = ?decision.reason,
                "the guard closed a change"
            );
        }
        if report.reset && !self.reset {
            tracing::error!(
                "the live state cannot be restored without the store: asked for a reset of the \
                 machine in the runtime directory. In this build nothing follows it"
            );
        }
        self.reset = report.reset;
    }
}

/// Guard the device until the process is killed. Everything that it has to know is in the
/// two directories, so it can be killed at any point.
pub fn run(open: OpenStore, runtime: &Path) -> Result<()> {
    // Another guard that is stopped, or that hangs in the kernel after a SIGKILL, must not
    // leave the device without one. Two of them restore the same LKG.
    let lock = open_runtime(runtime)?;
    let mut only = only_guard(&lock, TAKEOVER)?;
    if only.is_none() {
        tracing::warn!("another guard does not end, going on next to it");
    }
    let budget = Budget::new(GUARD_PATIENCE);
    let host = ProcessHost::guard(open, budget.clone(), runtime)?;
    let mut guard = guard(host, runtime)?;
    // The program itself can be on the storage that hangs.
    if let Err(error) = mlockall(MlockAllFlags::CURRENT) {
        tracing::warn!("the guard can be paged out: {error}");
    }
    tracing::info!(changes_host = false, "the guard runs");
    let mut log = Log::default();
    loop {
        // `check` and `settle` ask this lock whether a guard runs. An error here is no reason
        // to stop guarding.
        if only.is_none() {
            only = only_guard(&lock, Duration::ZERO).ok().flatten();
        }
        budget.renew();
        let report = guard.poll();
        log.write(&report);
        // Zero would mean a loop without a pause.
        sleep(report.next.clamp(Duration::from_millis(1), IDLE_POLL));
    }
}

/// Do what is due, in case no guard runs. A change that waits for its confirm is left alone
/// and not acknowledged.
pub fn check(open: OpenStore, runtime: &Path) -> Result<()> {
    let Some(_only) = only_guard(&open_runtime(runtime)?, Duration::ZERO)? else {
        return Ok(());
    };
    tracing::warn!("no guard runs");
    let budget = Budget::new(GUARD_PATIENCE);
    let host = ProcessHost::check(open, budget.clone(), runtime)?;
    let mut guard = guard(host, runtime)?;
    let mut log = Log::default();
    let begin = Instant::now();
    loop {
        budget.renew();
        let report = guard.poll();
        log.write(&report);
        match report.state {
            GuardState::Fencing | GuardState::Restoring => {}
            _ if report.next.is_zero() => {}
            _ => return Ok(()),
        }
        ensure!(begin.elapsed() < CHECK_LIMIT, "the restore does not verify");
        sleep(report.next.clamp(Duration::from_millis(1), IDLE_POLL));
    }
}

/// A host for a step of the boot, with the engine lock.
fn boot_host(open: OpenStore, runtime: &Path) -> Result<ProcessHost> {
    let mut host = ProcessHost::guard(open, Budget::new(BOOT_PATIENCE), runtime)?;
    if !host.wait_for_lock(BOOT_LOCK) {
        bail!("routerd or the guard is working on the device");
    }
    Ok(host)
}

/// Select what the device boots, and close an open change. The recovery profile is a
/// result too, which [`net`] then loads.
pub fn settle(open: OpenStore, runtime: &Path) -> Result<()> {
    let Some(_only) = only_guard(&open_runtime(runtime)?, Duration::ZERO)? else {
        bail!("a guard is running, so this is not a boot");
    };
    let host = boot_host(open, runtime)?;
    let settled = routerd_engine::settle::settle(Box::new(host), true);
    if let Some(decision) = &settled.decided {
        tracing::warn!(
            transaction = %decision.transaction_id,
            state = ?decision.state,
            "closed a change that was open at the last stop"
        );
    }
    if settled.slot_damaged {
        tracing::error!("one of the two last-known-good records is damaged");
    }
    match settled.state {
        SafeState::Lkg(_) => tracing::info!("selected the last-known-good configuration"),
        SafeState::Recovery(reason) => {
            tracing::error!(?reason, "selected the recovery profile");
        }
    }
    Ok(())
}

/// The network step has found a running device and has changed nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Somebody has to decide a change first, or nobody can tell whether there is one.
    ChangeOpen,
    /// The last-known-good configuration is not the one that the boot selected.
    StaleSelection,
    /// What the boot selected cannot be read any more.
    InDoubt,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ChangeOpen => {
                "refused: a change is open, or it cannot be told whether one is, so the device \
                 is left as it is. Confirm or revert the change first. This step belongs to a \
                 boot, after `settle`"
            }
            Self::StaleSelection => {
                "refused: the last-known-good configuration has changed since the boot, so the \
                 device is left as it is"
            }
            Self::InDoubt => {
                "refused: the device runs and the configuration that the boot selected cannot \
                 be read, so the device is left as it is"
            }
        })
    }
}

impl std::error::Error for Refused {}

/// Load what [`settle`] has selected. The guard compares it afterwards. The error is
/// [`Refused`] if this is no boot.
pub fn net(open: OpenStore, runtime: &Path) -> Result<()> {
    let mut device = SharedDevice::open(simulated_adapter()?, runtime)?;
    let host = boot_host(open, runtime)?;
    // The host goes away with the store, and nobody else may work on the device before the
    // end of this.
    let _lock = host.lock_handle()?;
    match network_step(Box::new(host), &mut device) {
        SafeState::Lkg(_) => {}
        SafeState::Recovery(RecoveryReason::ChangeOpen) => bail!(Refused::ChangeOpen),
        SafeState::Recovery(RecoveryReason::StaleSelection) => bail!(Refused::StaleSelection),
        SafeState::Recovery(RecoveryReason::RunningInDoubt) => bail!(Refused::InDoubt),
        SafeState::Recovery(reason) => {
            tracing::error!(?reason, "started the recovery profile");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs::DirBuilder;
    use std::os::unix::fs::DirBuilderExt;

    use super::*;
    use crate::fast_directory::fast_directory;

    /// A store that works and needs its time for every read.
    struct Slow(Directory);

    impl StoreFiles for Slow {
        fn read(&self, name: &str) -> io::Result<Option<String>> {
            sleep(Duration::from_millis(350));
            self.0.read(name)
        }
        fn replace(&self, name: &str, content: &[u8]) -> io::Result<()> {
            self.0.replace(name, content)
        }
        fn append(&self, name: &str, text: &[u8]) -> io::Result<()> {
            self.0.append(name, text)
        }
        fn remove(&self, name: &str) -> io::Result<()> {
            self.0.remove(name)
        }
        fn names(&self) -> io::Result<Vec<String>> {
            self.0.names()
        }
    }

    /// Every read is far below its limit, and together they need more than a revert may.
    #[test]
    fn a_slow_store_does_not_stop_the_comparison_after_a_boot() {
        let place = fast_directory();
        let (state, runtime) = (place.path().join("state"), place.path().join("run"));
        DirBuilder::new().mode(0o700).create(&runtime).unwrap();
        settle(new_or_existing_store(state.clone()), &runtime).unwrap();
        net(existing_store(state.clone()), &runtime).unwrap();
        let verified = || {
            let boot = fs::read_to_string(runtime.join("boot-ok")).unwrap();
            boot.contains("\"verify\":false")
        };
        assert!(!verified());
        let open: OpenStore = Box::new(move || Ok(Box::new(Slow(open_store(&state)?))));
        // It tries again for a minute.
        check(open, &runtime).unwrap();
        assert!(verified());
    }
}
