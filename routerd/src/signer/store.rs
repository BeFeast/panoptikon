//! The directory of a signer.
//!
//! ```text
//! lock          held while something here is changed
//! operator-key  private key of the operator, only for this user
//! devices.json  public keys of the devices whose plans can be signed
//! ```
//!
//! Nobody else may be able to look into it. Nothing in it is ever replaced by something that is
//! damaged or that says something else: a file that is not understood stops every command.

use std::collections::BTreeSet;
use std::fs::{self, TryLockError};
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use routerd_engine::{PublicKey, SigningKey};
use routerd_protocol::common::Uuid;
use routerd_protocol::{ErrorCode, ProtocolError, Wire};
use serde::{Deserialize, Serialize};

use crate::exact::decode_exact;
use crate::files::{target_of, Directory};
use crate::random::new_seed;
use crate::state::{create_durably, read_private_key};

const OPERATOR_KEY: &str = "operator-key";
const DEVICES: &str = "devices.json";
const LOCK: &str = "lock";
const FILES: [&str; 2] = [OPERATOR_KEY, DEVICES];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Format {
    #[serde(rename = "panoptikon-signer/devices/v1")]
    V1,
}

/// A device and the key that an operator has compared with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub device_id: Uuid,
    pub public_key: PublicKey,
}

/// The devices whose plans can be signed. An ID has one key, and a key belongs to one ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Devices {
    format: Format,
    devices: Vec<Device>,
}

impl Default for Devices {
    fn default() -> Self {
        Self {
            format: Format::V1,
            devices: Vec::new(),
        }
    }
}

impl Wire for Devices {
    fn validate(&self) -> Result<(), ProtocolError> {
        let refuse = |message| {
            let code = ErrorCode::SchemaInvalid;
            Err(ProtocolError::at(code, "/devices", message))
        };
        let count = self.devices.len();
        let ids: BTreeSet<_> = self.devices.iter().map(|own| &own.device_id).collect();
        if ids.len() < count {
            return refuse("a device is listed twice");
        }
        let keys: BTreeSet<_> = self.devices.iter().map(|own| &own.public_key).collect();
        if keys.len() < count {
            return refuse("two devices have the same key");
        }
        Ok(())
    }
}

impl Devices {
    /// The only key that can have signed a plan of this device.
    pub fn key(&self, device_id: &Uuid) -> Option<&PublicKey> {
        let mut all = self.devices.iter();
        all.find(|own| own.device_id == *device_id)
            .map(|own| &own.public_key)
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = &Device> {
        self.devices.iter()
    }

    /// `false` if exactly this is there already. Nothing here changes a key quietly.
    fn enroll(&mut self, new: Device) -> Result<bool> {
        if self.devices.contains(&new) {
            return Ok(false);
        }
        if let Some(key) = self.key(&new.device_id) {
            bail!(
                "device {} has another key, {}. If the device really has a new one, remove the \
                 old one first",
                new.device_id,
                key.key_id()
            );
        }
        if let Some(own) = self
            .iter()
            .find(|own| own.public_key.key_id() == new.public_key.key_id())
        {
            bail!(
                "this is the key of device {}. If its ID has changed, remove the old one first",
                own.device_id
            );
        }
        self.devices.push(new);
        self.devices.sort_by(|a, b| a.device_id.cmp(&b.device_id));
        Ok(true)
    }

    fn remove(&mut self, device_id: &Uuid) -> bool {
        let before = self.devices.len();
        self.devices.retain(|own| own.device_id != *device_id);
        self.devices.len() < before
    }
}

fn read_devices(directory: &Directory) -> Result<Devices> {
    let text = directory
        .read(DEVICES)
        .context("cannot read the device keys")?;
    let Some(text) = text else {
        return Ok(Devices::default());
    };
    decode_exact(text.as_bytes(), "a list of devices", "this program writes")
        .with_context(|| format!("{DEVICES} is damaged, it was left as it is"))
}

/// The directory, to read it. Every file is replaced as a whole, so this needs no lock.
pub struct SignerDir(Directory);

impl SignerDir {
    pub fn open(path: &Path) -> Result<Self> {
        Directory::open_private(path)
            .map(Self)
            .context("cannot use the signer directory")
    }

    pub fn operator_key(&self) -> Result<SigningKey> {
        let seed = read_private_key(&self.0, OPERATOR_KEY, "the operator key")?
            .context("there is no operator key, `init` makes one")?;
        Ok(SigningKey::from_seed(&seed)?)
    }

