//! The state directory, and the commit-confirm store in it.
//!
//! ```text
//! lock            held while a daemon uses the directory
//! device-id
//! device-key      private key of the device, only for this user
//! approvers.json  public keys of those who may approve a change, see `ctl`
//! events.json     events that Core does not have yet, from the last clean stop
//! store/          the store of the simulated device
//! ```
//!
//! [`FileHost`] is the [`Host`] of a simulated device that is all in one process. Its files
//! are real and every write is durable. Its boot is the run of this process: the boot ID,
//! the clock, the engine lock and the files that belong on tmpfs are in memory and end with
//! the process. With a guard of its own the device has a
//! [`ProcessHost`](crate::process_host::ProcessHost) in its place.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, TryLockError};
use std::io::{self, ErrorKind};
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use routerd_engine::host::{File, Host, Slot, StoreFault, Target};
use routerd_engine::telemetry::SavedEvents;
use routerd_engine::{Approvers, History, SigningKey, Store};
use routerd_protocol::common::{Generation, Uuid};
use routerd_protocol::Wire;

use crate::clock;
use crate::files::{target_of, Directory};
use crate::random::{new_seed, new_uuid};

const DEVICE_ID: &str = "device-id";
const DEVICE_KEY: &str = "device-key";
const APPROVERS: &str = "approvers.json";
const EVENTS: &str = "events.json";
const STORE: &str = "store";

/// The store in a state directory that another process may have open.
pub(crate) fn open_store(state: &Path) -> io::Result<Directory> {
    Directory::open(state)?
        .subdirectory(STORE)?
        .ok_or_else(|| ErrorKind::NotFound.into())
}

/// The approvers in a state directory that another process may have open. A damaged list is
/// an error: a start without it would quietly take the way to confirm from the operators.
pub(crate) fn read_approvers(state: &Directory) -> Result<Approvers> {
    let text = state
        .read(APPROVERS)
        .context("cannot read the approver keys")?;
    text.map_or_else(
        || Ok(Approvers::default()),
        |text| {
            // The reason could quote the file.
            serde_json::from_str(&text)
                .map_err(|_| anyhow!("{APPROVERS} is damaged, it was left as it is"))
        },
    )
}

/// The device key in a state directory that another process may have open. `None` before the
/// first start of routerd.
pub(crate) fn read_device_key(state: &Directory) -> Result<Option<SigningKey>> {
    let text = state
        .read_secret(DEVICE_KEY)
        .context("cannot read the device key")?;
    // No error may quote the file.
    let damaged = || anyhow!("{DEVICE_KEY} is damaged, it was left as it is");
    text.map(|text| {
        let seed = STANDARD.decode(text.trim()).map_err(|_| damaged())?;
        let seed: [u8; 32] = seed.try_into().map_err(|_| damaged())?;
        SigningKey::from_seed(&seed).map_err(|_| damaged())
    })
    .transpose()
}

/// The state directory. Only one process can have it open.
pub struct StateDir {
    directory: Directory,
    /// The kernel releases it when the process ends.
    _lock: fs::File,
}

