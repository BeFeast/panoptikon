//! Finding and killing the routerd of this device, and nothing else.
//!
//! A PID alone does not name a process: the kernel gives it to another one later. routerd
//! therefore records its PID together with the time it started, and a signal goes to a
//! pidfd that was compared with both.
//!
//! The children of routerd go too: every descendant, and every process in its process
//! group. A process that has left the group **and** has lost its parent is not found. On
//! x86 the control group of the unit has it, and systemd ends that after routerd.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;

use rustix::process::{
    getpgrp, getpid, kill_process_group, pidfd_open, pidfd_send_signal, setpgid, Pid, PidfdFlags,
    Signal,
};

/// How often the process table is read to find children that were just made.
const ROUNDS: usize = 20;

/// One process, now and after its PID has been given to another one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    pid: i32,
    /// Clock ticks from the boot to the start of the process.
    start: u64,
}

#[derive(Debug, Clone, Copy)]
struct Stat {
    ended: bool,
    parent: i32,
    group: i32,
    start: u64,
}

fn parse(stat: &str) -> Option<Stat> {
    // The name of the program is in parentheses and can have any character.
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    Some(Stat {
        ended: matches!(*fields.first()?, "Z" | "X"),
        parent: fields.get(1)?.parse().ok()?,
        group: fields.get(2)?.parse().ok()?,
        start: fields.get(19)?.parse().ok()?,
    })
}

/// Whether there is no such process, or it ended while it was read.
fn is_missing(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
        || error.raw_os_error() == Some(rustix::io::Errno::SRCH.raw_os_error())
}

fn stat(pid: i32) -> Option<Stat> {
    let bytes = fs::read(format!("/proc/{pid}/stat")).ok()?;
    parse(&String::from_utf8_lossy(&bytes))
}

/// Every process but this one.
fn processes() -> Vec<(i32, Stat)> {
    let own = getpid().as_raw_pid();
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|pid| *pid != own)
        .filter_map(|pid| Some((pid, stat(pid)?)))
        .collect()
}

impl Identity {
    /// This process.
    pub fn own() -> io::Result<Self> {
        let pid = getpid().as_raw_pid();
        let found = stat(pid).ok_or_else(|| io::Error::other("cannot read /proc/self/stat"))?;
        Ok(Self {
            pid,
            start: found.start,
        })
    }

    pub fn to_text(self) -> String {
        format!("{} {}\n", self.pid, self.start)
    }

    pub fn from_text(text: &str) -> Option<Self> {
        let (pid, start) = text.trim_end().split_once(' ')?;
        let pid = pid.parse().ok().filter(|pid| *pid > 1)?;
        let start = start.parse().ok()?;
        Some(Self { pid, start })
    }

    fn stat(self) -> Option<Stat> {
        stat(self.pid).filter(|found| found.start == self.start)
    }

    /// Whether the process exists and has not ended.
    pub fn is_running(self) -> bool {
        self.stat().is_some_and(|found| !found.ended)
    }

