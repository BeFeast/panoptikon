//! The state directory, and the commit-confirm store in it.
//!
//! ```text
//! lock            held while a daemon uses the directory
//! identity.json   ID of the device and fingerprint of its key
//! device-key      private key of the device, only for this user
//! approvers.json  public keys of those who may approve a change, and where their passkeys
//!                 may be used, see `ctl`
//! local-policy.json
//!                 the management paths, in the form of `co_located`. An operator may keep
//!                 the file here, so that a backup and an import know it
//! events.json     events that Core does not have yet, from the last clean stop
//! secrets/        one file for each filled secret slot, only for this user
//! store/          the store of the simulated device
//! factory-reset.json
//!                 a factory reset has begun and has not ended
//! ```
//!
//! The state directory has a trusted path, and its files belong to the user of routerd. That
//! keeps other users away from the keys. It does not keep Core away if Core runs as the same
//! user, so on a real device the two need accounts of their own.
//!
//! # Factory reset
//!
//! [`StateDir::factory_reset`] writes its marker before it deletes anything, and removes it when
//! there is a new store. Whoever opens the directory to change something goes on with a reset
//! that was interrupted, and everybody else refuses to read what is left. It can be repeated at
//! any point, because every step is the same for a file that is gone already.
//!
//! [`FileHost`] is the [`Host`] of a simulated device that is all in one process. Its files
//! are real and every write is durable. Its boot is the run of this process: the boot ID,
//! the clock, the engine lock and the files that belong on tmpfs are in memory and end with
//! the process. With a guard of its own the device has a
//! [`ProcessHost`](crate::process_host::ProcessHost) in its place.

use std::collections::{BTreeMap, BTreeSet};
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
use routerd_protocol::common::{Generation, Sha256, SlotName, Uuid};
use routerd_protocol::Wire;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::clock;
#[cfg(test)]
use crate::files::fault;
use crate::files::{target_of, Directory};
use crate::random::{new_seed, new_uuid};

/// Written once by versions without a device key.
const OLD_DEVICE_ID: &str = "device-id";
const IDENTITY: &str = "identity.json";
const IDENTITY_VERSION: u32 = 1;
const DEVICE_KEY: &str = "device-key";
const APPROVERS: &str = "approvers.json";
const POLICY: &str = "local-policy.json";
const EVENTS: &str = "events.json";
const RESET: &str = "factory-reset.json";
const RESET_VERSION: u32 = 1;
const STORE: &str = "store";
const NEW_STORE: &str = "store.new-";
const SECRETS: &str = "secrets";
/// Name of the directory above the state directory for [`fault`].
#[cfg(test)]
const ABOVE: &str = "..";
/// The files that are replaced as a whole.
const RECORDS: [&str; 6] = [IDENTITY, DEVICE_KEY, APPROVERS, POLICY, EVENTS, RESET];

/// The state directory, to look at it while another process may have it open. What an
/// interrupted factory reset has left says nothing, so that is an error.
pub(crate) fn open_to_read(state: &Path) -> io::Result<Directory> {
    let state = Directory::open(state)?;
    refuse_reset(&state)?;
    Ok(state)
}

/// An error if a factory reset has begun and has not ended.
pub(crate) fn refuse_reset(state: &Directory) -> io::Result<()> {
    if state.read(RESET)?.is_some() {
        return Err(io::Error::other(
            "a factory reset has begun and has not ended: it goes on when the device boots, or \
             when `ctl --offline factory-reset` is repeated",
        ));
    }
    Ok(())
}

/// The store in a state directory that another process may have open.
pub(crate) fn open_store(state: &Path) -> io::Result<Directory> {
    open_to_read(state)?
        .subdirectory(STORE)?
        .ok_or_else(|| ErrorKind::NotFound.into())
}

/// The store to read it, without a runtime directory. It has no lock and no boot.
pub(crate) fn store_to_read(state: &Directory) -> Result<Store> {
    let store = state
        .subdirectory(STORE)
        .context("cannot open the store")?
        .context("this device has no store yet")?;
    Ok(Store::new(Box::new(FileHost::new(store))))
}