impl StateDir {
    /// Creates the directory, but not the ones above it.
    pub fn open(path: &Path) -> Result<Self> {
        match DirBuilder::new().mode(0o700).create(path) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => {
                return Err(error).context("cannot create the state directory");
            }
            _ => {}
        }
        let directory = Directory::open(path).context("cannot use the state directory")?;
        let lock = directory
            .lock_file("lock")
            .context("cannot open the lock of the state directory")?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => bail!("another process uses the state directory"),
            Err(TryLockError::Error(error)) => {
                return Err(error).context("cannot lock the state directory");
            }
        }
        Ok(Self {
            directory,
            _lock: lock,
        })
    }

    fn stored_device_id(&self) -> Result<Option<Uuid>> {
        let text = self
            .directory
            .read(DEVICE_ID)
            .context("cannot read the device ID")?;
        text.map(|text| Uuid::new(text.trim()).context("the stored device ID is damaged"))
            .transpose()
    }

    /// The ID of this device: the stored one, or else the `given` one, or else a random
    /// one. A device never changes its ID, so another given one is an error. This stores
    /// nothing.
    pub fn device_id(&self, given: Option<&Uuid>) -> Result<Uuid> {
        let stored = self.stored_device_id()?;
        ensure!(
            stored.is_none() || given.is_none() || stored.as_ref() == given,
            "the state directory belongs to another device ID than the command line or \
             the device certificate"
        );
        Ok(stored.or_else(|| given.cloned()).unwrap_or_else(new_uuid))
    }

    /// Store the result of [`device_id`](Self::device_id).
    pub fn keep_device_id(&self, id: &Uuid) -> Result<()> {
        if self.stored_device_id()?.is_none() {
            self.directory
                .replace(DEVICE_ID, format!("{id}\n").as_bytes())
                .context("cannot store the device ID")?;
        }
        Ok(())
    }

    pub fn approvers(&self) -> Result<Approvers> {
        read_approvers(&self.directory)
    }

    /// Store the approvers. Only `ctl` does this, never on behalf of Core.
    pub(crate) fn keep_approvers(&self, approvers: &Approvers) -> Result<()> {
        let mut text = serde_json::to_vec(approvers).context("cannot encode the approver keys")?;
        text.push(b'\n');
        self.directory
            .replace(APPROVERS, &text)
            .context("cannot store the approver keys")
    }

    /// The key of this device. The first call makes it. A damaged one is never replaced,
    /// because a signer knows the device by it.
    pub fn device_key(&self) -> Result<SigningKey> {
        if let Some(key) = read_device_key(&self.directory)? {
            return Ok(key);
        }
        let seed = new_seed().map_err(|_| anyhow!("the system has no randomness"))?;
        let key = SigningKey::from_seed(&seed)?;
        self.directory
            .replace(
                DEVICE_KEY,
                format!("{}\n", STANDARD.encode(seed)).as_bytes(),
            )
            .context("cannot store the device key")?;
        Ok(key)
    }

    /// The device with its store.
    pub fn host(&self) -> Result<FileHost> {
        Ok(FileHost::new(self.store()?))
    }

    /// The store if there is one. Nothing is changed, because a guard can be using it.
    pub fn existing_store(&self) -> Result<Directory> {
        self.directory
            .subdirectory(STORE)
            .context("cannot open the store")?
            .context("there is no store, run `panoptikon-guard settle` first")
    }

    /// The store, for the only process that uses it. A missing one is created, and a
    /// damaged one is left as it is.
    pub fn store(&self) -> Result<Directory> {
        let open = || {
            self.directory
                .subdirectory(STORE)
                .context("cannot open the store")
        };
        let mut store = open()?;
        if store.is_none() {
            self.create_store().context("cannot create the store")?;
            store = open()?;
        }
        let store = store.context("the store has disappeared")?;
        // A crash can leave a temporary file. The names are exact, so nothing else goes.
        for name in store.names().context("cannot read the store")? {
            if target_of(&name).and_then(file_named).is_some() {
                store
                    .remove(&name)
                    .context("cannot remove a temporary file")?;
            }
        }
        Ok(store)
    }

    /// The store gets its name when it is complete, so there is never a part of one.
    /// Until then it has a name of its own, and only that directory is ever removed.
    fn create_store(&self) -> Result<()> {
        let name = format!("{STORE}.new-{}", new_uuid());
        let new = self.directory.create_subdirectory(&name)?;
        let result = Store::new(Box::new(FileHost::new(new)))
            .create(&new_uuid(), &History::adopted())
            .map_err(anyhow::Error::from)
            .and_then(|_| Ok(self.directory.rename(&name, STORE)?));
        if result.is_err() {
            // Nothing is there any more if only the last sync has failed.
            let _ = self.directory.remove_subdirectory(&name);
        }
        result
    }

    /// Events of the last clean stop. Call [`forget_events`](Self::forget_events) before
    /// the first session: the events after them would get the same numbers again.
    ///
    /// A file with anything else is an error, because it would be removed after this.
    pub fn events(&self) -> Result<Option<SavedEvents>> {
        let text = self
            .directory
            .read(EVENTS)
            .context("cannot read the stored events")?;
        let Some(text) = text else {
            return Ok(None);
        };
        // The reason could quote the file, so it is not in the error.
        let saved = serde_json::from_str::<SavedEvents>(&text)
            .ok()
            .filter(|saved| saved.validate().is_ok());
        ensure!(
            saved.is_some(),
            "{EVENTS} in the state directory does not have the stored events of a routerd, \
             it was left as it is: move it away to start with a new event stream"
        );
        Ok(saved)
    }

    pub fn forget_events(&self) -> Result<()> {
        self.directory
            .remove(EVENTS)
            .context("cannot remove the stored events")
    }

    pub fn save_events(&self, events: &SavedEvents) -> Result<()> {
        let text = serde_json::to_vec(events).context("cannot encode the events")?;
        self.directory
            .replace(EVENTS, &text)
            .context("cannot store the events")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Process {
    Routerd,
    /// The guard and the settle step.
    Guard,
}

struct Boot {
    directory: Directory,
    id: Uuid,
    /// Time of the host at which the device booted.
    start: Duration,
    /// Time since the boot at which a test has stopped the clock.
    #[cfg(test)]
    stopped: Option<Duration>,
    #[cfg(test)]
    suspended: Duration,
    /// What would be on tmpfs.
    runtime: BTreeMap<File, String>,
    lock: Option<Process>,
    /// The guard has fenced the engine.
    routerd_ended: bool,
}

/// The simulated device as the engine or as its guard sees it. Clones are the same one.
#[derive(Clone)]
pub struct FileHost {
    boot: Arc<Mutex<Boot>>,
    process: Process,
}

pub(crate) fn file_name(file: File) -> String {
    match file {
        File::Head => "head".into(),
        File::Document(n) => format!("gen-{n}.document"),
        File::Artifact(n) => format!("gen-{n}.artifact"),
        File::Manifest(n) => format!("gen-{n}.manifest"),
        File::Lkg(Slot::A) => "lkg.a".into(),
        File::Lkg(Slot::B) => "lkg.b".into(),
        File::LkgCopy => "lkg-copy".into(),
        File::Tx => "tx.json".into(),
        File::Journal => "journal".into(),
        File::Reserve => "reserve".into(),
        File::Uci(kind) => format!("uci.{}", kind.as_str()),
        File::Active => "active".into(),
        File::BootOk => "boot-ok".into(),
        File::GuardAck => "guard.ack".into(),
        File::RevertRequest => "revert-request".into(),
        File::Taint => "taint".into(),
        File::ResetRequest => "reset-request".into(),
        File::Running => "running".into(),
    }
}

/// The file that has this name, `None` for a temporary or foreign one.
pub(crate) fn file_named(name: &str) -> Option<File> {
    const FIXED: [File; 7] = [
        File::Head,
        File::Lkg(Slot::A),
        File::Lkg(Slot::B),
        File::LkgCopy,
        File::Tx,
        File::Journal,
        File::Reserve,
    ];
    let numbered = || {
        let (number, part) = name.strip_prefix("gen-")?.split_once('.')?;
        let number = Generation::new(number.parse().ok()?).ok()?;
        match part {
            "document" => Some(File::Document(number)),
            "artifact" => Some(File::Artifact(number)),
            "manifest" => Some(File::Manifest(number)),
            _ => None,
        }
    };
    FIXED
        .into_iter()
        .chain(numbered())
        .find(|file| file_name(*file) == name)
}

/// An error that says nothing about the content counts as a store that takes no writes.
pub(crate) fn fault(error: io::Error) -> StoreFault {
    match error.kind() {
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => StoreFault::Full,
        ErrorKind::InvalidData => StoreFault::Corrupt,
        _ => StoreFault::ReadOnly,
    }
}

impl FileHost {
    /// Boot the device. The result is the view of the guard.
    fn new(directory: Directory) -> Self {
        Self {
            boot: Arc::new(Mutex::new(Boot {
                directory,
                id: new_uuid(),
                start: clock::boottime(),
                #[cfg(test)]
                stopped: None,
                #[cfg(test)]
                suspended: Duration::ZERO,
                runtime: BTreeMap::new(),
                lock: None,
                routerd_ended: false,
            })),
            process: Process::Guard,
        }
    }

    /// The view of the engine, which the guard can end.
    pub fn routerd(&self) -> Self {
        Self {
            boot: Arc::clone(&self.boot),
            process: Process::Routerd,
        }
    }

    /// From now on time passes only in [`suspend`](Self::suspend). A slow disk or a busy
    /// machine then uses up no time limit.
    #[cfg(test)]
    pub fn stop_clock(&self) {
        let now = self.boottime();
        self.boot().stopped = now;
    }

    /// Let time pass as in a suspend: for the boot-scoped clock and for no other.
    #[cfg(test)]
    pub fn suspend(&self, time: Duration) {
        self.boot().suspended += time;
    }

    fn boot(&self) -> MutexGuard<'_, Boot> {
        self.boot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn running(&self) -> Result<MutexGuard<'_, Boot>, StoreFault> {
        let boot = self.boot();
        if self.process == Process::Routerd && boot.routerd_ended {
            return Err(StoreFault::Dead);
        }
        Ok(boot)
    }
}

