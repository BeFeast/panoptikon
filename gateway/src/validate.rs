//! Check a rendered tree with the real daemons' own config checkers, when
//! they are installed: `unbound-checkconf`, `nft -c`, `dnsmasq --test`,
//! `sh -n`. A checker that is missing (or lacks privileges) is reported as
//! skipped, never as passed. PARTIAL means the checker ran but could not do
//! all of its work (nft without CAP_NET_ADMIN: the ruleset was parsed and
//! evaluated in userspace, the kernel did not see it).

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::import::sha256_hex;
use crate::render::TRUST_ANCHOR;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Pass,
    /// Ran with a reduced scope; the reason says what was not checked.
    Partial(String),
    Fail(String),
    SkippedMissingTool(String),
    SkippedNoPrivilege(String),
    NotApplicable,
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub name: &'static str,
    pub status: Status,
}

impl Outcome {
    pub fn line(&self) -> String {
        match &self.status {
            Status::Pass => format!("PASS     {}", self.name),
            Status::Partial(why) => format!("PARTIAL  {}: {why}", self.name),
            Status::Fail(e) => format!("FAIL     {}\n{}", self.name, indent(e)),
            Status::SkippedMissingTool(t) => {
                format!("SKIPPED  {}: `{t}` is not installed", self.name)
            }
            Status::SkippedNoPrivilege(why) => format!("SKIPPED  {}: {why}", self.name),
            Status::NotApplicable => format!("N/A      {}: file not rendered", self.name),
        }
    }
}

