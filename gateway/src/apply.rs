//! `apply` / `confirm`: install a rendered tree on the gateway with a timed
//! automatic rollback that survives crashes and reboots.
//!
//! Transaction states (file `state` in the transaction directory, written
//! durably): `installing` -> `installed` -> `confirmed` | `rolling-back` ->
//! `rolled-back`. Every transition happens under one exclusive lock
//! (`flock` on a file in the persistent state directory), so apply, confirm,
//! the watcher, the guards and boot recovery never overlap:
//!
//! 1. The rendered tree is validated (manifest, checkers).
//! 2. On the live root, the boot recovery unit and a copy of this binary are
//!    installed and enabled first (they are owned by `apply`, not the render).
//! 3. Every file that will change (and every file the previous apply
//!    installed but the new tree drops) is backed up durably, symlinks as
//!    symlinks, and the state of every affected service is recorded.
//! 4. On the live root the guards are armed before anything is installed,
//!    also with `--foreground`: a transient watcher unit whose
//!    `ExecStopPost` rolls back if it dies, and an independent backstop timer
//!    at the deadline + 60 s. The boot recovery unit rolls back any
//!    undecided transaction before the gateway services start.
//! 5. Files are installed atomically and the affected services reloaded; any
//!    failure rolls back at once. Only then is the state `installed`, and only
//!    then is `confirm` accepted.
//! 6. Without `confirm` before the deadline the previous files are restored
//!    and every affected service is returned to its recorded state. The
//!    transaction is `rolled-back` only when all of that succeeded; otherwise
//!    it stays `rolling-back` and the next guard, boot or apply retries.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::validate::{self, Status};

/// State directory, relative to the root (persistent disk, not tmpfs).
pub const STATE_DIR: &str = "var/lib/panoptikon-gw/apply";
/// Copy of the binary used by the boot recovery unit.
pub const RECOVERY_BIN: &str = "/var/lib/panoptikon-gw/bin/panoptikon-gw";
pub const RECOVERY_UNIT: &str = "panoptikon-gw-apply-recover.service";
/// The backstop timer fires this long after the deadline.
pub const BACKSTOP_GRACE_SECS: u64 = 60;

const INSTALLING: &str = "installing";
const INSTALLED: &str = "installed";
const CONFIRMED: &str = "confirmed";
const ROLLING_BACK: &str = "rolling-back";
const ROLLED_BACK: &str = "rolled-back";

#[derive(Debug, Clone)]
pub struct ApplyOptions {
    /// Install root; `/` on the gateway. Anything else is a scratch install
    /// for tests: no service actions and no systemd units.
    pub root: PathBuf,
    pub confirm_timeout: u64,
    /// Also wait for the decision in this process. On the live root the
    /// guards are armed regardless.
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
    /// Was each affected unit active before the change (live root only)?
    #[serde(default)]
    pub services: BTreeMap<String, bool>,
    /// Kernel boot id when the transaction started. Boot recovery only rolls
    /// back transactions of an earlier boot; within the same boot the
    /// watcher, the backstop and the next apply are responsible.
    #[serde(default)]
    pub boot_id: Option<String>,
}