impl Host for FileHost {
    fn target(&self) -> Target {
        Target::Linux
    }

    fn read(&self, file: File) -> Result<Option<String>, StoreFault> {
        let boot = self.running()?;
        if file.is_runtime() {
            return Ok(boot.runtime.get(&file).cloned());
        }
        boot.directory.read(&file_name(file)).map_err(fault)
    }

    fn replace(&mut self, file: File, content: &str) -> Result<(), StoreFault> {
        let mut boot = self.running()?;
        if file.is_runtime() {
            boot.runtime.insert(file, content.to_owned());
            return Ok(());
        }
        boot.directory
            .replace(&file_name(file), content.as_bytes())
            .map_err(fault)
    }

    fn append(&mut self, file: File, text: &str) -> Result<(), StoreFault> {
        let boot = self.running()?;
        boot.directory
            .append(&file_name(file), text.as_bytes())
            .map_err(fault)
    }

    fn remove(&mut self, file: File) -> Result<(), StoreFault> {
        let mut boot = self.running()?;
        if file.is_runtime() {
            boot.runtime.remove(&file);
            return Ok(());
        }
        boot.directory.remove(&file_name(file)).map_err(fault)
    }

    fn list(&self) -> Result<Vec<File>, StoreFault> {
        let boot = self.running()?;
        let names = boot.directory.names().map_err(fault)?;
        Ok(names.iter().filter_map(|name| file_named(name)).collect())
    }

