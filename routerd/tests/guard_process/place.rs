//! One device with its processes, and how the tests look at it from outside.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use routerd::clock::boottime;
use routerd::device::simulated_adapter;
use routerd::shared_device::SharedDevice;
use routerd_engine::Adapter;
use routerd_protocol::desired_state::Resources;
use serde_json::Value;
use tempfile::TempDir;

use crate::base::{document, variant};
use crate::fast_directory::fast_directory;
use crate::worker::{ANSWER, CTL, PLACE};

const PATIENCE: Duration = Duration::from_secs(60);

pub fn wait<T>(what: &str, mut find: impl FnMut() -> Option<T>) -> T {
    let begin = Instant::now();
    loop {
        if let Some(found) = find() {
            return found;
        }
        assert!(begin.elapsed() < PATIENCE, "no {what}");
        sleep(Duration::from_millis(2));
    }
}

/// Whether a process exists and is no zombie.
pub fn is_alive(pid: &str) -> bool {
    let stat = fs::read_to_string(format!("/proc/{}/stat", pid.trim()));
    stat.is_ok_and(|stat| !stat.rsplit_once(')').unwrap().1.starts_with(" Z"))
}

pub fn kill(pid: &str) {
    signal("KILL", pid);
}

fn signal(name: &str, pid: &str) {
    let status = Command::new("/bin/sh")
        .args(["-c", "kill -s \"$1\" \"$2\"", "sh", name, pid.trim()])
        .status()
        .unwrap();
    assert!(status.success());
}

/// Ends with the test.
pub struct Process(Child);

impl Process {
    pub fn wait(&mut self) -> ExitStatus {
        wait("end of the process", || self.0.try_wait().unwrap())
    }

    pub fn is_running(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }

    pub fn stop(&self) {
        signal("STOP", &self.0.id().to_string());
    }

