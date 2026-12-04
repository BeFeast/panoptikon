//! `apply` / `confirm`: install a rendered tree on the gateway with a timed
//! automatic rollback.
//!
//! 1. The rendered tree is validated (manifest, checkers).
//! 2. Every file that will change (and every file the previous apply
//!    installed but the new tree drops) is copied into a transaction backup.
//! 3. The rollback guards are armed before anything is installed:
//!    - a transient systemd unit runs the watcher (`_watch`); its
//!      `ExecStopPost` (`_post`) rolls back if the watcher dies for any reason
//!      (crash, SIGKILL, OOM) before a decision;
//!    - an independent transient timer (`_deadline`, deadline + 60 s) rolls
//!      back if both the watcher and its `ExecStopPost` are gone.
//! 4. Files are installed atomically and the affected services reloaded.
//! 5. `panoptikon-gw confirm` keeps the change; without it the deadline
//!    restores the previous files and reloads again.
//!
//! The decision is a file created with `O_EXCL`: whoever creates it first
//! (confirm or rollback) wins, so a late confirm can never race a rollback.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::validate::{self, Status};

/// State directory, relative to the root.
pub const STATE_DIR: &str = "var/lib/panoptikon-gw/apply";
const DECISION: &str = "decision";
const ROLLED_BACK: &str = "rolled-back";

#[derive(Debug, Clone)]
pub struct ApplyOptions {
    /// Install root; `/` on the gateway. Anything else is a dry install for
    /// tests: no service actions, no systemd units (use `foreground`).
    pub root: PathBuf,
    pub confirm_timeout: u64,
    /// Wait for the decision in this process instead of a systemd unit.
    pub foreground: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tx {
    pub id: String,
    pub created: u64,
    pub deadline: u64,
    /// Files touched by this transaction, with their previous state.
    pub files: Vec<Backup>,
    /// Paths the new tree installs (becomes the installed list on confirm).
    pub installed: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Backup {
    pub path: String,
    pub existed: bool,
    pub mode: u32,
}

/// Outcome of `apply` for the CLI.
#[derive(Debug, PartialEq, Eq)]
pub enum ApplyResult {
    NothingToDo,
    /// Armed; waiting for confirm in a systemd unit.
    Armed(String),
    Confirmed(String),
    RolledBack(String),
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn state_dir(root: &Path) -> PathBuf {
    root.join(STATE_DIR)
}

fn tx_dir(root: &Path, id: &str) -> PathBuf {
    state_dir(root).join("tx").join(id)
}

fn is_live(root: &Path) -> bool {
    root == Path::new("/")
}

/// A manifest path must be relative and stay below the root.
fn safe_rel(p: &str) -> Result<&str> {
    let path = Path::new(p);
    if p.is_empty()
        || path.is_absolute()
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        bail!("unsafe path in manifest: {p:?}");
    }
    Ok(p)
}

/// Secret templates (`*.template`, `{{infisical://...}}` placeholders) are
/// never installed: filling them is the deploy step's job, and `apply` must
/// not put placeholder files next to real secrets.
pub fn is_template(path: &str) -> bool {
    path.ends_with(".template")
}

/// (path, mode) of every installable file in a rendered tree's MANIFEST.json
/// (templates excluded).
fn manifest_files(rendered: &Path) -> Result<Vec<(String, u32)>> {
    let raw = std::fs::read(rendered.join("MANIFEST.json")).context("reading MANIFEST.json")?;
    let v: Value = serde_json::from_slice(&raw).context("MANIFEST.json is not JSON")?;
    let mut out = Vec::new();
    for f in v["files"].as_array().into_iter().flatten() {
        let path = safe_rel(f["path"].as_str().unwrap_or_default())?.to_string();
        let mode = u32::from_str_radix(f["mode"].as_str().unwrap_or("0644"), 8)
            .map_err(|_| anyhow!("{path}: bad mode in MANIFEST.json"))?;
        if is_template(&path) {
            continue;
        }
        out.push((path, mode));
    }
    Ok(out)
}

fn installed_list(root: &Path) -> Vec<String> {
    std::fs::read(state_dir(root).join("installed.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok())
        .unwrap_or_default()
}

fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent", path.display()))?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.panoptikon-gw-tmp"));
    {
        let mut f =
            std::fs::File::create(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    set_mode(&tmp, mode)?;
    std::fs::rename(&tmp, path).with_context(|| format!("installing {}", path.display()))?;
    Ok(())
}

#[cfg(unix)]
fn set_mode(p: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode))
        .with_context(|| format!("chmod {}", p.display()))
}

#[cfg(not(unix))]
fn set_mode(_p: &Path, _mode: u32) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn mode_of(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.permissions().mode() & 0o7777)
        .unwrap_or(0o644)
}