fn indent(s: &str) -> String {
    s.lines()
        .map(|l| format!("         {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub const VALIDATORS: &[&str] = &["manifest", "sh", "unbound", "nftables", "dnsmasq"];

/// Find an executable in PATH or the usual sbin directories.
pub fn find_tool(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    for d in ["/usr/local/sbin", "/usr/sbin", "/sbin"] {
        dirs.push(PathBuf::from(d));
    }
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

fn run(cmd: &mut Command) -> Result<(bool, String)> {
    let out = cmd.output().with_context(|| format!("running {cmd:?}"))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok((out.status.success(), text.trim().to_string()))
}

/// A private scratch directory under $TMPDIR, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        // pid + time is unique per run; the counter covers a name that exists anyway.
        for attempt in 0..100 {
            let p = std::env::temp_dir().join(format!(
                "panoptikon-gw-validate-{}-{nanos}-{attempt}",
                std::process::id()
            ));
            match std::fs::create_dir(&p) {
                Ok(()) => return Ok(Scratch(p)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e).with_context(|| format!("creating {}", p.display())),
            }
        }
        anyhow::bail!(
            "could not create a scratch directory in {}",
            std::env::temp_dir().display()
        )
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn validate(rendered: &Path) -> Result<Vec<Outcome>> {
    Ok(vec![
        Outcome {
            name: "manifest",
            status: manifest(rendered)?,
        },
        Outcome {
            name: "sh",
            status: shell_scripts(rendered)?,
        },
        Outcome {
            name: "unbound",
            status: unbound(rendered)?,
        },
        Outcome {
            name: "nftables",
            status: nftables(rendered)?,
        },
        Outcome {
            name: "dnsmasq",
            status: dnsmasq(rendered)?,
        },
    ])
}

/// Every file listed with the right hash, and nothing unlisted.
fn manifest(root: &Path) -> Result<Status> {
    let path = root.join("MANIFEST.json");
    let raw = match std::fs::read(&path) {
        Ok(r) => r,
        Err(e) => return Ok(Status::Fail(format!("{}: {e}", path.display()))),
    };
    let v: Value = match serde_json::from_slice(&raw) {
        Ok(v) => v,
        Err(e) => return Ok(Status::Fail(format!("MANIFEST.json: {e}"))),
    };
    let mut problems = Vec::new();
    let mut listed = std::collections::BTreeSet::new();
    for f in v["files"].as_array().into_iter().flatten() {
        let rel = f["path"].as_str().unwrap_or_default().to_string();
        let want = f["sha256"].as_str().unwrap_or_default();
        match std::fs::read(root.join(&rel)) {
            Ok(bytes) if sha256_hex(&bytes) == want => {}
            Ok(_) => problems.push(format!("{rel}: sha256 mismatch")),
            Err(e) => problems.push(format!("{rel}: {e}")),
        }
        listed.insert(rel);
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir)? {
            let p = e?.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                let rel = p
                    .strip_prefix(root)
                    .expect("below root")
                    .to_string_lossy()
                    .replace('\\', "/");
                if rel != "MANIFEST.json" && !listed.contains(&rel) {
                    problems.push(format!("{rel}: not listed in MANIFEST.json"));
                }
            }
        }
    }
    Ok(if problems.is_empty() {
        Status::Pass
    } else {
        Status::Fail(problems.join("\n"))
    })
}

fn shell_scripts(root: &Path) -> Result<Status> {
    let scripts = [
        "usr/local/lib/panoptikon-gw/dhcp-event",
        "usr/local/lib/panoptikon-gw/ddns-update",
        "usr/local/lib/panoptikon-gw/wan-monitor",
        "usr/local/lib/panoptikon-gw/lan-monitor",
        "etc/ppp/ip-up.d/50-ddns",
    ];
    let present: Vec<PathBuf> = scripts
        .iter()
        .map(|s| root.join(s))
        .filter(|p| p.is_file())
        .collect();
    if present.is_empty() {
        return Ok(Status::NotApplicable);
    }
    let Some(sh) = find_tool("sh") else {
        return Ok(Status::SkippedMissingTool("sh".into()));
    };
    let mut fails = Vec::new();
    for p in present {
        let (ok, out) = run(Command::new(&sh).arg("-n").arg(&p))?;
        if !ok {
            fails.push(format!("{}: {out}", p.display()));
        }
    }
    Ok(if fails.is_empty() {
        Status::Pass
    } else {
        Status::Fail(fails.join("\n"))
    })
}

/// Public DS record of the DNSSEC root KSK-2017 (IANA root-anchors).
const ROOT_DS: &str =
    ". IN DS 20326 8 2 E06D44B80B8F1D39A95C0B0D7C65D08458E880409BBC683457104237C7F8EC8D\n";

/// Directories the stock Debian AppArmor profile of unbound can read.
const UNBOUND_READABLE: &[&str] = &["/etc/unbound/", "/var/lib/unbound/"];

/// `d PATH ...` entries of the rendered tmpfiles.d files.
fn tmpfiles_dirs(root: &Path) -> Vec<String> {
    let mut dirs = Vec::new();
    let Ok(entries) = std::fs::read_dir(root.join("etc/tmpfiles.d")) else {
        return dirs;
    };
    for e in entries.flatten() {
        let Ok(text) = std::fs::read_to_string(e.path()) else {
            continue;
        };
        for line in text.lines() {
            let mut f = line.split_whitespace();
            if matches!(f.next(), Some("d") | Some("D")) {
                if let Some(p) = f.next() {
                    dirs.push(p.trim_end_matches('/').to_string());
                }
            }
        }
    }
    dirs
}

/// Static checks of unbound's include paths, independent of the host:
/// every included file must be readable under the AppArmor profile and its
/// directory must exist before unbound starts (rendered, shipped by the
/// package, or created by a rendered tmpfiles.d entry).
fn unbound_include_problems(root: &Path, conf: &str) -> Vec<String> {
    let tmp_dirs = tmpfiles_dirs(root);
    let mut problems = Vec::new();
    for line in conf.lines() {
        let l = line.trim();
        let Some(rest) = l
            .strip_prefix("include-toplevel:")
            .or_else(|| l.strip_prefix("include:"))
        else {
            continue;
        };
        let path = rest.trim().trim_matches('"');
        let Some((dir, name)) = path.rsplit_once('/') else {
            problems.push(format!("include {path:?} is not an absolute path"));
            continue;
        };
        if !UNBOUND_READABLE.iter().any(|p| path.starts_with(p)) {
            problems.push(format!(
                "include {path}: outside {} (the stock AppArmor profile of unbound denies it; unbound would not start)",
                UNBOUND_READABLE.join(", ")
            ));
        }
        let rel = dir.trim_start_matches('/');
        let dir_exists = root.join(rel).is_dir()
            || dir == "/var/lib/unbound"
            || dir == "/etc/unbound"
            || dir == "/etc/unbound/unbound.conf.d"
            || tmp_dirs.iter().any(|d| d == dir);
        if !dir_exists {
            problems.push(format!(
                "include {path}: directory {dir} is neither rendered, shipped by the unbound package, nor created by a rendered tmpfiles.d entry (unbound fails on a missing directory)"
            ));
        }
        let globbed = name.contains(['*', '?', '[']);
        if !globbed && !root.join(path.trim_start_matches('/')).is_file() {
            problems.push(format!("include {path}: file is not rendered"));
        }
    }
    problems
}

fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let to = dst.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_tree(&e.path(), &to)?;
        } else {
            std::fs::copy(e.path(), &to)?;
        }
    }
    Ok(())
}