/// Whether `directory` is the state directory or one in it, where every name means something.
pub(crate) fn is_part_of(state: &Directory, directory: &Directory) -> io::Result<bool> {
    if state.is(directory)? {
        return Ok(true);
    }
    for name in [STORE, SECRETS] {
        if let Some(part) = state.subdirectory(name)? {
            if part.is(directory)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// The filled secret slots. `None` if there is no directory for them, as on a simulated device
/// that was never reset. The values are not read.
pub(crate) fn secret_slots(state: &Directory) -> Result<Option<BTreeSet<SlotName>>> {
    let directory = state
        .subdirectory(SECRETS)
        .context("cannot open the secret slots")?;
    let Some(directory) = directory else {
        return Ok(None);
    };
    let mut filled = BTreeSet::new();
    for name in directory.names().context("cannot read the secret slots")? {
        if target_of(&name).is_some() {
            continue;
        }
        let slot = SlotName::new(&*name)
            .map_err(|_| anyhow!("a file in {SECRETS} does not have the name of a slot"))?;
        if directory
            .has_secret(&name)
            .with_context(|| format!("cannot use the secret slot {slot}"))?
        {
            filled.insert(slot);
        }
    }
    Ok(Some(filled))
}

/// The local policy that an operator keeps in the state directory.
pub(crate) fn read_policy(state: &Directory) -> Result<Option<String>> {
    state.read(POLICY).context("cannot read the local policy")
}

/// The marker of a factory reset.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetMarker {
    version: u32,
    keep_identity: bool,
}

/// Read a record that has to be one JSON object. For serde alone an array is a struct too,
/// so `[[]]` would be a list without approvers.
fn parse_object<T: DeserializeOwned>(name: &str, text: &str) -> Result<T> {
    let is_object = text.trim_start().starts_with('{');
    let parsed = is_object.then(|| serde_json::from_str(text).ok()).flatten();
    // The reason could quote the file.
    parsed
        .with_context(|| format!("{name} is damaged or from another version, it was left as it is"))
}

/// The approvers in a state directory that another process may have open. A damaged list is
/// an error: a start without it would quietly take the way to confirm from the operators.
pub(crate) fn read_approvers(state: &Directory) -> Result<Approvers> {
    let text = state
        .read(APPROVERS)
        .context("cannot read the approver keys")?;
    text.map_or_else(
        || Ok(Approvers::default()),
        |text| parse_object(APPROVERS, &text),
    )
}

/// Which device this is, for good. With this record the device is initialized, and from then
/// on it never starts with another key than this one.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityRecord {
    version: u32,
    device_id: Uuid,
    /// Fingerprint of the public half of the device key.
    key_id: Sha256,
}

fn read_record(state: &Directory) -> Result<Option<IdentityRecord>> {
    let text = state
        .read(IDENTITY)
        .context("cannot read the identity of the device")?;
    let Some(text) = text else {
        return Ok(None);
    };
    let record: IdentityRecord = parse_object(IDENTITY, &text)?;
    ensure!(
        record.version == IDENTITY_VERSION,
        "{IDENTITY} is from another version, it was left as it is"
    );
    Ok(Some(record))
}

fn read_seed(state: &Directory) -> Result<Option<[u8; 32]>> {
    read_private_key(state, DEVICE_KEY, "the device key")
}

/// A file with an Ed25519 seed in base64 that nobody else can read. `what` is its name in an
/// error.
pub(crate) fn read_private_key(
    directory: &Directory,
    name: &str,
    what: &str,
) -> Result<Option<[u8; 32]>> {
    let text = directory
        .read_secret(name)
        .with_context(|| format!("cannot read {what}"))?;
    text.map(|text| {
        let seed = STANDARD.decode(text.trim()).ok();
        // The error does not quote the file.
        seed.and_then(|seed| seed.try_into().ok())
            .with_context(|| format!("{name} is damaged, it was left as it is"))
    })
    .transpose()
}

/// The seed of an initialized device.
fn recorded_seed(state: &Directory, record: &IdentityRecord) -> Result<[u8; 32]> {
    const WAY_OUT: &str = "restore the right file, or give the device a new key with \
                           `ctl --offline new-device-key`";
    let seed = read_seed(state)?
        .with_context(|| format!("{DEVICE_KEY} of this device is missing: {WAY_OUT}"))?;
    let key = SigningKey::from_seed(&seed)?;
    ensure!(
        *key.public().key_id() == record.key_id,
        "{DEVICE_KEY} is not the key of this device: {WAY_OUT}"
    );
    Ok(seed)
}

/// Whether a directory without a record is from a device that had one. Events are stored only
/// by a routerd that has stored its identity before. The key alone can be from an interrupted
/// first start, the store from the settle step of the guard, and the approvers from `ctl`.
fn has_lost_record(state: &Directory) -> Result<bool> {
    let names = state.names().context("cannot read the state directory")?;
    let has = |wanted| names.iter().any(|name| name == wanted);
    // A directory with the old ID has a way of its own.
    Ok(has(EVENTS) && !has(OLD_DEVICE_ID))
}

fn lost_record() -> anyhow::Error {
    anyhow!(
        "{IDENTITY} is missing, but this device was initialized: restore the file. If only this \
         file is lost, a start with --device-id and the ID that Core knows makes it again. To \
         start as a new device, use an empty state directory"
    )
}

/// The device key in a state directory that another process may have open. `None` before the
/// first start of routerd.
pub(crate) fn read_device_key(state: &Directory) -> Result<Option<SigningKey>> {
    Ok(read_identity(state)?.map(|(_, key)| key))
}

/// The ID of the device and its [key](read_device_key).
pub(crate) fn read_identity(state: &Directory) -> Result<Option<(Uuid, SigningKey)>> {
    let Some(record) = read_record(state)? else {
        if has_lost_record(state)? {
            return Err(lost_record());
        }
        return Ok(None);
    };
    let seed = recorded_seed(state, &record)?;
    Ok(Some((record.device_id, SigningKey::from_seed(&seed)?)))
}

/// The ID and the key of a device.
pub struct DeviceIdentity {
    pub id: Uuid,
    pub key: SigningKey,
    seed: [u8; 32],
    /// Whether the state directory has the record of it.
    recorded: bool,
}

/// Make a directory if it is missing, and make its entry in the directory above durable. `what`
/// is its name in an error.
///
/// An existing one can be from a start that could not sync the entry, so it is synced every
/// time. The one exception is a directory above that this user may not read. Nothing is
/// created there, so whoever made the directory has to have made it durable.
pub(crate) fn create_durably(path: &Path, what: &str) -> Result<()> {
    let above = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    let above = match fs::File::open(above.unwrap_or(Path::new("."))) {
        Ok(above) => above,
        Err(error)
            if error.kind() == ErrorKind::PermissionDenied && path.symlink_metadata().is_ok() =>
        {
            return Ok(());
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!("cannot create {what}: the directory above it cannot be opened")
            });
        }
    };
    match DirBuilder::new().mode(0o700).create(path) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => {
            return Err(error).with_context(|| format!("cannot create {what}"));
        }
        _ => {}
    }
    let sync = || {
        #[cfg(test)]
        fault::reach(ABOVE, fault::Step::SyncDirectory)?;
        above.sync_all()
    };
    sync().with_context(|| format!("cannot store {what}"))
}