/// Current kernel boot id (`PANOPTIKON_GW_BOOT_ID` overrides it for tests).
pub fn boot_id() -> Option<String> {
    std::env::var("PANOPTIKON_GW_BOOT_ID")
        .ok()
        .or_else(|| std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Backup {
    pub path: String,
    pub existed: bool,
    pub mode: u32,
    /// The path was a symlink to this target (restored as a symlink).
    #[serde(default)]
    pub symlink: Option<String>,
    /// Raw bytes of a symlink target that is not UTF-8 (wins over `symlink`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symlink_bytes: Option<Vec<u8>>,
}

impl Backup {
    fn link_target(&self) -> Option<PathBuf> {
        if let Some(b) = &self.symlink_bytes {
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStringExt;
                return Some(PathBuf::from(std::ffi::OsString::from_vec(b.clone())));
            }
            #[cfg(not(unix))]
            return Some(PathBuf::from(String::from_utf8_lossy(b).into_owned()));
        }
        self.symlink.as_ref().map(PathBuf::from)
    }
}

/// (UTF-8 target, raw target) of a symlink, byte-exact.
fn read_link_exact(p: &Path) -> Option<(Option<String>, Option<Vec<u8>>)> {
    if !is_symlink(p) {
        return None;
    }
    let t = std::fs::read_link(p).ok()?;
    match t.to_str() {
        Some(s) => Some((Some(s.to_string()), None)),
        None => {
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStrExt;
                Some((None, Some(t.as_os_str().as_bytes().to_vec())))
            }
            #[cfg(not(unix))]
            Some((Some(t.to_string_lossy().into_owned()), None))
        }
    }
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

/// The guards (watcher, backstop, boot recovery) are armed on every live
/// apply, `--foreground` included.
pub fn arms_guards(opts: &ApplyOptions) -> bool {
    is_live(&opts.root)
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

/// `installed.json`: `{"tx": id, "paths": [...]}`; r1 wrote a bare array.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Inventory {
    tx: Option<String>,
    paths: Vec<String>,
}

fn read_inventory(root: &Path) -> Inventory {
    let Ok(raw) = std::fs::read(state_dir(root).join("installed.json")) else {
        return Inventory::default();
    };
    if let Ok(inv) = serde_json::from_slice::<Inventory>(&raw) {
        return inv;
    }
    Inventory {
        tx: None,
        paths: serde_json::from_slice::<Vec<String>>(&raw).unwrap_or_default(),
    }
}

fn write_inventory(root: &Path, tx: Option<&str>, paths: &BTreeSet<String>) -> Result<()> {
    let inv = Inventory {
        tx: tx.map(str::to_string),
        paths: paths.iter().cloned().collect(),
    };
    write_atomic(
        &state_dir(root).join("installed.json"),
        serde_json::to_string_pretty(&inv)?.as_bytes(),
        0o644,
    )
}

/// Paths installed by the last confirmed transaction. The commit record is
/// the transaction itself (`state` = confirmed + `tx.json` `installed`);
/// `installed.json` is a cache that may lag it after a crash.
///
/// `committed` names the last confirmed transaction and is written durably
/// by confirm and repaired before `current` is replaced, so the inventory
/// survives a crash after a confirm followed by a rolled-back candidate.
fn installed_list(root: &Path) -> Vec<String> {
    if let Some(id) = last_committed(root) {
        if let Ok(t) = load_tx(root, &id) {
            return t.installed;
        }
    }
    read_inventory(root).paths
}

/// The last confirmed transaction: `current` if it is confirmed (covers a
/// crash before `committed` was written), otherwise `committed`.
fn last_committed(root: &Path) -> Option<String> {
    if let Some(cur) = current_tx(root) {
        if tx_state(root, &cur) == CONFIRMED {
            return Some(cur);
        }
    }
    std::fs::read_to_string(state_dir(root).join("committed"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && tx_state(root, s) == CONFIRMED)
}

/// Record the last confirmed transaction durably (caller holds the lock).
fn write_committed(root: &Path, id: &str) -> Result<()> {
    write_atomic(&state_dir(root).join("committed"), id.as_bytes(), 0o644)
}

fn fsync_dir(dir: &Path) -> Result<()> {
    File::open(dir)
        .and_then(|d| d.sync_all())
        .with_context(|| format!("syncing {}", dir.display()))
}

/// Create a directory and its missing ancestors, each one made durable by
/// syncing its parent right after it is created (dependency order).
pub fn ensure_dir(dir: &Path) -> Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        ensure_dir(parent)?;
    }
    match std::fs::create_dir(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("creating {}", dir.display())),
    }
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        fsync_dir(parent)?;
    }
    Ok(())
}

/// Remove a file and make the removal durable.
fn remove_durable(p: &Path) -> Result<()> {
    std::fs::remove_file(p).with_context(|| format!("removing {}", p.display()))?;
    if let Some(parent) = p.parent() {
        fsync_dir(parent)?;
    }
    Ok(())
}

/// Write a file durably: temp file + fsync, rename, fsync of the directory.
fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent", path.display()))?;
    ensure_dir(dir)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.panoptikon-gw-tmp"));
    {
        let mut f = File::create(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    set_mode(&tmp, mode)?;
    std::fs::rename(&tmp, path).with_context(|| format!("installing {}", path.display()))?;
    fsync_dir(dir)
}

#[cfg(unix)]
fn write_symlink(path: &Path, target: &Path) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent", path.display()))?;
    ensure_dir(dir)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.panoptikon-gw-link"));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(target, &tmp)
        .with_context(|| format!("creating symlink {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("restoring {}", path.display()))?;
    fsync_dir(dir)
}

#[cfg(not(unix))]
fn write_symlink(_path: &Path, _target: &Path) -> Result<()> {
    bail!("symlinks are not supported on this platform")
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

fn is_symlink(p: &Path) -> bool {
    std::fs::symlink_metadata(p)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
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

/// State of a transaction.
///
/// Journals written before the state machine (r1, up to 1fd0b13) have no
/// `state` file: their outcome is the `decision` file (`confirm` or
/// `rollback`) plus a `rolled-back` marker file once a rollback finished.
/// Those are read as `confirmed`, `rolled-back` or `rolling-back`; a decided
/// legacy transaction is never treated as pending. Only a directory with
/// neither a state nor a decision (an apply that died) is `installing`.
pub fn tx_state(root: &Path, id: &str) -> String {
    let dir = tx_dir(root, id);
    if let Ok(s) = std::fs::read_to_string(dir.join("state")) {
        return s.trim().to_string();
    }
    match std::fs::read_to_string(dir.join("decision"))
        .map(|s| s.trim().to_string())
        .as_deref()
    {
        Ok("confirm") => CONFIRMED.to_string(),
        Ok("rollback") if dir.join("rolled-back").exists() => ROLLED_BACK.to_string(),
        Ok("rollback") => ROLLING_BACK.to_string(),
        _ => INSTALLING.to_string(),
    }
}

/// Write the derived state of a legacy journal as a `state` file (caller
/// holds the lock), so later readers never depend on the old layout.
fn migrate_legacy(root: &Path, id: &str) -> Result<()> {
    let dir = tx_dir(root, id);
    if dir.is_dir() && !dir.join("state").exists() && dir.join("decision").exists() {
        let st = tx_state(root, id);
        set_state(root, id, &st)?;
    }
    Ok(())
}

fn set_state(root: &Path, id: &str, state: &str) -> Result<()> {
    write_atomic(
        &tx_dir(root, id).join("state"),
        format!("{state}\n").as_bytes(),
        0o644,
    )
}

/// Not yet decided, or a rollback that did not finish.
fn unresolved(state: &str) -> bool {
    matches!(state, INSTALLING | INSTALLED | ROLLING_BACK)
}

/// The exclusive lock serializing every transaction operation. Held until
/// the returned file is dropped (or the process dies).
pub fn lock(root: &Path) -> Result<File> {
    let dir = state_dir(root);
    ensure_dir(&dir)?;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))
        .context("opening the apply lock")?;
    f.lock().context("taking the apply lock")?;
    Ok(f)
}

/// The apply lock if it is free right now; `None` if another process holds it.
pub fn try_lock(root: &Path) -> Result<Option<File>> {
    let dir = state_dir(root);
    ensure_dir(&dir)?;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))
        .context("opening the apply lock")?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e).context("taking the apply lock"),
    }
}