    fn try_lock(&mut self) -> bool {
        let Ok(mut boot) = self.running() else {
            return false;
        };
        if boot.lock.is_some_and(|holder| holder != self.process) {
            return false;
        }
        boot.lock = Some(self.process);
        true
    }

    fn unlock(&mut self) {
        let mut boot = self.boot();
        if boot.lock == Some(self.process) {
            boot.lock = None;
        }
    }

    fn holds_lock(&self) -> bool {
        self.running()
            .is_ok_and(|boot| boot.lock == Some(self.process))
    }

    fn kill_routerd(&mut self) {
        let mut boot = self.boot();
        boot.routerd_ended = true;
        if boot.lock == Some(Process::Routerd) {
            boot.lock = None;
        }
    }

    fn boot_id(&self) -> Uuid {
        self.boot().id.clone()
    }

    fn boottime(&self) -> Option<Duration> {
        let boot = self.boot();
        let time = clock::boottime().saturating_sub(boot.start);
        #[cfg(test)]
        let time = boot.stopped.unwrap_or(time) + boot.suspended;
        Some(time)
    }

    fn wall_clock(&self) -> Option<i64> {
        let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        i64::try_from(since.ok()?.as_millis()).ok()
    }
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{symlink, PermissionsExt};

    use super::*;
    use crate::base::approver;

    fn generation(n: u64) -> Generation {
        Generation::new(n).unwrap()
    }

    fn host(path: &Path) -> FileHost {
        FileHost::new(Directory::open(path).unwrap())
    }

