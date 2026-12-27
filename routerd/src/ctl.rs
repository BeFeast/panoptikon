//! `panoptikon-routerd ctl`: look at a device and decide about it, on the device itself.
//!
//! ```text
//! ctl --admin-socket PATH status [--json]
//! ctl --admin-socket PATH confirm [--yes]
//! ctl --admin-socket PATH revert
//! ctl --admin-socket PATH reset-exposure
//! ```
//!
//! These ask a running routerd and need UID 0, see [`online`](crate::online). Everything else in
//! here is `ctl --offline`, which works on the files without routerd:
//!
//! ```text
//! ctl --offline --state-dir DIR --runtime-dir DIR status [--json]
//! ctl --offline --state-dir DIR --runtime-dir DIR resolve --keep lkg|running
//! ctl --offline --state-dir DIR approver list
//! ctl --offline --state-dir DIR approver enroll --public-key KEY
//! ctl --offline --state-dir DIR approver enroll --passkey KEY --rp-id NAME --origin URL...
//! ctl --offline --state-dir DIR approver remove --key-id ID
//! ctl --offline --state-dir DIR device-key
//! ctl --offline --state-dir DIR new-device-key
//! ctl --offline --state-dir DIR backup --output FILE
//! ctl --offline --state-dir DIR --runtime-dir DIR import --input FILE
//!                                            [--device-public-key KEY | --unsigned]
//! ctl --offline --state-dir DIR --runtime-dir DIR factory-reset --yes [--keep-identity]
//! ```
//!
//! `status` only reads, takes no lock and works next to routerd and the guard. `resolve` is
//! for the marker that a restore without the store leaves, see [`routerd_engine::taint`]. It
//! works on the [simulated device](crate::shared_device) only, like everything here.
//!
//! `approver` is the only way to say whose signature confirms a change: no request of Core
//! reaches these keys. `list` and `device-key` only read. The others need the lock of the
//! state directory, so routerd has to be stopped, and it uses the new keys from its next start.
//! A passkey is enrolled with the relying party ID and the origins of the pages that may use it.
//! There is no other way to set them, so a change is to remove the key and to enroll it again.
//! An error of a write can come after the file was replaced. The way to know is to look. A
//! change of the approvers can be repeated, but each `new-device-key` makes another key.
//!
//! `backup` writes the last-known-good document with the signed record of its confirm, see
//! [`backup`](crate::backup). It only reads the device and needs neither Core nor a stopped
//! routerd. `import` checks such a file and stores its document as a new generation that was
//! never active. It applies nothing: that generation is staged, applied and confirmed like every
//! other change. `factory-reset` deletes what makes the device the one it is, see
//! [`state`](crate::state). Core has no request for any of the three.
//!
//! It runs as the user of routerd, because the store takes no files of another user.
//!
//! # Storage that hangs
//!
//! Store I/O is given up after a time, see [`store_io`](crate::store_io). A thread in `D`
//! state still keeps its process from ending, and whoever waits for it hangs too. So a second
//! process does the work. The first one waits for its answer, and not for its end, and kills
//! it if there is none in time. A write that is stuck then keeps its lock, because the
//! kernel closes the files of a process only when its last thread has ended: `resolve` has the
//! engine lock and the lock of the state directory, and a change of the keys only the latter. A
//! decision that is cut short can be repeated.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, bail, ensure, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use routerd_engine::confirm::ConfirmRules;
use routerd_engine::engine::import::{Import, Imported};
use routerd_engine::host::{File, Host};
use routerd_engine::inspect::{inspect, Inspection, Unknown};
use routerd_engine::settle::enter_recovery;
use routerd_engine::store::Lkg;
use routerd_engine::store::{Event, TaintDecision};
use routerd_engine::taint::{self, Keep, Refusal};
use routerd_engine::{Approvers, Passkey, PublicKey, SigningKey, Store};
use routerd_protocol::common::{Actor, Sha256, SlotName, Uuid};
use routerd_protocol::desired_state::DesiredState;
use routerd_protocol::handshake::{AuthContext, Grant, Principal, Transport};
use routerd_protocol::ProtocolError;
use rustix::process::{getpid, getppid, set_parent_process_death_signal, Pid, Signal};
use serde_json::{json, Value};

use crate::backup::{Backup, Unsigned, MAX_BACKUP};
use crate::clock;
use crate::co_located::{CoLocated, PolicyFile};
use crate::device::{
    filled_slots, simulated_adapter, simulated_adapter_with, simulated_engine_with_lock, Keys,
};
use crate::files::{open_named, Directory};
use crate::online::{self, Request};
use crate::process_host::{open_runtime, ProcessHost};
use crate::random::new_uuid;
use crate::shared_device::SharedDevice;
use crate::state::{
    file_name, is_part_of, open_store, open_to_read, read_approvers, read_device_key,
    read_identity, read_policy, refuse_reset, secret_slots, store_to_read, StateDir,
};
use crate::store_io::{Budget, OpenStore, Patience, StoreFiles};

pub const STATUS_PATIENCE: Patience = Patience {
    operation: Duration::from_secs(5),
    total: Duration::from_secs(10),
};
/// A decision needs about 20 durable writes, also on a slow disk.
pub const RESOLVE_PATIENCE: Patience = Patience {
    operation: Duration::from_secs(10),
    total: Duration::from_secs(60),
};
const NAME_TAKEN: &str = "there is something with the name of the output, which is left as it is";
/// How often a backup looks again if routerd confirms a change meanwhile.
const BACKUP_ATTEMPTS: usize = 4;
/// How long the guard may need the engine lock for a look at the store.
const LOCK_PATIENCE: Duration = Duration::from_secs(3);

/// How long to wait for the whole answer. It is longer than the limits above, for what they
/// do not cover: the runtime directory and the device.
const STATUS_LIMIT: Duration = Duration::from_secs(30);
const RESOLVE_LIMIT: Duration = Duration::from_secs(120);

/// What an operator has to know before the choice of `lkg`.
const NO_WAY_BACK: &str = "`lkg` has no confirm window and no automatic way back. If it cuts \
     off your access, only the console is left.";

/// Refused, or it did not work.
const FAILED: u8 = 1;
/// `status` could not read everything.
const INCOMPLETE: u8 = 3;

const HIDDEN: &str = "--answer-to-parent";
const NEEDS_SOCKET: &str =
    "`confirm`, `revert` and `reset-exposure` need a running routerd and --admin-socket";

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Side {
    /// The confirmed configuration in the store. It is loaded now, as a reboot would do.
    /// There is no confirm window and no automatic way back: if it cuts off your access, only
    /// the console is left
    Lkg,
    /// The configuration that the device runs. It becomes the last-known-good one under a new
    /// generation number, and the live state does not change
    Running,
}