/// The state directory. Only one process can have it open.
pub struct StateDir {
    directory: Directory,
    /// The kernel releases it when the process ends.
    _lock: fs::File,
}

impl StateDir {
    /// Creates the directory, but not the ones above it. A factory reset that was interrupted
    /// goes on first.
    pub fn open(path: &Path) -> Result<Self> {
        let state = Self::open_as_it_is(path)?;
        if let Some(marker) = state.reset_marker()? {
            state
                .finish_reset(marker.keep_identity)
                .context("a factory reset has begun and cannot go on")?;
            tracing::warn!("finished a factory reset that was interrupted");
        }
        Ok(state)
    }

    /// The same without a look at the marker. Only for a new factory reset.
    pub(crate) fn open_as_it_is(path: &Path) -> Result<Self> {
        create_durably(path, "the state directory")?;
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
        // Nobody else writes here now, so these are from a process that has ended.
        let names = directory
            .names()
            .context("cannot read the state directory")?;
        for name in names {
            if target_of(&name).is_some_and(|target| RECORDS.contains(&target)) {
                directory
                    .remove(&name)
                    .context("cannot remove a temporary file")?;
            }
        }
        Ok(Self {
            directory,
            _lock: lock,
        })
    }

    fn reset_marker(&self) -> Result<Option<ResetMarker>> {
        let text = self
            .directory
            .read(RESET)
            .context("cannot tell whether a factory reset has begun")?;
        let Some(text) = text else {
            return Ok(None);
        };
        let marker: ResetMarker = parse_object(RESET, &text)?;
        ensure!(
            marker.version == RESET_VERSION,
            "{RESET} is from another version, it was left as it is"
        );
        Ok(Some(marker))
    }

    /// Delete everything that makes this device the one it is, and begin with an empty store
    /// that has a new epoch. Returns whether the device still has its ID and its key: a reset
    /// before this one can have deleted them.
    ///
    /// After an error it may have begun. Then it goes on at the next [`open`](Self::open).
    pub(crate) fn factory_reset(&self, keep_identity: bool) -> Result<bool> {
        let keep_identity = match self.reset_marker() {
            Ok(before) => keep_identity && before.is_none_or(|before| before.keep_identity),
            Err(_) if !keep_identity => false,
            Err(error) => {
                return Err(error.context(
                    "nobody can tell what a reset before this one has left of the identity, so \
                     it cannot be kept",
                ));
            }
        };
        let marker = ResetMarker {
            version: RESET_VERSION,
            keep_identity,
        };
        let mut text = serde_json::to_vec(&marker).context("cannot encode the marker")?;
        text.push(b'\n');
        self.directory
            .replace(RESET, &text)
            .context("cannot store the marker of the reset, so nothing was deleted yet")?;
        self.finish_reset(keep_identity)?;
        Ok(keep_identity)
    }

    /// What follows the marker. Whatever is gone already is no error.
    fn finish_reset(&self, keep_identity: bool) -> Result<()> {
        // The secrets first. The directory stays: with it, no slot counts as filled.
        let secrets = match self.directory.subdirectory(SECRETS) {
            Ok(Some(secrets)) => Ok(secrets),
            Ok(None) => self.directory.create_subdirectory(SECRETS),
            Err(error) => Err(error),
        };
        secrets
            .and_then(|secrets| secrets.remove_all())
            .context("cannot empty the secret slots")?;
        // Events mean that there was an identity, so they go before it.
        let mut files = vec![APPROVERS, POLICY, EVENTS];
        if !keep_identity {
            files.extend([DEVICE_KEY, IDENTITY, OLD_DEVICE_ID]);
        }
        for name in files {
            self.directory
                .remove(name)
                .with_context(|| format!("cannot remove {name}"))?;
        }
        let names = self
            .directory
            .names()
            .context("cannot read the state directory")?;
        let is_unfinished = |name: &&String| {
            let id = name.strip_prefix(NEW_STORE);
            id.is_some_and(|id| Uuid::new(id).is_ok())
        };
        // An interrupted reset can have left a store that is not complete.
        let unfinished = names.iter().filter(is_unfinished).map(String::as_str);
        for name in unfinished.chain([STORE]) {
            self.directory
                .remove_subdirectory(name)
                .context("cannot remove the store")?;
        }
        self.create_store().context("cannot create a new store")?;
        self.directory
            .remove(RESET)
            .context("cannot remove the marker of the reset")
    }

    /// The device key, see [`read_device_key`].
    pub(crate) fn device_key(&self) -> Result<Option<SigningKey>> {
        read_device_key(&self.directory)
    }

    /// The filled secret slots, see [`secret_slots`].
    pub(crate) fn secret_slots(&self) -> Result<Option<BTreeSet<SlotName>>> {
        secret_slots(&self.directory)
    }

    /// The local policy in this directory, see [`read_policy`].
    pub(crate) fn policy(&self) -> Result<Option<String>> {
        read_policy(&self.directory)
    }

