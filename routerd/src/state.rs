//! The state directory, and the commit-confirm store in it.
//!
//! ```text
//! lock          held while a daemon uses the directory
//! device-id
//! events.json   events that Core does not have yet, from the last clean stop
//! store/        the store of the simulated device
//! ```
//!
//! [`FileHost`] is the [`Host`] of the **simulated** device. Its files are real and every
//! write is durable. Its boot is the run of this process: the boot ID, the clock, the
//! engine lock and the files that belong on tmpfs are in memory and end with the process.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{bail, ensure, Context, Result};
use routerd_engine::host::{File, Host, Slot, StoreFault, Target};
use routerd_engine::telemetry::SavedEvents;
use routerd_engine::{History, Store};
use routerd_protocol::common::{Generation, Uuid};
use routerd_protocol::Wire;

use crate::random::new_uuid;

const TEMPORARY: &str = ".tmp";

fn sync_directory(directory: &Path) -> io::Result<()> {
    fs::File::open(directory)?.sync_all()
}

/// Replace a file in one step. It is durable when this returns.
fn replace(directory: &Path, name: &str, content: &[u8]) -> io::Result<()> {
    let temporary = directory.join(format!("{name}{TEMPORARY}"));
    let write = || {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(content)?;
        file.sync_all()?;
        fs::rename(&temporary, directory.join(name))
    };
    if let Err(error) = write() {
        // On a full disk it would take the space that a revert needs.
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    sync_directory(directory)
}

/// Remove a file durably. It may be missing.
fn remove(directory: &Path, name: &str) -> io::Result<()> {
    match fs::remove_file(directory.join(name)) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => sync_directory(directory),
    }
}

/// Content of a file, `None` if there is none. What it returns is durable.
fn read(directory: &Path, name: &str) -> io::Result<Option<String>> {
    let file = match fs::File::open(directory.join(name)) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            sync_directory(directory)?;
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    file.sync_all()?;
    sync_directory(directory)?;
    io::read_to_string(file).map(Some)
}

