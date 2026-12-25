//! The device as one of several real processes sees it.
//!
//! routerd, the guard and the settle step each have a [`ProcessHost`] for the same two
//! directories. The kernel does the rest: the lock is a `flock`, the clock is
//! `CLOCK_BOOTTIME`, the boot has the ID of the kernel, and killing routerd is `SIGKILL`.
//!
//! ```text
//! <state>/store/       persistent, see `state`
//! <runtime>/           tmpfs in production, gone after a reboot
//!   active, boot-ok, guard.ack, revert-request, taint, reset-request, running
//!   engine.lock        whoever decides or changes the packet path
//!   guard.lock         the one guard
//!   routerd.pid        boot ID, PID and start time of routerd
//! ```
//!
//! routerd waits for the store like any program and hangs with it. Everybody else gives
//! up, see [`store_io`](crate::store_io).

use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use routerd_engine::host::{File, Host, StoreFault, Target};
use routerd_protocol::common::Uuid;

use crate::clock;
use crate::fence::{lead_group, Identity};
use crate::files::Directory;
use crate::state::{fault, file_name, file_named};
use crate::store_io::{Budget, OpenStore, StoreFiles, StoreIo};

const ENGINE_LOCK: &str = "engine.lock";
const ROUTERD: &str = "routerd.pid";

/// Open the runtime directory. It has to exist and belong to this user.
pub fn open_runtime(path: &Path) -> Result<Directory> {
    Directory::open(path).context("cannot use the runtime directory")
}

/// Time for the store I/O of one comparison after a boot, and of a revert without a copy in
/// memory. One operation still has the limit of the caller. Shorter than a starting routerd
/// waits for the engine lock.
const LONG_TOTAL: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Routerd,
    Guard,
    /// One pass of the guard. It ends before the change does, so it must not promise
    /// routerd to be there at the deadline, and it cannot tell for how long a store hangs.
    Check,
}

enum Access {
    Direct(Box<dyn StoreFiles>),
    Patient(StoreIo),
}

pub struct ProcessHost {
    role: Role,
    store: Access,
    runtime: Directory,
    /// The engine lock, while this process has it. Each time is a new open file, so the
    /// lock lasts until the last copy of it is closed.
    lock: Option<fs::File>,
    boot_id: Uuid,
    /// It was said that `running` cannot be written. The guard tries again and again.
    reported: bool,
}

impl ProcessHost {
    fn new(role: Role, store: Access, runtime: &Path) -> Result<Self> {
        Ok(Self {
            role,
            store,
            runtime: open_runtime(runtime)?,
            lock: None,
            boot_id: clock::boot_id()?,
            reported: false,
        })
    }

    /// The view of routerd. This makes the process the one that a guard kills. The caller
    /// makes sure that there is no other, which the lock of the state directory does.
    pub fn routerd(store: Box<dyn StoreFiles>, runtime: &Path) -> Result<Self> {
        let host = Self::new(Role::Routerd, Access::Direct(store), runtime)?;
        if let Some(before) = host.recorded_routerd() {
            before.kill_orphans();
        }
        lead_group().context("cannot get a process group")?;
        let own = Identity::own().context("cannot tell which process this is")?;
        let record = format!("{}\n{}", host.boot_id.as_str(), own.to_text());
        host.runtime
            .replace(ROUTERD, record.as_bytes())
            .context("cannot record which process this is")?;
        Ok(host)
    }

    /// The view of the guard, the settle step and the network step.
    pub fn guard(open: OpenStore, budget: Budget, runtime: &Path) -> Result<Self> {
        let io = StoreIo::start(open, budget).context("cannot start the store thread")?;
        Self::new(Role::Guard, Access::Patient(io), runtime)
    }

    /// The view of a guard that looks once, and of `ctl`. It can revert and it acknowledges
    /// nothing.
    pub fn check(open: OpenStore, budget: Budget, runtime: &Path) -> Result<Self> {
        Ok(Self {
            role: Role::Check,
            ..Self::guard(open, budget, runtime)?
        })
    }