    pub fn devices(&self) -> Result<Devices> {
        read_devices(&self.0)
    }

    pub fn is(&self, other: &Directory) -> Result<bool> {
        self.0.is(other).context("cannot use the signer directory")
    }
}

/// The directory, to change it. Only one process can have it open like this.
struct Changing {
    directory: Directory,
    /// The kernel releases it when the process ends.
    _lock: fs::File,
}

impl Changing {
    fn open(path: &Path) -> Result<Self> {
        let SignerDir(directory) = SignerDir::open(path)?;
        let lock = directory
            .lock_file(LOCK)
            .context("cannot open the lock of the signer directory")?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => bail!("another process changes the signer directory"),
            Err(TryLockError::Error(error)) => {
                return Err(error).context("cannot lock the signer directory");
            }
        }
        // Nobody else writes here now, so these are from a process that has ended. One can have
        // a private key that nobody knows about.
        let names = directory.names();
        for name in names.context("cannot read the signer directory")? {
            if target_of(&name).is_some_and(|target| FILES.contains(&target)) {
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

    fn keep_devices(&self, devices: &Devices) -> Result<()> {
        let mut text = serde_json::to_vec(devices).context("cannot encode the device keys")?;
        text.push(b'\n');
        self.directory
            .replace(DEVICES, &text)
            .context("the device keys may be stored or not, see `device list`")
    }
}

/// Make a key for the operator, and the directory if it is missing. A key that is there stays,
/// whatever is wrong with it.
pub fn init(path: &Path) -> Result<SigningKey> {
    create_durably(path, "the signer directory")?;
    let signer = Changing::open(path)?;
    // Only so that no key is made for nothing.
    let names = signer.directory.names();
    let names = names.context("cannot read the signer directory")?;
    ensure!(!names.iter().any(|name| name == OPERATOR_KEY), HAS_KEY);
    let seed = new_seed().map_err(|_| anyhow!("the system has no randomness"))?;
    let key = SigningKey::from_seed(&seed)?;
    keep_new_key(&signer.directory, &seed)?;
    Ok(key)
}

const HAS_KEY: &str =
    "there is an operator key already, it was left as it is. `public-key` shows it";

/// Store a key where there is none. This never replaces one, whoever has made it and when.
fn keep_new_key(directory: &Directory, seed: &[u8; 32]) -> Result<()> {
    let text = format!("{}\n", STANDARD.encode(seed));
    directory
        .create_new(OPERATOR_KEY, text.as_bytes())
        .map_err(|error| match error.kind() {
            ErrorKind::AlreadyExists => anyhow!(HAS_KEY),
            _ => anyhow!(error).context("the operator key may be stored or not, see `public-key`"),
        })
}

/// Returns whether the device is new here.
pub fn enroll_device(path: &Path, device: Device) -> Result<bool> {
    let signer = Changing::open(path)?;
    let mut devices = read_devices(&signer.directory)?;
    let is_new = devices.enroll(device)?;
    if is_new {
        signer.keep_devices(&devices)?;
    }
    Ok(is_new)
}

pub fn remove_device(path: &Path, device_id: &Uuid) -> Result<()> {
    let signer = Changing::open(path)?;
    let mut devices = read_devices(&signer.directory)?;
    ensure!(
        devices.remove(device_id),
        "no key is pinned for device {device_id}"
    );
    signer.keep_devices(&devices)
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::panic::{catch_unwind, AssertUnwindSafe};

    use serde_json::json;

    use super::*;
    use crate::base::{approver, uuid};
    use crate::files::fault::{self, How, Step};

    fn device(id: u64, name: &str) -> Device {
        Device {
            device_id: uuid(id),
            public_key: approver(name).public().clone(),
        }
    }

    fn key_id(path: &Path) -> Result<String> {
        let key = SignerDir::open(path)?.operator_key()?;
        Ok(key.public().key_id().to_string())
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn refusal<T>(result: Result<T>) -> String {
        format!("{:#}", result.err().expect("it has to be refused"))
    }

    #[test]
    fn an_operator_key_is_private_and_is_never_replaced() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("signer");
        let made = init(&path).unwrap();
        assert_eq!(key_id(&path).unwrap(), made.public().key_id().as_str());
        assert_eq!(mode(&path), 0o700);
        let file = path.join(OPERATOR_KEY);
        assert_eq!(mode(&file), 0o600);

        let kept = fs::read_to_string(&file).unwrap();
        assert!(refusal(init(&path)).contains("already"));
        // Not even if nobody can use it.
        for damaged in ["", "damaged", "AAAA"] {
            fs::write(&file, damaged).unwrap();
            assert!(refusal(init(&path)).contains("already"));
            assert_eq!(fs::read_to_string(&file).unwrap(), damaged);
            assert!(refusal(key_id(&path)).contains("is damaged"));
        }
        fs::write(&file, &kept).unwrap();
        for open in [0o640, 0o604, 0o660] {
            fs::set_permissions(&file, Permissions::from_mode(open)).unwrap();
            assert!(refusal(key_id(&path)).contains("closed for others"));
            assert!(refusal(init(&path)).contains("already"));
        }
        fs::remove_file(&file).unwrap();
        assert!(refusal(key_id(&path)).contains("`init` makes one"));
        symlink("elsewhere", &file).unwrap();
        assert!(refusal(init(&path)).contains("already"));
        // Also if it came after the first look, and then nothing is left behind.
        let directory = Directory::open_private(&path).unwrap();
        assert!(refusal(keep_new_key(&directory, &[7; 32])).contains("already"));
        assert!(file.is_symlink());
        assert_eq!(names(&path), [LOCK, OPERATOR_KEY]);
        assert!(!path.join("elsewhere").exists());
    }

    #[test]
    fn a_second_init_writes_nothing() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("signer");
        init(&path).unwrap();
        fault::set(OPERATOR_KEY, Step::Write, How::Fail);
        assert!(refusal(init(&path)).contains("already"));
        assert!(!fault::is_over(), "it has begun to write a key");
    }

    #[test]
    fn a_directory_that_others_can_look_into_is_refused() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("signer");
        init(&path).unwrap();
        for open in [0o750, 0o705, 0o770] {
            fs::set_permissions(&path, Permissions::from_mode(open)).unwrap();
            assert!(refusal(key_id(&path)).contains("signer directory"));
            assert!(refusal(init(&path)).contains("signer directory"));
            assert!(refusal(enroll_device(&path, device(1, "a"))).contains("signer directory"));
        }
        assert!(!path.join(DEVICES).exists());
    }

