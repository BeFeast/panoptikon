//! The real host.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::system::{ProbeError, ReadCommand, SystemFile, SystemProbe, Tool};

/// Longest time for one command.
const TIMEOUT: Duration = Duration::from_secs(5);
/// Output of a command. A full IPv4 table does not fit, and is refused, not cut.
const MAX_OUTPUT: usize = 16 * 1024 * 1024;
const MAX_FILE: usize = 64 * 1024;
const POLL: Duration = Duration::from_millis(2);

/// Reads the host this process runs on, with the rights it has.
#[derive(Debug, Clone, Copy, Default)]
pub struct HostProbe {
    /// For all commands together. Each one has [`TIMEOUT`] on top.
    deadline: Option<Instant>,
}

impl HostProbe {
    /// A probe whose commands are all over at this time. One that would start later is a
    /// [`ProbeError::Timeout`].
    pub fn until(deadline: Instant) -> Self {
        Self {
            deadline: Some(deadline),
        }
    }

    fn time_left(&self, deadline: Option<Instant>) -> Duration {
        let now = Instant::now();
        self.deadline
            .into_iter()
            .chain(deadline)
            .map(|deadline| deadline.saturating_duration_since(now))
            .fold(TIMEOUT, Duration::min)
    }

    fn run_read(
        &self,
        command: ReadCommand,
        deadline: Option<Instant>,
    ) -> Result<String, ProbeError> {
        let name = command.tool().name();
        let path = find(command.tool()).ok_or(ProbeError::Missing(name))?;
        let time = self.time_left(deadline);
        if time.is_zero() {
            return Err(ProbeError::Timeout(name));
        }
        let (output, code) = capture(
            Path::new(path),
            command.args(),
            Stream::Output,
            name,
            time,
            MAX_OUTPUT,
        )?;
        match code {
            Some(0) => Ok(output),
            Some(_) if command.accepts_failure() => Ok(output),
            _ => Err(ProbeError::Failed(name, code)),
        }
    }
}

pub(crate) fn find(tool: Tool) -> Option<&'static str> {
    tool.paths().iter().copied().find(|path| {
        fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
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

/// What a program writes to. The other one is thrown away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stream {
    Output,
    Error,
}

/// Text of the stream and exit code, `None` for a signal. The child is gone when this returns.
pub(crate) fn capture(
    path: &Path,
    args: &[impl AsRef<OsStr>],
    stream: Stream,
    name: &'static str,
    timeout: Duration,
    limit: usize,
) -> Result<(String, Option<i32>), ProbeError> {
    let deadline = Instant::now() + timeout;
    let pipe = |wanted| {
        if stream == wanted {
            Stdio::piped()
        } else {
            Stdio::null()
        }
    };
    let mut child = Command::new(path)
        .args(args)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(pipe(Stream::Output))
        .stderr(pipe(Stream::Error))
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
    let source: Box<dyn Read + Send> = match (child.stdout.take(), child.stderr.take()) {
        (Some(output), None) => Box::new(output),
        (None, Some(errors)) => Box::new(errors),
        _ => return Err(ProbeError::Io(name, ErrorKind::BrokenPipe)),
    };
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        // Nobody listens after a timeout.
        let _ = sender.send(read_all(source, limit, name));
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

impl SystemProbe for HostProbe {
    fn location(&self, tool: Tool) -> Option<&'static str> {
        find(tool)
    }

    fn run(&self, command: ReadCommand) -> Result<String, ProbeError> {
        self.run_read(command, None)
    }

    fn run_until(&self, command: ReadCommand, deadline: Instant) -> Result<String, ProbeError> {
        self.run_read(command, Some(deadline))
    }

    fn read(&self, file: SystemFile) -> Result<String, ProbeError> {
        let path = file.path();
        let source = File::open(path).map_err(|e| match e.kind() {
            ErrorKind::NotFound => ProbeError::Missing(path),
            kind => ProbeError::Io(path, kind),
        })?;
        read_all(source, MAX_FILE, path)
    }

    fn conntrack_clock(&self) -> Option<(u64, u64)> {
        use rustix::time::{clock_gettime, ClockId};

        let nanos = |clock| {
            let time = clock_gettime(clock);
            let seconds = u64::try_from(time.tv_sec).ok()?;
            let nanos = u64::try_from(time.tv_nsec).ok()?;
            seconds.checked_mul(1_000_000_000)?.checked_add(nanos)
        };
        let boot = nanos(ClockId::Boottime)?;
        Some((nanos(ClockId::Realtime)?, boot))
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
        capture(
            Path::new(path),
            args,
            Stream::Output,
            "test",
            timeout,
            limit,
        )
    }

    #[test]
    fn only_the_wanted_stream_is_read() {
        let script = ["-c", "echo out; echo error >&2; exit 3"];
        for (stream, text) in [(Stream::Output, "out\n"), (Stream::Error, "error\n")] {
            let found = capture(Path::new("/bin/sh"), &script, stream, "test", TIMEOUT, 100);
            assert_eq!(found, Ok((text.to_owned(), Some(3))));
        }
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
    fn a_deadline_holds_for_all_commands_together() {
        assert_eq!(HostProbe::default().time_left(None), TIMEOUT);
        let far = HostProbe::until(Instant::now() + 2 * TIMEOUT);
        assert_eq!(far.time_left(None), TIMEOUT);
        let near = HostProbe::until(Instant::now() + Duration::from_secs(1));
        assert!(near.time_left(None) <= Duration::from_secs(1));
        assert!(far.time_left(Some(Instant::now())).is_zero());
        let over = HostProbe::until(Instant::now());
        for command in ReadCommand::ALL {
            let name = command.tool().name();
            let expected = if over.installed(command.tool()) {
                ProbeError::Timeout(name)
            } else {
                ProbeError::Missing(name)
            };
            assert_eq!(over.run(command), Err(expected));
            assert_eq!(far.run_until(command, Instant::now()), over.run(command));
        }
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