    /// Who this device is. This stores nothing, see [`keep_identity`](Self::keep_identity).
    ///
    /// An initialized device has its recorded ID and key, and anything else is an error: a
    /// signer knows the device by its key. A new one gets the `given` ID, or else a random
    /// one, and the key that an interrupted first start has left, or else a new one.
    ///
    /// If the record is lost and that can be told, it is made again only for the `given` ID
    /// and the key that is still there.
    pub fn identity(&self, given: Option<&Uuid>) -> Result<DeviceIdentity> {
        let record = read_record(&self.directory)?;
        let (id, seed) = match &record {
            Some(record) => (
                record.device_id.clone(),
                recorded_seed(&self.directory, record)?,
            ),
            None => {
                ensure!(
                    self.old_device_id()?.is_none(),
                    "this device has an ID and no record of its key: if it is from before \
                     there were device keys, use `ctl --offline new-device-key`"
                );
                let seed = read_seed(&self.directory)?;
                if has_lost_record(&self.directory)? && (given.is_none() || seed.is_none()) {
                    return Err(lost_record());
                }
                let seed = match seed {
                    Some(seed) => seed,
                    None => new_seed().map_err(|_| anyhow!("the system has no randomness"))?,
                };
                (given.cloned().unwrap_or_else(new_uuid), seed)
            }
        };
        ensure!(
            given.is_none_or(|given| *given == id),
            "the state directory belongs to another device ID than the command line or \
             the device certificate"
        );
        Ok(DeviceIdentity {
            id,
            key: SigningKey::from_seed(&seed)?,
            seed,
            recorded: record.is_some(),
        })
    }

    /// The ID in a directory from before [`IDENTITY`].
    fn old_device_id(&self) -> Result<Option<Uuid>> {
        let text = self
            .directory
            .read(OLD_DEVICE_ID)
            .context("cannot read the device ID")?;
        text.map(|text| Uuid::new(text.trim()).context("the stored device ID is damaged"))
            .transpose()
    }

    /// Store the result of [`identity`](Self::identity). The record comes last, so a device
    /// that has one also has its key.
    pub fn keep_identity(&self, identity: &DeviceIdentity) -> Result<()> {
        if identity.recorded {
            return Ok(());
        }
        let seed = format!("{}\n", STANDARD.encode(identity.seed));
        self.directory
            .replace(DEVICE_KEY, seed.as_bytes())
            .context("cannot store the device key")?;
        let record = IdentityRecord {
            version: IDENTITY_VERSION,
            device_id: identity.id.clone(),
            key_id: identity.key.public().key_id().clone(),
        };
        let mut text = serde_json::to_vec(&record).context("cannot encode the identity")?;
        text.push(b'\n');
        self.directory
            .replace(IDENTITY, &text)
            .context("cannot store the identity of the device")
    }

