//! Running external commands without a shell, with a timeout and a cap on
//! the captured output.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Cut of captured output (stdout + stderr).
pub const OUTPUT_LIMIT: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandResult {
    pub command: Vec<String>,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub output: String,
}

impl CommandResult {
    pub fn success(&self) -> bool {
        self.exit_code == Some(0) && !self.timed_out
    }
}

fn cut(mut s: String, limit: usize) -> String {
    if s.len() > limit {
        let mut c = limit;
        while !s.is_char_boundary(c) {
            c -= 1;
        }
        s.truncate(c);
        s.push_str("\n... (cut)\n");
    }
    s
}

fn reader(mut r: impl Read + Send + 'static, limit: usize) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            match r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    // Keep draining so the child never blocks on a full pipe.
                    if out.len() < limit + 1 {
                        out.extend_from_slice(&buf[..n]);
                    }
                }
            }
        }
        out
    })
}

/// Run `argv` (no shell), kill it after `timeout`. stdout then stderr.
pub fn run(argv: &[String], timeout: Duration) -> CommandResult {
    let mut res = CommandResult {
        command: argv.to_vec(),
        exit_code: None,
        timed_out: false,
        output: String::new(),
    };
    let Some((exe, args)) = argv.split_first() else {
        res.output = "empty command".into();
        return res;
    };
    let mut child = match Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("LC_ALL", "C")
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            res.output = format!("cannot run {exe}: {e}");
            return res;
        }
    };
    let out = reader(child.stdout.take().expect("piped"), OUTPUT_LIMIT);
    let err = reader(child.stderr.take().expect("piped"), OUTPUT_LIMIT);
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if start.elapsed() >= timeout => {
                let _ = child.kill();
                res.timed_out = true;
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break None,
        }
    };
    res.exit_code = status.and_then(|s| s.code());
    let mut text = String::from_utf8_lossy(&out.join().unwrap_or_default()).to_string();
    text.push_str(&String::from_utf8_lossy(&err.join().unwrap_or_default()));
    res.output = cut(text, OUTPUT_LIMIT);
    res
}

/// Convenience: argv from string slices.
pub fn argv(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_binary_is_reported() {
        let r = run(
            &argv(&["/nonexistent/panoptikon-test"]),
            Duration::from_secs(1),
        );
        assert_eq!(r.exit_code, None);
        assert!(r.output.contains("cannot run"));
    }

    #[test]
    fn timeout_kills() {
        if !std::path::Path::new("/bin/sleep").exists() {
            return;
        }
        let r = run(&argv(&["/bin/sleep", "5"]), Duration::from_millis(200));
        assert!(r.timed_out);
        assert!(!r.success());
    }

    #[test]
    fn output_is_cut() {
        let s = cut("x".repeat(OUTPUT_LIMIT + 10), OUTPUT_LIMIT);
        assert!(s.ends_with("(cut)\n"));
    }
}
