//! A running `panoptikon-routerd`, and the place for its files.

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, Permissions};
use std::os::unix::fs::{chown, DirBuilderExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use crate::base::{approver, uuid};
use crate::fast_directory::fast_directory;
use crate::setup::own;

const BINARY: &str = "ROUTERD_TEST_BINARY";
const GUARD: &str = "ROUTERD_TEST_GUARD";
const SIGNER: &str = "ROUTERD_TEST_SIGNER";
/// An ordinary user for the tests that start as root.
pub const USER: u32 = 47_113;
const PATIENCE: Duration = Duration::from_secs(30);

pub fn binary() -> PathBuf {
    std::env::var_os(BINARY).map_or_else(
        || env!("CARGO_BIN_EXE_panoptikon-routerd").into(),
        PathBuf::from,
    )
}

fn guard_binary() -> PathBuf {
    std::env::var_os(GUARD).map_or_else(
        || env!("CARGO_BIN_EXE_panoptikon-guard").into(),
        PathBuf::from,
    )
}

pub fn signer_binary() -> PathBuf {
    std::env::var_os(SIGNER).map_or_else(
        || env!("CARGO_BIN_EXE_panoptikon-signer").into(),
        PathBuf::from,
    )
}

/// Whether the test can go on here. The socket never lets root in, and CI runs as root. In
/// that case the test runs again as an ordinary user, and the caller returns.
pub fn is_ordinary_user(test: &str) -> bool {
    if own().uid != 0 {
        return true;
    }
    let home = tempfile::tempdir().unwrap();
    // The build directory may be closed for others.
    let copy = |from: PathBuf, name: &str| {
        let to = home.path().join(name);
        // In a process of its own: a test that starts a program at this moment would hand on
        // the open copy, and the copy could not start ("Text file busy").
        let status = Command::new("cp").arg("--").arg(from).arg(&to).status();
        assert!(status.unwrap().success());
        fs::set_permissions(&to, Permissions::from_mode(0o755)).unwrap();
        to
    };
    let tests = copy(std::env::current_exe().unwrap(), "tests");
    let daemon = copy(binary(), "daemon");
    let guard = copy(guard_binary(), "guard");
    let signer = copy(signer_binary(), "signer");
    chown(home.path(), Some(USER), Some(USER)).unwrap();
    let output = Command::new(tests)
        .args(["--exact", test])
        .env("TMPDIR", home.path())
        .env(BINARY, daemon)
        .env(GUARD, guard)
        .env(SIGNER, signer)
        .current_dir(home.path())
        .uid(USER)
        .gid(USER)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("1 passed"), "no test has this name: {text}");
    false
}

pub struct Place {
    pub directory: TempDir,
}