    #[test]
    fn a_device_has_one_key_until_it_is_removed() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("signer");
        assert!(enroll_device(&path, device(1, "a")).is_err());
        assert!(!path.exists(), "only init makes the directory");
        init(&path).unwrap();
        let list = || SignerDir::open(&path).unwrap().devices().unwrap();
        assert_eq!(list().iter().len(), 0);
        assert!(enroll_device(&path, device(2, "b")).unwrap());
        assert!(enroll_device(&path, device(1, "a")).unwrap());
        assert_eq!(mode(&path.join(DEVICES)), 0o600);
        let kept = fs::read(path.join(DEVICES)).unwrap();
        assert!(!enroll_device(&path, device(1, "a")).unwrap());
        assert!(refusal(enroll_device(&path, device(1, "c"))).contains("has another key"));
        assert!(refusal(enroll_device(&path, device(3, "a"))).contains("the key of device"));
        assert!(refusal(remove_device(&path, &uuid(3))).contains("no key is pinned"));
        assert_eq!(fs::read(path.join(DEVICES)).unwrap(), kept);
        assert_eq!(list().key(&uuid(1)), Some(approver("a").public()));
        assert_eq!(list().key(&uuid(3)), None);

        remove_device(&path, &uuid(1)).unwrap();
        assert_eq!(list().key(&uuid(1)), None);
        assert!(enroll_device(&path, device(1, "c")).unwrap());
        assert_eq!(list().key(&uuid(1)), Some(approver("c").public()));
    }