    /// Give a device another key, because an operator says so. It keeps its ID. If this is
    /// interrupted, the device may refuse to start until it is repeated.
    pub(crate) fn replace_device_key(&self) -> Result<DeviceIdentity> {
        let id = match read_record(&self.directory)? {
            Some(record) => record.device_id,
            None if has_lost_record(&self.directory)? => return Err(lost_record()),
            None => self
                .old_device_id()?
                .context("this device has no key yet, routerd makes it at its first start")?,
        };
        let seed = new_seed().map_err(|_| anyhow!("the system has no randomness"))?;
        let identity = DeviceIdentity {
            id,
            key: SigningKey::from_seed(&seed)?,
            seed,
            recorded: false,
        };
        self.keep_identity(&identity)?;
        Ok(identity)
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
            .context("the approver keys may be stored or not, see `approver list`")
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
        let name = format!("{NEW_STORE}{}", new_uuid());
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
        File::Provenance(n) => format!("gen-{n}.provenance"),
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
            "provenance" => Some(File::Provenance(number)),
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
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::time::Instant;

    use serde_json::json;

    use routerd_engine::Passkey;

    use super::*;
    use crate::authenticator::{Authenticator, ORIGIN, RP_ID};
    use crate::base::approver;
    use crate::files::fault::{How, Step};

    fn generation(n: u64) -> Generation {
        Generation::new(n).unwrap()
    }

    fn host(path: &Path) -> FileHost {
        FileHost::new(Directory::open(path).unwrap())
    }

    fn passkey() -> Passkey {
        let origins = vec![ORIGIN.to_owned()];
        Passkey::new(&Authenticator::first().public_key(), RP_ID, origins).unwrap()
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

    /// Another test can have a copy of the lock for a moment, right after a fork.
    fn open(path: &Path) -> StateDir {
        let begin = Instant::now();
        loop {
            match StateDir::open(path) {
                Err(_) if begin.elapsed() < Duration::from_secs(30) => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                opened => return opened.unwrap(),
            }
        }
    }

    fn initialized(path: &Path) -> (StateDir, DeviceIdentity) {
        let state = open(path);
        state.keep_identity(&state.identity(None).unwrap()).unwrap();
        let identity = state.identity(None).unwrap();
        assert!(identity.recorded);
        (state, identity)
    }

    fn refusal(state: &StateDir) -> String {
        format!("{:#}", state.identity(None).err().unwrap())
    }

    fn temporary(path: &Path) -> usize {
        let names = Directory::open(path).unwrap().names().unwrap();
        names.iter().filter(|name| name.ends_with(".tmp")).count()
    }

    /// Run `change` up to a step of the write of `name`. It must not say that it worked.
    fn interrupt(name: &'static str, step: Step, how: How, change: impl FnOnce() -> Result<()>) {
        fault::set(name, step, how);
        let ended = catch_unwind(AssertUnwindSafe(change));
        assert!(fault::is_over(), "{name} {step:?} was not reached");
        match how {
            How::Fail => assert!(ended.unwrap().is_err(), "{name} {step:?}"),
            How::Die => assert!(ended.is_err(), "{name} {step:?}"),
        }
    }

    fn faults(names: &[&'static str]) -> Vec<(&'static str, Step, How)> {
        let of = |name| Step::ALL.map(|step| [(name, step, How::Fail), (name, step, How::Die)]);
        names.iter().flat_map(|name| of(*name)).flatten().collect()
    }

    #[test]
    fn a_device_keeps_its_id() {
        let place = tempfile::tempdir().unwrap();
        let open = |name: &str| StateDir::open(&place.path().join(name)).unwrap();
        let (given, other) = (new_uuid(), new_uuid());
        let id = |state: &StateDir, given| state.identity(given).map(|found| found.id);

        let state = open("random");
        assert_ne!(
            id(&state, None).unwrap(),
            id(&state, None).unwrap(),
            "nothing is stored yet"
        );
        let first = state.identity(None).unwrap();
        state.keep_identity(&first).unwrap();
        assert_eq!(id(&state, None).unwrap(), first.id);
        assert!(id(&state, Some(&other)).is_err());

        let state = open("given");
        let first = state.identity(Some(&given)).unwrap();
        assert_eq!(first.id, given);
        state.keep_identity(&first).unwrap();
        for same in [None, Some(&given)] {
            assert_eq!(id(&state, same).unwrap(), given);
        }
        assert!(id(&state, Some(&other)).is_err());
    }

    #[test]
    fn an_initialized_device_never_gets_another_key_by_itself() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("state");
        let (state, first) = initialized(&path);
        let file = path.join(DEVICE_KEY);
        let mode = fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let kept = fs::read_to_string(&file).unwrap();
        let record = fs::read_to_string(path.join(IDENTITY)).unwrap();

        fs::remove_file(&file).unwrap();
        for _ in 0..2 {
            assert!(refusal(&state).contains("is missing"));
            assert!(read_device_key(&state.directory).is_err());
            assert!(!file.exists());
        }
        // A valid key, but not the one of this device.
        let (_, other) = initialized(&place.path().join("other"));
        let other = STANDARD.encode(other.seed);
        for (content, reason) in [
            (other.as_str(), "is not the key of this device"),
            ("", "damaged"),
            ("precious", "damaged"),
            ("cHJlY2lvdXM=", "damaged"),
        ] {
            state
                .directory
                .replace(DEVICE_KEY, content.as_bytes())
                .unwrap();
            let error = refusal(&state);
            assert!(error.contains(reason), "{error}");
            assert!(content.is_empty() || !error.contains(content), "{error}");
            assert!(read_device_key(&state.directory).is_err());
            assert_eq!(fs::read_to_string(&file).unwrap(), content);
        }
        state
            .directory
            .replace(DEVICE_KEY, kept.as_bytes())
            .unwrap();
        fs::set_permissions(&file, Permissions::from_mode(0o644)).unwrap();
        assert!(state.identity(None).is_err());
        fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
        let found = state.identity(None).unwrap();
        assert_eq!(
            (&found.id, found.key.public()),
            (&first.id, first.key.public())
        );
        assert_eq!(fs::read_to_string(path.join(IDENTITY)).unwrap(), record);
    }

    #[test]
    fn a_damaged_identity_is_an_error_and_is_kept() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("state");
        let (state, _) = initialized(&path);
        let file = path.join(IDENTITY);
        let good = fs::read_to_string(&file).unwrap();
        let newer = good.replace("\"version\":1", "\"version\":2");
        let more = good.replace('{', "{\"more\":1,");
        let twice = good.replace('{', "{\"version\":1,");
        assert!(newer != good);
        for damaged in ["", "{}", "[]", &newer, &more, &twice] {
            fs::write(&file, damaged).unwrap();
            assert!(refusal(&state).contains(IDENTITY), "{damaged}");
            assert!(state.replace_device_key().is_err());
            assert_eq!(fs::read_to_string(&file).unwrap(), damaged);
        }
    }

    #[test]
    fn only_an_operator_gives_a_device_another_key() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("state");
        let state = open(&path);
        // The first start does that.
        assert!(state.replace_device_key().is_err());
        assert!(!path.join(DEVICE_KEY).exists());

        // From a version without a device key.
        let id = new_uuid();
        fs::write(path.join(OLD_DEVICE_ID), format!("{id}\n")).unwrap();
        assert!(refusal(&state).contains("no record of its key"));
        assert!(!path.join(DEVICE_KEY).exists());
        let first = state.replace_device_key().unwrap();
        assert_eq!(first.id, id);
        let first = first.key;
        let found = state.identity(Some(&id)).unwrap();
        assert!(found.recorded);
        assert_eq!(found.key.public(), first.public());

        // The old one is lost.
        fs::remove_file(path.join(DEVICE_KEY)).unwrap();
        let second = state.replace_device_key().unwrap().key;
        assert_ne!(second.public(), first.public());
        let found = state.identity(Some(&id)).unwrap();
        assert_eq!(found.key.public(), second.public());
    }

    /// Every step of both writes.
    #[test]
    fn an_interrupted_first_start_is_finished_by_the_next_one() {
        for (name, step, how) in faults(&[DEVICE_KEY, IDENTITY]) {
            let place = tempfile::tempdir().unwrap();
            let path = place.path().join("state");
            let state = open(&path);
            let first = state.identity(None).unwrap();
            interrupt(name, step, how, || state.keep_identity(&first));
            drop(state);
            let left = how == How::Die && step != Step::SyncDirectory;
            assert_eq!(
                temporary(&path),
                usize::from(left),
                "{name} {step:?} {how:?}"
            );

            let state = open(&path);
            assert_eq!(temporary(&path), 0);
            let second = state.identity(None).unwrap();
            // A key that has reached its name stays, and so does a record.
            let has_key = name == IDENTITY || step == Step::SyncDirectory;
            assert_eq!(second.key.public() == first.key.public(), has_key);
            let has_record = name == IDENTITY && step == Step::SyncDirectory;
            assert_eq!(second.recorded, has_record);
            assert_eq!(second.id == first.id, has_record);
            state.keep_identity(&second).unwrap();
            drop(state);

            let third = open(&path).identity(None).unwrap();
            assert!(third.recorded);
            assert_eq!(third.id, second.id);
            assert_eq!(third.key.public(), second.key.public());
        }
    }