impl From<Side> for Keep {
    fn from(side: Side) -> Self {
        match side {
            Side::Lkg => Self::Lkg,
            Side::Running => Self::Running,
        }
    }
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Show the last-known-good generation, an open change and why changes are blocked. Changes
    /// nothing. With --offline also the last outcomes, in a JSON form of its own, and exit code 3
    /// if something could not be read
    Status {
        /// Machine-readable, in a stable form
        #[arg(long)]
        json: bool,
    },
    /// Make the applied change the last-known-good configuration. It needs no approver key and no
    /// proof that an operator can still reach the device: whoever is at the console is the
    /// operator. Shows the change and asks. Only with --admin-socket
    Confirm {
        /// Do not ask. For tests: nobody has looked at the change then
        #[arg(long)]
        yes: bool,
    },
    /// Give up the open change. If it is applied, the device goes back to the last-known-good
    /// configuration. Only with --admin-socket
    Revert,
    /// Count the unconfirmed changes from zero again, so that Core can apply without a signed
    /// approval. The journal records it. It works while a change is staged, and not from its apply
    /// to its end. Only with --admin-socket
    ResetExposure,
    /// Decide which configuration is right after a store that hung, so that changes are
    /// accepted again. routerd has to be stopped. The guard can go on
    Resolve {
        /// The side that is right. There is no default
        #[arg(long, value_enum)]
        keep: Side,
    },
    /// Show or change whose signature can confirm a change. Core cannot do this
    #[command(subcommand)]
    Approver(ApproverAction),
    /// Show the ID of this device, and the ID and the public half of the key that it signs its
    /// plans with. `panoptikon-signer device enroll` needs the first and the last one
    DeviceKey,
    /// Give this device a new private key: because the old one is lost or known to others, or
    /// because the device is from before there were device keys. Prints the same line as
    /// `device-key`, because every signer has to learn the new key. routerd has to be stopped.
    /// Each run makes another key, so after an error look at `device-key` first
    NewDeviceKey,
    /// Write the last-known-good configuration to a file, with the signed record of its confirm,
    /// the local policy and the names of the secret slots. It has no secret value and no private
    /// key. Changes nothing on the device, and routerd can go on
    Backup {
        /// New file, in a directory that belongs to this user and that nobody else can write to
        #[arg(long, value_name = "FILE")]
        output: PathBuf,
    },
    /// Check a backup and store its document as a new generation. It is not applied: stage it
    /// with its number (`restore_generation`), and then apply and confirm it like every other
    /// change. The policy and the slots in the file are only shown. routerd has to be stopped,
    /// and the device has to be booted
    Import {
        #[arg(long, value_name = "FILE")]
        input: PathBuf,
        /// The backup is from the device with this Ed25519 public key, 32 bytes in base64
        /// [default: the key of this device]
        #[arg(long, value_name = "KEY", value_parser = public_key)]
        device_public_key: Option<PublicKey>,
        /// Accept a file without a valid signature. The journal records it. Nobody can tell
        /// then who has written the document
        #[arg(long, conflicts_with = "device_public_key")]
        unsigned: bool,
    },
    /// Delete the configuration, all generations, the journal, the local policy, the approver
    /// keys, the secrets, the ID and the key of this device. It enters the recovery profile at
    /// once, and boots without a configuration. Nothing brings this back but a backup. routerd
    /// has to be stopped. After an error or an interruption it goes on when the device boots, or
    /// when this is repeated
    FactoryReset {
        /// Really do it. This is not asked again
        #[arg(long, visible_alias = "confirm", required = true)]
        yes: bool,
        /// Keep the ID and the private key of the device. Core still sees that it was reset
        #[arg(long)]
        keep_identity: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ApproverAction {
    /// Show the ID and the public key of each approver, and of a passkey where it may be used
    List,
    /// Accept approvals that are signed with this key. routerd has to be stopped. Not every
    /// wrong key can be told from a right one here, so compare the printed ID with the one that
    /// the signer shows. With a wrong key nobody can confirm
    Enroll {
        /// Ed25519 public key, 32 bytes in base64
        #[arg(
            long,
            value_name = "KEY",
            value_parser = public_key,
            required_unless_present = "passkey",
            conflicts_with = "passkey"
        )]
        public_key: Option<PublicKey>,
        /// Public key of a passkey in place of an Ed25519 key: an ES256 key as an uncompressed
        /// P-256 point, 65 bytes in base64. These are the last 65 bytes of what the browser
        /// returns from `getPublicKey()`
        #[arg(long, value_name = "KEY", requires_all = ["rp_id", "origin"])]
        passkey: Option<String>,
        /// Relying party ID that the passkey was made for: a full domain name
        #[arg(
            long,
            value_name = "NAME",
            requires = "passkey",
            conflicts_with = "public_key"
        )]
        rp_id: Option<String>,
        /// Page that may use the passkey: https://NAME or https://NAME:PORT, never with an IP
        /// address. It can be repeated
        #[arg(
            long,
            value_name = "URL",
            requires = "passkey",
            conflicts_with = "public_key"
        )]
        origin: Vec<String>,
    },
    /// Accept no more approvals that are signed with this key. routerd has to be stopped
    Remove {
        /// ID of the key, as `list` shows it
        #[arg(long, value_name = "ID", value_parser = key_id)]
        key_id: Sha256,
    },
}

fn public_key(text: &str) -> Result<PublicKey, String> {
    PublicKey::try_from(text.to_owned()).map_err(|error| error.message)
}

fn key_id(text: &str) -> Result<Sha256, String> {
    Sha256::new(text).map_err(|_| "expected 64 lowercase hexadecimal digits".to_owned())
}

/// Look at a device and decide about it: through a running routerd with --admin-socket, or on its
/// files with --offline. Changes exist on the simulated device only. With a read-only host only
/// `status` has something to show. Nothing here changes the network of this host.
#[derive(Debug, Parser)]
#[command(name = "panoptikon-routerd ctl", version)]
struct Cli {
    /// Ask the running routerd that listens on this socket. Only for UID 0, and only for `status`,
    /// `confirm`, `revert` and `reset-exposure`. Absolute path without links. Nobody but root may
    /// be able to write a directory above the one of the socket
    #[arg(long, value_name = "PATH", conflicts_with_all = ["offline", "state_dir", "runtime_dir"])]
    admin_socket: Option<PathBuf>,

    /// Work on the files directly. All but the commands of --admin-socket need this
    #[arg(long)]
    offline: bool,

    /// State directory of routerd, with the store
    #[arg(long, value_name = "DIR", required_unless_present = "admin_socket")]
    state_dir: Option<PathBuf>,

    /// Runtime directory that routerd shares with `panoptikon-guard`. `status`, `resolve`,
    /// `import` and `factory-reset` need it
    #[arg(long, value_name = "DIR")]
    runtime_dir: Option<PathBuf>,

    /// PID of the process that waits for the answer
    #[arg(long, hide = true)]
    answer_to_parent: Option<i32>,

    #[command(subcommand)]
    action: Action,
}

/// What to print, and the exit code.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Answer {
    pub output: String,
    pub errors: String,
    pub code: u8,
}

/// Why the store could not be opened. The I/O thread has no other way to say it.
#[derive(Clone, Default)]
struct Notes(Arc<Mutex<Option<String>>>);

impl Notes {
    fn keep(&self, error: &anyhow::Error) -> io::Error {
        let mut last = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        *last = Some(format!("{error:#}"));
        io::Error::other("the store cannot be opened")
    }