    /// Whether the routerd that uses the runtime directory has not ended. An error means
    /// that nobody can tell.
    pub fn routerd_is_running(&self) -> io::Result<bool> {
        let Some(record) = self.runtime.read(ROUTERD)? else {
            return Ok(false);
        };
        let damaged = || io::Error::new(ErrorKind::InvalidData, "the record of it is damaged");
        let (boot_id, identity) = record.split_once('\n').ok_or_else(damaged)?;
        let boot_id = Uuid::new(boot_id).map_err(|_| damaged())?;
        let identity = Identity::from_text(identity).ok_or_else(damaged)?;
        if boot_id != self.boot_id {
            return Ok(false);
        }
        identity.is_running_in(Path::new("/proc"))
    }

    /// Try to get the engine lock for some time.
    pub fn wait_for_lock(&mut self, patience: Duration) -> bool {
        let begin = Instant::now();
        while !self.try_lock() {
            if begin.elapsed() >= patience {
                return false;
            }
            sleep(Duration::from_millis(20));
        }
        true
    }

    /// Another handle of the engine lock, `None` if this process does not have the lock.
    /// The kernel releases the lock only when every handle is closed.
    pub fn lock_handle(&self) -> io::Result<Option<fs::File>> {
        self.lock.as_ref().map(fs::File::try_clone).transpose()
    }

    /// `None` also for a record of an earlier boot, where PID and start time say nothing.
    fn recorded_routerd(&self) -> Option<Identity> {
        let record = self.runtime.read(ROUTERD).ok()??;
        let (boot_id, identity) = record.split_once('\n')?;
        if boot_id != self.boot_id.as_str() {
            return None;
        }
        Identity::from_text(identity)
    }

    fn read_store<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&dyn StoreFiles) -> io::Result<T> + Send + 'static,
    ) -> Result<T, StoreFault> {
        match &self.store {
            Access::Direct(files) => operation(files.as_ref()).map_err(fault),
            Access::Patient(io) => io.call(operation),
        }
    }

    /// Change the store. A change that is given up can still reach the disk. It keeps the
    /// lock until then, so nobody else decides before that is settled.
    fn write_store(
        &self,
        operation: impl FnOnce(&dyn StoreFiles) -> io::Result<()> + Send + 'static,
    ) -> Result<(), StoreFault> {
        let lock = self.lock_handle().map_err(fault)?;
        self.read_store(move |files| {
            let _lock = lock;
            operation(files)
        })
    }
}

impl Host for ProcessHost {
    fn target(&self) -> Target {
        Target::Linux
    }

    fn read(&self, file: File) -> Result<Option<String>, StoreFault> {
        let name = file_name(file);
        if file.is_runtime() {
            return self.runtime.read(&name).map_err(fault);
        }
        self.read_store(move |files| files.read(&name))
    }

    fn replace(&mut self, file: File, content: &str) -> Result<(), StoreFault> {
        let name = file_name(file);
        let is_for_guard = matches!(file, File::GuardAck | File::ResetRequest | File::Running);
        if is_for_guard && self.role == Role::Check {
            return Err(StoreFault::ReadOnly);
        }
        if file.is_runtime() {
            let written = self.runtime.replace(&name, content.as_bytes());
            if let (File::Running, Err(error)) = (file, &written) {
                if !std::mem::replace(&mut self.reported, true) {
                    tracing::error!("cannot record that the device runs: {error}");
                }
            }
            return written.map_err(fault);
        }
        let content = content.to_owned();
        self.write_store(move |files| files.replace(&name, content.as_bytes()))
    }

    fn append(&mut self, file: File, text: &str) -> Result<(), StoreFault> {
        let name = file_name(file);
        let text = text.to_owned();
        self.write_store(move |files| files.append(&name, text.as_bytes()))
    }