fn unbound(root: &Path) -> Result<Status> {
    let main = root.join("etc/unbound/unbound.conf.d/panoptikon.conf");
    if !main.is_file() {
        return Ok(Status::NotApplicable);
    }
    let conf = std::fs::read_to_string(&main)?;
    let problems = unbound_include_problems(root, &conf);
    if !problems.is_empty() {
        return Ok(Status::Fail(problems.join("\n")));
    }
    let Some(tool) = find_tool("unbound-checkconf") else {
        return Ok(Status::SkippedMissingTool("unbound-checkconf".into()));
    };
    // The scratch dir is a fake root holding only what exists on a fresh host
    // before unbound starts: the rendered /etc/unbound tree, the package's
    // /var/lib/unbound (with a trust anchor) and the directories of the
    // rendered tmpfiles.d entries. Nothing else is created, so an include of
    // a directory nobody creates fails here as it would on the host.
    let scratch = Scratch::new()?;
    let dir = &scratch.0;
    let dir_s = dir.to_string_lossy();
    copy_tree(&root.join("etc/unbound"), &dir.join("etc/unbound"))?;
    std::fs::create_dir_all(dir.join("var/lib/unbound"))?;
    for d in tmpfiles_dirs(root) {
        if UNBOUND_READABLE
            .iter()
            .any(|p| format!("{d}/").starts_with(p))
        {
            std::fs::create_dir_all(dir.join(d.trim_start_matches('/')))?;
        }
    }
    std::fs::write(dir.join(TRUST_ANCHOR.trim_start_matches('/')), ROOT_DS)?;
    let rewritten = conf
        .replace("\"/etc/unbound/", &format!("\"{dir_s}/etc/unbound/"))
        .replace(
            "\"/var/lib/unbound/",
            &format!("\"{dir_s}/var/lib/unbound/"),
        );
    let conf_path = dir.join("etc/unbound/unbound.conf.d/panoptikon.conf");
    std::fs::write(&conf_path, rewritten)?;
    let wrapper = format!(
        "server:\n\tchroot: \"\"\n\tusername: \"\"\n\tdirectory: \"{dir_s}\"\n\tpidfile: \"\"\n\tuse-syslog: no\ninclude-toplevel: \"{}\"\n",
        conf_path.display()
    );
    let wrapper_path = dir.join("unbound.conf");
    std::fs::write(&wrapper_path, wrapper)?;
    let (ok, out) = run(Command::new(tool).arg(&wrapper_path))?;
    Ok(if ok {
        Status::Pass
    } else {
        Status::Fail(out.replace(dir_s.as_ref(), "<rendered>"))
    })
}

fn nftables(root: &Path) -> Result<Status> {
    let file = root.join("etc/nftables.conf");
    if !file.is_file() {
        return Ok(Status::NotApplicable);
    }
    let Some(nft) = find_tool("nft") else {
        return Ok(Status::SkippedMissingTool("nft".into()));
    };
    let (ok, out) = run(Command::new(&nft).arg("-c").arg("-f").arg(&file))?;
    if ok {
        return Ok(Status::Pass);
    }
    // Without CAP_NET_ADMIN nft still parses and evaluates the whole ruleset
    // and reports those errors; only the final netlink check is refused.
    if !only_permission_errors(&out) {
        return Ok(Status::Fail(out));
    }
    // Retry in a private user + network namespace for the full check.
    if let Some(unshare) = find_tool("unshare") {
        let (ok2, out2) = run(Command::new(unshare)
            .arg("-rn")
            .arg(&nft)
            .arg("-c")
            .arg("-f")
            .arg(&file))?;
        if ok2 {
            return Ok(Status::Pass);
        }
        if !only_permission_errors(&out2) && !out2.contains("unshare failed") {
            return Ok(Status::Fail(out2));
        }
    }
    Ok(Status::Partial(
        "ruleset parsed and evaluated by nft; kernel acceptance not checked (no CAP_NET_ADMIN and no user namespace)".into(),
    ))
}

