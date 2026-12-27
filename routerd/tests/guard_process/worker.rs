//! The processes that this program is started as. Both tests here do nothing without the
//! environment that [`Place`](crate::place::Place) or the lab script gives them.
//!
//! `routerd` reads a command per line from standard input and answers each with one line
//! that starts with `@ `:
//!
//! | Command | Answer |
//! |---|---|
//! | `change <n> <window>` | `pending` when the change is applied, or `refused <code>` |
//! | `confirm` | `confirmed`, or `refused <code>` |
//! | `status` | the status as JSON |
//! | `at <point> stop\|kill\|hang\|wait` | `ok`. Do that when the point is reached |
//! | `child` | the PID of a child in a process group of its own |
//! | `wait-before-k8` | `ok`. Do `wait` before the next write of a last-known-good slot |
//! | `keep-lock` | `ok`. The next time, a foreign process gets a handle of the lock |

use std::fs::{File as OsFile, OpenOptions};
use std::io::{self, BufRead, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

use routerd::clock::boottime;
use routerd::ctl;
use routerd::device::{simulated_adapter, simulated_engine, Keys};
use routerd::files::Directory;
use routerd::guard_process;
use routerd::process_host::ProcessHost;
use routerd::shared_device::SharedDevice;
use routerd::state::StateDir;
use routerd::store_io::{OpenStore, Patience, StoreFiles};
use routerd_engine::engine::commit::Progress;
use routerd_engine::host::{CrashPoint, File, Host, StoreFault, Target};
use routerd_engine::taint::Keep;
use routerd_engine::{Approvers, RouterdEngine, Session};
use routerd_protocol::common::{Actor, Uuid};
use routerd_protocol::transaction::{
    ApprovalPurpose, ConfigApply, ConfigConfirm, ConfirmEvidence, ConfirmWindowSeconds,
    EvidenceType, TransactionStatus,
};
use routerd_protocol::ProtocolError;
use rustix::process::{getpid, kill_process, Signal};

use crate::base::{approver, core, stage_request, uuid, variant};

/// Directory with `state`, `run` and what else the processes share.
pub const PLACE: &str = "GUARD_TEST_PLACE";
/// Command of [`ctl`](self::ctl): `status`, `lkg` or `running`.
pub const CTL: &str = "GUARD_TEST_CTL";
/// The answer of [`ctl`](self::ctl).
pub const ANSWER: &str = "ctl-answer";
const APPROVER: &str = "operator";

fn place() -> Option<PathBuf> {
    std::env::var_os(PLACE).map(PathBuf::from)
}

/// A store that blocks while there is a FIFO with this name. To open a FIFO without a
/// writer is a system call that does not return.
struct Gated {
    files: Box<dyn StoreFiles>,
    gate: PathBuf,
    /// Whether reading blocks too.
    reads: bool,
    /// Every read takes some time while there is this file.
    slow: PathBuf,
    /// How many of the next reads of a last-known-good slot fail, if there is this file.
    errors: PathBuf,
}

/// The file with the number of reads that fail. See [`Gated::errors`].
pub const ERRORS: &str = "errors";

/// The file that makes the store of the guard slow. See [`SLOW_READ`].
pub const SLOW: &str = "slow";
/// Far below the limit for one operation. A revert needs more reads than fit into the time
/// that a guard with a copy in memory allows.
const SLOW_READ: Duration = Duration::from_millis(350);

/// The gate of a decision that stops at its first write.
pub const CTL_GATE: &str = "ctl-gate";

fn wait_at(gate: &Path) {
    while gate.exists() {
        // For a test that has to know that somebody is here.
        let _ = std::fs::write(gate.with_extension("reached"), "");
        let _ = OsFile::open(gate);
    }
}

impl StoreFiles for Gated {
    fn read(&self, name: &str) -> io::Result<Option<String>> {
        if self.reads {
            wait_at(&self.gate);
        }
        if self.slow.exists() {
            sleep(SLOW_READ);
        }
        if name.starts_with("lkg.") {
            let text = std::fs::read_to_string(&self.errors).unwrap_or_default();
            let left: u32 = text.parse().unwrap_or(0);
            if left > 0 {
                // The test can have removed the file by now, and then it has to stay away.
                let opened = OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(&self.errors);
                match opened {
                    Ok(mut file) => write!(file, "{}", left - 1).unwrap(),
                    Err(error) => assert_eq!(error.kind(), io::ErrorKind::NotFound),
                }
                return Err(io::Error::other("the test wants an error"));
            }
        }
        self.files.read(name)
    }

    fn replace(&self, name: &str, content: &[u8]) -> io::Result<()> {
        wait_at(&self.gate);
        self.files.replace(name, content)
    }

    fn append(&self, name: &str, text: &[u8]) -> io::Result<()> {
        wait_at(&self.gate);
        self.files.append(name, text)
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        wait_at(&self.gate);
        self.files.remove(name)
    }

    fn names(&self) -> io::Result<Vec<String>> {
        if self.reads {
            wait_at(&self.gate);
        }
        self.files.names()
    }
}

#[derive(Clone, Copy)]
enum Act {
    /// `SIGSTOP`.
    Stop,
    /// `SIGKILL`.
    Kill,
    /// Block in the kernel, together with the store.
    Hang,
    /// Say so in the file `reached`, and go on when there is a file `go`.
    Wait,
}

/// The host of routerd, with a failpoint.
struct Failing {
    host: ProcessHost,
    place: PathBuf,
    at: Option<(CrashPoint, Act)>,
}

impl Failing {
    fn is_asked(&self, name: &str) -> bool {
        std::fs::remove_file(self.place.join(name)).is_ok()
    }

    /// Say so in the file `reached`, and go on when there is a file `go`.
    fn wait_for_go(&self) {
        std::fs::write(self.place.join("reached"), "").unwrap();
        while !self.place.join("go").exists() {
            sleep(Duration::from_millis(5));
        }
    }
}

/// Give `lock` to a process that is no relative of this one.
fn give_away(lock: OsFile, place: &Path) {
    let output = Command::new("/bin/sh")
        .args(["-c", "sleep 600 >/dev/null & echo $!"])
        .process_group(0)
        .stderr(lock)
        .output()
        .unwrap();
    std::fs::write(place.join("holder"), output.stdout).unwrap();
}

impl Host for Failing {
    fn target(&self) -> Target {
        self.host.target()
    }
    fn read(&self, file: File) -> Result<Option<String>, StoreFault> {
        self.host.read(file)
    }
    fn replace(&mut self, file: File, content: &str) -> Result<(), StoreFault> {
        // The reads of a confirm sync too, and the first of them is without the lock.
        if matches!(file, File::Lkg(_)) && self.is_asked("wait-before-k8") {
            self.wait_for_go();
        }
        self.host.replace(file, content)
    }
    fn append(&mut self, file: File, text: &str) -> Result<(), StoreFault> {
        self.host.append(file, text)
    }
    fn remove(&mut self, file: File) -> Result<(), StoreFault> {
        self.host.remove(file)
    }
    fn list(&self) -> Result<Vec<File>, StoreFault> {
        self.host.list()
    }
    fn try_lock(&mut self) -> bool {
        let locked = self.host.try_lock();
        if locked && self.is_asked("keep-lock") {
            give_away(self.host.lock_handle().unwrap().unwrap(), &self.place);
        }
        locked
    }
    fn unlock(&mut self) {
        self.host.unlock();
    }
    fn holds_lock(&self) -> bool {
        self.host.holds_lock()
    }
    fn kill_routerd(&mut self) {
        self.host.kill_routerd();
    }
    fn boot_id(&self) -> Uuid {
        self.host.boot_id()
    }
    fn boottime(&self) -> Option<Duration> {
        self.host.boottime()
    }
    fn wall_clock(&self) -> Option<i64> {
        self.host.wall_clock()
    }

    fn reached(&mut self, point: CrashPoint) -> Result<(), StoreFault> {
        // The command can come at any time, so it is in a file.
        let path = self.place.join("failpoint");
        if let Ok(text) = std::fs::read_to_string(&path) {
            std::fs::remove_file(path).unwrap();
            self.at = failpoint(&text);
        }
        let Some((_, act)) = self.at.filter(|(at, _)| *at == point) else {
            return Ok(());
        };
        self.at = None;
        match act {
            Act::Stop => kill_process(getpid(), Signal::STOP).unwrap(),
            Act::Kill => kill_process(getpid(), Signal::KILL).unwrap(),
            Act::Hang => {
                let gate = self.place.join("gate");
                make_gate(&gate);
                wait_at(&gate);
            }
            Act::Wait => self.wait_for_go(),
        }
        Ok(())
    }
}

pub fn make_gate(path: &Path) {
    let made = Command::new("mkfifo").arg(path).status().unwrap();
    assert!(made.success());
}

fn failpoint(text: &str) -> Option<(CrashPoint, Act)> {
    let (point, act) = text.trim().split_once(' ')?;
    let point = match point {
        "K4" => CrashPoint::K4,
        "K6" => CrashPoint::K6(0),
        "K7" => CrashPoint::K7,
        "K8" => CrashPoint::K8,
        _ => return None,
    };
    let act = match act {
        "stop" => Act::Stop,
        "kill" => Act::Kill,
        "hang" => Act::Hang,
        "wait" => Act::Wait,
        _ => return None,
    };
    Some((point, act))
}

struct Worker {
    engine: RouterdEngine<SharedDevice>,
    open: Option<TransactionStatus>,
}

impl Worker {
    fn change(&mut self, n: u64, window: u32) -> Result<String, ProtocolError> {
        let id = 100 + n;
        let mut params = stage_request(id, self.engine.revision(), &variant(n));
        params.drift_digest = self.engine.status(boottime())?.drift.digest;
        let staged = self.engine.stage(&core(1), &params, boottime())?;
        let staged = staged.transaction.expect("the document changes something");
        let apply = ConfigApply {
            transaction_id: staged.transaction_id.clone(),
            generation: staged.generation,
            plan_digest: staged.plan_digest.clone().expect("the document is valid"),
            confirm_window_seconds: ConfirmWindowSeconds::new(window)?,
            actor: Actor::new("operator@example.test")?,
            approval: None,
        };
        self.engine.apply(&core(1), &apply, boottime())?;
        self.open = Some(staged);
        loop {
            match self.engine.poll(boottime()) {
                Progress::Applying => sleep(Duration::from_millis(5)),
                Progress::CloseSessions => return Ok("pending".to_owned()),
                other => return Ok(format!("{other:?}")),
            }
        }
    }

    fn confirm(&mut self) -> Result<String, ProtocolError> {
        // Only a session that is opened after the apply can confirm.
        sleep(Duration::from_millis(3));
        let open = self.open.clone().expect("there is a change");
        let statement = self.engine.approval_statement(ApprovalPurpose::Confirm)?;
        let confirm = ConfigConfirm {
            transaction_id: open.transaction_id,
            generation: open.generation,
            confirm_challenge: statement.challenge.clone(),
            evidence: vec![ConfirmEvidence {
                kind: EvidenceType::OperatorSigned,
                policy_id: None,
                approval: Some(approver(APPROVER).approve(&statement)?),
                path: None,
            }],
            actor: Actor::new("operator@example.test")?,
        };
        let auth = core(1);
        let session = Session {
            auth: &auth,
            opened: boottime(),
        };
        self.engine.confirm(session, &confirm, boottime())?;
        Ok("confirmed".to_owned())
    }

    fn status(&mut self) -> Result<String, ProtocolError> {
        let status = self.engine.status(boottime())?;
        Ok(serde_json::to_string(&status).unwrap())
    }
}

/// `sleep` in a process group of its own, but still a child.
#[expect(
    clippy::zombie_processes,
    reason = "the guard kills it with this process"
)]
fn child() -> String {
    let child = Command::new("sleep")
        .arg("600")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    child.id().to_string()
}