// ------------------------------------------------------------------ actions

/// Units whose state an apply can change, with the paths that affect them.
fn affected_units(paths: &BTreeSet<String>) -> Vec<&'static str> {
    let any = |pred: &dyn Fn(&str) -> bool| paths.iter().any(|p| pred(p));
    let mut u = Vec::new();
    if any(&|p| p.starts_with("etc/systemd/resolved.conf.d/")) {
        u.push("systemd-resolved.service");
    }
    if any(&|p| {
        p.starts_with("etc/unbound/")
            || p.ends_with("/dhcp-event")
            || p == RUNTIME_NAMES
            || p.starts_with("etc/systemd/system/unbound.service.d/")
    }) {
        u.push("unbound.service");
    }
    if any(&|p| p.starts_with("etc/dnsmasq.d/") || p == DHCP_HOSTSFILE) {
        u.push("dnsmasq.service");
    }
    if any(&|p| p.starts_with("etc/chrony/")) {
        u.push("chrony.service");
    }
    if any(&|p| p.starts_with("etc/ppp/peers/") || p.starts_with("etc/systemd/system/ppp@")) {
        u.push("ppp@wan.service");
    }
    u
}

/// Main unbound config of the render.
pub const UNBOUND_MAIN: &str = "etc/unbound/unbound.conf.d/panoptikon.conf";
/// dnsmasq reservations (dhcp-hostsfile), re-read on SIGHUP.
pub const DHCP_HOSTSFILE: &str = "etc/panoptikon-gw/dhcp-hosts";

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
/// restart only if both fail.
const UNBOUND_RELOAD_CHAIN: &str = "unbound-control reload_keep_cache || unbound-control reload || systemctl restart unbound.service";

/// Forward apply: nothing to do when unbound is not running.
pub fn unbound_reload() -> String {
    format!("systemctl is-active -q unbound.service || exit 0; {UNBOUND_RELOAD_CHAIN}")
}

/// How a changed unit is brought to the new configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    /// Only reloadable data changed.
    Reload,
    Restart,
}

/// Per affected unit: reload or restart.
fn change_kind(unit: &str, paths: &BTreeSet<String>, unbound_restart: bool) -> Change {
    match unit {
        "unbound.service" if !unbound_restart => Change::Reload,
        "dnsmasq.service" if !paths.iter().any(|p| p.starts_with("etc/dnsmasq.d/")) => {
            Change::Reload
        }
        _ => Change::Restart,
    }
}

/// Runtime DHCP registrations (outside the manifest). Never snapshotted:
/// apply and rollback rebuild them from the live lease file.
pub const RUNTIME_NAMES: &str = "var/lib/unbound/panoptikon/dhcp-dynamic.conf";

fn touches_dns(paths: &BTreeSet<String>) -> bool {
    paths
        .iter()
        .any(|p| p.starts_with("etc/unbound/") || p.ends_with("/dhcp-event") || p == RUNTIME_NAMES)
}