    #[test]
    fn a_list_of_devices_has_one_form() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("signer");
        init(&path).unwrap();
        enroll_device(&path, device(1, "a")).unwrap();
        let file = path.join(DEVICES);
        let format = "panoptikon-signer/devices/v1";
        let [a, b] = ["a", "b"].map(|name| approver(name).public().clone());
        let (a, b) = (&a, &b);
        let entry = |id: u64, key: &PublicKey| json!({"device_id": uuid(id), "public_key": key});
        let list = |devices| json!({"format": format, "devices": devices});
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&file).unwrap()).unwrap(),
            list(json!([entry(1, a)]))
        );
        let text = list(json!([entry(1, a)])).to_string();
        let mut more = entry(1, a);
        more["name"] = json!("x");
        for damaged in [
            String::new(),
            "null".to_owned(),
            "[]".to_owned(),
            // The fields in their order, which is a struct for serde.
            json!([format, []]).to_string(),
            list(json!([[uuid(1), a]])).to_string(),
            list(json!({})).to_string(),
            list(json!([more])).to_string(),
            list(json!([entry(1, a), entry(1, a)])).to_string(),
            list(json!([entry(1, a), entry(1, b)])).to_string(),
            list(json!([entry(1, a), entry(2, a)])).to_string(),
            json!({"devices": []}).to_string(),
            json!({"format": format}).to_string(),
            json!({"format": "panoptikon-signer/devices/v2", "devices": []}).to_string(),
            json!({"format": format, "devices": [], "more": 1}).to_string(),
            text.replacen('{', "{\"devices\":[],", 1),
            text.replacen("{\"device_id\"", "{\"device_id\":\"x\",\"device_id\"", 1),
            text.replace(&a.to_string(), a.to_string().trim_end_matches('=')),
            format!("{text}{text}"),
        ] {
            fs::write(&file, &damaged).unwrap();
            let read = SignerDir::open(&path).unwrap().devices();
            assert!(refusal(read).contains("left as it is"), "{damaged}");
            // Nobody writes over it either.
            assert!(enroll_device(&path, device(9, "z")).is_err(), "{damaged}");
            assert!(remove_device(&path, &uuid(1)).is_err(), "{damaged}");
            assert_eq!(fs::read_to_string(&file).unwrap(), damaged);
        }
        fs::write(&file, &text).unwrap();
        assert!(SignerDir::open(&path).unwrap().devices().is_ok());
        fs::set_permissions(&file, Permissions::from_mode(0o620)).unwrap();
        assert!(SignerDir::open(&path).unwrap().devices().is_err());
    }

    #[test]
    fn one_process_changes_a_directory_at_a_time() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().join("signer");
        init(&path).unwrap();
        let held = Changing::open(&path).unwrap();
        assert!(refusal(enroll_device(&path, device(1, "a"))).contains("another process"));
        assert!(refusal(init(&path)).contains("another process"));
        SignerDir::open(&path).unwrap().operator_key().unwrap();
        drop(held);
        enroll_device(&path, device(1, "a")).unwrap();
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

    fn names(path: &Path) -> Vec<String> {
        let mut names = Directory::open(path).unwrap().names().unwrap();
        names.sort();
        names
    }

    /// After every step there is no key or a whole one, and the next command cleans up.
    #[test]
    fn an_interrupted_init_leaves_no_key_or_a_whole_one() {
        for step in Step::ALL {
            for how in [How::Fail, How::Die] {
                let place = tempfile::tempdir().unwrap();
                let path = place.path().join("signer");
                interrupt(OPERATOR_KEY, step, how, || init(&path).map(drop));
                let stored = key_id(&path).ok();
                assert_eq!(stored.is_some(), step == Step::SyncDirectory, "{step:?}");
                let again = init(&path);
                match &stored {
                    Some(_) => assert!(refusal(again).contains("already")),
                    None => drop(again.unwrap()),
                }
                assert_eq!(names(&path), [LOCK, OPERATOR_KEY], "{step:?} {how:?}");
                if stored.is_some() {
                    assert_eq!(key_id(&path).ok(), stored);
                }
            }
        }
    }

    #[test]
    fn an_interrupted_change_leaves_the_old_list_or_the_new_one() {
        for step in Step::ALL {
            for how in [How::Fail, How::Die] {
                let place = tempfile::tempdir().unwrap();
                let path = place.path().join("signer");
                init(&path).unwrap();
                enroll_device(&path, device(1, "a")).unwrap();
                let list = || SignerDir::open(&path).unwrap().devices().unwrap();
                let old = list();
                interrupt(DEVICES, step, how, || {
                    enroll_device(&path, device(2, "b")).map(drop)
                });
                let is_new = list() != old;
                assert_eq!(is_new, step == Step::SyncDirectory, "{step:?}");
                assert_eq!(enroll_device(&path, device(2, "b")).unwrap(), !is_new);
                assert_eq!(names(&path), [DEVICES, LOCK, OPERATOR_KEY]);

                interrupt(DEVICES, step, how, || remove_device(&path, &uuid(1)));
                let is_there = list().key(&uuid(1)).is_some();
                assert_eq!(is_there, step != Step::SyncDirectory, "{step:?}");
                assert_eq!(remove_device(&path, &uuid(1)).is_ok(), is_there);
                assert_eq!(names(&path), [DEVICES, LOCK, OPERATOR_KEY]);
            }
        }
    }
}