#[test]
#[ignore = "a process of the other tests"]
fn routerd() {
    let Some(place) = place() else { return };
    let state = StateDir::open(&place.join("state")).unwrap();
    let runtime = place.join("run");
    let files = Gated {
        files: Box::new(state.existing_store().unwrap()),
        gate: place.join("gate"),
        reads: false,
        // Only the guard has to be slow.
        slow: place.join("never"),
        errors: place.join("never"),
    };
    let mut host = ProcessHost::routerd(Box::new(files), &runtime).unwrap();
    assert!(host.wait_for_lock(Duration::from_secs(10)));
    let host = Failing {
        host,
        place: place.clone(),
        at: None,
    };
    let device = SharedDevice::open(simulated_adapter().unwrap(), &runtime).unwrap();
    let mut approvers = Approvers::default();
    approvers.enroll(approver(APPROVER).public().clone());
    let keys = Keys {
        approvers,
        device: approver("the device"),
    };
    let engine = simulated_engine(device, Box::new(host), &uuid(0xd), keys, None, None).unwrap();
    let mut worker = Worker { engine, open: None };

    let answer = |text: String| {
        let mut out = io::stdout().lock();
        writeln!(out, "\n@ {text}").unwrap();
        out.flush().unwrap();
    };
    answer("ready".to_owned());
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        let words: Vec<&str> = line.split_whitespace().collect();
        let result = match words[..] {
            ["change", n, window] => worker.change(n.parse().unwrap(), window.parse().unwrap()),
            ["confirm"] => worker.confirm(),
            ["status"] => worker.status(),
            ["at", point, act] => {
                std::fs::write(place.join("failpoint"), format!("{point} {act}")).unwrap();
                Ok("ok".to_owned())
            }
            ["child"] => Ok(child()),
            [file @ ("keep-lock" | "wait-before-k8")] => {
                std::fs::write(place.join(file), "").unwrap();
                Ok("ok".to_owned())
            }
            _ => panic!("unknown command {line:?}"),
        };
        answer(result.unwrap_or_else(|e| format!("refused {}", e.code.as_str())));
    }
}

