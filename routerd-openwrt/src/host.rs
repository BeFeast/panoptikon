//! The router this process runs on.
//!
//! The way to run a program is the one of `routerd-linux`. It is a copy, because Edge and
//! the x86-64 Gateway are separate builds.

use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::system::{OpenWrtHost, ProbeError, ReadCommand, SystemFile, Tool};

/// Longest time for one command.
const TIMEOUT: Duration = Duration::from_secs(5);
/// Output of a command. More is refused, not cut. The smallest target has 128 MiB of RAM.
const MAX_OUTPUT: usize = 1024 * 1024;
const MAX_FILE: usize = 64 * 1024;
const POLL: Duration = Duration::from_millis(2);

/// Reads the host this process runs on, with the rights it has.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalHost;

fn is_program(path: &str) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Everything up to `limit`, and an error for one byte more.
fn read_all(source: impl Read, limit: usize, name: &'static str) -> Result<String, ProbeError> {
    let mut bytes = Vec::new();
    source
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| ProbeError::Io(name, e.kind()))?;
    if bytes.len() > limit {
        return Err(ProbeError::TooLarge(name));
    }
    String::from_utf8(bytes).map_err(|_| ProbeError::Malformed(name, "not UTF-8"))
}

/// Output and exit code, `None` for a signal. The child is gone when this returns.
fn capture(
    path: &Path,
    args: &[&str],
    name: &'static str,
    timeout: Duration,
    limit: usize,
) -> Result<(String, Option<i32>), ProbeError> {
    let deadline = Instant::now() + timeout;
    let mut child = Command::new(path)
        .args(args)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| ProbeError::Io(name, e.kind()))?;
    let result = collect(&mut child, name, deadline, limit);
    if result.is_err() {
        // It may have ended by itself. `wait` works in both cases.
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn collect(
    child: &mut Child,
    name: &'static str,
    deadline: Instant,
    limit: usize,
) -> Result<(String, Option<i32>), ProbeError> {
    let stdout = child
        .stdout
        .take()
        .ok_or(ProbeError::Io(name, ErrorKind::BrokenPipe))?;
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        // Nobody listens after a timeout.
        let _ = sender.send(read_all(stdout, limit, name));
    });
    let output = receiver
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| ProbeError::Timeout(name))??;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok((output, status.code())),
            Ok(None) if Instant::now() >= deadline => return Err(ProbeError::Timeout(name)),
            Ok(None) => thread::sleep(POLL),
            Err(e) => return Err(ProbeError::Io(name, e.kind())),
        }
    }
}

impl OpenWrtHost for LocalHost {
    fn installed(&self, tool: Tool) -> bool {
        is_program(tool.path())
    }

    fn run(&self, command: ReadCommand) -> Result<String, ProbeError> {
        let name = command.tool().name();
        if !self.installed(command.tool()) {
            return Err(ProbeError::Missing(name));
        }
        let path = Path::new(command.tool().path());
        let (output, code) = capture(path, command.args(), name, TIMEOUT, MAX_OUTPUT)?;
        match code {
            Some(0) => Ok(output),
            _ => Err(ProbeError::Failed(name, code)),
        }
    }

    fn read(&self, file: SystemFile) -> Result<String, ProbeError> {
        let path = file.path();
        let source = File::open(path).map_err(|e| match e.kind() {
            ErrorKind::NotFound => ProbeError::Missing(path),
            kind => ProbeError::Io(path, kind),
        })?;
        read_all(source, MAX_FILE, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn try_capture(
        path: &str,
        args: &[&str],
        timeout: Duration,
        limit: usize,
    ) -> Result<(String, Option<i32>), ProbeError> {
        capture(Path::new(path), args, "test", timeout, limit)
    }

    #[test]
    fn a_child_gets_its_arguments_literally_and_no_environment() {
        let (output, code) = try_capture("/bin/echo", &["$(id); `id`"], TIMEOUT, 100).unwrap();
        assert_eq!((output.as_str(), code), ("$(id); `id`\n", Some(0)));
        let (output, _) = try_capture("/usr/bin/env", &[], TIMEOUT, 100).unwrap();
        assert_eq!(output, "");
    }

    #[test]
    fn a_child_that_hangs_or_floods_is_stopped() {
        let started = Instant::now();
        let hangs = try_capture("/bin/sleep", &["60"], Duration::from_millis(50), 100);
        assert_eq!(hangs, Err(ProbeError::Timeout("test")));
        let floods = try_capture("/bin/cat", &["/dev/zero"], TIMEOUT, 1000);
        assert_eq!(floods, Err(ProbeError::TooLarge("test")));
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn failures_have_their_reason() {
        assert_eq!(
            try_capture("/bin/false", &[], TIMEOUT, 100).unwrap().1,
            Some(1)
        );
        assert_eq!(
            try_capture("/nonexistent/tool", &[], TIMEOUT, 100),
            Err(ProbeError::Io("test", ErrorKind::NotFound))
        );
        assert_eq!(
            read_all(&b"\xff"[..], 10, "test"),
            Err(ProbeError::Malformed("test", "not UTF-8"))
        );
        assert_eq!(read_all(&b"1234"[..], 4, "test").unwrap(), "1234");
    }
}