    fn take(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// The store with the lock of the state directory, which every routerd needs. So also one with
/// its guard inside, which does not know the engine lock, cannot start next to this.
struct Alone {
    store: Directory,
    _state: StateDir,
}

impl StoreFiles for Alone {
    fn read(&self, name: &str) -> io::Result<Option<String>> {
        self.store.read(name)
    }
    fn replace(&self, name: &str, content: &[u8]) -> io::Result<()> {
        self.store.replace(name, content)
    }
    fn append(&self, name: &str, text: &[u8]) -> io::Result<()> {
        self.store.append(name, text)
    }
    fn remove(&self, name: &str) -> io::Result<()> {
        self.store.remove(name)
    }
    fn names(&self) -> io::Result<Vec<String>> {
        self.store.names()
    }
}

/// Open the store of a device without a routerd. The I/O thread owns the result, so the lock
/// lasts until its last operation has ended.
pub fn open_alone(state: &Path) -> Result<Box<dyn StoreFiles>> {
    // First, because the other one creates a missing directory.
    let store = open_store(state).context("cannot open the store")?;
    Ok(Box::new(Alone {
        store,
        _state: StateDir::open(state)?,
    }))
}

/// Hand over an open state directory together with its store. So the lock is never free between
/// what was read there before and the last operation of the store.
fn open_kept(state: StateDir, notes: Notes) -> OpenStore {
    let kept = Mutex::new(Some(state));
    Box::new(move || {
        let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
        let state = kept.take();
        let state = state.ok_or_else(|| io::Error::other("the store was opened before"))?;
        match state.existing_store() {
            Ok(store) => Ok(Box::new(Alone {
                store,
                _state: state,
            })),
            Err(error) => {
                // It is tried again, and nobody else gets the directory meanwhile.
                *kept = Some(state);
                Err(notes.keep(&error))
            }
        }
    })
}

fn opener(state: PathBuf, alone: bool, notes: Notes) -> OpenStore {
    Box::new(move || {
        let opened = if alone {
            open_alone(&state)
        } else {
            open_store(&state)
                .context("cannot open the store")
                .map(|store| Box::new(store) as Box<dyn StoreFiles>)
        };
        opened.map_err(|error| notes.keep(&error))
    })
}

/// Look at a device.
pub fn status(open: OpenStore, runtime: &Path, json: bool) -> Result<Answer> {
    let host = ProcessHost::check(open, Budget::new(STATUS_PATIENCE), runtime)?;
    let routerd_running = host.routerd_is_running();
    let device = SharedDevice::open(simulated_adapter()?, runtime)?;
    let store = Store::new(Box::new(host));
    let mut found = inspect(&device, &store, &ConfirmRules::default());
    let routerd_running = routerd_running.map_or_else(
        |error| {
            found.unknown.push(Unknown {
                what: "routerd",
                reason: error.to_string(),
            });
            None
        },
        Some,
    );
    let code = if found.unknown.is_empty() {
        0
    } else {
        INCOMPLETE
    };
    let output = if json {
        let mut full = serde_json::to_value(&found)?;
        full["routerd_running"] = json!(routerd_running);
        format!("{full:#}\n")
    } else {
        text(&found, routerd_running)?
    };
    Ok(Answer {
        output,
        errors: String::new(),
        code,
    })
}

/// Get the engine lock, on a device without a routerd.
fn lock_alone(host: &mut ProcessHost) -> Result<()> {
    ensure!(host.wait_for_lock(LOCK_PATIENCE), Refusal::Busy);
    // It has the generations in memory and would not learn of a new one.
    let running = host.routerd_is_running();
    let running = running.context("cannot tell whether routerd is running")?;
    ensure!(!running, "routerd is running, stop it first");
    Ok(())
}

/// Decide about a tainted device.
pub fn resolve(open: OpenStore, runtime: &Path, keep: Keep, patience: Patience) -> Result<Answer> {
    let mut host = ProcessHost::check(open, Budget::new(patience), runtime)?;
    lock_alone(&mut host)?;
    let device = SharedDevice::open(simulated_adapter()?, runtime)?;
    let resolved = taint::resolve(device, Box::new(host), keep)?;
    let generation = resolved.generation;
    ensure!(
        resolved.finished,
        "decided for generation {generation}, but it is not verified yet: the guard goes on, \
         see `ctl --offline status`"
    );
    Ok(Answer {
        output: format!(
            "Generation {generation} is the last-known-good configuration and the device runs \
             it. Changes are accepted again.\n"
        ),
        ..Answer::default()
    })
}

const NO_APPROVER: &str = "No approver key is enrolled, so no signature can confirm a change.\n";

fn approver(state: &Path, action: ApproverAction) -> Result<Answer> {
    // First, because the other one creates a missing directory.
    Directory::open(state).context("cannot use the state directory")?;
    let output = match action {
        ApproverAction::List => {
            let directory = open_to_read(state).context("cannot use the state directory")?;
            let approvers = read_approvers(&directory)?;
            let mut text = String::new();
            for key in approvers.keys() {
                writeln!(text, "{} {key}", key.key_id())?;
            }
            for key in approvers.passkeys() {
                write!(text, "{} {key} rp_id={}", key.key_id(), key.rp_id())?;
                for origin in key.origins() {
                    write!(text, " origin={origin}")?;
                }
                text.push('\n');
            }
            if text.is_empty() {
                text.push_str(NO_APPROVER);
            }
            text
        }
        ApproverAction::Enroll {
            public_key,
            passkey,
            rp_id,
            origin,
        } => {
            let passkey = passkey
                .zip(rp_id)
                .map(|(key, rp_id)| Passkey::new(&key, rp_id, origin))
                .transpose()
                .map_err(|error| anyhow!(error.message))?;
            let state = StateDir::open(state)?;
            let mut approvers = state.approvers()?;
            let (id, is_new) = match (public_key, passkey) {
                (Some(key), None) => (key.key_id().clone(), approvers.enroll(key)),
                (None, Some(key)) => {
                    let id = key.key_id().clone();
                    let enrolled = approvers.enroll_passkey(key);
                    (id, enrolled.map_err(|error| anyhow!(error.message))?)
                }
                _ => bail!("one key is needed, --public-key or --passkey"),
            };
            if is_new {
                state.keep_approvers(&approvers)?;
                format!("Enrolled {id}. Compare this ID with the one that the signer shows.\n")
            } else {
                format!("{id} is enrolled already.\n")
            }
        }
        ApproverAction::Remove { key_id } => {
            let state = StateDir::open(state)?;
            let mut approvers = state.approvers()?;
            ensure!(
                approvers.remove(&key_id),
                "no approver has the key {key_id}"
            );
            state.keep_approvers(&approvers)?;
            let mut text = format!("Removed {key_id}.\n");
            if approvers.is_empty() {
                text.push_str(NO_APPROVER);
            }
            text
        }
    };
    Ok(Answer {
        output,
        ..Answer::default()
    })
}

fn new_device_key(state: &Path) -> Result<Answer> {
    // First, because the other one creates a missing directory.
    Directory::open(state).context("cannot use the state directory")?;
    let identity = StateDir::open(state)?.replace_device_key()?;
    Ok(identity_line(&identity.id, &identity.key))
}

/// As `panoptikon-signer device list` shows it, so that both can be compared.
fn identity_line(device_id: &Uuid, key: &SigningKey) -> Answer {
    let public = key.public();
    Answer {
        output: format!("{device_id} {} {public}\n", public.key_id()),
        ..Answer::default()
    }
}

fn device_key(state: &Path) -> Result<Answer> {
    let directory = open_to_read(state).context("cannot use the state directory")?;
    let (device_id, key) = read_identity(&directory)?
        .context("this device has no key yet, routerd makes it at its first start")?;
    Ok(identity_line(&device_id, &key))
}

/// What a backup is made of.
struct Parts {
    lkg: Lkg,
    /// `None` for the configuration of the platform.
    document: Option<DesiredState>,
    policy: Option<PolicyFile>,
    slots: BTreeSet<SlotName>,
    key: Option<SigningKey>,
}

fn read_parts(
    directory: &Directory,
    store: &Store,
    meanwhile: &impl Fn(),
) -> Result<Option<Parts>> {
    let lkg = store.lkg()?.context("there is no usable record of it")?;
    let document = store.lkg_document(&lkg);
    meanwhile();
    let policy = read_policy(directory)?
        .map(|text| PolicyFile::parse(text.as_bytes()))
        .transpose()?;
    let slots = filled_slots(secret_slots(directory)?)?;
    let key = read_device_key(directory)?;
    // If routerd has confirmed something meanwhile, the generation can be gone. After a factory
    // reset the store is another one, and this one is empty.
    if store.lkg()?.as_ref() != Some(&lkg) {
        return Ok(None);
    }
    Ok(Some(Parts {
        lkg,
        document: document?,
        policy,
        slots,
        key,
    }))
}

/// Read everything without a lock, so that all of it is from one device in one state. The tests
/// do something `meanwhile`.
fn read_consistently(directory: &Directory, meanwhile: impl Fn()) -> Result<Parts> {
    let store = store_to_read(directory)?;
    for _ in 0..BACKUP_ATTEMPTS {
        let parts = read_parts(directory, &store, &meanwhile);
        // A reset that has begun meanwhile explains every error, and what was read is worth
        // nothing: a policy or a slot can be gone already.
        refuse_reset(directory).context("cannot use the state directory")?;
        if let Some(parts) = parts? {
            return Ok(parts);
        }
    }
    bail!("the device changed while it was read, try it again")
}

fn backup(state: &Path, output: &Path) -> Result<Answer> {
    let directory = open_to_read(state).context("cannot use the state directory")?;
    let name = output.file_name().and_then(|name| name.to_str());
    let name = name.context("--output does not name a file")?;
    let above = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    let target = Directory::open(above.unwrap_or(Path::new(".")))
        .context("cannot use the directory of the output")?;
    ensure!(
        !is_part_of(&directory, &target)?,
        "a backup in the state directory would be no backup, use another directory"
    );
    ensure!(
        !target.names()?.iter().any(|other| other == name),
        NAME_TAKEN
    );

    let Parts {
        lkg,
        document,
        policy,
        slots,
        key,
    } = read_consistently(&directory, || {})?;
    let document = document.context(
        "nothing was confirmed on this device yet. It has the configuration of the platform, \
         and there is no document for that",
    )?;
    let generation = lkg.record.generation;
    let provenance = lkg.record.provenance.map(|provenance| *provenance);
    let made = Backup::new(document, provenance, policy, slots, key.as_ref())?;

    let mut answer = Answer::default();
    if lkg.other_damaged {
        answer.errors.push_str(
            "Warning: one of the two last-known-good records is damaged. It may have been the \
             newer one, so this can be the configuration before the last one.\n",
        );
    }
    let verified = match &key {
        Some(key) => made.verify(key.public()),
        None => Err(Unsigned("this device has no key".to_owned())),
    };
    if let Err(Unsigned(reason)) = &verified {
        writeln!(
            answer.errors,
            "Warning: this backup has no valid signature ({reason}), so an import needs \
             --unsigned. A backup after the next confirm has one."
        )?;
    }
    write_backup(&target, name, &made.encode()?)?;
    writeln!(answer.output, "Generation {generation} is in the backup.")?;
    if let (Some(key), Ok(())) = (&key, verified) {
        writeln!(
            answer.output,
            "It is signed. To import it on a device with another key, note this public key \
             somewhere else than in the backup:\n  --device-public-key {}",
            key.public()
        )?;
    }
    Ok(answer)
}

/// Another process can have made a file with this name since the first look.
fn write_backup(target: &Directory, name: &str, text: &str) -> Result<()> {
    target
        .create_new(name, text.as_bytes())
        .map_err(|error| match error.kind() {
            io::ErrorKind::AlreadyExists => anyhow!(NAME_TAKEN),
            _ => anyhow!(error).context("the backup may be there or not"),
        })
}

fn read_backup(path: &Path) -> Result<Backup> {
    let file = open_named(path).context("cannot open the backup")?;
    let found = file.metadata().context("cannot read the backup")?;
    ensure!(found.is_file(), "the backup is not a file");
    let mut text = Vec::new();
    file.take(MAX_BACKUP + 1)
        .read_to_end(&mut text)
        .context("cannot read the backup")?;
    ensure!(text.len() as u64 <= MAX_BACKUP, "the backup is too long");
    Backup::decode(&text)
}

/// One line for each finding. A path can have the name of something in the file, with control
/// characters.
fn list(findings: &[ProtocolError]) -> String {
    let line = |finding: &ProtocolError| {
        let place = finding.path().unwrap_or_default().escape_debug();
        format!("\n  {} {place}: {}", finding.code.as_str(), finding.message)
    };
    findings.iter().map(line).collect()
}

fn import(
    state: &Path,
    runtime: &Path,
    input: &Path,
    key: Option<PublicKey>,
    unsigned: bool,
    notes: Notes,
) -> Result<Answer> {
    let backup = read_backup(input)?;
    // First, because the other one creates a missing directory.
    Directory::open(state).context("cannot use the state directory")?;
    // Its lock stays taken until the end, so what is read here holds for the whole import.
    let state = StateDir::open(state)?;
    let own_key = state.device_key()?.map(|key| key.public().clone());
    let identity = state.identity(None)?;
    let policy = state.policy()?;
    let slots = state.secret_slots()?;
    let is_named = key.is_some();
    let checked = match key.or(own_key) {
        Some(key) => backup.verify(&key).map(|()| key.key_id().clone()),
        None => Err(Unsigned("this device has no key yet".to_owned())),
    };
    let signed_by = match checked {
        Ok(key_id) => Some(key_id),
        Err(_) if unsigned => None,
        Err(Unsigned(reason)) => {
            let whose = if is_named {
                "the device that --device-public-key names"
            } else {
                "this device. For a backup of another one, or from before a reset, use \
                 --device-public-key"
            };
            bail!(
                "refused, the backup has no valid signature: {reason}. The key is that of {whose}"
            )
        }
    };

    let policy = policy
        .map(|text| CoLocated::new(text.as_bytes(), None))
        .transpose()?;
    let has_policy = policy.is_some();
    let open = open_kept(state, notes);
    let mut host = ProcessHost::check(open, Budget::new(RESOLVE_PATIENCE), runtime)?;
    // The engine keeps this lock too.
    lock_alone(&mut host)?;
    // An engine would take over an open change.
    ensure!(
        host.read(File::Tx)?.is_none(),
        "a change is open, confirm or revert it first"
    );
    let device = SharedDevice::open(simulated_adapter_with(filled_slots(slots)?)?, runtime)?;
    let keys = Keys {
        approvers: Approvers::default(),
        device: identity.key,
    };
    let mut engine =
        simulated_engine_with_lock(device, Box::new(host), &identity.id, keys, policy)?;
    let auth = AuthContext {
        principal: Principal::LocalAdmin,
        grants: BTreeSet::from([Grant::Observe, Grant::Plan, Grant::Change, Grant::Decide]),
        // For the audit only, and nothing here writes one.
        transport: Transport::UnixSocket,
    };
    let request = Import {
        transaction_id: new_uuid(),
        document: backup.document.clone(),
        signed_by: signed_by.clone(),
        actor: Actor::new("ctl")?,
    };
    let imported = engine
        .import(&auth, request, clock::boottime())
        .map_err(|error| {
            anyhow!(
                "not imported, {}: {}. The document may have a number already, which is never \
                 active by itself. This can be repeated",
                error.code.as_str(),
                error.message
            )
        })?;
    let mut output = String::new();
    match imported {
        Imported::Refused(findings) => {
            bail!(
                "refused, the document does not fit this device:{}",
                list(&findings)
            );
        }
        Imported::NoChange => output
            .push_str("This is the last-known-good configuration already. Nothing was imported.\n"),
        Imported::Stored(generation) => {
            match &signed_by {
                Some(key_id) => {
                    writeln!(output, "The backup is signed by the device key {key_id}.")?
                }
                None => output.push_str(
                    "The backup has NO valid signature. The journal records that you have \
                     accepted it.\n",
                ),
            }
            writeln!(
                output,
                "Stored as generation {generation}. The device runs what it ran before. To use \
                 it, stage a change with `restore_generation` {generation}, and then apply and \
                 confirm it."
            )?;
        }
    }
    if backup.local_policy.is_some() && !has_policy {
        output.push_str(
            "The backup has a local policy and this device has none. It was not imported.\n",
        );
    }
    Ok(Answer {
        output,
        ..Answer::default()
    })
}

fn factory_reset(path: &Path, runtime: &Path, keep_identity: bool) -> Result<Answer> {
    // First, because the other one creates a missing directory.
    Directory::open(path).context("cannot use the state directory")?;
    // No routerd can start from here on.
    let state = StateDir::open_as_it_is(path)?;
    // It can be the store that is damaged, so nothing here may need it.
    let no_store: OpenStore = Box::new(|| Err(io::Error::other("the store is being deleted")));
    let mut host = ProcessHost::check(no_store, Budget::new(RESOLVE_PATIENCE), runtime)?;
    ensure!(host.wait_for_lock(LOCK_PATIENCE), Refusal::Busy);
    let _lock = host.lock_handle()?;
    let mut device = SharedDevice::open(simulated_adapter()?, runtime)?;
    // Before the marker, so that nobody who finds one runs the old configuration. An open change
    // ends here too: the guard restores nothing in the recovery profile.
    enter_recovery(Box::new(host), &mut device).context(
        "cannot enter the recovery profile, so nothing was deleted. The device may run its last \
         configuration still, and it has that again after a boot. Changes are blocked until then",
    )?;
    let kept = state.factory_reset(keep_identity).context(
        "the device is in the recovery profile. Repeat this, or boot the device: it goes on with \
         the reset if that has begun, and otherwise has its last configuration again",
    )?;
    let mut output = "The device is reset and in the recovery profile. Boot it to begin without \
                      a configuration.\n"
        .to_owned();
    output.push_str(if kept {
        "It has its ID and its key still. "
    } else if keep_identity {
        "Its ID and its key are gone, because a reset before this one had begun to delete them. "
    } else {
        "It gets a new ID and a new key at the next start. "
    });
    output.push_str(
        "Then store the local policy, fill the secret slots and enroll the approvers again.\n",
    );
    let mut answer = Answer {
        output,
        ..Answer::default()
    };
    if let Err(error) = forget_changes(runtime) {
        writeln!(
            answer.errors,
            "Warning: `status` may still show a change from before the reset, until the device \
             boots: {error:#}"
        )?;
    }
    Ok(answer)
}

/// Remove what the runtime directory says about changes from before a reset. The next boot does
/// that too. `active` and `running` are still true.
fn forget_changes(runtime: &Path) -> Result<()> {
    let runtime = open_runtime(runtime)?;
    for file in [
        File::Taint,
        File::GuardAck,
        File::RevertRequest,
        File::ResetRequest,
    ] {
        let name = file_name(file);
        runtime
            .remove(&name)
            .with_context(|| format!("cannot remove {name}"))?;
    }
    Ok(())
}

/// The name that a value has on the wire.
pub(crate) fn name(value: Value) -> String {
    match value {
        Value::String(name) => name,
        other => other.to_string(),
    }
}

fn describe(event: &Event) -> Result<String> {
    let side = |decision: &TaintDecision| {
        let keep = name(json!(decision.keep));
        format!("{keep}, generation {}", decision.generation)
    };
    Ok(match event {
        Event::Decided(decision) => {
            let mut text = format!(
                "generation {} {}",
                decision.generation,
                name(json!(decision.state))
            );
            if let Some(reason) = decision.reason {
                write!(text, " ({})", name(json!(reason)))?;
            }
            write!(text, ", change {}", decision.transaction_id)?;
            text
        }
        Event::Restored { transaction_id } => {
            format!("restored after the failed change {transaction_id}")
        }
        Event::ExposureReset => "exposure limit reset by an operator".to_owned(),
        Event::TaintCleared => "difference accepted by an operator".to_owned(),
        Event::TaintDecided(decision) => format!("operator chose {}", side(decision)),
        Event::TaintResolved(decision) => {
            format!("store and device agree again: {}", side(decision))
        }
        Event::BackupImported(import) => match &import.signed_by {
            Some(key_id) => format!("backup imported, signed by the device key {key_id}"),
            None => "backup WITHOUT a valid signature imported by an operator".to_owned(),
        },
        other => name(json!(other)),
    })
}

fn text(found: &Inspection, routerd_running: Option<bool>) -> Result<String> {
    let cannot = |what: &str| {
        let unknown = found.unknown.iter().find(|unknown| unknown.what == what);
        unknown.map(|unknown| format!("cannot tell: {}", unknown.reason))
    };
    let otherwise = |what: &str, none: &str| cannot(what).unwrap_or_else(|| none.to_owned());
    let mut out = String::new();

    let lkg = match &found.lkg {
        Some(lkg) => {
            let by = match lkg.confirmed_by {
                Some(kind) => format!(", confirmed by {}", name(json!(kind))),
                None => String::new(),
            };
            let damaged = if lkg.other_record_damaged {
                ", the other record is damaged and may have been newer"
            } else {
                ""
            };
            format!("generation {}{by}{damaged}", lkg.generation)
        }
        None => otherwise("lkg", "none"),
    };
    writeln!(out, "Last known good:  {lkg}")?;

    let running = match found.running {
        Some(running) => match running.generation {
            Some(generation) if running.is_lkg => format!("generation {generation}"),
            Some(generation) => {
                format!("generation {generation}, which is NOT the last-known-good one")
            }
            None => match cannot("running") {
                Some(cannot) => format!("NOT the last-known-good generation, {cannot}"),
                None => "NOT the last-known-good generation or the one before it".to_owned(),
            },
        },
        None => otherwise("running", "unknown"),
    };
    writeln!(out, "Device runs:      {running}")?;

    let open = match &found.open_transaction {
        Some(open) => {
            let mut text = format!(
                "{} for generation {}, {}",
                open.transaction_id,
                open.generation,
                name(json!(open.state))
            );
            if let Some(phase) = open.phase {
                write!(text, ", phase {}", name(json!(phase)))?;
            }
            match open.remaining_ms {
                Some(0) => text.push_str(", its time is over"),
                Some(left) => write!(text, ", {} s left", left.div_ceil(1000))?,
                None if open.phase.is_some() => text.push_str(", time left unknown"),
                None => {}
            }
            text
        }
        None => otherwise("open_transaction", "none"),
    };
    writeln!(out, "Open change:      {open}")?;

    let block = match &found.write_block {
        Some(block) => format!("blocked, {}: {}", name(json!(block.code)), block.reason),
        None => "accepted".to_owned(),
    };
    writeln!(out, "Changes:          {block}")?;

    let taint = match &found.taint {
        Some(taint) => match &taint.transaction_id {
            Some(id) => format!("yes, by change {id}"),
            None => "yes, and the marker is damaged".to_owned(),
        },
        None => otherwise("taint", "no"),
    };
    writeln!(out, "Tainted:          {taint}")?;
    let routerd = match routerd_running {
        Some(true) => "running".to_owned(),
        Some(false) => "stopped".to_owned(),
        None => otherwise("routerd", "unknown"),
    };
    writeln!(out, "routerd:          {routerd}")?;
    for (what, label) in [
        ("head", "Highest number:   "),
        ("boot", "Boot:             "),
    ] {
        if let Some(cannot) = cannot(what) {
            writeln!(out, "{label}{cannot}")?;
        }
    }

    writeln!(out, "Last outcomes:")?;
    if let Some(cannot) = cannot("outcomes") {
        writeln!(out, "  {cannot}")?;
    } else if found.outcomes.is_empty() {
        writeln!(out, "  none")?;
    }
    for outcome in &found.outcomes {
        writeln!(out, "  #{} {}", outcome.seq, describe(&outcome.event)?)?;
    }
    if let Some(cannot) = cannot("consistency") {
        writeln!(out, "\nThis may not fit together, {cannot}.")?;
    }

    if found.taint.is_some() {
        if found.open_transaction.is_some() || !found.unknown.is_empty() {
            writeln!(
                out,
                "\nA decision is needed later. It is possible when the store answers and no \
                 change is open."
            )?;
        } else {
            writeln!(
                out,
                "\nDecide which configuration is right. Stop routerd first, then use one of:\n  \
                 ctl --offline ... resolve --keep lkg      load the last-known-good generation\n  \
                 ctl --offline ... resolve --keep running  keep what the device runs\n\
                 {NO_WAY_BACK}"
            )?;
        }
    }
    Ok(out)
}

fn act(cli: Cli) -> Answer {
    let notes = Notes::default();
    // `check` lets nobody get here without it.
    let state = cli.state_dir.clone().unwrap_or_default();
    let open = |alone| opener(state.clone(), alone, notes.clone());
    let runtime = runtime(&cli).map(Path::to_owned);
    let result = match cli.action {
        Action::Status { json } => runtime.and_then(|dir| status(open(false), &dir, json)),
        // `check` lets nobody get here with these.
        Action::Confirm { .. } | Action::Revert | Action::ResetExposure => {
            Err(anyhow!(NEEDS_SOCKET))
        }
        Action::Resolve { keep } => {
            runtime.and_then(|dir| resolve(open(true), &dir, keep.into(), RESOLVE_PATIENCE))
        }
        Action::Approver(action) => approver(&state, action),
        Action::DeviceKey => device_key(&state),
        Action::NewDeviceKey => new_device_key(&state),
        Action::Backup { output } => backup(&state, &output),
        Action::Import {
            input,
            device_public_key,
            unsigned,
        } => runtime.and_then(|dir| {
            let key = device_public_key;
            import(&state, &dir, &input, key, unsigned, notes.clone())
        }),
        // `yes` is required, so it is there.
        Action::FactoryReset { keep_identity, .. } => {
            runtime.and_then(|dir| factory_reset(&state, &dir, keep_identity))
        }
    };
    let mut answer = result.unwrap_or_else(|error| Answer {
        errors: format!("{error:#}\n"),
        code: FAILED,
        ..Answer::default()
    });
    if let Some(note) = notes.take() {
        answer.errors.push_str(&note);
        answer.errors.push('\n');
    }
    answer
}

/// Send an answer to the process that waits for it: two texts, each with a zero byte after
/// it, and the exit code.
fn send(answer: &Answer) -> io::Result<()> {
    let mut frame = Vec::new();
    for text in [&answer.output, &answer.errors] {
        frame.extend(text.bytes().filter(|byte| *byte != 0));
        frame.push(0);
    }
    frame.push(answer.code);
    let mut to = io::stdout().lock();
    to.write_all(&frame)?;
    to.flush()
}

/// Read what [`send`] wrote.
fn read_answer(from: impl Read) -> Result<Answer> {
    let mut from = BufReader::new(from);
    let mut texts = Vec::new();
    for _ in 0..2 {
        let mut text = Vec::new();
        from.read_until(0, &mut text)?;
        if text.pop() != Some(0) {
            bail!("the process that reads the store has ended without an answer");
        }
        texts.push(String::from_utf8(text)?);
    }
    let mut code = [0];
    from.read_exact(&mut code)?;
    let errors = texts.pop().unwrap_or_default();
    let output = texts.pop().unwrap_or_default();
    Ok(Answer {
        output,
        errors,
        code: code[0],
    })
}

/// Start a process and wait for its answer, but not for its end.
fn receive(command: &mut Command, limit: Duration) -> Result<Answer> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        // An open handle would let the reader of a pipe wait for the end after all.
        .stderr(Stdio::null())
        .spawn()
        .context("cannot start the process that reads the store")?;
    let from = child.stdout.take().context("there is no pipe")?;
    let (answer, answered) = channel();
    thread::spawn(move || {
        let _ = answer.send(read_answer(from));
    });
    let result = answered.recv_timeout(limit).unwrap_or_else(|_| {
        Err(anyhow!(
            "no answer after {} s, gave up. A decision may be recorded in part, see `status`, \
             and an approver may be stored or not, see `approver list`. Both can be repeated. \
             A device may have its new key or not: before `new-device-key` is repeated, compare \
             `ctl --offline --state-dir DIR device-key` with the previous fingerprint, because \
             each run makes another key. A backup may be there or not. A factory reset that has \
             begun goes on when it is repeated or when the device boots",
            limit.as_secs()
        ))
    });
    // It has nothing left to do. In `D` state it ends later, and nobody waits for that.
    let _ = child.kill();
    let _ = child.try_wait();
    result
}

/// End this process when `parent` ends. An error if it has ended already.
pub fn end_with(parent: i32) -> Result<()> {
    set_parent_process_death_signal(Some(Signal::KILL))
        .context("cannot follow the process that waits")?;
    // It can have ended before that call.
    ensure!(
        getppid().map(Pid::as_raw_pid) == Some(parent),
        "nobody waits for the answer"
    );
    Ok(())
}

fn runtime(cli: &Cli) -> Result<&Path> {
    cli.runtime_dir
        .as_deref()
        .context("`status`, `resolve`, `import` and `factory-reset` need --runtime-dir")
}

fn check(cli: &Cli) -> Result<()> {
    let needs_routerd = matches!(
        cli.action,
        Action::Confirm { .. } | Action::Revert | Action::ResetExposure
    );
    ensure!(!needs_routerd, NEEDS_SOCKET);
    ensure!(
        cli.offline,
        "use --offline, or --admin-socket for `status`, `confirm`, `revert` and `reset-exposure`"
    );
    ensure!(cli.state_dir.is_some(), "--state-dir is missing");
    ensure!(
        cli.runtime_dir != cli.state_dir,
        "the state directory cannot be the runtime directory"
    );
    if matches!(
        cli.action,
        Action::Status { .. }
            | Action::Resolve { .. }
            | Action::Import { .. }
            | Action::FactoryReset { .. }
    ) {
        runtime(cli)?;
    }
    Ok(())
}

/// What to ask a running routerd.
fn request(action: &Action) -> Result<Request> {
    Ok(match action {
        Action::Status { json } => Request::Status { json: *json },
        Action::Confirm { yes } => Request::Confirm { yes: *yes },
        Action::Revert => Request::Revert,
        Action::ResetExposure => Request::ResetExposure,
        Action::Resolve { .. }
        | Action::Approver(_)
        | Action::DeviceKey
        | Action::NewDeviceKey
        | Action::Backup { .. }
        | Action::Import { .. }
        | Action::FactoryReset { .. } => bail!("this works only with --offline"),
    })
}

/// Print an answer and end with its code.
fn finish(result: Result<Answer>) -> ExitCode {
    let answer = result.unwrap_or_else(|error| Answer {
        errors: format!("{error:#}\n"),
        code: FAILED,
        ..Answer::default()
    });
    // A closed pipe is no reason for another exit code.
    let _ = io::stdout().write_all(answer.output.as_bytes());
    let _ = io::stderr().write_all(answer.errors.as_bytes());
    ExitCode::from(answer.code)
}

/// Run the command line after `panoptikon-routerd ctl`.
pub fn main(arguments: Vec<OsString>) -> ExitCode {
    let own = OsString::from("panoptikon-routerd ctl");
    let cli = Cli::parse_from(std::iter::once(&own).chain(&arguments));
    if let Some(socket) = &cli.admin_socket {
        // It opens no store, so it needs no second process.
        let output = request(&cli.action).and_then(|request| online::run(socket, request));
        return finish(output.map(|output| Answer {
            output,
            ..Answer::default()
        }));
    }
    let checked = check(&cli);
    if let (Ok(()), Some(parent)) = (&checked, cli.answer_to_parent) {
        let sent = end_with(parent).and_then(|()| Ok(send(&act(cli))?));
        return if sent.is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    let result = checked.and_then(|()| {
        let limit = match cli.action {
            Action::Status { .. }
            | Action::Approver(_)
            | Action::DeviceKey
            | Action::NewDeviceKey
            | Action::Backup { .. }
            // Refused above.
            | Action::Confirm { .. }
            | Action::Revert
            | Action::ResetExposure => STATUS_LIMIT,
            Action::Resolve { .. } | Action::Import { .. } | Action::FactoryReset { .. } => {
                RESOLVE_LIMIT
            }
        };
        // Not the path, which can be another program by now.
        let mut command = Command::new("/proc/self/exe");
        command.arg("ctl").arg(HIDDEN);
        command.arg(getpid().as_raw_pid().to_string());
        receive(command.args(&arguments), limit)
    });
    finish(result)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use routerd_engine::host::StoreFault;

    use super::*;
    use crate::fast_directory::fast_directory;
    use crate::store_io::StoreIo;

    fn parse(arguments: &str) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("ctl").chain(arguments.split_whitespace()))
    }