#[cfg(not(unix))]
fn mode_of(_p: &Path) -> u32 {
    0o644
}

fn load_tx(root: &Path, id: &str) -> Result<Tx> {
    let p = tx_dir(root, id).join("tx.json");
    let raw = std::fs::read(&p).with_context(|| format!("reading {}", p.display()))?;
    serde_json::from_slice(&raw).with_context(|| format!("{} is not a transaction", p.display()))
}

fn current_tx(root: &Path) -> Option<String> {
    std::fs::read_to_string(state_dir(root).join("current"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn decision(root: &Path, id: &str) -> Option<String> {
    std::fs::read_to_string(tx_dir(root, id).join(DECISION))
        .ok()
        .map(|s| s.trim().to_string())
}

/// Record `want` unless a decision exists; return the decision in force.
fn decide(root: &Path, id: &str, want: &str) -> Result<String> {
    let p = tx_dir(root, id).join(DECISION);
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&p)
    {
        Ok(mut f) => {
            f.write_all(want.as_bytes())?;
            f.sync_all()?;
            Ok(want.to_string())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            // The winner may still be writing; its content is one word.
            for _ in 0..50 {
                if let Some(d) = decision(root, id).filter(|d| !d.is_empty()) {
                    return Ok(d);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok("rollback".into())
        }
        Err(e) => Err(e).with_context(|| format!("creating {}", p.display())),
    }
}

/// Still undecided, or decided for rollback that did not finish.
fn unresolved(root: &Path, id: &str) -> bool {
    match decision(root, id).as_deref() {
        None => true,
        Some("rollback") => !tx_dir(root, id).join(ROLLED_BACK).exists(),
        _ => false,
    }
}

// ------------------------------------------------------------------ actions

/// Service actions for a set of changed paths, in a safe order: the firewall
/// first, the WAN last. Services are only restarted if they run
/// (`try-restart`); enabling units is the deploy step's job.
/// Main unbound config of the render.
pub const UNBOUND_MAIN: &str = "etc/unbound/unbound.conf.d/panoptikon.conf";

/// Settings that `unbound-control reload` cannot apply (sockets are bound
/// once, before privileges are dropped) or that affect the control channel.
const UNBOUND_RESTART_KEYS: &[&str] = &[
    "interface:",
    "interface-automatic:",
    "port:",
    "do-ip4:",
    "do-ip6:",
    "do-udp:",
    "do-tcp:",
    "ip-freebind:",
    "so-rcvbuf:",
    "so-sndbuf:",
    "so-reuseport:",
    "num-threads:",
    "outgoing-interface:",
    "username:",
    "chroot:",
    "tls-port:",
    "https-port:",
    "control-",
    "remote-control:",
];

fn unbound_listen_signature(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| UNBOUND_RESTART_KEYS.iter().any(|k| l.starts_with(k)))
        .map(str::to_string)
        .collect()
}

/// unbound needs a restart (not a reload) when the main config appears,
/// disappears, or changes a listening/control setting.
pub fn unbound_needs_restart(before: Option<&str>, after: Option<&str>) -> bool {
    match (before, after) {
        (Some(a), Some(b)) => unbound_listen_signature(a) != unbound_listen_signature(b),
        _ => true,
    }
}

/// Reload unbound in place, keeping its cache, so DNS never stops
/// answering: `reload_keep_cache` (unbound >= 1.18), then `reload`, and a
/// restart only if both fail. Does nothing when unbound is not running.
pub const UNBOUND_RELOAD: &str = "systemctl is-active -q unbound.service || exit 0; unbound-control reload_keep_cache || unbound-control reload || systemctl restart unbound.service";

pub fn actions_for(paths: &BTreeSet<String>, unbound_restart: bool) -> Vec<Vec<String>> {
    let any = |pred: &dyn Fn(&str) -> bool| paths.iter().any(|p| pred(p));
    let cmd = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let mut a = Vec::new();
    if any(&|p| p.starts_with("etc/systemd/")) {
        a.push(cmd(&["systemctl", "daemon-reload"]));
    }
    // Directories unbound includes must exist before it restarts.
    if any(&|p| p.starts_with("etc/tmpfiles.d/") || p.starts_with("etc/unbound/")) {
        a.push(cmd(&[
            "sh",
            "-c",
            "[ ! -f /etc/tmpfiles.d/panoptikon-gw.conf ] || systemd-tmpfiles --create /etc/tmpfiles.d/panoptikon-gw.conf",
        ]));
    }
    if any(&|p| p == "etc/nftables.conf") {
        a.push(cmd(&["nft", "-f", "/etc/nftables.conf"]));
    }
    if any(&|p| p.starts_with("etc/sysctl.d/")) {
        a.push(cmd(&["sysctl", "--system"]));
    }
    if any(&|p| p.starts_with("etc/systemd/resolved.conf.d/")) {
        a.push(cmd(&[
            "systemctl",
            "try-restart",
            "systemd-resolved.service",
        ]));
    }
    if any(&|p| p.starts_with("etc/unbound/")) {
        if unbound_restart {
            a.push(cmd(&["systemctl", "try-restart", "unbound.service"]));
        } else {
            a.push(cmd(&["sh", "-c", UNBOUND_RELOAD]));
        }
    }
    // dnsmasq: its config needs a restart; the reservations file only a
    // SIGHUP (the unit's ExecReload). dhcp-event needs nothing: dnsmasq
    // executes the script file afresh for every event.
    if any(&|p| p.starts_with("etc/dnsmasq.d/")) {
        a.push(cmd(&["systemctl", "try-restart", "dnsmasq.service"]));
    } else if any(&|p| p == "etc/panoptikon-gw/dhcp-hosts") {
        a.push(cmd(&[
            "systemctl",
            "try-reload-or-restart",
            "dnsmasq.service",
        ]));
    }
    if any(&|p| p == "etc/hostname") {
        a.push(cmd(&["hostname", "-F", "/etc/hostname"]));
    }
    if any(&|p| p.starts_with("etc/chrony/")) {
        a.push(cmd(&["systemctl", "try-restart", "chrony.service"]));
    }
    if any(&|p| p.starts_with("etc/ppp/peers/") || p.starts_with("etc/systemd/system/ppp@")) {
        a.push(cmd(&["systemctl", "try-restart", "ppp@wan.service"]));
    }
    a
}

fn run_actions(root: &Path, paths: &BTreeSet<String>, unbound_restart: bool) -> Result<()> {
    for a in actions_for(paths, unbound_restart) {
        if !is_live(root) {
            eprintln!(
                "apply: (root {}) would run: {}",
                root.display(),
                a.join(" ")
            );
            continue;
        }
        let st = Command::new(&a[0])
            .args(&a[1..])
            .status()
            .with_context(|| format!("running {}", a.join(" ")))?;
        if !st.success() {
            bail!("`{}` failed ({st})", a.join(" "));
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ apply

pub fn apply(rendered: &Path, opts: &ApplyOptions) -> Result<ApplyResult> {
    let root = opts.root.as_path();
    if !is_live(root) && !opts.foreground {
        bail!("--root other than / needs --foreground (no systemd units outside the live root)");
    }
    if is_live(root) && opts.confirm_timeout < 10 {
        bail!("--confirm-timeout must be at least 10 seconds");
    }
    // 1. The tree must be intact and accepted by the checkers.
    for o in validate::validate(rendered)? {
        if let Status::Fail(e) = &o.status {
            bail!("rendered tree fails validator {}:\n{e}", o.name);
        }
    }
    if let Some(id) = current_tx(root) {
        if unresolved(root, &id) {
            bail!("transaction {id} is still waiting for confirm or rollback; run `panoptikon-gw confirm` or wait");
        }
    }
    let new_files = manifest_files(rendered)?;
    let new_paths: BTreeSet<String> = new_files.iter().map(|(p, _)| p.clone()).collect();
    let old_paths: BTreeSet<String> = installed_list(root)
        .into_iter()
        .filter(|p| safe_rel(p).is_ok())
        .collect();

    // 2. What changes.
    let mut changed = BTreeSet::new();
    for (p, mode) in &new_files {
        let src = std::fs::read(rendered.join(p)).with_context(|| format!("reading {p}"))?;
        let dst = root.join(p);
        let same = std::fs::read(&dst).map(|b| b == src).unwrap_or(false) && mode_of(&dst) == *mode;
        if !same {
            changed.insert(p.clone());
        }
    }
    for p in old_paths.difference(&new_paths) {
        if root.join(p).exists() {
            changed.insert(p.clone());
        }
    }
    if changed.is_empty() {
        std::fs::create_dir_all(state_dir(root))?;
        write_atomic(
            &state_dir(root).join("installed.json"),
            serde_json::to_string_pretty(&new_paths)?.as_bytes(),
            0o644,
        )?;
        return Ok(ApplyResult::NothingToDo);
    }

    // 3. Backup.
    let created = now();
    let id = format!("{created}-{}", std::process::id());
    let dir = tx_dir(root, &id);
    std::fs::create_dir_all(dir.join("backup"))?;
    let mut files = Vec::new();
    for p in &changed {
        let dst = root.join(p);
        let existed = dst.is_file();
        let mode = if existed { mode_of(&dst) } else { 0 };
        if existed {
            let b = dir.join("backup").join(p);
            std::fs::create_dir_all(b.parent().unwrap())?;
            std::fs::copy(&dst, &b).with_context(|| format!("backing up {p}"))?;
        }
        files.push(Backup {
            path: p.clone(),
            existed,
            mode,
        });
    }
    let tx = Tx {
        id: id.clone(),
        created,
        deadline: created + opts.confirm_timeout,
        files,
        installed: new_paths.iter().cloned().collect(),
    };
    write_atomic(
        &dir.join("tx.json"),
        serde_json::to_string_pretty(&tx)?.as_bytes(),
        0o600,
    )?;
    write_atomic(&state_dir(root).join("current"), id.as_bytes(), 0o644)?;

    // 4. Arm the guards before touching anything.
    if !opts.foreground {
        if let Err(e) = arm(&id, opts.confirm_timeout) {
            let _ = decide(root, &id, "rollback");
            let _ = std::fs::write(dir.join(ROLLED_BACK), b"not installed\n");
            return Err(e.context("could not arm the rollback guards; nothing was installed"));
        }
    }

    // 5. Install and reload; any failure rolls back at once.
    let unbound_restart = unbound_needs_restart(
        std::fs::read_to_string(root.join(UNBOUND_MAIN))
            .ok()
            .as_deref(),
        std::fs::read_to_string(rendered.join(UNBOUND_MAIN))
            .ok()
            .as_deref(),
    );
    let install = || -> Result<()> {
        for (p, mode) in &new_files {
            if changed.contains(p) {
                let src = std::fs::read(rendered.join(p))?;
                write_atomic(&root.join(p), &src, *mode)?;
            }
        }
        for p in old_paths.difference(&new_paths) {
            if changed.contains(p) {
                std::fs::remove_file(root.join(p)).with_context(|| format!("removing {p}"))?;
            }
        }
        run_actions(root, &changed, unbound_restart)
    };
    if let Err(e) = install() {
        eprintln!("apply: {e:#}; rolling back");
        if decide(root, &id, "rollback")? == "rollback" {
            rollback(root, &id)?;
        }
        return Err(e.context(format!("transaction {id} rolled back")));
    }
    eprintln!(
        "apply: transaction {id} installed {} file(s); confirm within {} s with `panoptikon-gw confirm`",
        changed.len(),
        opts.confirm_timeout
    );
    if opts.foreground {
        return watch(root, &id);
    }
    Ok(ApplyResult::Armed(id))
}

/// Start the watcher unit (with its ExecStopPost) and the backstop timer.
fn arm(id: &str, timeout: u64) -> Result<()> {
    let exe = std::env::current_exe().context("locating panoptikon-gw")?;
    let exe = exe.to_string_lossy();
    let backstop = Command::new("systemd-run")
        .args([
            &format!("--unit=panoptikon-gw-apply-deadline-{id}"),
            "--collect",
            "--quiet",
            &format!("--on-active={}", timeout + 60),
            "-p",
            "TimeoutStartSec=600",
            &exe,
            "_deadline",
            "--root",
            "/",
            "--tx",
            id,
        ])
        .status()
        .context("running systemd-run")?;
    if !backstop.success() {
        bail!("systemd-run (backstop timer) failed: {backstop}");
    }
    let watcher = Command::new("systemd-run")
        .args([
            &format!("--unit=panoptikon-gw-apply-watch-{id}"),
            "--collect",
            "--quiet",
            "-p",
            "TimeoutStopSec=600",
            "-p",
            &format!("ExecStopPost={exe} _post --root / --tx {id}"),
            &exe,
            "_watch",
            "--root",
            "/",
            "--tx",
            id,
        ])
        .status()
        .context("running systemd-run")?;
    if !watcher.success() {
        let _ = Command::new("systemctl")
            .args(["stop", &format!("panoptikon-gw-apply-deadline-{id}.timer")])
            .status();
        bail!("systemd-run (watcher) failed: {watcher}");
    }
    Ok(())
}

/// Wait for a decision until the deadline; roll back unless confirmed.
pub fn watch(root: &Path, id: &str) -> Result<ApplyResult> {
    let tx = load_tx(root, id)?;
    loop {
        match decision(root, id).as_deref() {
            Some("confirm") => return Ok(ApplyResult::Confirmed(id.into())),
            Some("rollback") => {
                rollback(root, id)?;
                return Ok(ApplyResult::RolledBack(id.into()));
            }
            _ => {}
        }
        if now() >= tx.deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    match decide(root, id, "rollback")?.as_str() {
        "confirm" => Ok(ApplyResult::Confirmed(id.into())),
        _ => {
            eprintln!("apply: transaction {id} not confirmed before the deadline; rolling back");
            rollback(root, id)?;
            Ok(ApplyResult::RolledBack(id.into()))
        }
    }
}

/// ExecStopPost of the watcher and the backstop timer: roll back whatever is
/// still unresolved. A no-op after confirm or a finished rollback.
pub fn guard(root: &Path, id: &str) -> Result<()> {
    if !unresolved(root, id) {
        return Ok(());
    }
    if decide(root, id, "rollback")? == "rollback" {
        eprintln!("apply: transaction {id} unresolved (watcher gone); rolling back");
        rollback(root, id)?;
    }
    Ok(())
}

/// Restore the backup of a transaction and reload. Idempotent.
pub fn rollback(root: &Path, id: &str) -> Result<()> {
    let dir = tx_dir(root, id);
    if dir.join(ROLLED_BACK).exists() {
        return Ok(());
    }
    let tx = load_tx(root, id)?;
    let unbound_restart = unbound_needs_restart(
        std::fs::read_to_string(root.join(UNBOUND_MAIN))
            .ok()
            .as_deref(),
        match tx.files.iter().find(|b| b.path == UNBOUND_MAIN) {
            Some(b) if b.existed => {
                std::fs::read_to_string(dir.join("backup").join(UNBOUND_MAIN)).ok()
            }
            Some(_) => None,
            None => std::fs::read_to_string(root.join(UNBOUND_MAIN)).ok(),
        }
        .as_deref(),
    );
    let mut paths = BTreeSet::new();
    for b in &tx.files {
        let dst = root.join(safe_rel(&b.path)?);
        if b.existed {
            let bytes = std::fs::read(dir.join("backup").join(&b.path))
                .with_context(|| format!("reading backup of {}", b.path))?;
            write_atomic(&dst, &bytes, b.mode)?;
        } else if dst.exists() {
            std::fs::remove_file(&dst).with_context(|| format!("removing {}", b.path))?;
        }
        paths.insert(b.path.clone());
    }
    // Restore files first, then reload; a failing reload still leaves the
    // previous files in place and is reported.
    let reload = run_actions(root, &paths, unbound_restart);
    std::fs::write(dir.join(ROLLED_BACK), format!("{}\n", now()))?;
    if is_live(root) {
        let _ = Command::new("systemctl")
            .args(["stop", &format!("panoptikon-gw-apply-deadline-{id}.timer")])
            .status();
    }
    reload.context("previous files restored, but a reload failed")
}

/// Keep the pending transaction.
pub fn confirm(root: &Path) -> Result<String> {
    let id = current_tx(root).ok_or_else(|| anyhow!("no apply transaction to confirm"))?;
    match decision(root, &id).as_deref() {
        Some("confirm") => return Ok(format!("transaction {id} was already confirmed")),
        Some(_) => bail!("transaction {id} was rolled back; it cannot be confirmed"),
        None => {}
    }
    match decide(root, &id, "confirm")?.as_str() {
        "confirm" => {}
        _ => bail!("transaction {id} was rolled back before the confirm arrived"),
    }
    let tx = load_tx(root, &id)?;
    write_atomic(
        &state_dir(root).join("installed.json"),
        serde_json::to_string_pretty(&tx.installed)?.as_bytes(),
        0o644,
    )?;
    if is_live(root) {
        let _ = Command::new("systemctl")
            .args(["stop", &format!("panoptikon-gw-apply-deadline-{id}.timer")])
            .status();
    }
    Ok(format!("transaction {id} confirmed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unbound_reload_unless_listening_changes() {
        let base = "server:\n\tinterface: 10.0.0.1\n\tport: 53\n\tlocal-data: \"a. A 10.0.0.2\"\n";
        let more_data = format!("{base}\tlocal-data: \"b. A 10.0.0.3\"\n");
        assert!(!unbound_needs_restart(Some(base), Some(&more_data)));
        let new_if = base.replace("10.0.0.1", "10.0.0.9");
        assert!(unbound_needs_restart(Some(base), Some(&new_if)));
        assert!(unbound_needs_restart(None, Some(base)));
        let paths: BTreeSet<String> = [UNBOUND_MAIN.to_string()].into();
        let a: Vec<String> = actions_for(&paths, false)
            .iter()
            .map(|v| v.join(" "))
            .collect();
        assert!(a
            .iter()
            .any(|c| c.contains("unbound-control reload_keep_cache")));
        assert!(!a.iter().any(|c| c.contains("try-restart unbound")));
        // Reservation-only DHCP change: reload (SIGHUP), not restart.
        let paths: BTreeSet<String> = [
            "etc/panoptikon-gw/dhcp-hosts".to_string(),
            "usr/local/lib/panoptikon-gw/dhcp-event".to_string(),
        ]
        .into();
        let a: Vec<String> = actions_for(&paths, false)
            .iter()
            .map(|v| v.join(" "))
            .collect();
        assert_eq!(a, vec!["systemctl try-reload-or-restart dnsmasq.service"]);
    }

    #[test]
    fn templates_are_not_installable() {
        assert!(is_template("etc/ppp/chap-secrets.template"));
        assert!(!is_template("etc/ppp/peers/wan"));
    }

    #[test]
    fn unsafe_paths_are_refused() {
        assert!(safe_rel("etc/x").is_ok());
        assert!(safe_rel("/etc/x").is_err());
        assert!(safe_rel("etc/../../x").is_err());
        assert!(safe_rel("./etc/x").is_err());
        assert!(safe_rel("").is_err());
    }

    #[test]
    fn actions_order_firewall_first_wan_last() {
        let paths: BTreeSet<String> = [
            "etc/ppp/peers/wan",
            "etc/unbound/unbound.conf.d/panoptikon.conf",
            "etc/nftables.conf",
            "etc/systemd/system/x.timer",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let a: Vec<String> = actions_for(&paths, true)
            .iter()
            .map(|v| v.join(" "))
            .collect();
        assert_eq!(
            a,
            vec![
                "systemctl daemon-reload",
                "sh -c [ ! -f /etc/tmpfiles.d/panoptikon-gw.conf ] || systemd-tmpfiles --create /etc/tmpfiles.d/panoptikon-gw.conf",
                "nft -f /etc/nftables.conf",
                "systemctl try-restart unbound.service",
                "systemctl try-restart ppp@wan.service",
            ]
        );
    }
}