fn cmd(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// Steps that load changed configuration that is not owned by a service.
fn config_actions(paths: &BTreeSet<String>) -> Vec<Vec<String>> {
    let any = |pred: &dyn Fn(&str) -> bool| paths.iter().any(|p| pred(p));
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
    if any(&|p| p == "etc/hostname") {
        a.push(cmd(&["hostname", "-F", "/etc/hostname"]));
    }
    // Runtime DHCP names are rebuilt from the live lease file against the
    // configuration now on disk, before unbound loads them again.
    if touches_dns(paths) {
        a.push(cmd(&["sh", "-c", DHCP_REBUILD]));
    }
    a
}

/// Rebuild the runtime DHCP names (bounded lock wait; a failure fails apply).
pub const DHCP_REBUILD: &str =
    "[ ! -x /usr/local/lib/panoptikon-gw/dhcp-event ] || /usr/local/lib/panoptikon-gw/dhcp-event rebuild";
/// After unbound is back: rebuild again and reload unbound if a DHCP event
/// that was already running wrote a stale record meanwhile; if the DHCP lock
/// is busy, a deferred retry is scheduled (never blocks).
pub const DHCP_SETTLE: &str =
    "[ ! -x /usr/local/lib/panoptikon-gw/dhcp-event ] || /usr/local/lib/panoptikon-gw/dhcp-event settle";

fn settle_actions(paths: &BTreeSet<String>) -> Vec<Vec<String>> {
    if touches_dns(paths) {
        vec![cmd(&["sh", "-c", DHCP_SETTLE])]
    } else {
        Vec::new()
    }
}

/// Service actions for a set of changed paths, in a safe order: the firewall
/// first, the WAN last. Only running services are touched, and only as much
/// as needed: unbound is reloaded with its cache unless a listening setting
/// changed, dnsmasq gets a SIGHUP when only reservations changed. Enabling
/// units is the deploy step's job.
pub fn actions_for(paths: &BTreeSet<String>, unbound_restart: bool) -> Vec<Vec<String>> {
    let mut a = config_actions(paths);
    for u in affected_units(paths) {
        match (u, change_kind(u, paths, unbound_restart)) {
            ("unbound.service", Change::Reload) => a.push(cmd(&["sh", "-c", &unbound_reload()])),
            (_, Change::Reload) => a.push(cmd(&["systemctl", "try-reload-or-restart", u])),
            (_, Change::Restart) => a.push(cmd(&["systemctl", "try-restart", u])),
        }
    }
    a.extend(settle_actions(paths));
    a
}

/// Rollback actions: load the restored configuration, then return every
/// affected unit to its recorded state: restart what was active (it may have
/// died against the new configuration), stop what was not. Units without a
/// record (older transactions) get `try-restart`.
pub fn restore_actions(
    paths: &BTreeSet<String>,
    services: &BTreeMap<String, bool>,
    unbound_restart: bool,
) -> Vec<Vec<String>> {
    let mut a = config_actions(paths);
    for u in affected_units(paths) {
        match (services.get(u), change_kind(u, paths, unbound_restart)) {
            // Was active: reload, but start it again if it died (the reload
            // chain ends in a restart; reload-or-restart starts a dead unit).
            (Some(true), Change::Reload) if u == "unbound.service" => {
                a.push(cmd(&["sh", "-c", UNBOUND_RELOAD_CHAIN]))
            }
            (Some(true), Change::Reload) => a.push(cmd(&["systemctl", "reload-or-restart", u])),
            (Some(true), Change::Restart) => a.push(cmd(&["systemctl", "restart", u])),
            (Some(false), _) => a.push(cmd(&["systemctl", "stop", u])),
            (None, _) => a.push(cmd(&["systemctl", "try-restart", u])),
        }
    }
    a.extend(settle_actions(paths));
    a
}

/// Rollback at boot, ordered before the services: put the files back and
/// load what is not owned by a service; the services then start normally.
fn boot_actions(paths: &BTreeSet<String>) -> Vec<Vec<String>> {
    // systemd-sysctl, nftables and the services start after recovery and
    // read the restored files themselves; reconcile runs in unbound's
    // ExecStartPre.
    config_actions(paths)
        .into_iter()
        .filter(|c| {
            !c.iter()
                .any(|w| w.contains("dhcp-event") || w == "sysctl" || w == "nft")
        })
        .collect()
}

fn run_actions(root: &Path, actions: &[Vec<String>]) -> Result<()> {
    for a in actions {
        if !is_live(root) {
            eprintln!(
                "apply: (root {}) would run: {}",
                root.display(),
                a.join(" ")
            );
            // Test hook, scratch roots only: make every action fail.
            if root.join(".panoptikon-gw-fail-actions").exists() {
                bail!("`{}` failed (test hook)", a.join(" "));
            }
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

fn unit_active(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", unit])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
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
    // Boot recovery must be installed and active before the lock is taken
    // (see ensure_recovery): restarts issued under the lock then never wait
    // on it.
    if arms_guards(opts) {
        ensure_recovery().context("installing the boot recovery unit; nothing was changed")?;
    }
    let lock = lock(root)?;
    if let Some(id) = current_tx(root) {
        migrate_legacy(root, &id)?;
        let state = tx_state(root, &id);
        if unresolved(&state) {
            let deadline = load_tx(root, &id).map(|t| t.deadline).unwrap_or(0);
            if now() < deadline + BACKSTOP_GRACE_SECS {
                bail!("transaction {id} is {state} and waits for confirm or rollback until its deadline; run `panoptikon-gw confirm --tx {id}` or wait");
            }
            // Its guards are gone (reboot, killed units): finish it here.
            eprintln!(
                "apply: transaction {id} is {state} past its deadline; rolling it back first"
            );
            rollback(root, &id, false)
                .with_context(|| format!("rolling back stale transaction {id}"))?;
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
        let same = !is_symlink(&dst)
            && std::fs::read(&dst).map(|b| b == src).unwrap_or(false)
            && mode_of(&dst) == *mode;
        if !same {
            changed.insert(p.clone());
        }
    }
    for p in old_paths.difference(&new_paths) {
        if root.join(p).exists() || is_symlink(&root.join(p)) {
            changed.insert(p.clone());
        }
    }
    if changed.is_empty() {
        let cur = current_tx(root).filter(|c| tx_state(root, c) == CONFIRMED);
        write_inventory(root, cur.as_deref(), &new_paths)?;
        return Ok(ApplyResult::NothingToDo);
    }

    // 4. Durable backup and service states.
    let created = now();
    let id = new_tx_id(root, created)?;
    let dir = tx_dir(root, &id);
    ensure_dir(&dir.join("backup"))?;
    let mut files = Vec::new();
    // The runtime DHCP names are not snapshotted: a rollback rebuilds them
    // from dnsmasq's live lease file instead (see dhcp-event rebuild), so
    // leases that changed during the pending window are kept as they are.
    for p in &changed {
        let dst = root.join(p);
        let (link, link_bytes) = match read_link_exact(&dst) {
            Some((s, b)) => (s, b),
            None => (None, None),
        };
        let is_link = link.is_some() || link_bytes.is_some();
        let existed = is_link || dst.is_file();
        let mode = if existed && !is_link {
            mode_of(&dst)
        } else {
            0
        };
        if existed && !is_link {
            let bytes = std::fs::read(&dst).with_context(|| format!("backing up {p}"))?;
            write_atomic(&dir.join("backup").join(p), &bytes, 0o600)?;
        }
        files.push(Backup {
            path: p.clone(),
            existed,
            mode,
            symlink: link,
            symlink_bytes: link_bytes,
        });
    }
    let services = if is_live(root) {
        affected_units(&changed)
            .into_iter()
            .map(|u| (u.to_string(), unit_active(u)))
            .collect()
    } else {
        BTreeMap::new()
    };
    let tx = Tx {
        id: id.clone(),
        created,
        deadline: created + opts.confirm_timeout,
        files,
        installed: new_paths.iter().cloned().collect(),
        services,
        boot_id: boot_id(),
    };
    write_atomic(
        &dir.join("tx.json"),
        serde_json::to_string_pretty(&tx)?.as_bytes(),
        0o600,
    )?;
    set_state(root, &id, INSTALLING)?;
    // Before `current` moves on, the last confirmed transaction must be
    // reachable through `committed` (repairs a crash after a confirm).
    if let Some(prev) = last_committed(root) {
        write_committed(root, &prev)?;
    }
    write_atomic(&state_dir(root).join("current"), id.as_bytes(), 0o644)?;

    // 5. Arm the guards before touching anything.
    if arms_guards(opts) {
        if let Err(e) = arm(&id, opts.confirm_timeout) {
            set_state(root, &id, ROLLED_BACK)?;
            return Err(e.context("could not arm the rollback guards; nothing was installed"));
        }
    }

    // 6. Install and reload; any failure rolls back at once.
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
                remove_durable(&root.join(p))?;
            }
        }
        run_actions(root, &actions_for(&changed, unbound_restart))
    };
    if let Err(e) = install() {
        eprintln!("apply: {e:#}; rolling back");
        rollback(root, &id, false)?;
        return Err(e.context(format!("transaction {id} rolled back")));
    }
    set_state(root, &id, INSTALLED)?;
    drop(lock);
    eprintln!(
        "apply: transaction {id} installed {} file(s); confirm within {} s with `panoptikon-gw confirm --tx {id}`",
        changed.len(),
        opts.confirm_timeout
    );
    if opts.foreground {
        return watch(root, &id);
    }
    Ok(ApplyResult::Armed(id))
}

/// A transaction id that is unique even for several applies from one
/// process within one second: seconds, pid, nanoseconds, and a counter; the
/// directory is created exclusively, so an id is never reused.
fn new_tx_id(root: &Path, created: u64) -> Result<String> {
    let parent = state_dir(root).join("tx");
    ensure_dir(&parent)?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    for n in 0..1000u32 {
        let id = format!("{created}-{}-{nanos:09}-{n}", std::process::id());
        match std::fs::create_dir(parent.join(&id)) {
            Ok(()) => {
                fsync_dir(&parent)?;
                return Ok(id);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).context("creating the transaction directory"),
        }
    }
    bail!("could not allocate a transaction id")
}

fn recovery_unit_text() -> String {
    format!(
        "# managed by panoptikon-gw apply, do not edit\n[Unit]\nDescription=Panoptikon gateway: roll back an unconfirmed apply left by a crash or reboot\nDefaultDependencies=no\nRequiresMountsFor=/var/lib/panoptikon-gw /etc\nAfter=local-fs.target\nBefore=systemd-sysctl.service sysinit.target network-pre.target {}\nConditionPathExists=/{STATE_DIR}/current\n\n[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart={RECOVERY_BIN} _recover --root /\nTimeoutStartSec=300\n\n[Install]\nWantedBy=sysinit.target\n",
        GATED_UNITS.join(" ")
    )
}

/// Units that must not start with candidate files when boot recovery fails.
pub const GATED_UNITS: &[&str] = &[
    // Candidate sysctls (ip_forward=1) must not load either.
    "systemd-sysctl.service",
    "nftables.service",
    "unbound.service",
    "dnsmasq.service",
    "chrony.service",
    "ppp@wan.service",
];

/// Drop-in that makes a gated unit require successful recovery. With the
/// recovery unit skipped (no transaction) the dependency is satisfied; with
/// recovery failed the unit does not start: the WAN stays down (fail
/// closed), and the gateway stays reachable on the LAN by SSH (no ruleset
/// loaded) and on the hypervisor console.
fn recovery_dropin_text() -> String {
    format!(
        "# managed by panoptikon-gw apply, do not edit\n# Start only after a successful boot recovery of an unconfirmed apply.\n[Unit]\nRequires={RECOVERY_UNIT}\nAfter={RECOVERY_UNIT}\n"
    )
}

fn recovery_dropin_path(unit: &str) -> PathBuf {
    Path::new("/etc/systemd/system")
        .join(format!("{unit}.d"))
        .join("05-panoptikon-gw-recover.conf")
}

/// Install the recovery unit and its binary, and enable the unit.
fn ensure_recovery() -> Result<()> {
    let exe = std::env::current_exe().context("locating panoptikon-gw")?;
    let bytes = std::fs::read(&exe).context("reading panoptikon-gw")?;
    if std::fs::read(RECOVERY_BIN).ok().as_deref() != Some(bytes.as_slice()) {
        write_atomic(Path::new(RECOVERY_BIN), &bytes, 0o755)?;
    }
    let unit = Path::new("/etc/systemd/system").join(RECOVERY_UNIT);
    let text = recovery_unit_text();
    let mut reload = false;
    if std::fs::read_to_string(&unit).ok().as_deref() != Some(text.as_str()) {
        write_atomic(&unit, text.as_bytes(), 0o644)?;
        reload = true;
    }
    let dropin = recovery_dropin_text();
    for u in GATED_UNITS {
        let p = recovery_dropin_path(u);
        if std::fs::read_to_string(&p).ok().as_deref() != Some(dropin.as_str()) {
            write_atomic(&p, dropin.as_bytes(), 0o644)?;
            reload = true;
        }
    }
    if reload {
        run_actions(Path::new("/"), &[cmd(&["systemctl", "daemon-reload"])])?;
    }
    // Activate it now, before the lock is taken (it stays active,
    // RemainAfterExit), so later restarts of the gated units find their
    // dependency satisfied and never start it while apply holds the lock.
    run_actions(
        Path::new("/"),
        &[cmd(&["systemctl", "start", RECOVERY_UNIT])],
    )?;
    let enabled = Command::new("systemctl")
        .args(["is-enabled", "--quiet", RECOVERY_UNIT])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !enabled {
        run_actions(
            Path::new("/"),
            &[cmd(&["systemctl", "enable", "--quiet", RECOVERY_UNIT])],
        )?;
        // The wants link and its directory must survive a power loss.
        fsync_dir(Path::new("/etc/systemd/system/sysinit.target.wants"))?;
        fsync_dir(Path::new("/etc/systemd/system"))?;
    }
    Ok(())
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
            &format!("--on-active={}", timeout + BACKSTOP_GRACE_SECS),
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

/// Wait until the transaction is decided or its deadline passes; then roll
/// back unless it was confirmed.
pub fn watch(root: &Path, id: &str) -> Result<ApplyResult> {
    let tx = load_tx(root, id)?;
    loop {
        match tx_state(root, id).as_str() {
            CONFIRMED => return Ok(ApplyResult::Confirmed(id.into())),
            ROLLED_BACK => return Ok(ApplyResult::RolledBack(id.into())),
            _ => {}
        }
        if now() >= tx.deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let _lock = lock(root)?;
    match tx_state(root, id).as_str() {
        CONFIRMED => Ok(ApplyResult::Confirmed(id.into())),
        ROLLED_BACK => Ok(ApplyResult::RolledBack(id.into())),
        _ => {
            eprintln!("apply: transaction {id} not confirmed before the deadline; rolling back");
            rollback(root, id, false)?;
            Ok(ApplyResult::RolledBack(id.into()))
        }
    }
}

/// ExecStopPost of the watcher and the backstop timer: roll back whatever is
/// still unresolved. A no-op after confirm or a finished rollback.
pub fn guard(root: &Path, id: &str) -> Result<()> {
    let _lock = lock(root)?;
    migrate_legacy(root, id)?;
    let state = tx_state(root, id);
    if !tx_dir(root, id).exists() || !unresolved(&state) {
        return Ok(());
    }
    eprintln!("apply: transaction {id} is {state} without a watcher; rolling back");
    rollback(root, id, false)
}

/// Boot recovery, before the gateway services start: roll back the current
/// transaction if it was never confirmed.
pub fn recover(root: &Path) -> Result<()> {
    // Never wait for the apply lock: at boot nobody holds it (flocks do not
    // survive a reboot). If it is held, an apply, confirm, watcher or guard
    // is running and owns the transaction; recovery is started then only as a
    // dependency of a service restart that holder issued, and waiting would
    // deadlock it. So: nothing to recover, succeed at once.
    let Some(_lock) = try_lock(root)? else {
        eprintln!("apply: recovery skipped: the apply lock is held by a running transaction");
        return Ok(());
    };
    let Some(id) = current_tx(root) else {
        return Ok(());
    };
    migrate_legacy(root, &id)?;
    let state = tx_state(root, &id);
    if !tx_dir(root, &id).exists() || !unresolved(&state) {
        return Ok(());
    }
    // Started during the same boot (e.g. activated by apply itself): the
    // transaction's guards own it.
    let tx_boot = load_tx(root, &id).ok().and_then(|t| t.boot_id);
    if tx_boot.is_some() && tx_boot == boot_id() {
        eprintln!("apply: transaction {id} is {state} in this boot; its guards own it");
        return Ok(());
    }
    eprintln!("apply: transaction {id} was {state} at boot; rolling back");
    rollback(root, &id, true)
}

/// Restore the backup of a transaction and return the services to their
/// recorded state. The caller holds the lock. Marks `rolled-back` only when
/// every step succeeded; a failure leaves `rolling-back` for a retry.
fn rollback(root: &Path, id: &str, boot: bool) -> Result<()> {
    let dir = tx_dir(root, id);
    if tx_state(root, id) == ROLLED_BACK {
        return Ok(());
    }
    let tx = load_tx(root, id)?;
    // Compare the installed main unbound config with the one restored.
    let unbound_restart = unbound_needs_restart(
        std::fs::read_to_string(root.join(UNBOUND_MAIN))
            .ok()
            .as_deref(),
        match tx.files.iter().find(|b| b.path == UNBOUND_MAIN) {
            Some(b) if b.existed && b.symlink.is_none() => {
                std::fs::read_to_string(dir.join("backup").join(UNBOUND_MAIN)).ok()
            }
            Some(_) => None,
            None => std::fs::read_to_string(root.join(UNBOUND_MAIN)).ok(),
        }
        .as_deref(),
    );
    set_state(root, id, ROLLING_BACK)?;
    let mut paths = BTreeSet::new();
    for b in &tx.files {
        let dst = root.join(safe_rel(&b.path)?);
        match (b.link_target(), b.existed) {
            (Some(target), _) => write_symlink(&dst, &target)?,
            (None, true) => {
                let bytes = std::fs::read(dir.join("backup").join(&b.path))
                    .with_context(|| format!("reading backup of {}", b.path))?;
                write_atomic(&dst, &bytes, b.mode)?;
            }
            (None, false) => {
                if dst.exists() || is_symlink(&dst) {
                    remove_durable(&dst)?;
                }
            }
        }
        paths.insert(b.path.clone());
    }
    let actions = if boot {
        boot_actions(&paths)
    } else {
        restore_actions(&paths, &tx.services, unbound_restart)
    };
    run_actions(root, &actions).context(format!(
        "transaction {id}: previous files restored, but restoring the services failed; it stays {ROLLING_BACK} and is retried"
    ))?;
    set_state(root, id, ROLLED_BACK)?;
    if is_live(root) {
        for unit in [
            format!("panoptikon-gw-apply-deadline-{id}.timer"),
            format!("panoptikon-gw-apply-watch-{id}.service"),
        ] {
            // The watcher unit may be the caller; --no-block avoids waiting on it.
            let _ = Command::new("systemctl")
                .args(["stop", "--no-block", &unit])
                .status();
        }
    }
    Ok(())
}

/// Keep the pending transaction. Accepted only once it is fully installed
/// (files in place, services reloaded), and only for `tx` if given.
pub fn confirm(root: &Path, tx: Option<&str>) -> Result<String> {
    let _lock = lock(root)?;
    let id = current_tx(root).ok_or_else(|| anyhow!("no apply transaction to confirm"))?;
    migrate_legacy(root, &id)?;
    if let Some(want) = tx {
        if want != id {
            bail!("transaction {want} is not the current one ({id})");
        }
    }
    match tx_state(root, &id).as_str() {
        INSTALLED => {}
        CONFIRMED => return Ok(format!("transaction {id} was already confirmed")),
        INSTALLING => bail!(
            "transaction {id} is still installing (or its apply died); it cannot be confirmed"
        ),
        s => bail!("transaction {id} is {s}; it cannot be confirmed"),
    }
    let t = load_tx(root, &id)?;
    // Checked under the lock: a confirm that arrives after the deadline
    // (e.g. queued behind a slow install) never overrides the rollback.
    if now() >= t.deadline {
        bail!("transaction {id} is past its deadline; it is rolled back, not confirmed");
    }
    // Commit record: the state file. The inventory is the transaction's own
    // `installed` list; installed.json only caches it (see installed_list).
    set_state(root, &id, CONFIRMED)?;
    write_committed(root, &id)?;
    write_inventory(root, Some(&id), &t.installed.iter().cloned().collect())?;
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
    fn transaction_ids_are_unique_within_a_second() {
        let tmp = std::env::temp_dir().join(format!(
            "panoptikon-gw-txid-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut ids = BTreeSet::new();
        for _ in 0..50 {
            assert!(ids.insert(new_tx_id(&tmp, 1_700_000_000).unwrap()));
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn foreground_on_the_live_root_still_arms_guards() {
        let live = ApplyOptions {
            root: PathBuf::from("/"),
            confirm_timeout: 60,
            foreground: true,
        };
        assert!(arms_guards(&live));
        let scratch = ApplyOptions {
            root: PathBuf::from("/nonexistent/scratch"),
            ..live
        };
        assert!(!arms_guards(&scratch));
    }

    #[test]
    fn recovery_unit_runs_before_the_gateway_services() {
        let u = recovery_unit_text();
        for s in [
            "nftables.service",
            "unbound.service",
            "dnsmasq.service",
            "ppp@wan.service",
        ] {
            let before = u.lines().find(|l| l.starts_with("Before=")).unwrap();
            assert!(before.contains(s), "{s}");
        }
        assert!(u.contains("\nDefaultDependencies=no\n"));
        assert!(u.contains("\nRequiresMountsFor=/var/lib/panoptikon-gw /etc\n"));
        assert!(u.contains(&format!("\nExecStart={RECOVERY_BIN} _recover --root /\n")));
        assert!(u.contains("\nWantedBy=sysinit.target\n"));
        // r2 B2: before systemd-sysctl, and the gated units require it.
        let before = u.lines().find(|l| l.starts_with("Before=")).unwrap();
        assert!(before.contains("systemd-sysctl.service"), "{before}");
        assert!(u.contains("\nRemainAfterExit=yes\n"));
        let d = recovery_dropin_text();
        assert!(d.contains(&format!("\nRequires={RECOVERY_UNIT}\n")));
        assert!(d.contains(&format!("\nAfter={RECOVERY_UNIT}\n")));
        for u in [
            "systemd-sysctl.service",
            "nftables.service",
            "ppp@wan.service",
            "unbound.service",
            "dnsmasq.service",
        ] {
            assert!(GATED_UNITS.contains(&u), "{u}");
        }
        let paths: BTreeSet<String> = [
            "etc/nftables.conf".to_string(),
            "etc/sysctl.d/90-panoptikon-gw.conf".to_string(),
        ]
        .into();
        assert!(
            boot_actions(&paths).is_empty(),
            "systemd-sysctl and nftables start after recovery"
        );
    }

    /// r3 F4: a rollback rebuilds the runtime DHCP names from the live lease
    /// file (rebuild before the restart, settle after it); it does not
    /// restore a snapshot.
    #[test]
    fn rollback_rebuilds_runtime_names_from_leases() {
        let paths: BTreeSet<String> =
            ["etc/unbound/unbound.conf.d/panoptikon.conf".to_string()].into();
        let services: BTreeMap<String, bool> = [("unbound.service".to_string(), true)].into();
        let a: Vec<String> = restore_actions(&paths, &services, true)
            .iter()
            .map(|v| v.join(" "))
            .collect();
        let rebuild = a
            .iter()
            .position(|c| c.ends_with("dhcp-event rebuild"))
            .unwrap();
        let restart = a
            .iter()
            .position(|c| c == "systemctl restart unbound.service")
            .unwrap();
        let settle = a
            .iter()
            .position(|c| c.ends_with("dhcp-event settle"))
            .unwrap();
        assert!(rebuild < restart && restart < settle, "{a:?}");
    }

    #[test]
    fn legacy_r1_journal_states() {
        let tmp = std::env::temp_dir().join(format!(
            "panoptikon-gw-legacy-{}-{}",
            std::process::id(),
            now()
        ));
        for (id, decision, marker, want) in [
            ("1-1", Some("confirm"), false, CONFIRMED),
            ("1-2", Some("rollback"), true, ROLLED_BACK),
            ("1-3", Some("rollback"), false, ROLLING_BACK),
            ("1-4", None, false, INSTALLING),
        ] {
            let d = tx_dir(&tmp, id);
            std::fs::create_dir_all(&d).unwrap();
            if let Some(x) = decision {
                std::fs::write(d.join("decision"), x).unwrap();
            }
            if marker {
                std::fs::write(d.join("rolled-back"), "1700000000\n").unwrap();
            }
            assert_eq!(tx_state(&tmp, id), want, "{id}");
        }
        let _ = std::fs::remove_dir_all(&tmp);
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
                "sh -c [ ! -x /usr/local/lib/panoptikon-gw/dhcp-event ] || /usr/local/lib/panoptikon-gw/dhcp-event rebuild",
                "systemctl try-restart unbound.service",
                "systemctl try-restart ppp@wan.service",
                "sh -c [ ! -x /usr/local/lib/panoptikon-gw/dhcp-event ] || /usr/local/lib/panoptikon-gw/dhcp-event settle",
            ]
        );
    }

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
        // Rollback of a data-only change, unbound active before: the reload
        // chain without the is-active guard (a dead unbound is restarted).
        let services: BTreeMap<String, bool> = [("unbound.service".to_string(), true)].into();
        let r: Vec<String> = restore_actions(&paths, &services, false)
            .iter()
            .map(|v| v.join(" "))
            .collect();
        assert!(r
            .iter()
            .any(|c| c.ends_with(UNBOUND_RELOAD_CHAIN) && !c.contains("is-active")));
        // Reservation-only DHCP change: reload (SIGHUP), not restart.
        let paths: BTreeSet<String> = [
            DHCP_HOSTSFILE.to_string(),
            "usr/local/lib/panoptikon-gw/dhcp-event".to_string(),
        ]
        .into();
        let a: Vec<String> = actions_for(&paths, false)
            .iter()
            .map(|v| v.join(" "))
            .collect();
        assert!(a.contains(&"systemctl try-reload-or-restart dnsmasq.service".to_string()));
        assert!(!a.iter().any(|c| c.contains("try-restart dnsmasq")));
    }

    #[test]
    fn rollback_restores_recorded_service_states() {
        let paths: BTreeSet<String> = [
            "etc/unbound/unbound.conf.d/panoptikon.conf",
            "etc/chrony/conf.d/panoptikon.conf",
            "etc/ppp/peers/wan",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let services: BTreeMap<String, bool> = [
            ("unbound.service".to_string(), true),
            ("ppp@wan.service".to_string(), false),
        ]
        .into();
        let a: Vec<String> = restore_actions(&paths, &services, true)
            .iter()
            .map(|v| v.join(" "))
            .collect();
        // Active before: restart (try-restart would not start a unit that
        // died against the new configuration).
        assert!(a.contains(&"systemctl restart unbound.service".to_string()));
        assert!(!a
            .iter()
            .any(|c| c == "systemctl try-restart unbound.service"));
        assert!(a.contains(&"systemctl stop ppp@wan.service".to_string()));
        // No record: try-restart.
        assert!(a.contains(&"systemctl try-restart chrony.service".to_string()));
        // At boot nothing is started; the services start after recovery.
        let b: Vec<String> = boot_actions(&paths).iter().map(|v| v.join(" ")).collect();
        assert!(!b
            .iter()
            .any(|c| c.starts_with("systemctl restart") || c.contains("dhcp-event")));
    }
}