    pub fn kill(&mut self) {
        self.0.kill().unwrap();
        self.wait();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub struct Routerd {
    pub process: Process,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Routerd {
    /// Send a command that may never be answered.
    pub fn send(&mut self, command: &str) {
        writeln!(self.input, "{command}").unwrap();
    }

    fn answer(&mut self) -> String {
        loop {
            let mut line = String::new();
            let read = self.output.read_line(&mut line).unwrap();
            assert!(read > 0, "routerd has ended");
            if let Some(answer) = line.strip_prefix("@ ") {
                return answer.trim_end().to_owned();
            }
        }
    }

    pub fn ask(&mut self, command: &str) -> String {
        self.send(command);
        self.answer()
    }

    pub fn status(&mut self) -> Value {
        serde_json::from_str(&self.ask("status")).unwrap()
    }
}

pub struct Place {
    directory: TempDir,
    device: SharedDevice,
}

impl Place {
    /// A device after its boot, without a process.
    pub fn new() -> Self {
        let directory = fast_directory();
        let runtime = directory.path().join("run");
        DirBuilder::new().mode(0o700).create(&runtime).unwrap();
        let device = SharedDevice::open(simulated_adapter().unwrap(), &runtime).unwrap();
        let place = Self { directory, device };
        for step in ["settle", "net"] {
            assert!(place.step(step).success(), "{step}");
        }
        place
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    fn command(&self, step: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_panoptikon-guard"));
        command
            .arg(step)
            .arg("--state-dir")
            .arg(self.path("state"))
            .arg("--runtime-dir")
            .arg(self.path("run"))
            .stdin(Stdio::null());
        command
    }

    /// Run a step of the guard binary that ends.
    pub fn step(&self, step: &str) -> ExitStatus {
        Process(self.command(step).spawn().unwrap()).wait()
    }

    /// `panoptikon-guard net`. Returns the exit code and what it printed.
    pub fn net(&self) -> (i32, String) {
        let output = self.command("net").output().unwrap();
        (
            output.status.code().unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    }

    /// What a power cut or a reset does to tmpfs. No process may be left.
    pub fn forget_runtime(&self) {
        for entry in fs::read_dir(self.path("run")).unwrap() {
            fs::remove_file(entry.unwrap().path()).unwrap();
        }
    }

    /// Both steps of a boot with a store that can hang.
    pub fn gated_boot(&self) {
        let mut worker = self.worker("worker::boot");
        worker.stdin(Stdio::null()).stdout(Stdio::null());
        assert!(Process(worker.spawn().unwrap()).wait().success());
    }

    /// The request for a reset and the inode that it is in. Nothing here follows a request:
    /// the tests are the watchdog. Another write would be another inode.
    pub fn reset_request(&self) -> Option<(u64, Value)> {
        let inode = fs::metadata(self.path("run/reset-request")).ok()?.ino();
        Some((inode, self.record("run/reset-request")?))
    }

    /// `panoptikon-guard run`. Returns when it has compared the device with the store.
    pub fn guard(&self) -> Process {
        self.verified(Process(self.command("run").spawn().unwrap()))
    }

    /// `panoptikon-routerd ctl --offline`. Returns the exit code and what it printed.
    pub fn ctl(&self, arguments: &[&str]) -> (i32, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_panoptikon-routerd"))
            .args(["ctl", "--offline", "--state-dir"])
            .arg(self.path("state"))
            .arg("--runtime-dir")
            .arg(self.path("run"))
            .args(arguments)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let text = [output.stdout, output.stderr].concat();
        (
            output.status.code().unwrap(),
            String::from_utf8(text).unwrap(),
        )
    }

    /// The same code over a store that can hang. Returns the first line of its answer and
    /// the rest.
    pub fn gated_ctl(&self, command: &str) -> (String, String) {
        let process = self.start_gated_ctl(command);
        self.answer_of(process)
    }

    pub fn start_gated_ctl(&self, command: &str) -> Process {
        let _ = fs::remove_file(self.path(ANSWER));
        let mut worker = self.worker("worker::ctl");
        worker
            .env(CTL, command)
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        Process(worker.spawn().unwrap())
    }

    /// A process that waits for a child, which writes its PID to the file `follower`.
    pub fn parent(&self) -> Process {
        let mut worker = self.worker("worker::parent");
        worker.stdin(Stdio::null()).stdout(Stdio::null());
        Process(worker.spawn().unwrap())
    }

    /// `panoptikon-routerd` with the guard inside. Its messages go to a file.
    pub fn embedded(&self, messages: &str) -> Process {
        let mut command = Command::new(env!("CARGO_BIN_EXE_panoptikon-routerd"));
        command
            .args(["--core-id", "00000000-0000-4000-8000-000000000001"])
            .args(["--allowed-peer-uid", "1", "--unix-socket"])
            .arg(self.path("socket"))
            .arg("--state-dir")
            .arg(self.path("state"))
            .stdin(Stdio::null())
            .stderr(File::create(self.path(messages)).unwrap());
        Process(command.spawn().unwrap())
    }

    pub fn answer_of(&self, mut process: Process) -> (String, String) {
        assert!(process.wait().success());
        let text = fs::read_to_string(self.path(ANSWER)).unwrap();
        let (first, rest) = text.split_once('\n').unwrap();
        (first.to_owned(), rest.to_owned())
    }

    fn worker(&self, test: &str) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", test, "--ignored", "--nocapture"])
            .env(PLACE, self.directory.path());
        command
    }

    /// The same guard with a store that can hang.
    pub fn gated_guard(&self) -> Process {
        self.verified(self.start_gated_guard())
    }

    pub fn start_gated_guard(&self) -> Process {
        let mut command = self.worker("worker::guard");
        command.stdin(Stdio::null()).stdout(Stdio::null());
        Process(command.spawn().unwrap())
    }

    fn verified(&self, guard: Process) -> Process {
        wait("verified boot", || {
            let boot = fs::read_to_string(self.path("run/boot-ok")).ok()?;
            boot.contains("\"verify\":false").then_some(())
        });
        guard
    }

    pub fn routerd(&self) -> Routerd {
        let mut child = self
            .worker("worker::routerd")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut routerd = Routerd {
            process: Process(child),
            input,
            output,
        };
        assert_eq!(routerd.answer(), "ready");
        routerd
    }

    /// A routerd that has confirmed [`variant`] 1 as generation 1.
    pub fn routerd_with_lkg(&self) -> Routerd {
        let mut routerd = self.routerd();
        assert_eq!(routerd.ask("change 1 300"), "pending");
        // On a busy machine the lock may not come free in time. Nothing has changed then, and
        // the change stays open for longer than `wait` repeats this.
        let answer = wait("answer that is not busy", || {
            Some(routerd.ask("confirm")).filter(|answer| answer != "refused busy")
        });
        assert_eq!(answer, "confirmed");
        assert!(self.runs(1));
        routerd
    }

    fn live(&self) -> Resources {
        self.device.observe().unwrap()
    }

    /// Whether the device runs [`variant`] `n`.
    pub fn runs(&self, n: u64) -> bool {
        self.live() == document(&variant(n)).resources
    }

    /// Wait until the device runs the variant. Returns the time on the clock of the deadline.
    pub fn wait_for(&self, n: u64) -> Duration {
        wait("restored device", || self.runs(n).then(boottime))
    }

    pub fn record(&self, name: &str) -> Option<Value> {
        let text = fs::read_to_string(self.path(name)).ok()?;
        let sealed: Value = serde_json::from_str(&text).unwrap();
        Some(sealed["record"].clone())
    }

    /// Deadline of the open change.
    pub fn deadline(&self) -> Duration {
        let tx = wait("open change", || self.record("state/store/tx.json"));
        Duration::from_millis(tx["deadline_ms"].as_u64().unwrap())
    }

    pub fn is_open(&self) -> bool {
        self.path("state/store/tx.json").exists()
    }

    pub fn is_tainted(&self) -> bool {
        self.path("run/taint").exists()
    }

    /// Generation that one slot names.
    pub fn lkg_in(&self, slot: &str) -> u64 {
        self.record(slot).unwrap()["generation"].as_u64().unwrap()
    }

    /// Generation that the newer slot names.
    pub fn lkg(&self) -> u64 {
        let slots = ["state/store/lkg.a", "state/store/lkg.b"];
        let slots = slots.into_iter().filter_map(|name| self.record(name));
        let newest = slots.max_by_key(|slot| slot["seq"].as_u64()).unwrap();
        newest["generation"].as_u64().unwrap()
    }

    /// State and reason of every decided change, oldest first.
    pub fn decisions(&self) -> Vec<(String, Option<String>)> {
        let journal = fs::read_to_string(self.path("state/store/journal")).unwrap();
        let text = |value: &Value| value.as_str().map(str::to_owned);
        journal
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["record"]["event"].clone())
            .filter(|event| event["type"] == "decided")
            .map(|event| (text(&event["state"]).unwrap(), text(&event["reason"])))
            .collect()
    }

    /// Every file of the store and of the runtime directory that decides something.
    pub fn files(&self) -> Vec<(PathBuf, String)> {
        let store = fs::read_dir(self.path("state/store")).unwrap();
        let mut paths: Vec<PathBuf> = store.map(|entry| entry.unwrap().path()).collect();
        for name in ["taint", "boot-ok", "active", "simulated-device"] {
            paths.push(self.path("run").join(name));
        }
        paths.sort();
        let read = |path: PathBuf| {
            let text = fs::read_to_string(&path).unwrap_or_default();
            (path, text)
        };
        paths.into_iter().map(read).collect()
    }

    pub fn wait_until_closed(&self) {
        wait("closed change", || (!self.is_open()).then_some(()));
    }

    /// Whether some process has the engine lock.
    pub fn is_locked(&self) -> bool {
        let lock = File::open(self.path("run/engine.lock")).unwrap();
        lock.try_lock().is_err()
    }

    /// Whether some process says that it is the guard.
    pub fn has_guard(&self) -> bool {
        let lock = File::open(self.path("run/guard.lock")).unwrap();
        lock.try_lock().is_err()
    }

    /// Let the store work again. Keep the result: it is the writer that a FIFO needs.
    pub fn open_gate(&self) -> File {
        self.open_gate_named("gate")
    }

    pub fn open_gate_named(&self, name: &str) -> File {
        let opened = self.path(&format!("opened-{name}"));
        fs::rename(self.path(name), &opened).unwrap();
        // This does not block, because it is a reader too.
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(opened)
            .unwrap()
    }
}