/// `panoptikon-guard run` over a store with a gate.
#[test]
#[ignore = "a process of the other tests"]
fn guard() {
    let Some(place) = place() else { return };
    guard_process::run(gated(&place), &place.join("run")).unwrap();
}

/// The settle step and the network step over a store with a gate.
#[test]
#[ignore = "a process of the other tests"]
fn boot() {
    let Some(place) = place() else { return };
    guard_process::settle(gated(&place), &place.join("run")).unwrap();
    guard_process::net(gated(&place), &place.join("run")).unwrap();
}

fn gated(place: &Path) -> OpenStore {
    let (store, gate) = (place.join("state/store"), place.join("gate"));
    let slow = place.join(SLOW);
    let errors = place.join(ERRORS);
    Box::new(move || {
        Ok(Box::new(Gated {
            files: Box::new(Directory::open(&store)?),
            gate: gate.clone(),
            reads: true,
            slow: slow.clone(),
            errors: errors.clone(),
        }) as Box<dyn StoreFiles>)
    })
}

/// `panoptikon-routerd ctl` over a store with a gate. The first line of the answer is the
/// exit code or `refused`.
#[test]
#[ignore = "a process of the other tests"]
fn ctl() {
    let (Some(place), Ok(command)) = (place(), std::env::var(CTL)) else {
        return;
    };
    let (open, runtime) = (gated(&place), place.join("run"));
    let answer = match command.as_str() {
        "status" => ctl::status(open, &runtime, true),
        "lkg" => ctl::resolve(open, &runtime, Keep::Lkg, ctl::RESOLVE_PATIENCE),
        "running" => ctl::resolve(open, &runtime, Keep::Running, ctl::RESOLVE_PATIENCE),
        // The way the program opens the store.
        "running-alone" => {
            let state = place.join("state");
            let gate = place.join(CTL_GATE);
            let slow = place.join(SLOW);
            let errors = place.join(ERRORS);
            let open: OpenStore = Box::new(move || {
                Ok(Box::new(Gated {
                    files: ctl::open_alone(&state).map_err(io::Error::other)?,
                    gate: gate.clone(),
                    reads: false,
                    slow: slow.clone(),
                    errors: errors.clone(),
                }) as Box<dyn StoreFiles>)
            });
            // It must not give up while the test looks at it.
            let patience = Patience {
                operation: Duration::from_secs(300),
                total: Duration::from_secs(600),
            };
            ctl::resolve(open, &runtime, Keep::Running, patience)
        }
        other => panic!("unknown command {other:?}"),
    };
    let text = match answer {
        Ok(answer) => format!("{}\n{}", answer.code, answer.output),
        Err(error) => format!("refused\n{error:#}"),
    };
    std::fs::write(place.join(ANSWER), text).unwrap();
}

/// A process that waits for another one, as `ctl` does.
#[test]
#[ignore = "a process of the other tests"]
fn parent() {
    if place().is_none() {
        return;
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "worker::follower", "--ignored"])
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    child.wait().unwrap();
}

#[test]
#[ignore = "a process of the other tests"]
fn follower() {
    let Some(place) = place() else { return };
    let parent = std::os::unix::process::parent_id();
    ctl::end_with(i32::try_from(parent).unwrap()).unwrap();
    assert!(ctl::end_with(1).is_err() || parent == 1);
    Directory::open(&place)
        .unwrap()
        .replace("follower", std::process::id().to_string().as_bytes())
        .unwrap();
    sleep(Duration::from_secs(600));
}