/// True when every error line is a refused netlink/namespace operation.
/// Error lines are nft's `...: Error: ...` diagnostics and `unshare:` failures;
/// any other output (rule echo, caret markers) is context. Output that has no
/// error line at all is not treated as a permission problem.
fn only_permission_errors(out: &str) -> bool {
    let denied = |l: &str| l.contains("Operation not permitted") || l.contains("Permission denied");
    let errors: Vec<&str> = out
        .lines()
        .filter(|l| l.contains("Error:") || l.trim_start().starts_with("unshare:"))
        .collect();
    !errors.is_empty() && errors.iter().all(|l| denied(l))
}

fn dnsmasq(root: &Path) -> Result<Status> {
    let file = root.join("etc/dnsmasq.d/panoptikon-dhcp.conf");
    if !file.is_file() {
        return Ok(Status::NotApplicable);
    }
    let Some(tool) = find_tool("dnsmasq") else {
        return Ok(Status::SkippedMissingTool("dnsmasq".into()));
    };
    // `--test` does not read dhcp-hostsfile, so the reservations are inlined
    // as dhcp-host= lines into a scratch copy and checked with the config.
    let scratch = Scratch::new()?;
    let mut conf = String::new();
    for line in std::fs::read_to_string(&file)?.lines() {
        match line.strip_prefix("dhcp-hostsfile=") {
            Some(path) => {
                let hosts = root.join(path.trim().trim_start_matches('/'));
                let text = match std::fs::read_to_string(&hosts) {
                    Ok(t) => t,
                    Err(e) => {
                        return Ok(Status::Fail(format!(
                            "dhcp-hostsfile {}: not rendered ({e})",
                            path.trim()
                        )))
                    }
                };
                for h in text.lines().map(str::trim) {
                    if !h.is_empty() && !h.starts_with('#') {
                        conf.push_str(&format!("dhcp-host={h}\n"));
                    }
                }
            }
            None => {
                conf.push_str(line);
                conf.push('\n');
            }
        }
    }
    let inlined = scratch.0.join("panoptikon-dhcp.conf");
    std::fs::write(&inlined, conf)?;
    let (ok, out) = run(Command::new(tool)
        .arg("--test")
        .arg(format!("--conf-file={}", inlined.display())))?;
    let dir = scratch.0.to_string_lossy().into_owned();
    Ok(if ok {
        Status::Pass
    } else {
        Status::Fail(out.replace(&dir, "<rendered>"))
    })
}

#[cfg(test)]
mod tests {
    use super::only_permission_errors;

    #[test]
    fn nft_permission_vs_real_errors() {
        let eperm = "x.nft:7:1-14: Error: Could not process rule: Operation not permitted\nflush ruleset\n^^^^";
        assert!(only_permission_errors(eperm));
        let unshare = "unshare: unshare failed: Operation not permitted";
        assert!(only_permission_errors(unshare));
        let syntax = "x.nft:54:59-65: Error: syntax error, unexpected comment\n\toifname x";
        assert!(!only_permission_errors(syntax));
        let mixed = format!("{eperm}\n{syntax}");
        assert!(!only_permission_errors(&mixed));
        assert!(!only_permission_errors(""));
        // A non-error line mentioning "failed" does not turn a real error into PARTIAL.
        let noisy = format!("{eperm}\nnote: cache update failed\n{syntax}");
        assert!(!only_permission_errors(&noisy));
        assert!(only_permission_errors(&format!(
            "{eperm}\nnote: cache update failed"
        )));
    }
}