/// The state directory. Only one process can have it open.
pub struct StateDir {
    path: PathBuf,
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
        let found = fs::metadata(path).context("cannot read the state directory")?;
        ensure!(
            found.is_dir() && found.permissions().mode() & 0o022 == 0,
            "the state directory has to be a directory that only its owner can write"
        );
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path.join("lock"))
            .context("cannot open the lock of the state directory")?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => bail!("another process uses the state directory"),
            Err(TryLockError::Error(error)) => {
                return Err(error).context("cannot lock the state directory");
            }
        }
        Ok(Self {
            path: path.to_owned(),
            _lock: lock,
        })
    }

    /// The ID of this device, made at the first start.
    pub fn device_id(&self) -> Result<Uuid> {
        const NAME: &str = "device-id";
        if let Some(text) = read(&self.path, NAME).context("cannot read the device ID")? {
            return Uuid::new(text.trim()).context("the stored device ID is damaged");
        }
        let id = new_uuid();
        replace(&self.path, NAME, format!("{id}\n").as_bytes())
            .context("cannot store the device ID")?;
        Ok(id)
    }

    /// The device with its store. A missing store is created, and a damaged one is left
    /// as it is.
    pub fn host(&self) -> Result<FileHost> {
        let store = self.path.join("store");
        if !store.try_exists().context("cannot look for the store")? {
            // It gets its name when it is complete, so there is never a part of a store.
            let new = self.path.join("store.new");
            match fs::remove_dir_all(&new) {
                Err(error) if error.kind() != ErrorKind::NotFound => {
                    return Err(error).context("cannot remove an incomplete store");
                }
                _ => {}
            }
            DirBuilder::new()
                .mode(0o700)
                .create(&new)
                .context("cannot create the store")?;
            Store::new(Box::new(FileHost::new(new.clone())))
                .create(&new_uuid(), &History::adopted())
                .context("cannot create the store")?;
            fs::rename(&new, &store)
                .and_then(|()| sync_directory(&self.path))
                .context("cannot create the store")?;
        }
        Ok(FileHost::new(store))
    }

    /// Events of the last clean stop. The file is gone when this returns, because the
    /// events after it would get the same numbers again.
    pub fn take_events(&self) -> Result<Option<SavedEvents>> {
        const NAME: &str = "events.json";
        let text = read(&self.path, NAME).context("cannot read the stored events")?;
        remove(&self.path, NAME).context("cannot remove the stored events")?;
        // They are only events. A damaged file is reported as a new stream.
        Ok(text
            .and_then(|text| serde_json::from_str::<SavedEvents>(&text).ok())
            .filter(|saved| saved.validate().is_ok()))
    }

    pub fn save_events(&self, events: &SavedEvents) -> Result<()> {
        let text = serde_json::to_vec(events).context("cannot encode the events")?;
        replace(&self.path, "events.json", &text).context("cannot store the events")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Process {
    Routerd,
    /// The guard and the settle step.
    Guard,
}

struct Boot {
    directory: PathBuf,
    id: Uuid,
    start: Instant,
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

fn file_name(file: File) -> String {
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
    }
}

/// The file that has this name, `None` for a temporary or foreign one.
fn file_named(name: &str) -> Option<File> {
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
fn fault(error: io::Error) -> StoreFault {
    match error.kind() {
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => StoreFault::Full,
        ErrorKind::InvalidData => StoreFault::Corrupt,
        _ => StoreFault::ReadOnly,
    }
}

impl FileHost {
    /// Boot the device. The result is the view of the guard.
    fn new(directory: PathBuf) -> Self {
        Self {
            boot: Arc::new(Mutex::new(Boot {
                directory,
                id: new_uuid(),
                start: Instant::now(),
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
        read(&boot.directory, &file_name(file)).map_err(fault)
    }

    fn replace(&mut self, file: File, content: &str) -> Result<(), StoreFault> {
        let mut boot = self.running()?;
        if file.is_runtime() {
            boot.runtime.insert(file, content.to_owned());
            return Ok(());
        }
        replace(&boot.directory, &file_name(file), content.as_bytes()).map_err(fault)
    }

    fn append(&mut self, file: File, text: &str) -> Result<(), StoreFault> {
        let boot = self.running()?;
        let append = || {
            let mut opened = OpenOptions::new()
                .append(true)
                .create(true)
                .mode(0o600)
                .open(boot.directory.join(file_name(file)))?;
            opened.write_all(text.as_bytes())?;
            opened.sync_all()?;
            sync_directory(&boot.directory)
        };
        append().map_err(fault)
    }

    fn remove(&mut self, file: File) -> Result<(), StoreFault> {
        let mut boot = self.running()?;
        if file.is_runtime() {
            boot.runtime.remove(&file);
            return Ok(());
        }
        remove(&boot.directory, &file_name(file)).map_err(fault)
    }

    fn list(&self) -> Result<Vec<File>, StoreFault> {
        let boot = self.running()?;
        let mut files = Vec::new();
        for entry in fs::read_dir(&boot.directory).map_err(fault)? {
            let name = entry.map_err(fault)?.file_name();
            files.extend(name.to_str().and_then(file_named));
        }
        Ok(files)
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
        Some(self.boot().start.elapsed())
    }

    fn wall_clock(&self) -> Option<i64> {
        let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        i64::try_from(since.ok()?.as_millis()).ok()
    }
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;

    use super::*;

    fn generation(n: u64) -> Generation {
        Generation::new(n).unwrap()
    }

    #[test]
    fn a_state_directory_has_one_user_and_keeps_its_id() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("state");
        let state = StateDir::open(&path).unwrap();
        assert!(StateDir::open(&path).is_err());
        let id = state.device_id().unwrap();
        drop(state);
        assert_eq!(StateDir::open(&path).unwrap().device_id().unwrap(), id);

        fs::set_permissions(&path, Permissions::from_mode(0o777)).unwrap();
        assert!(StateDir::open(&path).is_err());
    }

    #[test]
    fn a_store_is_created_once_and_never_in_parts() {
        let place = tempfile::tempdir().unwrap();
        let state = StateDir::open(&place.path().join("state")).unwrap();
        // Left behind by a crash.
        fs::create_dir(state.path.join("store.new")).unwrap();
        fs::write(state.path.join("store.new/journal"), "half").unwrap();
        let epoch = |host: FileHost| Store::new(Box::new(host)).epoch();
        let first = epoch(state.host().unwrap()).unwrap();
        assert_eq!(epoch(state.host().unwrap()).unwrap(), first);
        assert!(!state.path.join("store.new").exists());

        // A damaged store is not replaced by an empty one.
        fs::write(state.path.join("store/head"), "damaged").unwrap();
        assert_eq!(epoch(state.host().unwrap()), Err(StoreFault::Corrupt));
    }

    #[test]
    fn files_are_replaced_appended_listed_and_removed() {
        let place = tempfile::tempdir().unwrap();
        let mut host = FileHost::new(place.path().to_owned());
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
        let mut guard = FileHost::new(place.path().to_owned());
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