    fn remove(&mut self, file: File) -> Result<(), StoreFault> {
        let name = file_name(file);
        if file.is_runtime() {
            return self.runtime.remove(&name).map_err(fault);
        }
        self.write_store(move |files| files.remove(&name))
    }

    fn list(&self) -> Result<Vec<File>, StoreFault> {
        let names = self.read_store(|files| files.names())?;
        Ok(names.iter().filter_map(|name| file_named(name)).collect())
    }

    fn try_lock(&mut self) -> bool {
        if self.lock.is_some() {
            return true;
        }
        let locked = self.runtime.lock_file(ENGINE_LOCK).and_then(|file| {
            file.try_lock()
                .map_err(|_| io::Error::from(ErrorKind::WouldBlock))?;
            Ok(file)
        });
        let Ok(file) = locked else {
            return false;
        };
        self.lock = Some(file);
        if self.role != Role::Routerd {
            // routerd can be dead and a child of it at work.
            if let Some(routerd) = self.recorded_routerd() {
                routerd.kill_orphans();
            }
        }
        true
    }

    fn unlock(&mut self) {
        self.lock = None;
    }

    fn holds_lock(&self) -> bool {
        self.lock.is_some()
    }

    fn kill_routerd(&mut self) {
        if self.role == Role::Routerd {
            return;
        }
        match self.recorded_routerd() {
            Some(routerd) => {
                let processes = routerd.kill_tree();
                tracing::warn!(
                    processes,
                    "routerd has the lock after the deadline, killed it"
                );
            }
            None => tracing::error!("the lock is taken and no routerd is recorded"),
        }
    }

    fn boot_id(&self) -> Uuid {
        self.boot_id.clone()
    }

    fn boottime(&self) -> Option<Duration> {
        Some(clock::boottime())
    }

    fn needs_time(&mut self) {
        if let Access::Patient(io) = &self.store {
            io.budget().extend(LONG_TOTAL);
        }
    }

