//! A device in memory: disk, tmpfs, lock, clocks and processes, with faults to inject.
//!
//! Each process of the simulated device has its own [`SimulatedHost`] handle. The disk
//! has no page cache: what [`Host::replace`] returned `Ok` for is durable, and a power
//! cut in the middle leaves the old content or the new one.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use routerd_protocol::common::Uuid;

use crate::host::{CrashPoint, File, Host, StoreFault, Target};

/// A condition of the disk that stays until it is changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskFault {
    /// Only the reserve is left.
    Full,
    ReadOnly,
    /// Every operation returns an error.
    Unreadable,
    /// No operation returns.
    Hung,
}

/// What a power cut in the middle of a write leaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Landed {
    Old,
    New,
    /// Half of an appended line. A replaced file is never torn, so it stays old.
    Torn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Crash {
    /// The process that reached the point is killed.
    Process,
    Power,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Process {
    Running,
    /// In `D` state. `killed` tells whether a `SIGKILL` waits for it.
    Blocked {
        killed: bool,
    },
    Ended,
}

struct Device {
    target: Target,
    disk: BTreeMap<File, String>,
    tmpfs: BTreeMap<File, String>,
    processes: BTreeMap<u32, (Process, bool)>,
    lock: Option<u32>,
    boot: u64,
    boottime: Duration,
    clock_readable: bool,
    wall_ms: i64,
    powered: bool,
    fault: Option<DiskFault>,
    /// The write that a blocked process is stuck in.
    in_flight: Option<(File, String)>,
    writes: usize,
    /// Reads of persistent files since [`SimulatedHost::watch_reads`].
    reads: usize,
    cut: Option<(usize, Landed)>,
    hang: Option<usize>,
    /// Reads of persistent files until the disk hangs.
    hang_read: Option<usize>,
    /// Reads that still work, and then reads that fail with an error.
    failing_reads: Option<(usize, usize)>,
    /// Files that cannot be read.
    broken: Vec<File>,
    /// A file, the writes of it that still work, and how those after them fail.
    failing_writes: Option<(File, usize, StoreFault)>,
    /// How often a process has given up the lock.
    releases: usize,
    /// How long a read takes that fails with an error.
    error_time: Duration,
    crash: Option<(CrashPoint, Crash)>,
    reached: BTreeSet<CrashPoint>,
}

impl Device {
    fn end(&mut self, pid: u32) {
        if let Some((process, _)) = self.processes.get_mut(&pid) {
            *process = Process::Ended;
        }
        if self.lock == Some(pid) {
            self.lock = None;
        }
    }

    fn power_off(&mut self) {
        self.powered = false;
        let pids: Vec<u32> = self.processes.keys().copied().collect();
        for pid in pids {
            self.end(pid);
        }
        self.tmpfs.clear();
        self.in_flight = None;
    }

    fn is_running(&self, pid: u32) -> bool {
        self.powered && matches!(self.processes.get(&pid), Some((Process::Running, _)))
    }
}

/// Handle of one process. Clones belong to the same process.
#[derive(Clone)]
pub struct SimulatedHost {
    device: Arc<Mutex<Device>>,
    pid: u32,
    /// Reads the disk whatever its condition, as with the disk in another machine.
    inspects: bool,
}

impl SimulatedHost {
    /// A powered device with an empty disk, seen by a process that is not routerd.
    pub fn new(target: Target) -> Self {
        let device = Device {
            target,
            disk: BTreeMap::new(),
            tmpfs: BTreeMap::new(),
            processes: BTreeMap::from([(0, (Process::Running, false))]),
            lock: None,
            boot: 1,
            boottime: Duration::from_secs(20),
            clock_readable: true,
            wall_ms: 1_700_000_000_000,
            powered: true,
            fault: None,
            in_flight: None,
            writes: 0,
            reads: 0,
            cut: None,
            hang: None,
            hang_read: None,
            failing_reads: None,
            broken: Vec::new(),
            failing_writes: None,
            releases: 0,
            error_time: Duration::ZERO,
            crash: None,
            reached: BTreeSet::new(),
        };
        Self {
            device: Arc::new(Mutex::new(device)),
            pid: 0,
            inspects: false,
        }
    }

    fn device(&self) -> MutexGuard<'_, Device> {
        self.device.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start(&self, routerd: bool) -> Self {
        let mut device = self.device();
        let pid = device.processes.keys().last().map_or(0, |last| last + 1);
        device.processes.insert(pid, (Process::Running, routerd));
        Self {
            device: Arc::clone(&self.device),
            pid,
            inspects: false,
        }
    }

    /// Start the guard, the settle step or a tool.
    pub fn start_process(&self) -> Self {
        self.start(false)
    }

    /// A view of the files that no fault and no power cut affects. It cannot write.
    pub fn inspect(&self) -> Self {
        Self {
            inspects: true,
            ..self.clone()
        }
    }

    /// Start routerd, the process that [`Host::kill_routerd`] ends.
    pub fn start_routerd(&self) -> Self {
        self.start(true)
    }

    /// Kill the process of this handle, unless it is in `D` state.
    pub fn kill(&self) {
        let mut device = self.device();
        match device.processes.get_mut(&self.pid) {
            Some((Process::Blocked { killed }, _)) => *killed = true,
            _ => device.end(self.pid),
        }
    }

    pub fn is_running(&self) -> bool {
        self.device().is_running(self.pid)
    }

    /// Whether the process waits in `D` state.
    pub fn is_blocked(&self) -> bool {
        matches!(
            self.device().processes.get(&self.pid),
            Some((Process::Blocked { .. }, _))
        )
    }

    pub fn is_locked(&self) -> bool {
        self.device().lock.is_some()
    }

    pub fn is_powered(&self) -> bool {
        self.device().powered
    }

    pub fn cut_power(&self) {
        self.device().power_off();
    }

    /// Boot after a power cut or a reset. The handle becomes a process of the new boot.
    pub fn power_on(&mut self) {
        let mut device = self.device();
        device.power_off();
        device.processes.clear();
        device.processes.insert(0, (Process::Running, false));
        device.powered = true;
        device.boot += 1;
        device.boottime = Duration::from_secs(5);
        device.clock_readable = true;
        device.cut = None;
        device.hang = None;
        device.hang_read = None;
        device.crash = None;
        drop(device);
        self.pid = 0;
    }

    /// Restart user space only. The kernel, its clock, the boot ID and tmpfs stay.
    pub fn soft_reboot(&mut self) {
        let mut device = self.device();
        let pids: Vec<u32> = device.processes.keys().copied().collect();
        for pid in pids {
            device.end(pid);
        }
        drop(device);
        *self = self.start_process();
    }

    pub fn advance(&self, time: Duration) {
        let mut device = self.device();
        device.boottime += time;
        let ms = i64::try_from(time.as_millis()).unwrap_or(i64::MAX);
        device.wall_ms = device.wall_ms.saturating_add(ms);
    }

    /// Step the wall clock, as NTP or a dead battery does.
    pub fn step_wall_clock(&self, ms: i64) {
        let mut device = self.device();
        device.wall_ms = device.wall_ms.saturating_add(ms);
    }

    pub fn set_clock_readable(&self, readable: bool) {
        self.device().clock_readable = readable;
    }

    /// Change the condition of the disk. To end [`DiskFault::Hung`] use
    /// [`recover`](Self::recover).
    pub fn set_fault(&self, fault: Option<DiskFault>) {
        self.device().fault = fault;
    }

    /// End a hang. The write that was stuck reached the disk or was lost. A process in
    /// `D` state ends, by the `SIGKILL` that waited for it or as if one had.
    pub fn recover(&self, landed: bool) {
        let mut device = self.device();
        device.fault = None;
        if let Some((file, content)) = device.in_flight.take() {
            if landed {
                device.disk.insert(file, content);
            }
        }
        let blocked: Vec<u32> = device
            .processes
            .iter()
            .filter(|(_, (process, _))| matches!(process, Process::Blocked { .. }))
            .map(|(pid, _)| *pid)
            .collect();
        for pid in blocked {
            device.end(pid);
        }
    }

    /// End a process, or the power, right after a point is reached.
    pub fn crash_at(&self, point: CrashPoint, crash: Crash) {
        self.device().crash = Some((point, crash));
    }

    /// Cut the power during the persistent write with this number, counted from now.
    pub fn cut_at_write(&self, number: usize, landed: Landed) {
        let mut device = self.device();
        device.cut = Some((device.writes + number, landed));
    }

    /// Let the disk hang in the persistent write with this number, counted from now.
    pub fn hang_at_write(&self, number: usize) {
        let mut device = self.device();
        device.hang = Some(device.writes + number);
    }

    /// Let the disk hang in the read of a persistent file with this number, counted from now.
    pub fn hang_at_read(&self, number: usize) {
        self.device().hang_read = Some(number);
    }

    /// Let `count` reads of persistent files fail, from the one with this number on, counted
    /// from now.
    pub fn fail_reads(&self, number: usize, count: usize) {
        self.device().failing_reads = Some((number - 1, count));
    }

    /// Whether reads of [`fail_reads`](Self::fail_reads) are left.
    pub fn has_failing_reads(&self) -> bool {
        self.device().failing_reads.is_some()
    }

    /// Let every read of these files fail with an error, until there are others or none.
    pub fn break_files(&self, files: &[File]) {
        self.device().broken = files.to_vec();
    }

    /// Let every write of this file fail after `working` ones, until this is called again. The
    /// rest of the disk works.
    pub fn fail_writes(&self, failing: Option<(File, usize, StoreFault)>) {
        self.device().failing_writes = failing;
    }

    /// How often a process has given up the engine lock so far. The end of one does not count.
    pub fn releases(&self) -> usize {
        self.device().releases
    }

    /// Let this time pass in each read that fails with an error.
    pub fn slow_errors(&self, time: Duration) {
        self.device().error_time = time;
    }

    /// Persistent writes so far.
    pub fn writes(&self) -> usize {
        self.device().writes
    }

    /// Count the reads of persistent files from now on.
    pub fn watch_reads(&self) {
        self.device().reads = 0;
    }

    /// Reads of persistent files since [`watch_reads`](Self::watch_reads).
    pub fn reads(&self) -> usize {
        self.device().reads
    }

    pub fn reached(&self) -> BTreeSet<CrashPoint> {
        self.device().reached.clone()
    }

    /// Damage a file on disk.
    pub fn corrupt(&self, file: File) {
        let mut device = self.device();
        if let Some(content) = device.disk.get_mut(&file) {
            let half = content.len() / 2;
            content.truncate(half);
        }
    }

    /// Set a file on disk, as a person with a shell would.
    pub fn edit(&self, file: File, content: Option<String>) {
        let mut device = self.device();
        match content {
            Some(content) => device.disk.insert(file, content),
            None => device.disk.remove(&file),
        };
    }

    /// Content on disk or tmpfs, whatever the condition of either.
    pub fn peek(&self, file: File) -> Option<String> {
        let device = self.device();
        let from = if file.is_runtime() {
            &device.tmpfs
        } else {
            &device.disk
        };
        from.get(&file).cloned()
    }

    /// Checks before any file operation. `write` is the content a write would leave.
    fn access(&self, file: File, write: Option<Option<&str>>) -> Result<(), StoreFault> {
        if self.inspects {
            return write.map_or(Ok(()), |_| Err(StoreFault::ReadOnly));
        }
        let mut device = self.device();
        if !device.is_running(self.pid) {
            return Err(StoreFault::Dead);
        }
        if file.is_runtime() {
            return write.map_or(Ok(()), |_| Self::check_injected_write(&mut device, file));
        }
        if write.is_some() && device.hang == Some(device.writes + 1) {
            device.hang = None;
            device.fault = Some(DiskFault::Hung);
        }
        let Some(content) = write else {
            device.reads += 1;
            device.hang_read = device.hang_read.map(|left| left.saturating_sub(1));
            if device.hang_read == Some(0) {
                device.hang_read = None;
                device.fault = Some(DiskFault::Hung);
            }
            if device.fault == Some(DiskFault::Hung) {
                self.block(&mut device, None);
                return Err(StoreFault::Hung);
            }
            let fails = match &mut device.failing_reads {
                Some((0, left)) => {
                    *left -= 1;
                    if *left == 0 {
                        device.failing_reads = None;
                    }
                    true
                }
                Some((working, _)) => {
                    *working -= 1;
                    false
                }
                None => false,
            };
            if fails || device.broken.contains(&file) || device.fault == Some(DiskFault::Unreadable)
            {
                let time = device.error_time;
                device.boottime += time;
                return Err(StoreFault::ReadOnly);
            }
            return Ok(());
        };
        match device.fault {
            Some(DiskFault::Hung) => {
                self.block(&mut device, content.map(|c| (file, c.to_owned())));
                return Err(StoreFault::Hung);
            }
            Some(DiskFault::ReadOnly | DiskFault::Unreadable) => return Err(StoreFault::ReadOnly),
            Some(DiskFault::Full)
                if content.is_some()
                    && (file == File::Reserve || device.disk.contains_key(&File::Reserve)) =>
            {
                return Err(StoreFault::Full);
            }
            _ => {}
        }
        Self::check_injected_write(&mut device, file)?;
        device.writes += 1;
        Ok(())
    }

    fn check_injected_write(device: &mut Device, file: File) -> Result<(), StoreFault> {
        if let Some((failing, working, fault)) = &mut device.failing_writes {
            if *failing == file {
                if *working == 0 {
                    return Err(*fault);
                }
                *working -= 1;
            }
        }
        Ok(())
    }

    /// routerd waits for the disk itself. The others give up.
    fn block(&self, device: &mut Device, write: Option<(File, String)>) {
        if let Some((process, true)) = device.processes.get_mut(&self.pid) {
            *process = Process::Blocked { killed: false };
            device.in_flight = write;
        }
    }

    /// What the power cut that is due now leaves, if one is.
    fn cut(&self) -> Option<Landed> {
        let device = self.device();
        device
            .cut
            .filter(|(number, _)| device.writes == *number)
            .map(|(_, landed)| landed)
    }

    fn write(&self, file: File, content: Option<String>) -> Result<(), StoreFault> {
        let cut = if file.is_runtime() { None } else { self.cut() };
        let mut device = self.device();
        if matches!(cut, None | Some(Landed::New)) {
            let to = if file.is_runtime() {
                &mut device.tmpfs
            } else {
                &mut device.disk
            };
            match content {
                Some(content) => to.insert(file, content),
                None => to.remove(&file),
            };
        }
        if cut.is_some() {
            device.power_off();
            return Err(StoreFault::Dead);
        }
        Ok(())
    }
}

impl Host for SimulatedHost {
    fn target(&self) -> Target {
        self.device().target
    }

    fn read(&self, file: File) -> Result<Option<String>, StoreFault> {
        self.access(file, None)?;
        Ok(self.peek(file))
    }

    fn replace(&mut self, file: File, content: &str) -> Result<(), StoreFault> {
        self.access(file, Some(Some(content)))?;
        self.write(file, Some(content.to_owned()))
    }

    fn append(&mut self, file: File, text: &str) -> Result<(), StoreFault> {
        let mut content = self.peek(file).unwrap_or_default();
        let half = content.len() + text.len() / 2;
        content.push_str(text);
        self.access(file, Some(Some(&content)))?;
        if self.cut() == Some(Landed::Torn) {
            content.truncate(half);
            self.device().disk.insert(file, content.clone());
        }
        self.write(file, Some(content))
    }

    fn remove(&mut self, file: File) -> Result<(), StoreFault> {
        if self.peek(file).is_none() {
            return self.access(file, None);
        }
        self.access(file, Some(None))?;
        self.write(file, None)
    }

    fn list(&self) -> Result<Vec<File>, StoreFault> {
        self.access(File::Head, None)?;
        Ok(self.device().disk.keys().copied().collect())
    }

    fn try_lock(&mut self) -> bool {
        let mut device = self.device();
        if !device.is_running(self.pid) || device.lock.is_some_and(|pid| pid != self.pid) {
            return false;
        }
        device.lock = Some(self.pid);
        true
    }

    fn unlock(&mut self) {
        let mut device = self.device();
        if device.lock == Some(self.pid) {
            device.lock = None;
            device.releases += 1;
        }
    }

    fn holds_lock(&self) -> bool {
        let device = self.device();
        device.is_running(self.pid) && device.lock == Some(self.pid)
    }

    fn kill_routerd(&mut self) {
        let mut device = self.device();
        let routerd: Vec<u32> = device
            .processes
            .iter()
            .filter(|(_, (_, routerd))| *routerd)
            .map(|(pid, _)| *pid)
            .collect();
        for pid in routerd {
            match device.processes.get_mut(&pid) {
                Some((Process::Blocked { killed }, _)) => *killed = true,
                _ => device.end(pid),
            }
        }
    }

    fn boot_id(&self) -> Uuid {
        let boot = self.device().boot;
        Uuid::new(format!("00000000-0000-4000-b000-{boot:012x}")).expect("a UUID")
    }

    fn boottime(&self) -> Option<Duration> {
        let device = self.device();
        device.clock_readable.then_some(device.boottime)
    }

    fn wall_clock(&self) -> Option<i64> {
        Some(self.device().wall_ms)
    }

    fn reached(&mut self, point: CrashPoint) -> Result<(), StoreFault> {
        let mut device = self.device();
        if !device.is_running(self.pid) {
            return Err(StoreFault::Dead);
        }
        device.reached.insert(point);
        match device.crash {
            Some((at, crash)) if at == point => {
                device.crash = None;
                match crash {
                    Crash::Process => device.end(self.pid),
                    Crash::Power => device.power_off(),
                }
                Err(StoreFault::Dead)
            }
            _ => Ok(()),
        }
    }
}
