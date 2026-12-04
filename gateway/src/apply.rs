//! `apply` / `confirm` / `rollback`: generations and one atomic switch.
//!
//! * `/var/lib/panoptikon-gw/gen/<N>/` holds one complete rendered tree per
//!   apply, immutable once written (files and directories fsynced).
//! * `/etc/panoptikon-gw/active` is a relative symlink to the active
//!   generation; every rendered path (`/etc/...`, `/usr/local/lib/...`) is a
//!   relative symlink to `/etc/panoptikon-gw/active/<path>`, created once.
//!   The set of these links is the inventory: a link whose path the active
//!   generation does not have is stale and is pruned on confirm/rollback.
//! * `/var/lib/panoptikon-gw/state.json` is the only state:
//!   `{"confirmed": N}` or `{"pending": N, "prev": M, "deadline": <uptime>,
//!   "boot_id": .., "services": {..}}`, always replaced atomically.
//!
//! Activate, roll back = `rename()` of a fresh symlink over `active` +
//! fsync of its directory. One `flock` serializes the CLI commands (apply,
//! confirm, rollback, watcher, guards); boot code and service units never
//! take it. Deadlines are boot-scoped monotonic seconds (`/proc/uptime`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::validate::{self, Status};

pub const GEN_DIR: &str = "var/lib/panoptikon-gw/gen";
pub const ACTIVE: &str = "etc/panoptikon-gw/active";
pub const STATE: &str = "var/lib/panoptikon-gw/state.json";
pub const LOCK: &str = "var/lib/panoptikon-gw/apply.lock";
/// Copy of the binary used by the boot unit, the guards and the DHCP hooks.
pub const GW_BIN: &str = "/var/lib/panoptikon-gw/bin/panoptikon-gw";
pub const BOOT_UNIT: &str = "panoptikon-gw-boot.service";
/// The backstop timer fires this long after the deadline.
pub const BACKSTOP_GRACE_SECS: u64 = 60;
/// Generations kept besides the active, pending and previous one.
pub const KEEP_GENERATIONS: usize = 5;
/// Journal of the first apply (r1, up to 1fd0b13) and of r2–r4.
pub const LEGACY_DIR: &str = "var/lib/panoptikon-gw/apply";

#[derive(Debug, Clone)]
pub struct ApplyOptions {
    /// Install root; `/` on the gateway. Anything else is a scratch install
    /// for tests: no service actions and no systemd units.
    pub root: PathBuf,
    pub confirm_timeout: u64,
    /// Also wait for the decision in this process (live: guards still armed).
    pub foreground: bool,
}

/// Outcome of `apply` for the CLI.
#[derive(Debug, PartialEq, Eq)]
pub enum ApplyResult {
    NothingToDo,
    /// Armed; waiting for confirm in a systemd unit.
    Armed(u64),
    Confirmed(u64),
    RolledBack(u64),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev: Option<u64>,
    /// Uptime seconds (same boot) after which the pending change is rolled back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
    /// Was each affected unit active before the pending change?
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub services: BTreeMap<String, bool>,
    /// A rollback restored the files but restoring these services failed:
    /// the next CLI call or guard retries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<Restore>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restore {
    pub paths: BTreeSet<String>,
    pub services: BTreeMap<String, bool>,
}

// ------------------------------------------------------------------ basics

fn is_live(root: &Path) -> bool {
    root == Path::new("/")
}

/// The guards (watcher, backstop) and the boot unit are armed on every live
/// apply, `--foreground` included.
pub fn arms_guards(opts: &ApplyOptions) -> bool {
    is_live(&opts.root)
}

/// Seconds since boot, monotonic across wall-clock steps.
/// `PANOPTIKON_GW_UPTIME_OFFSET` adds seconds (tests only).
pub fn uptime() -> f64 {
    let base = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0)
        });
    let off = std::env::var("PANOPTIKON_GW_UPTIME_OFFSET")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    base + off
}