    #[test]
    fn a_state_directory_has_one_user() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("state");
        let state = StateDir::open(&path).unwrap();
        assert!(StateDir::open(&path).is_err());
        drop(state);
        drop(StateDir::open(&path).unwrap());

        fs::set_permissions(&path, Permissions::from_mode(0o777)).unwrap();
        assert!(StateDir::open(&path).is_err());
        fs::set_permissions(&path, Permissions::from_mode(0o700)).unwrap();

        fs::remove_file(path.join("lock")).unwrap();
        symlink(place.path().join("elsewhere"), path.join("lock")).unwrap();
        assert!(StateDir::open(&path).is_err());
        assert!(!place.path().join("elsewhere").exists());
    }

    #[test]
    fn a_device_keeps_its_id() {
        let place = tempfile::tempdir().unwrap();
        let open = |name: &str| StateDir::open(&place.path().join(name)).unwrap();
        let (given, other) = (new_uuid(), new_uuid());

        let state = open("random");
        assert_ne!(
            state.device_id(None).unwrap(),
            state.device_id(None).unwrap(),
            "nothing is stored yet"
        );
        let id = state.device_id(None).unwrap();
        state.keep_device_id(&id).unwrap();
        assert_eq!(state.device_id(None).unwrap(), id);
        assert!(state.device_id(Some(&other)).is_err());

        let state = open("given");
        assert_eq!(state.device_id(Some(&given)).unwrap(), given);
        state.keep_device_id(&given).unwrap();
        for same in [None, Some(&given)] {
            assert_eq!(state.device_id(same).unwrap(), given);
        }
        assert!(state.device_id(Some(&other)).is_err());
    }

    #[test]
    fn a_device_keeps_its_key_and_shows_it_to_nobody() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("state");
        let state = StateDir::open(&path).unwrap();
        assert!(read_device_key(&state.directory).unwrap().is_none());
        let first = state.device_key().unwrap().public().clone();
        assert_eq!(state.device_key().unwrap().public(), &first);
        let file = path.join("device-key");
        let mode = fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let other = StateDir::open(&place.path().join("other")).unwrap();
        assert_ne!(other.device_key().unwrap().public(), &first);

        for damaged in ["", "precious", "cHJlY2lvdXM="] {
            fs::write(&file, damaged).unwrap();
            let error = format!("{:#}", state.device_key().err().unwrap());
            assert!(error.contains("damaged"), "{error}");
            assert!(!error.contains("cHJl") && !error.contains("precious"));
            assert_eq!(fs::read_to_string(&file).unwrap(), damaged);
        }
        fs::remove_file(&file).unwrap();
        state.device_key().unwrap();
        fs::set_permissions(&file, Permissions::from_mode(0o644)).unwrap();
        assert!(state.device_key().is_err());
    }

    #[test]
    fn a_damaged_list_of_approvers_is_an_error_and_is_kept() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("state");
        let state = StateDir::open(&path).unwrap();
        assert_eq!(state.approvers().unwrap(), Approvers::default());
        let mut approvers = Approvers::default();
        approvers.enroll(approver("operator").public().clone());
        state.keep_approvers(&approvers).unwrap();
        assert_eq!(state.approvers().unwrap(), approvers);

        let file = path.join("approvers.json");
        for damaged in ["", "{}", "{\"ed25519\":[\"x\"]}"] {
            fs::write(&file, damaged).unwrap();
            assert!(state.approvers().is_err(), "{damaged}");
            assert_eq!(fs::read_to_string(&file).unwrap(), damaged);
        }
        // Who can write this file can approve everything.
        state.keep_approvers(&approvers).unwrap();
        fs::set_permissions(&file, Permissions::from_mode(0o620)).unwrap();
        assert!(state.approvers().is_err());
    }

    #[test]
    fn a_store_is_created_once_and_never_in_parts() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("state");
        let state = StateDir::open(&path).unwrap();
        let epoch = |host: FileHost| Store::new(Box::new(host)).epoch();
        let first = epoch(state.host().unwrap()).unwrap();
        assert_eq!(epoch(state.host().unwrap()).unwrap(), first);
        let mut names = state.directory.names().unwrap();
        names.sort();
        assert_eq!(names, ["lock", "store"]);

        // A damaged store is not replaced by an empty one.
        fs::write(path.join("store/head"), "damaged").unwrap();
        assert_eq!(epoch(state.host().unwrap()), Err(StoreFault::Corrupt));
    }

    #[test]
    fn only_what_is_from_here_is_removed() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("state");
        let state = StateDir::open(&path).unwrap();
        // Nobody knows whose these are.
        fs::create_dir(path.join("store.new")).unwrap();
        fs::write(path.join("store.new/journal"), "precious").unwrap();
        state.host().unwrap();
        let kept = fs::read_to_string(path.join("store.new/journal")).unwrap();
        assert_eq!(kept, "precious");

        let left = format!("store/head.{}.tmp", new_uuid());
        let foreign = format!("store/notes.{}.tmp", new_uuid());
        for name in [&left, &foreign, "store/head.tmp"] {
            fs::write(path.join(name), "x").unwrap();
        }
        state.host().unwrap();
        assert!(!path.join(&left).exists());
        assert!(path.join(&foreign).exists() && path.join("store/head.tmp").exists());
    }

    #[test]
    fn a_store_that_cannot_be_completed_leaves_nothing() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("state");
        let state = StateDir::open(&path).unwrap();
        // The new store cannot get this name.
        fs::write(path.join("store"), "precious").unwrap();
        assert!(state.host().is_err());
        assert!(state.create_store().is_err());
        assert_eq!(fs::read_to_string(path.join("store")).unwrap(), "precious");
        let mut names = state.directory.names().unwrap();
        names.sort();
        assert_eq!(names, ["lock", "store"]);

        // A link is not a store, wherever it points.
        fs::remove_file(path.join("store")).unwrap();
        fs::create_dir(place.path().join("elsewhere")).unwrap();
        symlink(place.path().join("elsewhere"), path.join("store")).unwrap();
        assert!(state.host().is_err());
        let elsewhere = fs::read_dir(place.path().join("elsewhere")).unwrap();
        assert_eq!(elsewhere.count(), 0);
    }

    #[test]
    fn files_are_replaced_appended_listed_and_removed() {
        let place = tempfile::tempdir().unwrap();
        let mut host = host(place.path());
        let files = [
            File::Head,
            File::Document(generation(12)),
            File::Manifest(generation(12)),
            File::Lkg(Slot::B),
            File::Journal,
        ];
        for file in files {
            assert_eq!(host.read(file), Ok(None));
            host.replace(file, "old").unwrap();
            host.replace(file, "new").unwrap();
            assert_eq!(host.read(file), Ok(Some("new".into())));
        }
        host.append(File::Journal, "er").unwrap();
        assert_eq!(host.read(File::Journal), Ok(Some("newer".into())));
        fs::write(place.path().join("head.tmp"), "").unwrap();
        fs::write(place.path().join("gen-012.document"), "").unwrap();
        let mut listed = host.list().unwrap();
        listed.sort();
        let mut expected = files.to_vec();
        expected.sort();
        assert_eq!(listed, expected);

        host.remove(File::Head).unwrap();
        host.remove(File::Head).unwrap();
        assert_eq!(host.read(File::Head), Ok(None));
        // What belongs on tmpfs never reaches the disk.
        host.replace(File::BootOk, "x").unwrap();
        assert_eq!(host.read(File::BootOk), Ok(Some("x".into())));
        assert!(!place.path().join("boot-ok").exists());
    }

    #[test]
    fn the_guard_can_take_the_lock_from_the_engine() {
        let place = tempfile::tempdir().unwrap();
        let mut guard = host(place.path());
        let mut engine = guard.routerd();
        assert!(engine.try_lock() && engine.holds_lock());
        assert!(!guard.try_lock());
        guard.unlock();
        assert!(engine.holds_lock());
        guard.kill_routerd();
        assert!(guard.try_lock());
        assert!(!engine.try_lock());
        assert_eq!(engine.read(File::Head), Err(StoreFault::Dead));
        assert_eq!(engine.replace(File::Head, "x"), Err(StoreFault::Dead));
        assert_eq!(guard.read(File::Head), Ok(None));
    }
}