    fn save_no_events(state: &StateDir) {
        let stream = json!({"stream_id": new_uuid(), "acked": 0, "last_seq": 0, "events": []});
        let events: SavedEvents = serde_json::from_value(stream).unwrap();
        state.save_events(&events).unwrap();
    }

    #[test]
    fn a_lost_record_is_made_again_only_for_a_given_id_and_the_same_key() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("state");
        let (state, first) = initialized(&path);
        save_no_events(&state);
        let key = fs::read_to_string(path.join(DEVICE_KEY)).unwrap();
        fs::remove_file(path.join(IDENTITY)).unwrap();
        for _ in 0..2 {
            assert!(refusal(&state).contains("was initialized"));
            let changed = state.replace_device_key().err().unwrap();
            assert!(format!("{changed:#}").contains("was initialized"));
            let shown = read_device_key(&state.directory).err().unwrap();
            assert!(format!("{shown:#}").contains("was initialized"));
            assert!(!path.join(IDENTITY).exists());
            assert_eq!(fs::read_to_string(path.join(DEVICE_KEY)).unwrap(), key);
        }

        // With an ID, but it would need another key.
        fs::remove_file(path.join(DEVICE_KEY)).unwrap();
        for given in [None, Some(&first.id)] {
            let error = state.identity(given).err().unwrap();
            assert!(format!("{error:#}").contains("was initialized"));
        }
        assert!(!path.join(DEVICE_KEY).exists());