    #[test]
    fn a_decision_has_no_default_side() {
        let base = "--offline --state-dir /s --runtime-dir /r";
        for refused in [
            "resolve",
            "resolve --keep",
            "resolve --keep yes",
            "resolve lkg",
            "",
        ] {
            assert!(parse(&format!("{base} {refused}")).is_err(), "{refused}");
        }
        for (text, side) in [("lkg", Side::Lkg), ("running", Side::Running)] {
            let cli = parse(&format!("{base} resolve --keep {text}")).unwrap();
            assert!(matches!(cli.action, Action::Resolve { keep } if keep == side));
        }
        assert!(parse(&format!("{base} {HIDDEN} 7 status --json"))
            .unwrap()
            .answer_to_parent
            .is_some());
        assert!(parse("--offline status").is_err());
    }

    #[test]
    fn each_command_has_the_way_that_it_works_on() {
        let online = ["confirm", "confirm --yes", "revert", "reset-exposure"];
        for action in online.into_iter().chain(["status", "status --json"]) {
            let cli = parse(&format!("--admin-socket /a {action}")).unwrap();
            assert!(request(&cli.action).is_ok(), "{action}");
        }
        for action in online {
            let base = "--offline --state-dir /s --runtime-dir /r";
            let error = check(&parse(&format!("{base} {action}")).unwrap()).unwrap_err();
            assert!(error.to_string().contains("--admin-socket"), "{error}");
        }
        for action in [
            "resolve --keep lkg",
            "approver list",
            "device-key",
            "new-device-key",
            "backup --output f",
            "import --input f",
            "factory-reset --yes",
        ] {
            let cli = parse(&format!("--admin-socket /a {action}")).unwrap();
            let error = request(&cli.action).unwrap_err();
            assert!(error.to_string().contains("--offline"), "{action}: {error}");
        }
        for mixed in ["--offline", "--state-dir /s", "--runtime-dir /r"] {
            assert!(parse(&format!("--admin-socket /a {mixed} status")).is_err());
        }
        assert!(parse("status").is_err());
    }

    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    const LONG: Duration = Duration::from_secs(120);