impl Place {
    pub fn new() -> Self {
        Self {
            directory: fast_directory(),
        }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    pub fn socket(&self) -> PathBuf {
        self.path("run/routerd.sock")
    }

    /// Write a file that only this user can read.
    pub fn secret(&self, name: &str, content: &str) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, content).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        path
    }

    /// Core has the ID 1. The device has to find out its own.
    pub fn without_id(&self) -> Command {
        let mut command = Command::new(binary());
        command
            .args(["--core-id", uuid(1).as_str()])
            .stdin(Stdio::null());
        command
    }

    /// Core has the ID 1 and the device the ID 0xd.
    pub fn command(&self) -> Command {
        let mut command = self.without_id();
        command.args(["--device-id", uuid(0xd).as_str()]);
        command
    }

    /// Listen on the socket for this user, with every grant.
    pub fn local(&self) -> Command {
        let mut command = self.command();
        command
            .arg("--unix-socket")
            .arg(self.socket())
            .args(["--allowed-peer-uid", &own().uid.to_string()])
            .args(["--allowed-peer-gid", &own().gid.to_string()])
            .args(["--grants", "observe,plan,change,decide,action,identity"]);
        command
    }

    pub fn simulator(&self) -> Command {
        let mut command = self.local();
        command
            .args(["--mode", "simulator", "--state-dir"])
            .arg(self.path("state"));
        command
    }

    /// The simulator with a guard of its own, on a runtime directory that has to exist.
    pub fn guarded(&self) -> Command {
        let mut command = self.simulator();
        command.arg("--runtime-dir").arg(self.path("runtime"));
        command
    }

    /// A step of `panoptikon-guard` on the same directories.
    pub fn guard(&self, step: &str) -> Command {
        let mut command = Command::new(guard_binary());
        command
            .arg(step)
            .arg("--state-dir")
            .arg(self.path("state"))
            .arg("--runtime-dir")
            .arg(self.path("runtime"))
            .stdin(Stdio::null());
        command
    }

    /// Boot the device: settle, load the network, and start the guard. This returns when the
    /// guard has seen the LKG running. Changes are blocked until then, and Core reads the
    /// status of an idle device only now and then, so a session from before would stay blocked.
    pub async fn boot(&self) -> GuardProcess {
        let runtime = self.path("runtime");
        DirBuilder::new().mode(0o700).create(&runtime).unwrap();
        for step in ["settle", "net"] {
            assert!(self.guard(step).status().unwrap().success(), "{step}");
        }
        let guard = GuardProcess(self.guard("run").spawn().unwrap());
        let start = Instant::now();
        while !fs::read_to_string(runtime.join("boot-ok"))
            .is_ok_and(|boot| boot.contains("\"verify\":false"))
        {
            assert!(start.elapsed() < PATIENCE, "no verified boot");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        guard
    }

    /// `panoptikon-routerd ctl` on the state directory.
    pub fn ctl(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(binary());
        command
            .args(["ctl", "--offline", "--state-dir"])
            .arg(self.path("state"))
            .args(arguments)
            .stdin(Stdio::null());
        command
    }

    pub fn admin_socket(&self) -> PathBuf {
        self.path("run/admin.sock")
    }

    /// `panoptikon-routerd ctl` through the running daemon.
    pub fn console(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(binary());
        command
            .args(["ctl", "--admin-socket"])
            .arg(self.admin_socket())
            .args(arguments)
            .stdin(Stdio::null());
        command
    }

    /// Enroll an [`approver`], also on a device that was never started.
    pub fn enroll(&self, name: &str) {
        let state = self.path("state");
        if !state.exists() {
            DirBuilder::new().mode(0o700).create(state).unwrap();
        }
        let key = approver(name).public().to_string();
        let output = self
            .ctl(&["approver", "enroll", "--public-key", &key])
            .output()
            .unwrap();
        let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
        assert!(output.status.success(), "{text}");
        assert!(text.contains(approver(name).public().key_id().as_str()));
    }

    /// Start it and wait until Core can connect.
    pub fn start(&self, command: &mut Command) -> Daemon {
        let log = self.path("log");
        let mut child = command
            .stdout(Stdio::null())
            .stderr(File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let start = Instant::now();
        loop {
            let text = fs::read_to_string(&log).unwrap();
            if text.contains("ready for Core") {
                return Daemon { child, log };
            }
            let ended = child.try_wait().unwrap();
            assert!(ended.is_none() && start.elapsed() < PATIENCE, "{text}");
            sleep(Duration::from_millis(5));
        }
    }
}

/// Run a command that has to fail, and return what it says.
pub fn refused(command: &mut Command) -> String {
    let mut child = command
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A daemon that starts after all would never end.
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > PATIENCE {
            child.kill().unwrap();
            let text = child.wait_with_output().unwrap().stderr;
            panic!("not refused: {}", String::from_utf8_lossy(&text));
        }
        sleep(Duration::from_millis(5));
    }
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success(), "{text}");
    text
}

fn send_signal(child: &Child, name: impl AsRef<OsStr>) {
    // A builtin of every shell, so that no package is needed.
    let status = Command::new("/bin/sh")
        .args(["-c", "kill -s \"$1\" \"$2\"", "sh"])
        .arg(name)
        .arg(child.id().to_string())
        .status()
        .unwrap();
    assert!(status.success());
}

/// A running `panoptikon-guard`.
pub struct GuardProcess(Child);

impl GuardProcess {
    pub fn signal(&self, name: impl AsRef<OsStr>) {
        send_signal(&self.0, name);
    }
}

impl Drop for GuardProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub struct Daemon {
    child: Child,
    log: PathBuf,
}

impl Daemon {
    pub fn log(&self) -> String {
        fs::read_to_string(&self.log).unwrap()
    }

    /// Wait for a line that the daemon writes on its own time.
    pub fn wait_for_log(&self, text: &str) {
        let start = Instant::now();
        while !self.log().contains(text) {
            assert!(start.elapsed() < PATIENCE, "no {text}: {}", self.log());
            sleep(Duration::from_millis(5));
        }
    }

    pub fn signal(&self, name: impl AsRef<OsStr>) {
        send_signal(&self.child, name);
    }

    pub fn wait(&mut self) -> ExitStatus {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(start.elapsed() < PATIENCE, "{}", self.log());
            sleep(Duration::from_millis(5));
        }
    }

    /// Files and sockets that the process has open.
    pub fn open_files(&self) -> usize {
        let files = fs::read_dir(format!("/proc/{}/fd", self.child.id()));
        files.unwrap().count()
    }

    pub fn stop(mut self) {
        self.signal("TERM");
        let status = self.wait();
        assert!(status.success(), "{}", self.log());
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