    /// The same for somebody who must not take an error for the end of the process. `proc` is
    /// `/proc`.
    pub fn is_running_in(self, proc: &Path) -> io::Result<bool> {
        let bytes = match fs::read(proc.join(format!("{}/stat", self.pid))) {
            Ok(bytes) => bytes,
            Err(error) if is_missing(&error) => {
                // Not if there is no process table at all.
                fs::read(proc.join("self/stat"))?;
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        let found = parse(&String::from_utf8_lossy(&bytes))
            .ok_or_else(|| io::Error::other("the state of the process cannot be read"))?;
        Ok(found.start == self.start && !found.ended)
    }

    /// A handle that never means another process.
    fn open(self) -> Option<OwnedFd> {
        let handle = pidfd_open(Pid::from_raw(self.pid)?, PidfdFlags::empty()).ok()?;
        // The PID had this start time after the handle was made. If the handle were for an
        // earlier process with the PID, that one would have ended before this one started,
        // and `self` was recorded by a process that was running.
        self.stat().map(|_| handle)
    }

    /// `SIGKILL` for the process, its descendants and its process group. Returns the number
    /// of processes that were found.
    ///
    /// They are stopped first, so that none makes a child while the others are looked for.
    /// A process in `D` state keeps both signals until its system call returns.
    pub fn kill_tree(self) -> usize {
        let Some(handle) = self.open() else {
            return self.kill_orphans();
        };
        let _ = pidfd_send_signal(&handle, Signal::STOP);
        let leads = self.stat().is_some_and(|found| found.group == self.pid);
        let mut found = BTreeMap::from([(self.pid, handle)]);
        for _ in 0..ROUNDS {
            let new: Vec<_> = processes()
                .into_iter()
                .filter(|(pid, stat)| {
                    !found.contains_key(pid)
                        && !stat.ended
                        && (found.contains_key(&stat.parent) || (leads && stat.group == self.pid))
                })
                .filter_map(|(pid, stat)| {
                    let start = stat.start;
                    Some((pid, Self { pid, start }.open()?))
                })
                .collect();
            if new.is_empty() {
                break;
            }
            for (pid, handle) in new {
                let _ = pidfd_send_signal(&handle, Signal::STOP);
                found.insert(pid, handle);
            }
        }
        // As long as routerd exists, also as a zombie, the number of the group is its own. If
        // something else has ended it by now, the handles below are all that is safe.
        let leads = leads && self.stat().is_some_and(|found| found.group == self.pid);
        if leads && getpgrp().as_raw_pid() != self.pid {
            if let Some(group) = Pid::from_raw(self.pid) {
                let _ = kill_process_group(group, Signal::KILL);
            }
        }
        for handle in found.values() {
            let _ = pidfd_send_signal(handle, Signal::KILL);
        }
        found.len()
    }

    /// After the process has ended: `SIGKILL` for what is left of its process group. Such a
    /// child could still finish a step of an apply that is being reverted.
    pub fn kill_orphans(self) -> usize {
        if self.is_running() || stat(self.pid).is_some_and(|found| found.start != self.start) {
            // The number belongs to a running process, and so does the group.
            return 0;
        }
        processes()
            .into_iter()
            .filter(|(pid, stat)| {
                *pid != self.pid
                    && !stat.ended
                    && stat.group == self.pid
                    && stat.start >= self.start
            })
            .filter_map(|(pid, stat)| {
                let start = stat.start;
                pidfd_send_signal(Self { pid, start }.open()?, Signal::KILL).ok()
            })
            .count()
    }
}

/// Give this process a process group of its own, which its children inherit.
pub fn lead_group() -> io::Result<()> {
    if getpgrp() == getpid() {
        return Ok(());
    }
    Ok(setpgid(None, None)?)
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn an_error_is_not_the_end_of_a_process() {
        let place = tempfile::tempdir().unwrap();
        let proc = place.path();
        let own = Identity::own().unwrap();
        assert!(own.is_running_in(Path::new("/proc")).unwrap());
        assert!(own.is_running_in(proc).is_err(), "no process table");
        fs::create_dir(proc.join("self")).unwrap();
        let stat = fs::read_to_string("/proc/self/stat").unwrap();
        fs::write(proc.join("self/stat"), &stat).unwrap();
        assert!(!own.is_running_in(proc).unwrap(), "no such process");
        let process = proc.join(own.pid.to_string());
        fs::create_dir(&process).unwrap();
        fs::write(process.join("stat"), &stat).unwrap();
        assert!(own.is_running_in(proc).unwrap());
        let later = Identity {
            start: own.start + 1,
            ..own
        };
        assert!(!later.is_running_in(proc).unwrap(), "the PID was reused");
        fs::write(process.join("stat"), "1 (x").unwrap();
        assert!(own.is_running_in(proc).is_err(), "damaged");
        fs::remove_file(process.join("stat")).unwrap();
        fs::create_dir(process.join("stat")).unwrap();
        assert!(own.is_running_in(proc).is_err(), "not readable");
    }

    fn identity(pid: i32) -> Identity {
        let start = stat(pid).unwrap().start;
        Identity { pid, start }
    }

    fn of(child: &Child) -> Identity {
        identity(Pid::from_child(child).as_raw_pid())
    }

    fn wait(what: &str, mut done: impl FnMut() -> bool) {
        let begin = Instant::now();
        while !done() {
            assert!(begin.elapsed() < Duration::from_secs(30), "{what}");
            sleep(Duration::from_millis(2));
        }
    }

    /// A shell that leads a group, with one child in it.
    fn family() -> (Child, Identity, Identity) {
        let parent = Command::new("/bin/sh")
            .args(["-c", "sleep 600 & wait"])
            .process_group(0)
            .spawn()
            .unwrap();
        let root = of(&parent);
        let mut child = None;
        wait("the child starts", || {
            child = processes().into_iter().find(|(_, s)| s.parent == root.pid);
            child.is_some()
        });
        let child = identity(child.unwrap().0);
        (parent, root, child)
    }

    #[test]
    fn a_program_name_does_not_confuse_the_parser() {
        let rest = "R 7 8 9 0 -1 4194304 1 0 0 0 0 0 0 0 20 0 1 0 12345 0 0";
        let found = parse(&format!("42 (a) b) Z 1 2) {rest}")).unwrap();
        assert_eq!((found.parent, found.group, found.start), (7, 8, 12345));
        assert!(!found.ended);
        assert!(parse("42 (x) R 1").is_none());
    }

    #[test]
    fn an_identity_survives_its_text_and_bad_text_is_none() {
        let own = Identity::own().unwrap();
        assert!(own.is_running());
        assert_eq!(Identity::from_text(&own.to_text()), Some(own));
        for bad in ["", "1 5", "0 5", "-7 5", "12", "12 x"] {
            assert_eq!(Identity::from_text(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_reused_pid_is_never_signalled() {
        let (mut parent, root, child) = family();
        let earlier = Identity {
            start: root.start - 1,
            ..root
        };
        assert!(!earlier.is_running());
        assert_eq!(earlier.kill_tree(), 0);
        sleep(Duration::from_millis(50));
        assert!(root.is_running() && child.is_running());

        assert_eq!(root.kill_tree(), 2);
        assert!(!parent.wait().unwrap().success());
        wait("the child ends", || !child.is_running());
    }

    #[test]
    fn a_child_in_another_group_is_found_by_its_parent() {
        let mut parent = Command::new("/bin/sh")
            .args(["-c", "setsid sleep 600 & wait"])
            .process_group(0)
            .spawn()
            .unwrap();
        let root = of(&parent);
        let mut child = None;
        wait("the child leaves the group", || {
            child = processes()
                .into_iter()
                .find(|(_, s)| s.parent == root.pid && s.group != root.pid);
            child.is_some()
        });
        let child = identity(child.unwrap().0);
        assert_eq!(root.kill_tree(), 2);
        parent.wait().unwrap();
        wait("the child ends", || !child.is_running());
    }

    #[test]
    fn orphans_of_a_dead_process_are_killed() {
        let (mut parent, root, child) = family();
        assert_eq!(root.kill_orphans(), 0, "their parent is there");
        parent.kill().unwrap();
        parent.wait().unwrap();
        assert!(child.is_running());
        assert_eq!(root.kill_orphans(), 1);
        wait("the orphan ends", || !child.is_running());
    }
}