    fn wait(what: &str, done: impl Fn() -> bool) {
        let begin = Instant::now();
        while !done() {
            assert!(begin.elapsed() < LONG, "no {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn has_ended(pid: &str) -> bool {
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", pid.trim()));
        stat.map_or(true, |stat| {
            stat.rsplit_once(')').unwrap().1.starts_with(" Z")
        })
    }

    /// A process whose thread hangs in the kernel does not end after its answer.
    #[test]
    fn an_answer_does_not_wait_for_the_end_of_the_process() {
        let begin = Instant::now();
        let script = r"echo $$; printf '\000why\000\003'; exec sleep 300";
        let answer = receive(&mut shell(script), LONG).unwrap();
        assert!(begin.elapsed() < LONG);
        assert_eq!((answer.errors.as_str(), answer.code), ("why", INCOMPLETE));
        wait("end of the process", || has_ended(&answer.output));
        for cut in [
            "exit 0",
            "printf text",
            r"printf 'a\000b'",
            r"printf '\000\000'",
        ] {
            assert!(receive(&mut shell(cut), LONG).is_err(), "{cut}");
        }
    }

    /// Before its first byte, and in the middle of an answer.
    #[test]
    fn a_process_that_does_not_answer_is_given_up_and_killed() {
        let place = fast_directory();
        let file = place.path().join("pid");
        for start in ["", "printf text; "] {
            let begin = Instant::now();
            let script = format!("{start}echo $$ > '{}'; exec sleep 300", file.display());
            let limit = Duration::from_secs(3);
            let error = receive(&mut shell(&script), limit).unwrap_err();
            let text = format!("{error}");
            assert!(text.contains("no answer"), "{text}");
            let look = "compare `ctl --offline --state-dir DIR device-key` with the previous";
            assert!(text.contains(look), "{text}");
            assert!((limit..LONG).contains(&begin.elapsed()));
            // Without the file it was killed before it got that far.
            if let Ok(pid) = std::fs::read_to_string(&file) {
                wait("end of the process", || has_ended(&pid));
            }
        }
    }

    #[test]
    fn the_hidden_option_skips_no_check() {
        for arguments in [
            "--state-dir /s --runtime-dir /r",
            "--offline --state-dir /s --runtime-dir /s",
            "--offline --state-dir /s",
        ] {
            for action in ["status", "import --input f", "factory-reset --yes"] {
                let cli = parse(&format!("{HIDDEN} 1 {arguments} {action}")).unwrap();
                assert!(check(&cli).is_err(), "{arguments} {action}");
            }
        }
    }

    #[test]
    fn a_reset_and_an_unsigned_import_have_to_be_asked_for() {
        let base = "--offline --state-dir /s --runtime-dir /r";
        let key = "--device-public-key 11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=";
        for refused in [
            "factory-reset",
            "factory-reset --keep-identity",
            "factory-reset --yes=no",
            "import",
            "import --unsigned",
            "backup",
            "import --input f --device-public-key x",
            &format!("import --input f --unsigned {key}"),
        ] {
            assert!(parse(&format!("{base} {refused}")).is_err(), "{refused}");
        }
        for (text, kept) in [
            ("--yes", false),
            ("--confirm", false),
            ("--yes --keep-identity", true),
        ] {
            let cli = parse(&format!("{base} factory-reset {text}")).unwrap();
            assert!(matches!(
                cli.action,
                Action::FactoryReset { yes: true, keep_identity } if keep_identity == kept
            ));
        }
        let cli = parse(&format!("{base} import --input f")).unwrap();
        assert!(matches!(
            cli.action,
            Action::Import {
                unsigned: false,
                device_public_key: None,
                ..
            }
        ));
        parse(&format!("{base} import --input f {key}")).unwrap();
    }

    #[test]
    fn a_key_that_nobody_owns_cannot_be_enrolled() {
        let key = |text: &str| {
            parse(&format!(
                "--state-dir /s approver enroll --public-key {text}"
            ))
        };
        key("11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=").unwrap();
        let neutral = format!("AQ{}=", "A".repeat(41));
        for refused in [&neutral, "11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo", "x"] {
            assert!(key(refused).is_err(), "{refused}");
        }
        let enroll = |text: &str| parse(&format!("--state-dir /s approver enroll {text}"));
        let origin = "--origin https://a.example.test";
        enroll(&format!(
            "--passkey x --rp-id example.test {origin} {origin}"
        ))
        .unwrap();
        let ed25519 = "--public-key 11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=";
        for refused in [
            "",
            "--passkey x",
            "--passkey x --rp-id example.test",
            &format!("--passkey x {origin}"),
            &format!("--rp-id example.test {origin}"),
            &format!("{ed25519} --rp-id example.test"),
            &format!("{ed25519} {origin}"),
            &format!("{ed25519} --passkey x --rp-id example.test {origin}"),
        ] {
            assert!(enroll(refused).is_err(), "{refused}");
        }
        assert!(parse("--state-dir /s approver remove").is_err());
        assert!(parse("--state-dir /s approver remove --key-id ABC").is_err());
    }

    /// An open state directory with a store.
    fn state_with_store(place: &Path) -> (PathBuf, StateDir) {
        let path = place.join("state");
        let state = StateDir::open(&path).unwrap();
        state.store().unwrap();
        (path, state)
    }

    /// From before the store is opened until the last user of it has ended.
    #[test]
    fn an_import_never_gives_the_state_directory_away() {
        let place = fast_directory();
        let (path, state) = state_with_store(place.path());
        let notes = Notes::default();
        let open = open_kept(state, notes.clone());
        assert!(StateDir::open(&path).is_err());
        // A store that cannot be opened is tried again, with the same lock.
        std::fs::rename(path.join("store"), path.join("away")).unwrap();
        assert!(open().is_err());
        assert!(notes.take().unwrap().contains("there is no store"));
        assert!(StateDir::open(&path).is_err());
        std::fs::rename(path.join("away"), path.join("store")).unwrap();
        let files = open().unwrap();
        assert!(files.read("head").unwrap().is_some());
        assert!(StateDir::open(&path).is_err());
        drop(open);
        assert!(StateDir::open(&path).is_err());
        drop(files);
        wait("free state directory", || StateDir::open(&path).is_ok());
    }

    #[test]
    fn a_backup_leaves_a_file_that_came_after_the_first_look() {
        let place = fast_directory();
        let target = Directory::open(place.path()).unwrap();
        std::fs::write(place.path().join("backup"), "precious").unwrap();
        let error = write_backup(&target, "backup", "new").unwrap_err();
        assert!(error.to_string().contains("left as it is"), "{error:#}");
        let kept = std::fs::read_to_string(place.path().join("backup")).unwrap();
        assert_eq!(kept, "precious");
        assert_eq!(target.names().unwrap(), ["backup"]);
    }

    /// A reset can begin and even end while a backup reads.
    #[test]
    fn a_backup_is_not_made_of_what_a_reset_has_left() {
        let place = fast_directory();
        let (path, state) = state_with_store(place.path());
        let directory = open_to_read(&path).unwrap();
        read_consistently(&directory, || {}).unwrap();
        let marker = path.join("factory-reset.json");
        let begin = || std::fs::write(&marker, "{}").unwrap();
        let error = read_consistently(&directory, begin).err().unwrap();
        let text = format!("{error:#}");
        assert!(text.contains("a factory reset has begun"), "{text}");
        std::fs::remove_file(&marker).unwrap();

        let reset = || assert!(!state.factory_reset(false).unwrap());
        assert!(read_consistently(&directory, reset).is_err());
        read_consistently(&directory, || {}).unwrap();
    }

    #[test]
    fn a_finding_cannot_write_to_the_terminal() {
        let path = "/resources/\u{1b}[2J";
        let finding = ProtocolError::at(routerd_protocol::ErrorCode::SchemaInvalid, path, "why");
        let text = list(&[finding.clone(), finding]);
        assert!(!text.contains('\u{1b}'), "{text:?}");
        assert_eq!(text.lines().count(), 3);
    }

    /// Whoever has the lock can still change the store.
    #[test]
    fn a_late_write_keeps_the_state_directory() {
        let place = fast_directory();
        let state = place.path().join("state");
        drop(StateDir::open(&state).unwrap().store().unwrap());
        let started = Instant::now();
        let open: OpenStore = {
            let state = state.clone();
            // Right after a fork, a child of another test has a copy of the lock above.
            Box::new(move || loop {
                match open_alone(&state) {
                    Err(_) if started.elapsed() < LONG => thread::sleep(Duration::from_millis(5)),
                    opened => return opened.map_err(io::Error::other),
                }
            })
        };
        let budget = Budget::new(Patience {
            operation: Duration::from_secs(3),
            total: LONG,
        });
        let io = StoreIo::start(open, budget).unwrap();
        let (release, held) = channel::<()>();
        let (begin, begun) = channel();
        let hung = io.call(move |files| {
            begin.send(()).unwrap();
            let _ = held.recv();
            files.replace("late", b"write")
        });
        assert_eq!(hung, Err(StoreFault::Hung));
        // On a busy machine the thread may open the store only after that.
        begun.recv().unwrap();
        drop(io);
        assert!(StateDir::open(&state).is_err());
        release.send(()).unwrap();
        wait("free state directory", || StateDir::open(&state).is_ok());
        assert!(state.join("store/late").exists());
    }

    #[test]
    fn the_help_says_that_there_is_no_way_back() {
        let help = parse("resolve --help").unwrap_err().to_string();
        assert!(help.contains("no automatic way back"), "{help}");
        assert!(help.contains("console"), "{help}");
    }
}