    fn wall_clock(&self) -> Option<i64> {
        let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        i64::try_from(since.ok()?.as_millis()).ok()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{channel, Receiver};
    use std::sync::{Arc, Mutex};

    use tempfile::TempDir;

    use super::*;
    use crate::fast_directory::fast_directory;
    use crate::store_io::Patience;

    /// For a store that works, on a machine that may be busy.
    const LONG: Duration = Duration::from_secs(60);

    /// A store whose next replacement waits for the test.
    struct Held(Directory, Arc<Mutex<Option<Receiver<()>>>>);

    impl StoreFiles for Held {
        fn read(&self, name: &str) -> io::Result<Option<String>> {
            self.0.read(name)
        }
        fn replace(&self, name: &str, content: &[u8]) -> io::Result<()> {
            if let Some(held) = self.1.lock().unwrap().take() {
                let _ = held.recv();
            }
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

    fn place() -> TempDir {
        let place = fast_directory();
        for name in ["store", "run"] {
            fs::create_dir(place.path().join(name)).unwrap();
        }
        place
    }

    fn guard(
        place: &TempDir,
        held: Arc<Mutex<Option<Receiver<()>>>>,
        operation: Duration,
    ) -> ProcessHost {
        let budget = Budget::new(Patience {
            operation,
            total: LONG,
        });
        let store = place.path().join("store");
        let open: OpenStore = Box::new(move || {
            Ok(Box::new(Held(Directory::open(&store)?, Arc::clone(&held))) as Box<dyn StoreFiles>)
        });
        ProcessHost::guard(open, budget, &place.path().join("run")).unwrap()
    }

    #[test]
    fn files_are_in_the_directory_where_they_belong() {
        let place = place();
        let mut host = guard(&place, Arc::default(), LONG);
        host.replace(File::Head, "h").unwrap();
        host.append(File::Journal, "j").unwrap();
        host.replace(File::GuardAck, "a").unwrap();
        for (file, content) in [
            (File::Head, "h"),
            (File::Journal, "j"),
            (File::GuardAck, "a"),
        ] {
            assert_eq!(host.read(file), Ok(Some(content.to_owned())));
        }
        assert!(place.path().join("store/head").exists());
        assert!(place.path().join("run/guard.ack").exists());
        assert_eq!(host.list().unwrap().len(), 2);
        for file in [File::Head, File::GuardAck] {
            host.remove(file).unwrap();
            assert_eq!(host.read(file), Ok(None));
        }
    }

    #[test]
    fn a_routerd_of_an_earlier_boot_is_nobody() {
        let place = place();
        let host = guard(&place, Arc::default(), LONG);
        let own = Identity::own().unwrap();
        let record = |boot_id: &str| {
            let text = format!("{boot_id}\n{}", own.to_text());
            host.runtime.replace(ROUTERD, text.as_bytes()).unwrap();
        };
        record(host.boot_id.as_str());
        assert_eq!(host.recorded_routerd(), Some(own));
        record("00000000-0000-4000-8000-000000000000");
        assert_eq!(host.recorded_routerd(), None);
    }

    #[test]
    fn a_damaged_record_of_routerd_tells_nothing() {
        let place = place();
        let host = guard(&place, Arc::default(), LONG);
        assert!(!host.routerd_is_running().unwrap(), "no record");
        let own = Identity::own().unwrap().to_text();
        let boot_id = host.boot_id.as_str();
        for (record, running) in [
            (format!("{boot_id}\n{own}"), Some(true)),
            (format!("{boot_id}\n{}\n", "2147483647 1"), Some(false)),
            (
                format!("00000000-0000-4000-8000-000000000000\n{own}"),
                Some(false),
            ),
            (format!("{}\n{own}", &boot_id[1..]), None),
            (format!("{boot_id}\n"), None),
            (boot_id.to_owned(), None),
        ] {
            host.runtime.replace(ROUTERD, record.as_bytes()).unwrap();
            assert_eq!(host.routerd_is_running().ok(), running, "{record:?}");
        }
    }

    #[test]
    fn a_check_acknowledges_nothing_and_asks_for_no_reset() {
        let place = place();
        let host = guard(&place, Arc::default(), LONG);
        let mut host = ProcessHost {
            role: Role::Check,
            ..host
        };
        for file in [File::GuardAck, File::ResetRequest, File::Running] {
            assert!(host.replace(file, "a").is_err());
            assert_eq!(host.read(file), Ok(None));
        }
        host.replace(File::Taint, "t").unwrap();
    }

    #[test]
    fn a_write_that_hangs_keeps_the_lock_until_it_has_landed() {
        let place = place();
        let held = Arc::new(Mutex::new(None));
        let mut first = guard(&place, Arc::clone(&held), Duration::from_secs(2));
        let mut second = guard(&place, Arc::default(), LONG);
        assert!(first.try_lock() && first.holds_lock());
        assert!(!second.try_lock());
        first.unlock();
        assert!(second.try_lock());
        second.unlock();

        let (release, wait) = channel();
        *held.lock().unwrap() = Some(wait);
        assert!(first.try_lock());
        assert_eq!(first.replace(File::Tx, "late"), Err(StoreFault::Hung));
        first.unlock();
        // Neither giving up the lock nor the end of the caller releases it.
        assert!(!second.try_lock());
        assert!(!first.try_lock());
        assert_eq!(first.read(File::Head), Err(StoreFault::Hung));
        assert_eq!(second.read(File::Tx), Ok(None));
        drop(first);
        assert!(!second.try_lock());

        release.send(()).unwrap();
        assert!(second.wait_for_lock(Duration::from_secs(30)));
        assert_eq!(second.read(File::Tx), Ok(Some("late".into())));
    }
}