        state.directory.replace(DEVICE_KEY, key.as_bytes()).unwrap();
        let found = state.identity(Some(&first.id)).unwrap();
        state.keep_identity(&found).unwrap();
        let found = state.identity(None).unwrap();
        assert!(found.recorded);
        assert_eq!(
            (&found.id, found.key.public()),
            (&first.id, first.key.public())
        );
    }

    /// The settle step and `ctl` can both come before the first start.
    #[test]
    fn a_store_and_approvers_do_not_make_a_device_initialized() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("state");
        let state = open(&path);
        state.store().unwrap();
        state.keep_approvers(&Approvers::default()).unwrap();
        let first = state.identity(None).unwrap();
        interrupt(IDENTITY, Step::Write, How::Fail, || {
            state.keep_identity(&first)
        });
        let second = state.identity(None).unwrap();
        assert_eq!(second.key.public(), first.key.public());
        state.keep_identity(&second).unwrap();
        assert_eq!(state.identity(None).unwrap().id, second.id);
    }

    /// A device with everything that a reset has to delete.
    fn used(path: &Path) -> (StateDir, DeviceIdentity) {
        let (state, identity) = initialized(path);
        state.store().unwrap();
        fs::write(path.join("store/gen-7.document"), "precious").unwrap();
        let mut approvers = Approvers::default();
        approvers.enroll(approver("operator").public().clone());
        state.keep_approvers(&approvers).unwrap();
        save_no_events(&state);
        state.directory.replace(POLICY, b"precious").unwrap();
        let secrets = state.directory.create_subdirectory(SECRETS).unwrap();
        secrets.replace("pppoe-user", b"precious").unwrap();
        (state, identity)
    }

    /// The result of the first try that is not about the lock, see [`open`].
    fn locked(open: impl Fn() -> Result<StateDir>) -> Result<StateDir> {
        let begin = Instant::now();
        loop {
            match open() {
                Err(error)
                    if error.to_string().contains("another process uses")
                        && begin.elapsed() < Duration::from_secs(30) =>
                {
                    std::thread::sleep(Duration::from_millis(1));
                }
                result => return result,
            }
        }
    }

    fn epoch(path: &Path) -> Uuid {
        let store = Directory::open(&path.join(STORE)).unwrap();
        Store::new(Box::new(FileHost::new(store))).epoch().unwrap()
    }

    /// Nothing of before is there, whoever has finished the reset.
    fn assert_reset(path: &Path, before: &DeviceIdentity, keep: bool, old: &Uuid, what: &str) {
        let mut names = Directory::open(path).unwrap().names().unwrap();
        names.sort();
        let mut expected = vec!["lock", SECRETS, STORE];
        if keep {
            expected.extend([IDENTITY, DEVICE_KEY]);
        }
        expected.sort_unstable();
        assert_eq!(names, expected, "{what}");
        assert_eq!(fs::read_dir(path.join(SECRETS)).unwrap().count(), 0);
        assert!(!path.join("store/gen-7.document").exists(), "{what}");
        assert_ne!(epoch(path), *old, "{what}");

        let state = open(path);
        assert_eq!(state.approvers().unwrap(), Approvers::default());
        assert_eq!(state.secret_slots().unwrap(), Some(BTreeSet::new()));
        assert_eq!(state.policy().unwrap(), None);
        let now = state.identity(None).unwrap();
        assert_eq!(now.recorded, keep, "{what}");
        assert_eq!(now.id == before.id, keep, "{what}");
        assert_eq!(now.key.public() == before.key.public(), keep, "{what}");
        // It is adopted, and the next change is the first one.
        let store = state.store().unwrap();
        let history = Store::new(Box::new(FileHost::new(store))).history();
        assert_eq!(history.unwrap(), History::adopted(), "{what}");
    }

    #[test]
    fn a_factory_reset_deletes_what_makes_the_device_the_one_it_is() {
        for keep in [false, true] {
            let place = tempfile::tempdir().unwrap();
            let path = place.path().join("state");
            let (state, before) = used(&path);
            let old = epoch(&path);
            assert_eq!(state.factory_reset(keep).unwrap(), keep);
            drop(state);
            assert_reset(&path, &before, keep, &old, &format!("keep: {keep}"));
        }
    }

    /// Every step of every write and every removal. Whatever is left is finished by the next one
    /// who opens the directory, and until then nobody reads it.
    #[test]
    fn an_interrupted_factory_reset_goes_on() {
        let removed = [
            "pppoe-user",
            APPROVERS,
            POLICY,
            EVENTS,
            DEVICE_KEY,
            IDENTITY,
            "gen-7.document",
            "journal",
            STORE,
            RESET,
        ]
        .map(|name| (name, Step::Remove));
        // The first two are of the marker and of the new store, and the last one gives that its
        // name.
        let written = [RESET, "head"].map(|name| Step::ALL.map(|step| (name, step)));
        let points = written
            .into_iter()
            .flatten()
            .chain(removed)
            .chain([(STORE, Step::Rename)]);
        for (name, step) in points {
            for (how, keep) in [
                (How::Fail, false),
                (How::Die, false),
                (How::Fail, true),
                (How::Die, true),
            ] {
                if keep && [DEVICE_KEY, IDENTITY].contains(&name) {
                    continue;
                }
                let what = format!("{name} {step:?} {how:?} keep: {keep}");
                let place = tempfile::tempdir().unwrap();
                let path = place.path().join("state");
                let (state, before) = used(&path);
                let old = epoch(&path);
                interrupt(name, step, how, || state.factory_reset(keep).map(drop));
                drop(state);

                if name == RESET && step != Step::SyncDirectory && step != Step::Remove {
                    // It has not begun.
                    assert_eq!(epoch(&path), old, "{what}");
                    let state = open(&path);
                    assert_eq!(state.identity(None).unwrap().id, before.id, "{what}");
                    assert_eq!(temporary(&path), 0, "{what}");
                    assert!(path.join("secrets/pppoe-user").exists(), "{what}");
                    continue;
                }
                assert!(path.join(RESET).exists(), "{what}");
                for error in [
                    open_to_read(&path).map(drop).unwrap_err(),
                    open_store(&path).map(drop).unwrap_err(),
                ] {
                    assert!(error.to_string().contains("factory reset"), "{error}");
                }
                drop(open(&path));
                assert_reset(&path, &before, keep, &old, &what);
            }
        }
    }

    /// Interrupted again and again, at another step each time.
    #[test]
    fn a_factory_reset_can_be_interrupted_more_than_once() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("state");
        let (state, before) = used(&path);
        let old = epoch(&path);
        interrupt(APPROVERS, Step::Remove, How::Die, || {
            state.factory_reset(false).map(drop)
        });
        drop(state);
        for (name, step) in [
            (IDENTITY, Step::Remove),
            (STORE, Step::Remove),
            (STORE, Step::Rename),
            (RESET, Step::Remove),
        ] {
            interrupt(name, step, How::Die, || {
                drop(open(&path));
                Ok(())
            });
            assert!(path.join(RESET).exists());
        }
        drop(open(&path));
        assert_reset(&path, &before, false, &old, "in the end");
    }

    #[test]
    fn a_new_reset_cannot_keep_what_the_last_one_has_begun_to_delete() {
        for (first, second, kept) in [
            (false, true, false),
            (true, false, false),
            (true, true, true),
        ] {
            let place = tempfile::tempdir().unwrap();
            let path = place.path().join("state");
            let (state, before) = used(&path);
            let old = epoch(&path);
            interrupt(APPROVERS, Step::Remove, How::Fail, || {
                state.factory_reset(first).map(drop)
            });
            assert_eq!(state.factory_reset(second).unwrap(), kept);
            drop(state);
            assert_reset(&path, &before, kept, &old, &format!("{first} {second}"));
        }

        // Nobody can tell what a damaged marker means, so nothing goes on by itself.
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("state");
        let (state, before) = used(&path);
        let old = epoch(&path);
        drop(state);
        let newer = "{\"version\":2,\"keep_identity\":true}";
        let more = "{\"version\":1,\"keep_identity\":true,\"more\":1}";
        for damaged in ["", "{}", "[1,true]", newer, more] {
            fs::write(path.join(RESET), damaged).unwrap();
            let error = locked(|| StateDir::open(&path)).err().unwrap();
            assert!(format!("{error:#}").contains(RESET), "{error:#}");
            assert_eq!(epoch(&path), old, "{damaged}");
        }
        let state = locked(|| StateDir::open_as_it_is(&path)).unwrap();
        assert!(state.factory_reset(true).is_err());
        assert_eq!(epoch(&path), old);
        assert!(!state.factory_reset(false).unwrap());
        drop(state);
        assert_reset(&path, &before, false, &old, "damaged marker");
    }

    #[test]
    fn a_secret_slot_is_filled_by_a_file_that_nobody_else_can_read() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("state");
        let state = open(&path);
        assert_eq!(state.secret_slots().unwrap(), None);
        let secrets = state.directory.create_subdirectory(SECRETS).unwrap();
        secrets.replace("filled", b"precious").unwrap();
        secrets.replace("empty", b"").unwrap();
        fs::write(path.join(format!("secrets/late.{}.tmp", new_uuid())), "x").unwrap();
        let filled = BTreeSet::from([SlotName::new("filled").unwrap()]);
        assert_eq!(state.secret_slots().unwrap(), Some(filled));

        let file = path.join("secrets/filled");
        fs::set_permissions(&file, Permissions::from_mode(0o640)).unwrap();
        assert!(state.secret_slots().is_err());
        fs::remove_file(&file).unwrap();
        fs::write(path.join("secrets/No Slot"), "x").unwrap();
        assert!(state.secret_slots().is_err());
    }

    /// Not with the helper that opens again after an error, because it would hide these.
    #[test]
    fn a_new_state_directory_is_used_only_when_its_entry_is_durable() {
        for how in [How::Fail, How::Die] {
            let place = tempfile::tempdir().unwrap();
            let path = place.path().join("state");
            for how in [how, How::Fail] {
                interrupt(ABOVE, Step::SyncDirectory, how, || {
                    StateDir::open(&path).map(drop)
                });
                assert!(path.exists(), "it was made before the sync");
                assert!(!path.join("lock").exists());
            }
            let state = StateDir::open(&path).unwrap();
            state.keep_identity(&state.identity(None).unwrap()).unwrap();
        }
    }

    #[test]
    fn an_interrupted_new_key_is_the_old_one_the_new_one_or_an_error() {
        for (name, step, how) in faults(&[DEVICE_KEY, IDENTITY]) {
            let place = tempfile::tempdir().unwrap();
            let path = place.path().join("state");
            let (state, first) = initialized(&path);
            interrupt(name, step, how, || state.replace_device_key().map(drop));
            drop(state);

            let state = open(&path);
            assert_eq!(temporary(&path), 0);
            let found = state.identity(None);
            match (name == IDENTITY, step == Step::SyncDirectory) {
                (false, false) => {
                    assert_eq!(found.unwrap().key.public(), first.key.public());
                }
                (true, true) => assert_ne!(found.unwrap().key.public(), first.key.public()),
                // The new key without its record.
                _ => assert!(refusal(&state).contains("is not the key of this device")),
            }
            let last = state.replace_device_key().unwrap().key;
            let found = state.identity(None).unwrap();
            assert_eq!((&found.id, found.key.public()), (&first.id, last.public()));
        }
    }

    #[test]
    fn an_interrupted_change_of_the_approvers_leaves_the_old_or_the_new_ones() {
        let key = |name: &str| approver(name).public().clone();
        let old = {
            let mut approvers = Approvers::default();
            approvers.enroll(key("operator"));
            approvers
        };
        let mut more = old.clone();
        more.enroll(key("another operator"));
        let mut passkey = old.clone();
        assert!(passkey.enroll_passkey(self::passkey()).unwrap());
        // To enroll the first one, to enroll another one, and to remove the last one.
        for (old, new) in [
            (None, &old),
            (Some(&old), &more),
            (Some(&old), &Approvers::default()),
            (Some(&old), &passkey),
            (Some(&passkey), &old),
        ] {
            for (name, step, how) in faults(&[APPROVERS]) {
                let place = tempfile::tempdir().unwrap();
                let path = place.path().join("state");
                let state = open(&path);
                if let Some(old) = old {
                    state.keep_approvers(old).unwrap();
                }
                interrupt(name, step, how, || state.keep_approvers(new));
                drop(state);

                let state = open(&path);
                assert_eq!(temporary(&path), 0);
                let is_new = step == Step::SyncDirectory;
                let expected = if is_new { Some(new) } else { old };
                assert_eq!(
                    state.approvers().unwrap(),
                    expected.cloned().unwrap_or_default()
                );
                state.keep_approvers(new).unwrap();
                assert_eq!(state.approvers().unwrap(), *new);
            }
        }
    }

    #[test]
    fn only_own_temporary_files_are_removed_from_the_state_directory() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("state");
        drop(open(&path));
        let own = RECORDS.map(|name| format!("{name}.{}.tmp", new_uuid()));
        let foreign = [
            format!("notes.{}.tmp", new_uuid()),
            "device-key.tmp".to_owned(),
        ];
        for name in own.iter().chain(&foreign) {
            fs::write(path.join(name), "x").unwrap();
        }
        drop(open(&path));
        assert!(own.iter().all(|name| !path.join(name).exists()));
        assert!(foreign.iter().all(|name| path.join(name).exists()));
    }

    #[test]
    fn a_damaged_list_of_approvers_is_an_error_and_is_kept() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("state");
        let state = StateDir::open(&path).unwrap();
        assert_eq!(state.approvers().unwrap(), Approvers::default());
        let mut approvers = Approvers::default();
        approvers.enroll(approver("operator").public().clone());
        approvers.enroll_passkey(passkey()).unwrap();
        state.keep_approvers(&approvers).unwrap();
        assert_eq!(state.approvers().unwrap(), approvers);

        let file = path.join("approvers.json");
        let good = fs::read_to_string(&file).unwrap();
        let more = good.replace('{', "{\"more\":1,");
        let fields = good.replacen('{', "{\"ed25519\":[],", 1);
        let page = good.replace("https:", "http:");
        let address = good.replace("https://gateway.example.test", "https://192.0.2.1");
        assert!(page != good && address != good);
        for damaged in [
            "",
            "{}",
            "[[]]",
            " [[]]",
            "{\"ed25519\":[\"x\"]}",
            &more,
            &fields,
            &page,
            &address,
        ] {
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
            File::Provenance(generation(12)),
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