/// Current kernel boot id (`PANOPTIKON_GW_BOOT_ID` overrides it for tests).
pub fn boot_id() -> Option<String> {
    std::env::var("PANOPTIKON_GW_BOOT_ID")
        .ok()
        .or_else(|| std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn now_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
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

/// Secret templates are never part of a generation: filling them is the
/// deploy step's job.
pub fn is_template(path: &str) -> bool {
    path.ends_with(".template")
}

/// (path, mode) of every file in a rendered tree's MANIFEST.json, templates
/// excluded.
fn manifest_files(rendered: &Path) -> Result<Vec<(String, u32)>> {
    let raw = std::fs::read(rendered.join("MANIFEST.json")).context("reading MANIFEST.json")?;
    let v: Value = serde_json::from_slice(&raw).context("MANIFEST.json is not JSON")?;
    let mut out = Vec::new();
    for f in v["files"].as_array().into_iter().flatten() {
        let path = safe_rel(f["path"].as_str().unwrap_or_default())?.to_string();
        let mode = u32::from_str_radix(f["mode"].as_str().unwrap_or("0644"), 8)
            .map_err(|_| anyhow!("{path}: bad mode in MANIFEST.json"))?;
        if !is_template(&path) {
            out.push((path, mode));
        }
    }
    Ok(out)
}

fn fsync_dir(dir: &Path) -> Result<()> {
    File::open(dir)
        .and_then(|d| d.sync_all())
        .with_context(|| format!("syncing {}", dir.display()))
}

/// Create a directory and its missing ancestors, each made durable by
/// syncing its parent right after it is created.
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

/// Point `link` at `target` atomically (new symlink renamed over it).
#[cfg(unix)]
fn symlink_atomic(link: &Path, target: &Path) -> Result<()> {
    let dir = link
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent", link.display()))?;
    ensure_dir(dir)?;
    let name = link.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.panoptikon-gw-link"));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(target, &tmp)
        .with_context(|| format!("creating symlink {}", tmp.display()))?;
    std::fs::rename(&tmp, link).with_context(|| format!("switching {}", link.display()))?;
    fsync_dir(dir)
}

#[cfg(not(unix))]
fn symlink_atomic(_link: &Path, _target: &Path) -> Result<()> {
    bail!("generations need symlinks (unix only)")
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
    std::fs::symlink_metadata(p)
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

/// The exclusive CLI lock (apply, confirm, rollback, watcher, guards).
pub fn lock(root: &Path) -> Result<File> {
    let p = root.join(LOCK);
    ensure_dir(p.parent().unwrap())?;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&p)
        .context("opening the apply lock")?;
    f.lock().context("taking the apply lock")?;
    Ok(f)
}

pub fn read_state(root: &Path) -> Result<State> {
    match std::fs::read(root.join(STATE)) {
        Ok(b) => serde_json::from_slice(&b).context("state.json is not valid"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
        Err(e) => Err(e).context("reading state.json"),
    }
}

fn write_state(root: &Path, s: &State) -> Result<()> {
    write_atomic(
        &root.join(STATE),
        serde_json::to_string_pretty(s)?.as_bytes(),
        0o644,
    )
}

// ------------------------------------------------------------------ generations

pub fn gen_path(root: &Path, n: u64) -> PathBuf {
    root.join(GEN_DIR).join(n.to_string())
}

fn generations(root: &Path) -> Vec<u64> {
    let mut v: Vec<u64> = std::fs::read_dir(root.join(GEN_DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect();
    v.sort_unstable();
    v
}

/// The generation `active` points to.
pub fn active_gen(root: &Path) -> Option<u64> {
    let t = std::fs::read_link(root.join(ACTIVE)).ok()?;
    t.file_name()?.to_str()?.parse().ok()
}

/// Reserve the next generation number (exclusive mkdir).
fn new_gen(root: &Path) -> Result<u64> {
    let base = root.join(GEN_DIR);
    ensure_dir(&base)?;
    let mut n = generations(root).last().copied().unwrap_or(0) + 1;
    loop {
        match std::fs::create_dir(base.join(n.to_string())) {
            Ok(()) => {
                fsync_dir(&base)?;
                return Ok(n);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e).context("creating a generation"),
        }
    }
}

/// Entry of a generation: a regular file (bytes, mode) or a symlink target.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    File(Vec<u8>, u32),
    Link(PathBuf),
}

fn read_entry(p: &Path) -> Option<Entry> {
    if is_symlink(p) {
        return std::fs::read_link(p).ok().map(Entry::Link);
    }
    if p.is_file() {
        return Some(Entry::File(std::fs::read(p).ok()?, mode_of(p)));
    }
    None
}

/// Paths (relative) of every file or symlink in a generation.
fn gen_paths(root: &Path, n: u64) -> BTreeSet<String> {
    let base = gen_path(root, n);
    let mut out = BTreeSet::new();
    let mut stack = vec![base.clone()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                stack.push(p);
            } else if let Ok(rel) = p.strip_prefix(&base) {
                out.insert(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    out
}

/// Write one entry into a generation durably (dirs created and synced).
fn put_entry(gen_root: &Path, rel: &str, e: &Entry) -> Result<()> {
    let p = gen_root.join(rel);
    match e {
        Entry::File(bytes, mode) => write_atomic(&p, bytes, *mode),
        Entry::Link(target) => symlink_atomic(&p, target),
    }
}

/// Remove old generations, keeping the newest KEEP_GENERATIONS and the
/// ones the state names.
fn gc(root: &Path, st: &State) {
    let keep: BTreeSet<u64> = [st.confirmed, st.pending, st.prev, active_gen(root)]
        .into_iter()
        .flatten()
        .collect();
    let all = generations(root);
    let cut = all.len().saturating_sub(KEEP_GENERATIONS);
    for n in &all[..cut] {
        if !keep.contains(n) {
            let _ = std::fs::remove_dir_all(gen_path(root, *n));
        }
    }
}

// ------------------------------------------------------------------ links

/// Target of the link that serves `rel` from the active generation, relative
/// to the link's own directory (works on the live root and under a scratch
/// root alike).
pub fn link_target(rel: &str) -> PathBuf {
    let depth = Path::new(rel).components().count() - 1;
    let mut t = PathBuf::new();
    for _ in 0..depth {
        t.push("..");
    }
    t.push(ACTIVE);
    t.push(rel);
    t
}

fn is_our_link(root: &Path, rel: &str) -> bool {
    std::fs::read_link(root.join(rel))
        .map(|t| t == link_target(rel))
        .unwrap_or(false)
}

/// Point `active` at generation `n` (atomic).
fn switch(root: &Path, n: u64) -> Result<()> {
    let target = PathBuf::from("../..").join(GEN_DIR).join(n.to_string());
    symlink_atomic(&root.join(ACTIVE), &target)
}

/// Remove our links for paths that generation `keep` does not have.
fn prune_links(root: &Path, candidates: &BTreeSet<String>, keep: u64) -> Result<()> {
    let have = gen_paths(root, keep);
    for rel in candidates {
        if !have.contains(rel) && is_our_link(root, rel) {
            let p = root.join(rel);
            std::fs::remove_file(&p).with_context(|| format!("removing {}", p.display()))?;
            fsync_dir(p.parent().unwrap())?;
        }
    }
    Ok(())
}

/// Paths whose content differs between two generations.
fn diff_gens(root: &Path, a: u64, b: u64) -> BTreeSet<String> {
    let pa = gen_paths(root, a);
    let pb = gen_paths(root, b);
    pa.union(&pb)
        .filter(|rel| {
            read_entry(&gen_path(root, a).join(rel)) != read_entry(&gen_path(root, b).join(rel))
        })
        .cloned()
        .collect()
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
        p.starts_with("etc/unbound/") || p.starts_with("etc/systemd/system/unbound.service.d/")
    }) {
        u.push("unbound.service");
    }
    if any(&|p| p.starts_with("etc/dnsmasq.d/")) {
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

fn touches_dns(paths: &BTreeSet<String>) -> bool {
    paths
        .iter()
        .any(|p| p.starts_with("etc/unbound/") || p.ends_with("/dhcp-event"))
}

fn cmd(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn self_exe() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| GW_BIN.into())
}

/// Steps that load changed configuration that is not owned by a service.
fn config_actions(paths: &BTreeSet<String>) -> Vec<Vec<String>> {
    let any = |pred: &dyn Fn(&str) -> bool| paths.iter().any(|p| pred(p));
    let mut a = Vec::new();
    if any(&|p| p.starts_with("etc/systemd/")) {
        a.push(cmd(&["systemctl", "daemon-reload"]));
    }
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
    // Runtime DHCP names rebuilt from the lease file under the now active
    // policy, before unbound loads them again.
    if touches_dns(paths) {
        a.push(vec![self_exe(), "dhcp-names".into(), "rebuild".into()]);
    }
    a
}

/// After the services: rebuild again and reload unbound if anything changed
/// meanwhile; one coalesced follow-up catches an event that was already
/// running.
fn settle_actions(paths: &BTreeSet<String>) -> Vec<Vec<String>> {
    if touches_dns(paths) {
        vec![vec![
            self_exe(),
            "dhcp-names".into(),
            "settle".into(),
            "--first".into(),
        ]]
    } else {
        Vec::new()
    }
}

/// Forward apply: the firewall first, the WAN last; only running services
/// are restarted.
pub fn actions_for(paths: &BTreeSet<String>) -> Vec<Vec<String>> {
    let mut a = config_actions(paths);
    for u in affected_units(paths) {
        a.push(cmd(&["systemctl", "try-restart", u]));
    }
    a.extend(settle_actions(paths));
    a
}

/// Rollback: return every affected unit to its recorded state (restart what
/// was active, stop what was not; no record: try-restart).
pub fn restore_actions(
    paths: &BTreeSet<String>,
    services: &BTreeMap<String, bool>,
) -> Vec<Vec<String>> {
    let mut a = config_actions(paths);
    for u in affected_units(paths) {
        let verb = match services.get(u) {
            Some(true) => "restart",
            Some(false) => "stop",
            None => "try-restart",
        };
        a.push(cmd(&["systemctl", verb, u]));
    }
    a.extend(settle_actions(paths));
    a
}

fn run_actions(root: &Path, actions: &[Vec<String>]) -> Result<()> {
    for a in actions {
        if !is_live(root) {
            eprintln!(
                "apply: (root {}) would run: {}",
                root.display(),
                a.join(" ")
            );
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

// ------------------------------------------------------------------ legacy

/// Journals of the per-file designs (r1 up to 1fd0b13, r2–r4): decided
/// transactions are final and ignored; an undecided one must be resolved
/// with the binary that wrote it.
fn check_legacy(root: &Path) -> Result<()> {
    let dir = root.join(LEGACY_DIR);
    let Ok(cur) = std::fs::read_to_string(dir.join("current")) else {
        return Ok(());
    };
    let tx = dir.join("tx").join(cur.trim());
    if !tx.is_dir() {
        return Ok(());
    }
    let state = std::fs::read_to_string(tx.join("state")).ok();
    let decision = std::fs::read_to_string(tx.join("decision")).ok();
    let decided = match (
        state.as_deref().map(str::trim),
        decision.as_deref().map(str::trim),
    ) {
        (Some("confirmed" | "rolled-back"), _) => true,
        (Some(_), _) => false,
        (None, Some("confirm")) => true,
        (None, Some("rollback")) => tx.join("rolled-back").exists(),
        (None, _) => false,
    };
    if !decided {
        bail!(
            "a transaction of the previous apply design ({}) is still undecided; resolve it with the binary that started it, then retry",
            cur.trim()
        );
    }
    Ok(())
}

// ------------------------------------------------------------------ bootstrap

/// Boot unit: flips a pending generation of an earlier boot back to its
/// predecessor before the services start. No lock, no dependents.
pub fn boot_unit_text() -> String {
    format!(
        "# managed by panoptikon-gw apply, do not edit\n[Unit]\nDescription=Panoptikon gateway: undo an unconfirmed apply of an earlier boot\nDefaultDependencies=no\nRequiresMountsFor=/var/lib/panoptikon-gw /etc\nAfter=local-fs.target\nBefore=sysinit.target systemd-sysctl.service network-pre.target nftables.service unbound.service dnsmasq.service chrony.service systemd-resolved.service ppp@wan.service\nConditionPathExists=/{STATE}\n\n[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart={GW_BIN} _boot --root /\nTimeoutStartSec=60\n\n[Install]\nWantedBy=sysinit.target\n"
    )
}

/// AppArmor: the unbound and chronyd profiles check the resolved path of
/// their configuration, which now lives in the generations.
pub const APPARMOR_LOCAL: &[(&str, &str)] = &[
    ("usr.sbin.unbound", "/etc/apparmor.d/local/usr.sbin.unbound"),
    ("usr.sbin.chronyd", "/etc/apparmor.d/local/usr.sbin.chronyd"),
];

pub fn apparmor_local_text() -> String {
    "# managed by panoptikon-gw apply: configuration is served from generations\n/var/lib/panoptikon-gw/gen/ r,\n/var/lib/panoptikon-gw/gen/** r,\n/etc/panoptikon-gw/ r,\n/etc/panoptikon-gw/** r,\n".to_string()
}

/// Files of the r2–r4 boot recovery (lab installs only).
const OLD_RECOVERY_UNIT: &str = "panoptikon-gw-apply-recover.service";
const OLD_GATED: &[&str] = &[
    "systemd-sysctl.service",
    "nftables.service",
    "unbound.service",
    "dnsmasq.service",
    "chrony.service",
    "ppp@wan.service",
];

/// Install the binary copy, the boot unit and the AppArmor includes once;
/// remove the r2–r4 recovery machinery.
fn bootstrap() -> Result<()> {
    let sys = Path::new("/etc/systemd/system");
    let mut reload = false;
    let exe = std::env::current_exe().context("locating panoptikon-gw")?;
    let bytes = std::fs::read(&exe).context("reading panoptikon-gw")?;
    if std::fs::read(GW_BIN).ok().as_deref() != Some(bytes.as_slice()) {
        write_atomic(Path::new(GW_BIN), &bytes, 0o755)?;
    }
    let unit = sys.join(BOOT_UNIT);
    let text = boot_unit_text();
    if std::fs::read_to_string(&unit).ok().as_deref() != Some(text.as_str()) {
        write_atomic(&unit, text.as_bytes(), 0o644)?;
        reload = true;
    }
    if sys.join(OLD_RECOVERY_UNIT).exists() {
        let _ = Command::new("systemctl")
            .args(["disable", "--quiet", OLD_RECOVERY_UNIT])
            .status();
        std::fs::remove_file(sys.join(OLD_RECOVERY_UNIT))?;
        for u in OLD_GATED {
            let _ = std::fs::remove_file(sys.join(format!("{u}.d/05-panoptikon-gw-recover.conf")));
        }
        reload = true;
    }
    if reload {
        run_actions(Path::new("/"), &[cmd(&["systemctl", "daemon-reload"])])?;
    }
    let enabled = Command::new("systemctl")
        .args(["is-enabled", "--quiet", BOOT_UNIT])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !enabled {
        run_actions(
            Path::new("/"),
            &[cmd(&["systemctl", "enable", "--quiet", BOOT_UNIT])],
        )?;
        fsync_dir(&sys.join("sysinit.target.wants"))?;
        fsync_dir(sys)?;
    }
    let local = apparmor_local_text();
    for (profile, path) in APPARMOR_LOCAL {
        let prof = Path::new("/etc/apparmor.d").join(profile);
        if !prof.exists() {
            continue;
        }
        if std::fs::read_to_string(path).ok().as_deref() != Some(local.as_str()) {
            write_atomic(Path::new(path), local.as_bytes(), 0o644)?;
            if Path::new("/sbin/apparmor_parser").exists()
                || Path::new("/usr/sbin/apparmor_parser").exists()
            {
                run_actions(
                    Path::new("/"),
                    &[vec![
                        "apparmor_parser".into(),
                        "-r".into(),
                        prof.to_string_lossy().into_owned(),
                    ]],
                )?;
            }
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
    for o in validate::validate(rendered)? {
        if let Status::Fail(e) = &o.status {
            bail!("rendered tree fails validator {}:\n{e}", o.name);
        }
    }
    let new_files = manifest_files(rendered)?;
    let lock = lock(root)?;
    check_legacy(root)?;
    retry_restore(root)?;
    let st = read_state(root)?;
    if let Some(n) = st.pending {
        let same_boot = st.boot_id.is_some() && st.boot_id == boot_id();
        let deadline = st.deadline.unwrap_or(0.0);
        if same_boot && uptime() < deadline + BACKSTOP_GRACE_SECS as f64 {
            bail!(
                "generation {n} is pending until its deadline; run `panoptikon-gw confirm` or wait"
            );
        }
        eprintln!("apply: generation {n} is pending past its deadline; rolling it back first");
        rollback_locked(root, false)?;
    }
    if arms_guards(opts) {
        bootstrap().context("installing the boot unit; nothing was changed")?;
    }

    let new_paths: BTreeSet<String> = new_files.iter().map(|(p, _)| p.clone()).collect();

    // 1. The previous generation: the active one, plus whatever the rendered
    //    paths hold today that is not yet served by a link (adoption: the
    //    first apply after gw-deploy or r1, or a newly rendered path).
    let active = active_gen(root);
    let adopt: Vec<(String, Entry)> = new_paths
        .iter()
        .filter(|rel| !is_our_link(root, rel))
        .filter_map(|rel| read_entry(&root.join(rel)).map(|e| (rel.clone(), e)))
        .collect();
    let prev = match (active, adopt.is_empty()) {
        (Some(m), true) => m,
        _ => {
            let m = new_gen(root)?;
            let gm = gen_path(root, m);
            if let Some(a) = active {
                for rel in gen_paths(root, a) {
                    if let Some(e) = read_entry(&gen_path(root, a).join(&rel)) {
                        put_entry(&gm, &rel, &e)?;
                    }
                }
            }
            for (rel, e) in &adopt {
                let e = match e {
                    // Relative symlink targets keep their meaning from the
                    // original location.
                    Entry::Link(t) if t.is_relative() => Entry::Link(
                        Path::new("/")
                            .join(Path::new(rel).parent().unwrap_or(Path::new("")))
                            .join(t),
                    ),
                    other => other.clone(),
                };
                put_entry(&gm, rel, &e)?;
            }
            fsync_dir(&gm)?;
            // Same content as what is live: activate it before linking.
            switch(root, m)?;
            write_state(
                root,
                &State {
                    confirmed: Some(m),
                    ..State::default()
                },
            )?;
            m
        }
    };
    // 2. The candidate generation.
    let n = new_gen(root)?;
    let gn = gen_path(root, n);
    for (rel, mode) in &new_files {
        let bytes = std::fs::read(rendered.join(rel)).with_context(|| format!("reading {rel}"))?;
        put_entry(&gn, rel, &Entry::File(bytes, *mode))?;
    }

    // 3. Links for every rendered path (once; they point at `active`).
    for rel in &new_paths {
        if !is_our_link(root, rel) {
            symlink_atomic(&root.join(rel), &link_target(rel))?;
        }
    }
    let changed = diff_gens(root, prev, n);
    if changed.is_empty() {
        let _ = std::fs::remove_dir_all(&gn);
        drop(lock);
        return Ok(ApplyResult::NothingToDo);
    }

    // 4. Record the pending switch, arm the guards, switch, reload.
    let services = if is_live(root) {
        affected_units(&changed)
            .into_iter()
            .map(|u| (u.to_string(), unit_active(u)))
            .collect()
    } else {
        BTreeMap::new()
    };
    write_state(
        root,
        &State {
            pending: Some(n),
            prev: Some(prev),
            deadline: Some(uptime() + opts.confirm_timeout as f64),
            boot_id: boot_id(),
            services,
            ..State::default()
        },
    )?;
    if arms_guards(opts) {
        if let Err(e) = arm(n, opts.confirm_timeout) {
            write_state(
                root,
                &State {
                    confirmed: Some(prev),
                    ..State::default()
                },
            )?;
            return Err(e.context("could not arm the rollback guards; nothing was switched"));
        }
    }
    switch(root, n)?;
    if let Err(e) = run_actions(root, &actions_for(&changed)) {
        eprintln!("apply: {e:#}; rolling back");
        rollback_locked(root, false)?;
        return Err(e.context(format!("generation {n} rolled back")));
    }
    drop(lock);
    eprintln!(
        "apply: generation {n} active ({} path(s) changed); confirm within {} s with `panoptikon-gw confirm`",
        changed.len(),
        opts.confirm_timeout
    );
    if opts.foreground {
        return watch(root, n);
    }
    Ok(ApplyResult::Armed(n))
}

/// Start the watcher unit (with its ExecStopPost) and the backstop timer.
fn arm(n: u64, timeout: u64) -> Result<()> {
    let exe = self_exe();
    let stamp = now_epoch();
    let backstop = Command::new("systemd-run")
        .args([
            &format!("--unit=panoptikon-gw-apply-deadline-{n}-{stamp}"),
            "--collect",
            "--quiet",
            &format!("--on-active={}", timeout + BACKSTOP_GRACE_SECS),
            "-p",
            "TimeoutStartSec=600",
            &exe,
            "_deadline",
            "--root",
            "/",
            "--gen",
            &n.to_string(),
        ])
        .status()
        .context("running systemd-run")?;
    if !backstop.success() {
        bail!("systemd-run (backstop timer) failed: {backstop}");
    }
    let watcher = Command::new("systemd-run")
        .args([
            &format!("--unit=panoptikon-gw-apply-watch-{n}-{stamp}"),
            "--collect",
            "--quiet",
            "-p",
            "TimeoutStopSec=600",
            "-p",
            &format!("ExecStopPost={exe} _post --root / --gen {n}"),
            &exe,
            "_watch",
            "--root",
            "/",
            "--gen",
            &n.to_string(),
        ])
        .status()
        .context("running systemd-run")?;
    if !watcher.success() {
        bail!("systemd-run (watcher) failed: {watcher}");
    }
    Ok(())
}

fn outcome(st: &State, n: u64) -> ApplyResult {
    if st.confirmed == Some(n) {
        ApplyResult::Confirmed(n)
    } else {
        ApplyResult::RolledBack(n)
    }
}

/// Wait until generation `n` is decided or its deadline passes; then roll
/// back unless it was confirmed.
pub fn watch(root: &Path, n: u64) -> Result<ApplyResult> {
    loop {
        let st = read_state(root)?;
        if st.pending != Some(n) {
            return Ok(outcome(&st, n));
        }
        if uptime() >= st.deadline.unwrap_or(0.0) {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let _lock = lock(root)?;
    let st = read_state(root)?;
    if st.pending != Some(n) {
        return Ok(outcome(&st, n));
    }
    eprintln!("apply: generation {n} not confirmed before the deadline; rolling back");
    rollback_locked(root, false)?;
    Ok(ApplyResult::RolledBack(n))
}

/// ExecStopPost of the watcher and the backstop timer: roll back generation
/// `n` if it is still pending; retry a failed service restore.
pub fn guard(root: &Path, n: u64) -> Result<()> {
    let _lock = lock(root)?;
    retry_restore(root)?;
    if read_state(root)?.pending == Some(n) {
        eprintln!("apply: generation {n} still pending without a watcher; rolling back");
        rollback_locked(root, false)?;
    }
    Ok(())
}

/// Manual rollback of the pending generation.
pub fn rollback(root: &Path) -> Result<String> {
    let _lock = lock(root)?;
    let st = read_state(root)?;
    let Some(n) = st.pending else {
        bail!("no pending generation to roll back");
    };
    rollback_locked(root, false)?;
    Ok(format!("generation {n} rolled back"))
}

/// Switch back to `prev` (caller holds the lock, or it is boot).
fn rollback_locked(root: &Path, boot: bool) -> Result<()> {
    let st = read_state(root)?;
    let (Some(n), Some(m)) = (st.pending, st.prev) else {
        return Ok(());
    };
    switch(root, m)?;
    let changed = diff_gens(root, m, n);
    let restore = (!boot).then(|| Restore {
        paths: changed.clone(),
        services: st.services.clone(),
    });
    write_state(
        root,
        &State {
            confirmed: Some(m),
            restore: restore.clone(),
            ..State::default()
        },
    )?;
    prune_links(root, &gen_paths(root, n), m)?;
    if restore.is_some() {
        retry_restore(root)?;
    }
    Ok(())
}

/// Return the services of a rolled-back generation to their recorded state;
/// on success the record is cleared, on failure it stays for the next try.
fn retry_restore(root: &Path) -> Result<()> {
    let st = read_state(root)?;
    let Some(r) = st.restore.clone() else {
        return Ok(());
    };
    run_actions(root, &restore_actions(&r.paths, &r.services)).context(
        "the previous generation is active, but restoring the services failed; retried by the next guard or CLI call",
    )?;
    write_state(
        root,
        &State {
            restore: None,
            ..st
        },
    )
}

/// Keep the pending generation: same boot, before its deadline.
pub fn confirm(root: &Path) -> Result<String> {
    let _lock = lock(root)?;
    let st = read_state(root)?;
    let Some(n) = st.pending else {
        return match st.confirmed {
            Some(c) => Ok(format!("generation {c} was already confirmed")),
            None => bail!("no pending generation to confirm"),
        };
    };
    if st.boot_id.is_none() || st.boot_id != boot_id() {
        bail!("generation {n} is from an earlier boot; it is rolled back, not confirmed");
    }
    if uptime() >= st.deadline.unwrap_or(0.0) {
        bail!("generation {n} is past its deadline; it is rolled back, not confirmed");
    }
    let prev = st.prev;
    let new = State {
        confirmed: Some(n),
        ..State::default()
    };
    write_state(root, &new)?;
    if let Some(m) = prev {
        prune_links(root, &gen_paths(root, m), n)?;
    }
    gc(root, &new);
    if is_live(root) {
        let _ = Command::new("sh")
            .args([
                "-c",
                &format!("systemctl stop 'panoptikon-gw-apply-deadline-{n}-*.timer' 2>/dev/null"),
            ])
            .status();
    }
    Ok(format!("generation {n} confirmed"))
}

/// Boot, before the services start, without any lock (no apply can run this
/// early): a generation still pending from an earlier boot is switched back
/// to its predecessor. Same boot (e.g. started by hand): left to the guards.
pub fn boot(root: &Path) -> Result<()> {
    let st = read_state(root)?;
    let Some(n) = st.pending else {
        // A restore owed by a previous boot is moot: services start fresh.
        if st.restore.is_some() {
            write_state(
                root,
                &State {
                    restore: None,
                    ..st
                },
            )?;
        }
        return Ok(());
    };
    if st.boot_id.is_some() && st.boot_id == boot_id() {
        return Ok(());
    }
    eprintln!("apply: generation {n} was pending at boot; switching back");
    rollback_locked(root, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_are_not_part_of_a_generation() {
        assert!(is_template("etc/ppp/chap-secrets.template"));
        assert!(!is_template("etc/ppp/peers/wan"));
    }

    #[test]
    fn unsafe_paths_are_refused() {
        assert!(safe_rel("etc/x").is_ok());
        assert!(safe_rel("/etc/x").is_err());
        assert!(safe_rel("etc/../../x").is_err());
        assert!(safe_rel("").is_err());
    }

    #[test]
    fn link_targets_are_relative_to_the_link() {
        assert_eq!(
            link_target("etc/nftables.conf"),
            PathBuf::from("../etc/panoptikon-gw/active/etc/nftables.conf")
        );
        assert_eq!(
            link_target("usr/local/lib/panoptikon-gw/dhcp-event"),
            PathBuf::from(
                "../../../../etc/panoptikon-gw/active/usr/local/lib/panoptikon-gw/dhcp-event"
            )
        );
    }

    #[test]
    fn boot_unit_is_ordered_but_never_required() {
        let u = boot_unit_text();
        let before = u.lines().find(|l| l.starts_with("Before=")).unwrap();
        for s in [
            "systemd-sysctl.service",
            "nftables.service",
            "unbound.service",
            "dnsmasq.service",
            "ppp@wan.service",
        ] {
            assert!(before.contains(s), "{s}");
        }
        assert!(u.contains("\nDefaultDependencies=no\n"));
        assert!(!u.contains("Requires="));
        assert!(u.contains(&format!("\nExecStart={GW_BIN} _boot --root /\n")));
    }

    #[test]
    fn foreground_on_the_live_root_still_arms_guards() {
        let live = ApplyOptions {
            root: PathBuf::from("/"),
            confirm_timeout: 60,
            foreground: true,
        };
        assert!(arms_guards(&live));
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
        let a: Vec<String> = actions_for(&paths).iter().map(|v| v.join(" ")).collect();
        let pos = |needle: &str| a.iter().position(|c| c.contains(needle)).unwrap();
        assert!(pos("daemon-reload") < pos("nft -f"));
        assert!(pos("nft -f") < pos("dhcp-names rebuild"));
        assert!(pos("dhcp-names rebuild") < pos("try-restart unbound"));
        assert!(pos("try-restart unbound") < pos("try-restart ppp@wan"));
        assert!(pos("try-restart ppp@wan") < pos("dhcp-names settle"));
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
        let a: Vec<String> = restore_actions(&paths, &services)
            .iter()
            .map(|v| v.join(" "))
            .collect();
        assert!(a.contains(&"systemctl restart unbound.service".to_string()));
        assert!(a.contains(&"systemctl stop ppp@wan.service".to_string()));
        assert!(a.contains(&"systemctl try-restart chrony.service".to_string()));
    }
}
