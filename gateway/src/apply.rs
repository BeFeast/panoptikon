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
//!   "boot_id": .., "services": {..}, "sysctls": {..}}`, always replaced atomically.
//!
//! Activate, roll back = `rename()` of a fresh symlink over `active` +
//! fsync of its directory. One `flock` serializes the CLI commands (apply,
//! confirm, rollback, watcher, guards); boot code and service units never
//! take it. Deadlines are boot-scoped monotonic seconds (`/proc/uptime`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::import::sha256_hex;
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
/// Created by the boot unit once the selected generation is settled; the
/// gated services only start when it exists (fail closed).
pub const BOOT_OK: &str = "run/panoptikon-gw/boot-ok";
/// Units recorded in each generation for the boot unit to (re)start.
const GEN_UNITS: &str = ".units_to_enable.json";
const GEN_MANIFEST: &str = ".manifest.json";
const ACTION_TIMEOUT: Duration = Duration::from_secs(30);
/// Minimum remaining budget before launching a live action; below this floor
/// we skip the action and roll back explicitly instead of running `timeout`
/// with a near-zero duration.
const MIN_ACTION_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
pub struct ApplyOptions {
    /// Install root; `/` on the gateway. Anything else is a scratch install
    /// for tests: no service actions and no systemd units.
    pub root: PathBuf,
    pub confirm_timeout: u64,
    /// The CLI will also watch for the decision (live: guards still armed).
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
    /// Runtime values before apply for keys absent from the previous generation.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sysctls: BTreeMap<String, String>,
    /// The pending generation is active and its service actions finished:
    /// only then can it be confirmed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub applied: bool,
    /// A rollback restored the files but restoring these services failed:
    /// the next CLI call or guard retries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<Restore>,
}

impl State {
    /// Whether this apply state was recorded during the current kernel boot.
    /// Same comparison the store and the boot unit used before: the recorded
    /// id must equal the current one. A different id, or a missing recorded id
    /// while the kernel reports one, is another boot. On a kernel that reports
    /// no id, states are recorded without one too (both `None`), count as the
    /// current boot, and only the deadlines expire them.
    pub fn is_current_boot(&self) -> bool {
        self.boot_id == boot_id()
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restore {
    pub paths: BTreeSet<String>,
    pub services: BTreeMap<String, bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sysctls: BTreeMap<String, String>,
    /// Whether restoring the previous generation requires restarting unbound
    /// instead of reloading it in place. Defaults to `true` for older state files.
    #[serde(default = "default_true")]
    pub unbound_restart: bool,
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

#[derive(Deserialize, Serialize)]
struct FileDigest {
    mode: u32,
    sha256: String,
}

/// Files to install and their expected digests (templates are excluded).
fn manifest_files(rendered: &Path) -> Result<(BTreeMap<String, FileDigest>, Vec<String>)> {
    let raw = std::fs::read(rendered.join("MANIFEST.json")).context("reading MANIFEST.json")?;
    let v: Value = serde_json::from_slice(&raw).context("MANIFEST.json is not JSON")?;
    let files = v["files"]
        .as_array()
        .context("MANIFEST.json has no files array")?;
    let mut out = BTreeMap::new();
    for f in files {
        let path = safe_rel(f["path"].as_str().unwrap_or_default())?.to_string();
        if path.starts_with('.') {
            bail!("{path}: generation metadata is reserved");
        }
        let mode = u32::from_str_radix(f["mode"].as_str().unwrap_or("0644"), 8)
            .map_err(|_| anyhow!("{path}: bad mode in MANIFEST.json"))?;
        if !is_template(&path) {
            let sha256 = f["sha256"]
                .as_str()
                .context("missing file checksum")?
                .into();
            out.insert(path, FileDigest { mode, sha256 });
        }
    }
    let units = serde_json::from_value(v["units_to_enable"].clone())
        .context("invalid units_to_enable in MANIFEST.json")?;
    Ok((out, units))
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
        set_mode(&tmp, mode)?;
        f.sync_all()?;
    }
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

/// Non-blocking attempt to take the exclusive apply lock. Returns `Ok(None)`
/// if another apply/confirm/rollback/guard operation currently holds it.
pub fn try_lock(root: &Path) -> Result<Option<File>> {
    let p = root.join(LOCK);
    ensure_dir(p.parent().unwrap())?;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&p)
        .context("opening the apply lock")?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e).context("taking the apply lock"),
    }
}

/// Units recorded for generation `n`, if present.
pub(crate) fn gen_units(root: &Path, n: u64) -> Vec<String> {
    std::fs::read(gen_path(root, n).join(GEN_UNITS))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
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
    let n = t.file_name()?.to_str()?.parse().ok()?;
    (t == active_target(n)).then_some(n)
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
                let rel = rel.to_string_lossy().replace('\\', "/");
                if !rel.starts_with('.') {
                    out.insert(rel);
                }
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

fn write_gen_manifest(base: &Path, files: &BTreeMap<String, FileDigest>) -> Result<()> {
    write_atomic(&base.join(GEN_MANIFEST), &serde_json::to_vec(files)?, 0o644)
}

/// Check the installed inventory without following symlinks. The manifest
/// covers the exact files served by active, plus the boot unit's unit list.
fn verify_generation(root: &Path, n: u64) -> Result<()> {
    let base = gen_path(root, n);
    verify_gen_files(&base).with_context(|| format!("generation {n} failed integrity verification"))
}

/// Compare the live links, immutable files and required services with the
/// apply generation. Runtime policy contents need a module-specific probe.
pub fn observe(root: &Path) -> Value {
    let n = active_gen(root);
    let mut drift = Vec::new();
    if let Some(n) = n {
        if verify_generation(root, n).is_err() {
            drift.push(serde_json::json!({"component":"files","code":"generation_integrity","message":"The active rendered files differ from their manifest."}));
        }
        for rel in gen_paths(root, n) {
            if !is_our_link(root, &rel) {
                drift.push(serde_json::json!({"component":"configuration","code":"managed_link","message":format!("Managed link {rel} differs from the applied generation.")}));
            }
        }
        if is_live(root) {
            let units: Vec<String> = std::fs::read(gen_path(root, n).join(GEN_UNITS))
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default();
            for unit in units
                .iter()
                .filter(|unit| GATED_UNITS.contains(&unit.as_str()))
            {
                if !unit_active(unit) {
                    drift.push(serde_json::json!({"component":unit,"code":"inactive_unit","message":"An expected service is inactive."}));
                }
            }
        }
    }
    serde_json::json!({
        "generation": n,
        "checked_at": n.map(|_| now_epoch()),
        "matches_applied": (!drift.is_empty()).then_some(false),
        "drift": drift,
    })
}

fn verify_gen_files(base: &Path) -> Result<()> {
    if !std::fs::symlink_metadata(base)?.is_dir() {
        bail!("generation directory is not a directory");
    }
    let manifest = base.join(GEN_MANIFEST);
    let metadata = std::fs::symlink_metadata(&manifest)
        .context("missing or unreadable generation manifest")?;
    if !metadata.is_file() {
        bail!("generation manifest is not a regular file");
    }
    let mut expected: BTreeMap<String, FileDigest> =
        serde_json::from_slice(&std::fs::read(&manifest)?)
            .context("invalid generation manifest")?;
    let mut dirs = vec![base.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path == manifest {
                continue;
            }
            let rel = path
                .strip_prefix(base)?
                .to_str()
                .context("non-UTF-8 path")?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                dirs.push(path);
                continue;
            }
            let digest = expected
                .remove(rel)
                .with_context(|| format!("{rel}: not in generation manifest"))?;
            if !kind.is_file() {
                bail!("{rel}: not a regular file");
            }
            #[cfg(unix)]
            if mode_of(&path) != digest.mode {
                bail!("{rel}: mode mismatch");
            }
            if sha256_hex(&std::fs::read(&path).with_context(|| format!("reading {rel}"))?)
                != digest.sha256
            {
                bail!("{rel}: sha256 mismatch");
            }
        }
    }
    if let Some((rel, _)) = expected.first_key_value() {
        bail!("{rel}: missing from generation");
    }
    Ok(())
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

fn active_target(n: u64) -> PathBuf {
    PathBuf::from("../..").join(GEN_DIR).join(n.to_string())
}

/// Verify the target, then point `active` at generation `n` (atomic).
fn switch(root: &Path, n: u64) -> Result<()> {
    verify_generation(root, n)?;
    symlink_atomic(&root.join(ACTIVE), &active_target(n))
}

/// Remove a link only if, after atomically moving it aside, it is still
/// our link (an administrator may have replaced it in the meantime).
fn remove_our_link(root: &Path, rel: &str) -> Result<()> {
    let p = root.join(rel);
    let dir = p.parent().unwrap();
    let aside = dir.join(format!(
        ".{}.panoptikon-gw-prune",
        p.file_name().unwrap_or_default().to_string_lossy()
    ));
    match std::fs::rename(&p, &aside) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()), // gone already
        Err(e) => return Err(e).with_context(|| format!("removing {}", p.display())),
    }
    if std::fs::read_link(&aside)
        .map(|t| t == link_target(rel))
        .unwrap_or(false)
    {
        std::fs::remove_file(&aside)?;
    } else {
        std::fs::rename(&aside, &p)
            .with_context(|| format!("restoring {} after a concurrent change", p.display()))?;
    }
    fsync_dir(dir)
}

/// Every path any generation on disk serves: the durable record of which
/// links may exist.
fn managed_paths(root: &Path) -> BTreeSet<String> {
    generations(root)
        .into_iter()
        .flat_map(|n| gen_paths(root, n))
        .collect()
}

/// Remove our links for paths the active generation does not serve. Run at
/// the start of every CLI command and after every decision, so cleanup that
/// a crash interrupted is always finished later.
fn reconcile_links(root: &Path) -> Result<()> {
    let Some(active) = active_gen(root) else {
        return Ok(());
    };
    let have = gen_paths(root, active);
    for rel in managed_paths(root) {
        if !have.contains(&rel) && is_our_link(root, &rel) {
            remove_our_link(root, &rel)?;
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
/// Verbatim pfSense custom options for unbound.
pub const UNBOUND_CUSTOM: &str = "etc/unbound/panoptikon/custom-options.conf";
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

/// Whether transitioning from `from_gen` to `to_gen` requires restarting
/// unbound rather than reloading it in place. Covers main config listening/control
/// keys, custom options listening/control keys, and systemd unit drop-ins.
fn unbound_restart_for_gens(
    root: &Path,
    from_gen: u64,
    to_gen: u64,
    paths: &BTreeSet<String>,
) -> bool {
    if paths
        .iter()
        .any(|p| p.starts_with("etc/systemd/system/unbound.service.d/"))
    {
        return true;
    }
    let read = |g: u64, rel: &str| std::fs::read_to_string(gen_path(root, g).join(rel)).ok();
    let main_before = read(from_gen, UNBOUND_MAIN);
    let main_after = read(to_gen, UNBOUND_MAIN);
    if unbound_needs_restart(main_before.as_deref(), main_after.as_deref()) {
        return true;
    }
    let custom_before = read(from_gen, UNBOUND_CUSTOM)
        .map(|s| unbound_listen_signature(&s))
        .unwrap_or_default();
    let custom_after = read(to_gen, UNBOUND_CUSTOM)
        .map(|s| unbound_listen_signature(&s))
        .unwrap_or_default();
    custom_before != custom_after
}

/// Reload unbound in place, keeping its cache, so DNS never stops
/// answering: `reload_keep_cache` (unbound >= 1.18), then `reload`, and a
/// restart only if both fail (which also starts it if it was inactive/failed).
const UNBOUND_RELOAD_CHAIN: &str =
    "unbound-control reload_keep_cache || unbound-control reload || systemctl restart unbound.service";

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

/// Parse assignments in the managed sysctl drop-ins. Normalize each key to
/// its procfs path, including names with dots in an interface component.
fn sysctl_keys(root: &Path, n: u64) -> Result<BTreeMap<String, bool>> {
    let mut keys = BTreeMap::new();
    for rel in gen_paths(root, n)
        .iter()
        .filter(|p| p.starts_with("etc/sysctl.d/") && p.ends_with(".conf"))
    {
        for line in std::fs::read_to_string(gen_path(root, n).join(rel))?.lines() {
            let line = line.trim();
            if line.starts_with(['#', ';']) {
                continue;
            }
            let Some((name, _)) = line.split_once('=') else {
                continue;
            };
            let name = name.trim();
            let (optional, name) = name
                .strip_prefix('-')
                .map_or((false, name), |name| (true, name.trim()));
            let path = if name
                .find(['.', '/'])
                .is_some_and(|i| name.as_bytes()[i] == b'.')
            {
                name.chars()
                    .map(|c| match c {
                        '.' => '/',
                        '/' => '.',
                        c => c,
                    })
                    .collect()
            } else {
                name.to_string()
            };
            keys.insert(safe_rel(&path)?.to_string(), optional);
        }
    }
    Ok(keys)
}

fn snapshot_sysctls(root: &Path, prev: u64, next: u64) -> Result<BTreeMap<String, String>> {
    let old = sysctl_keys(root, prev)?;
    let mut saved = BTreeMap::new();
    for (key, optional) in sysctl_keys(root, next)? {
        if old.contains_key(&key) {
            continue;
        }
        let path = root.join("proc/sys").join(&key);
        let mut value = std::fs::read_to_string(&path);
        if is_live(root)
            && value
                .as_ref()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            && matches!(
                key.as_str(),
                "net/netfilter/nf_conntrack_max" | "net/netfilter/nf_conntrack_udp_timeout_stream"
            )
        {
            // On a fresh install nft would load this module. Load it
            // before reading its defaults, before any sysctl is changed.
            run_actions(root, &[cmd(&["modprobe", "nf_conntrack"])])?;
            value = std::fs::read_to_string(&path);
        }
        match value {
            Ok(value) => {
                saved.insert(key, value.trim_end_matches('\n').to_string());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && (optional || !is_live(root)) => {}
            Err(e) => return Err(e).with_context(|| format!("saving pre-apply sysctl {key}")),
        }
    }
    Ok(saved)
}

fn restore_sysctls(root: &Path, saved: &BTreeMap<String, String>) -> Result<()> {
    let mut result = Ok(());
    for (key, value) in saved {
        let key = safe_rel(key)?;
        let write = run_actions(
            root,
            &[cmd(&["sysctl", "-w", "--", &format!("{key}={value}")])],
        );
        result = result.and(write);
    }
    result
}

/// Steps that load changed configuration that is not owned by a service.
fn config_actions(paths: &BTreeSet<String>) -> Vec<Vec<String>> {
    let any = |pred: &dyn Fn(&str) -> bool| paths.iter().any(|p| pred(p));
    let mut a = Vec::new();
    if any(&|p| p.starts_with("etc/systemd/")) {
        a.push(cmd(&["systemctl", "daemon-reload"]));
    }
    if any(&|p| p.starts_with("etc/sysusers.d/")) {
        a.push(cmd(&["systemd-sysusers"]));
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
    if any(&|p| p == "etc/hostname") {
        a.push(cmd(&["hostname", "-F", "/etc/hostname"]));
    }
    // Runtime DHCP names rebuilt from the lease file under the now active
    // policy, before unbound loads them again.
    // Optional ('-'): runtime names never block the service actions.
    if touches_dns(paths) {
        a.push(vec![
            format!("-{}", self_exe()),
            "dhcp-names".into(),
            "rebuild".into(),
        ]);
    }
    a
}

/// The PPPoE unit (Type=notify) is ready only once the session is up: with no
/// carrier on the WAN (a gateway deployed links-down before its cutover, a
/// dead modem) a blocking restart runs into the action timeout and fails the
/// whole apply. The restart is queued instead; whether the WAN came back is
/// what the operator confirms (or the deadline rolls back).
const PPP_UNIT: &str = "ppp@wan.service";

fn ppp_restart(verb: &str) -> Vec<String> {
    cmd(&["systemctl", verb, PPP_UNIT, "--no-block"])
}

/// The API may be waiting for this apply to return its transaction ID.
/// Restart it after the other service actions, outside the request process.
fn api_restart(paths: &BTreeSet<String>) -> Vec<Vec<String>> {
    if !paths.contains("etc/systemd/system/panoptikon-gw-api.service") {
        return Vec::new();
    }
    vec![cmd(&[
        "systemd-run",
        "--on-active=3",
        "--collect",
        "--quiet",
        "/bin/sh",
        "-c",
        "if [ -f /etc/systemd/system/panoptikon-gw-api.service ]; then systemctl try-restart panoptikon-gw-api.service; else systemctl stop panoptikon-gw-api.service panoptikon-gw-priv.socket; fi",
    ])]
}

/// After the services: rebuild again and reload unbound if anything changed
/// meanwhile; one coalesced follow-up catches an event that was already
/// running.
fn settle_actions(paths: &BTreeSet<String>) -> Vec<Vec<String>> {
    if touches_dns(paths) {
        vec![vec![
            format!("-{}", self_exe()),
            "dhcp-names".into(),
            "settle".into(),
            "--first".into(),
        ]]
    } else {
        Vec::new()
    }
}

/// Forward apply: the firewall first, the WAN last. Unbound is reloaded in
/// place with its cache unless a listening/control setting or systemd drop-in
/// changed; dnsmasq gets a SIGHUP when only reservations changed. Reload
/// chains fall back to starting/restarting inactive or failed units.
pub fn actions_for(paths: &BTreeSet<String>, unbound_restart: bool) -> Vec<Vec<String>> {
    let mut a = config_actions(paths);
    for u in affected_units(paths) {
        let kind = change_kind(u, paths, unbound_restart);
        if u == "dnsmasq.service" {
            // DHCP removed: stop dnsmasq instead of restarting it on its
            // package defaults (DNS on port 53, where unbound listens).
            let verb = match kind {
                Change::Reload => "reload-or-restart",
                Change::Restart => "restart",
            };
            a.push(cmd(&[
                "sh",
                "-c",
                &format!(
                    "if [ -e /etc/dnsmasq.d/panoptikon-dhcp.conf ]; then exec systemctl {verb} dnsmasq.service; else exec systemctl stop dnsmasq.service; fi"
                ),
            ]));
            continue;
        }
        match (u, kind) {
            ("unbound.service", Change::Reload) => a.push(cmd(&["sh", "-c", UNBOUND_RELOAD_CHAIN])),
            (_, Change::Reload) => a.push(cmd(&["systemctl", "reload-or-restart", u])),
            (PPP_UNIT, Change::Restart) => a.push(ppp_restart("restart")),
            (_, Change::Restart) => a.push(cmd(&["systemctl", "restart", u])),
        }
    }
    a.extend(settle_actions(paths));
    a.extend(api_restart(paths));
    a
}

/// Rollback: return every affected unit to its recorded state (reload or
/// restart what was active, stop what was not; no record: try-restart).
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
            (Some(true), Change::Restart) if u == PPP_UNIT => a.push(ppp_restart("restart")),
            (Some(true), Change::Restart) => a.push(cmd(&["systemctl", "restart", u])),
            (Some(false), _) => a.push(cmd(&["systemctl", "stop", u])),
            (None, _) if u == PPP_UNIT => a.push(ppp_restart("try-restart")),
            (None, _) => a.push(cmd(&["systemctl", "try-restart", u])),
        }
    }
    a.extend(settle_actions(paths));
    a.extend(api_restart(paths));
    a
}

/// Run actions in order. An action whose program starts with `-` is
/// optional: its failure is reported but does not stop the others.
fn run_actions(root: &Path, actions: &[Vec<String>]) -> Result<()> {
    run_actions_until(root, actions, None)
}

fn action_timeout(deadline: Option<f64>, now: f64) -> Result<Duration> {
    match deadline {
        Some(deadline) => {
            let remaining = deadline - now;
            if remaining.is_nan() || remaining < MIN_ACTION_TIMEOUT.as_secs_f64() {
                bail!("the confirmation deadline expired during apply");
            }
            Ok(Duration::from_secs_f64(remaining).min(ACTION_TIMEOUT))
        }
        None => Ok(ACTION_TIMEOUT),
    }
}

fn run_actions_until(root: &Path, actions: &[Vec<String>], deadline: Option<f64>) -> Result<()> {
    for a in actions {
        let (optional, prog) = match a[0].strip_prefix('-') {
            Some(p) => (true, p.to_string()),
            None => (false, a[0].clone()),
        };
        let line = format!("{prog} {}", a[1..].join(" "));
        let timeout = action_timeout(deadline, uptime())?;
        let ok = if !is_live(root) {
            eprintln!("apply: (root {}) would run: {line}", root.display());
            !root.join(".panoptikon-gw-fail-actions").exists()
        } else {
            match action_status(&prog, &a[1..], timeout) {
                Ok(status) if status.success() => true,
                Ok(status) => {
                    eprintln!("apply: `{line}` exited with {status}");
                    false
                }
                Err(error) => {
                    eprintln!("apply: could not run `{line}`: {error}");
                    false
                }
            }
        };
        if !ok {
            if optional {
                eprintln!("apply: `{line}` failed (optional; continuing)");
            } else {
                bail!("`{line}` failed");
            }
        }
    }
    Ok(())
}

/// GNU timeout limits the command and its process group, including shell
/// children. Keep stdout reserved for the helper's JSON response.
fn action_status(prog: &str, args: &[String], timeout: Duration) -> std::io::Result<ExitStatus> {
    let seconds = format!("{:.3}s", timeout.as_secs_f64().max(0.001));
    Command::new("timeout")
        .args(["--kill-after=2s", "--", &seconds, prog])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
}

fn unit_active(unit: &str) -> bool {
    action_status(
        "systemctl",
        &cmd(&["is-active", "--quiet", unit]),
        ACTION_TIMEOUT,
    )
    .map(|s| s.success())
    .unwrap_or(false)
}

// ------------------------------------------------------------------ bootstrap

/// Boot unit: flips a pending generation of an earlier boot back to its
/// predecessor before the services start. No lock, no dependents.
pub fn boot_unit_text() -> String {
    format!(
        "# managed by panoptikon-gw apply, do not edit\n[Unit]\nDescription=Panoptikon gateway: settle the active generation before the gateway services\nDefaultDependencies=no\nRequiresMountsFor=/var/lib/panoptikon-gw /etc\nAfter=local-fs.target\nBefore=sysinit.target network-pre.target {}\n\n[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart={GW_BIN} _boot --root /\nTimeoutStartSec=60\n\n[Install]\nWantedBy=sysinit.target\n",
        GATED_UNITS.join(" ")
    )
}

/// Gateway services that start only after a successful boot unit (they read
/// the generation it settles).
pub const GATED_UNITS: &[&str] = &[
    "systemd-sysctl.service",
    "nftables.service",
    "unbound.service",
    "dnsmasq.service",
    "chrony.service",
    "ppp@wan.service",
];

/// Gate drop-in: start after the boot unit, and only if it succeeded
/// (`/run/panoptikon-gw/boot-ok`). A failed boot unit leaves these services
/// down (no candidate sysctls, no WAN, no DNS/DHCP); the console and SSH are
/// not gated. A condition, not a dependency: no lock, no job wait.
pub fn gate_dropin_text() -> String {
    format!(
        "# managed by panoptikon-gw apply, do not edit\n[Unit]\nAfter={BOOT_UNIT}\nConditionPathExists=/{BOOT_OK}\n"
    )
}

pub const GATE_DROPIN: &str = "05-panoptikon-gw-boot.conf";

/// AppArmor: the unbound and chronyd profiles check the resolved path of
/// their configuration, which now lives in the generations.
pub const APPARMOR_LOCAL: &[(&str, &str)] = &[
    ("usr.sbin.unbound", "/etc/apparmor.d/local/usr.sbin.unbound"),
    ("usr.sbin.chronyd", "/etc/apparmor.d/local/usr.sbin.chronyd"),
];

const AA_BEGIN: &str = "# BEGIN panoptikon-gw (configuration is served from generations)";
const AA_END: &str = "# END panoptikon-gw";

/// The local include with our block (replaced in place when present); the
/// administrator's own rules are kept as they are.
pub fn merge_apparmor_local(profile: &str, existing: &str) -> String {
    let capability = if profile == "usr.sbin.unbound" {
        "# Allow unbound to set its configured socket buffers.\ncapability net_admin,\n"
    } else {
        ""
    };
    let block = format!(
        "{AA_BEGIN}\n/var/lib/panoptikon-gw/gen/ r,\n/var/lib/panoptikon-gw/gen/** r,\n/etc/panoptikon-gw/ r,\n/etc/panoptikon-gw/** r,\n{capability}{AA_END}\n"
    );
    if let (Some(b), Some(e)) = (existing.find(AA_BEGIN), existing.find(AA_END)) {
        if b < e {
            let mut end = e + AA_END.len();
            if existing[end..].starts_with('\n') {
                end += 1;
            }
            return format!("{}{block}{}", &existing[..b], &existing[end..]);
        }
    }
    let mut o = existing.to_string();
    if !o.is_empty() && !o.ends_with('\n') {
        o.push('\n');
    }
    o.push_str(&block);
    o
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

/// Remove the r2–r4 recovery machinery, dependents first, resumable: every
/// file is checked on its own, so an interrupted cleanup finishes next time.
pub fn cleanup_old_recovery(sys: &Path) -> Result<bool> {
    let mut changed = false;
    for u in OLD_GATED {
        let d = sys.join(format!("{u}.d/05-panoptikon-gw-recover.conf"));
        if std::fs::symlink_metadata(&d).is_ok() {
            std::fs::remove_file(&d)?;
            fsync_dir(d.parent().unwrap())?;
            changed = true;
        }
    }
    let wants = sys.join("sysinit.target.wants").join(OLD_RECOVERY_UNIT);
    if std::fs::symlink_metadata(&wants).is_ok() {
        std::fs::remove_file(&wants)?;
        fsync_dir(wants.parent().unwrap())?;
        changed = true;
    }
    let unit = sys.join(OLD_RECOVERY_UNIT);
    if std::fs::symlink_metadata(&unit).is_ok() {
        std::fs::remove_file(&unit)?;
        fsync_dir(sys)?;
        changed = true;
    }
    Ok(changed)
}

/// Install the binary copy, the boot unit (started now, so this boot has
/// its marker), the gate drop-ins and the AppArmor blocks; remove the r2–r4
/// recovery machinery.
fn bootstrap() -> Result<()> {
    let sys = Path::new("/etc/systemd/system");
    let mut reload = cleanup_old_recovery(sys)?;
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
    // This boot needs its marker before any gate exists.
    run_actions(Path::new("/"), &[cmd(&["systemctl", "start", BOOT_UNIT])])?;
    if !Path::new("/").join(BOOT_OK).exists() {
        bail!("{BOOT_UNIT} did not create /{BOOT_OK}; gates not installed");
    }
    let gate = gate_dropin_text();
    let mut gates_changed = false;
    for u in GATED_UNITS {
        let p = sys.join(format!("{u}.d")).join(GATE_DROPIN);
        if std::fs::read_to_string(&p).ok().as_deref() != Some(gate.as_str()) {
            write_atomic(&p, gate.as_bytes(), 0o644)?;
            gates_changed = true;
        }
    }
    if gates_changed {
        run_actions(Path::new("/"), &[cmd(&["systemctl", "daemon-reload"])])?;
    }
    for (profile, path) in APPARMOR_LOCAL {
        let prof = Path::new("/etc/apparmor.d").join(profile);
        if !prof.exists() {
            continue;
        }
        let existing = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e).with_context(|| format!("reading {path}")),
        };
        let merged = merge_apparmor_local(profile, &existing);
        if merged != existing {
            write_atomic(Path::new(path), merged.as_bytes(), 0o644)?;
        }
        // Reloaded until it succeeds: the marker names the content loaded.
        let marker = Path::new("/var/lib/panoptikon-gw").join(format!("apparmor-{profile}.loaded"));
        let digest = sha256_hex(merged.as_bytes());
        if std::fs::read_to_string(&marker).ok().as_deref() != Some(digest.as_str()) {
            run_actions(
                Path::new("/"),
                &[vec![
                    "apparmor_parser".into(),
                    "-r".into(),
                    prof.to_string_lossy().into_owned(),
                ]],
            )?;
            write_atomic(&marker, digest.as_bytes(), 0o644)?;
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ apply

/// The first apply needs a clean host: refuse rendered paths that exist and
/// are not our links (distro files such as the stock nftables.conf, an
/// earlier deploy).
fn refuse_foreign(root: &Path, paths: &BTreeSet<String>) -> Result<()> {
    let foreign: Vec<&str> = paths
        .iter()
        .filter(|rel| !is_our_link(root, rel) && std::fs::symlink_metadata(root.join(rel)).is_ok())
        .map(|s| s.as_str())
        .collect();
    if !foreign.is_empty() {
        bail!(
            "these rendered paths exist and are not managed by panoptikon-gw; nothing was changed. Remove them (deploy on a clean host) and retry:\n  {}",
            foreign.join("\n  ")
        );
    }
    Ok(())
}

pub fn apply(
    rendered: &Path,
    opts: &ApplyOptions,
    lock_store: impl FnOnce() -> Result<File>,
) -> Result<ApplyResult> {
    apply_inner(
        rendered,
        opts,
        false,
        || lock_store().map(Some),
        |_, _| Ok(()),
    )
}

/// Desired-state changes need a decision even when the rendered files match.
/// Scratch roots can be advanced explicitly by the store without a watcher.
pub fn apply_state(
    rendered: &Path,
    opts: &ApplyOptions,
    record_candidate: impl FnOnce(u64, f64) -> Result<()>,
) -> Result<ApplyResult> {
    apply_inner(rendered, opts, true, || Ok(None), record_candidate)
}

/// Compare the candidate's installable files against the active generation.
pub fn planned_changes(rendered: &Path, root: &Path) -> Result<BTreeSet<String>> {
    let (new, _) = manifest_files(rendered)?;
    let active = active_gen(root);
    let old = active.map(|n| gen_paths(root, n)).unwrap_or_default();
    let paths: BTreeSet<_> = old.iter().chain(new.keys()).cloned().collect();
    Ok(paths
        .into_iter()
        .filter(|p| match new.get(p) {
            Some(digest) => {
                let Some(n) = active else { return true };
                let installed = gen_path(root, n).join(p);
                mode_of(&installed) != digest.mode
                    || std::fs::read(installed)
                        .map(|bytes| sha256_hex(&bytes) != digest.sha256)
                        .unwrap_or(true)
            }
            None => true,
        })
        .collect())
}

fn apply_inner(
    rendered: &Path,
    opts: &ApplyOptions,
    track_state: bool,
    lock_store: impl FnOnce() -> Result<Option<File>>,
    record_candidate: impl FnOnce(u64, f64) -> Result<()>,
) -> Result<ApplyResult> {
    let root = opts.root.as_path();
    if !is_live(root) && !opts.foreground && !track_state {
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
    let (mut new_files, units) = manifest_files(rendered)?;
    let new_paths: BTreeSet<String> = new_files.keys().cloned().collect();
    // 1. Nothing is adopted: a rendered path must be ours (a link through
    //    `active`) or absent. Checked before anything is written (lock,
    //    bootstrap included): a refused apply changes nothing.
    refuse_foreign(root, &new_paths)?;
    let _store_lock = lock_store()?;
    let lock = lock(root)?;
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
    let previous = active_gen(root);
    if let Some(prev) = previous {
        verify_generation(root, prev)
            .context("cannot use the active generation as a rollback target")?;
    }
    reconcile_links(root)?;
    refuse_foreign(root, &new_paths)?; // again, under the lock
    if arms_guards(opts) {
        bootstrap().context("installing the boot unit; nothing was switched")?;
    }
    let prev = match previous {
        Some(m) => m,
        None => {
            // First apply: the previous generation is empty.
            let m = new_gen(root)?;
            write_gen_manifest(&gen_path(root, m), &BTreeMap::new())?;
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
    for (rel, digest) in &new_files {
        let bytes = std::fs::read(rendered.join(rel)).with_context(|| format!("reading {rel}"))?;
        put_entry(&gn, rel, &Entry::File(bytes, digest.mode))?;
    }
    let units = serde_json::to_vec(&units)?;
    write_atomic(&gn.join(GEN_UNITS), &units, 0o644)?;
    new_files.insert(
        GEN_UNITS.into(),
        FileDigest {
            mode: 0o644,
            sha256: sha256_hex(&units),
        },
    );
    write_gen_manifest(&gn, &new_files)?;
    verify_generation(root, n)?;

    let changed = diff_gens(root, prev, n);
    let sysctls = snapshot_sysctls(root, prev, n)?;

    // 3. Links for every rendered path (once; they point at `active`).
    for rel in &new_paths {
        if !is_our_link(root, rel) {
            symlink_atomic(&root.join(rel), &link_target(rel))?;
        }
    }
    if changed.is_empty() && !track_state {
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
    let deadline = uptime() + opts.confirm_timeout as f64;
    write_state(
        root,
        &State {
            pending: Some(n),
            prev: Some(prev),
            deadline: Some(deadline),
            boot_id: boot_id(),
            services,
            sysctls,
            ..State::default()
        },
    )?;
    if arms_guards(opts) {
        if let Err(e) = arm(n, deadline) {
            write_state(
                root,
                &State {
                    confirmed: Some(prev),
                    ..State::default()
                },
            )?;
            reconcile_links(root)?; // the candidate-only links
            return Err(e.context("could not arm the rollback guards; nothing was switched"));
        }
    }
    if let Err(e) = record_candidate(n, deadline) {
        write_state(
            root,
            &State {
                confirmed: Some(prev),
                ..State::default()
            },
        )?;
        reconcile_links(root)?;
        return Err(e.context("could not record the candidate; nothing was switched"));
    }
    let unbound_restart = unbound_restart_for_gens(root, prev, n, &changed);
    switch(root, n)?;
    let activated = run_actions_until(
        root,
        &actions_for(&changed, unbound_restart),
        Some(deadline),
    )
    .and_then(|()| {
        if uptime() >= deadline {
            bail!("the confirmation deadline expired during apply");
        }
        Ok(())
    });
    if let Err(e) = activated {
        eprintln!("apply: {e:#}; rolling back");
        rollback_locked(root, false)?;
        return Err(e.context(format!("generation {n} rolled back")));
    }
    // Durable completion marker: only now can it be confirmed.
    let mut st = read_state(root)?;
    st.applied = true;
    write_state(root, &st)?;
    drop(lock);
    eprintln!(
        "apply: generation {n} active ({} path(s) changed); confirm within {} s with `panoptikon-gw confirm`",
        changed.len(),
        opts.confirm_timeout
    );
    Ok(ApplyResult::Armed(n))
}

/// Start the watcher unit (with its ExecStopPost) and the backstop timer.
fn arm(n: u64, deadline: f64) -> Result<()> {
    let exe = self_exe();
    let stamp = now_epoch();
    let backstop = Command::new("systemd-run")
        .args([
            &format!("--unit=panoptikon-gw-apply-deadline-{n}-{stamp}"),
            "--collect",
            "--quiet",
            &backstop_schedule(deadline),
            "--timer-property=AccuracySec=1s",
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

/// Both guards use a deadline anchored to boot; daemon-reload and wall
/// clock changes cannot move the timer's reference point.
fn backstop_schedule(deadline: f64) -> String {
    format!("--on-boot={:.3}s", deadline + BACKSTOP_GRACE_SECS as f64)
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
    guard_locked(root, n)
}

/// [`guard`] for a caller that already holds the engine lock.
fn guard_locked(root: &Path, n: u64) -> Result<()> {
    retry_restore(root)?;
    if read_state(root)?.pending == Some(n) {
        eprintln!("apply: generation {n} still pending without a watcher; rolling back");
        rollback_locked(root, false)?;
    }
    Ok(())
}

/// How [`guard_unrecorded`] decided a stale pending generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrphanOutcome {
    /// Not pending any more (someone else decided it).
    Gone,
    /// Never switched in: the record and the candidate-only links are
    /// dropped; no service is touched.
    Discarded,
    /// Switched in (or mid-activation/restore): full rollback, as the
    /// backstop does, including the recorded service restores.
    RolledBack,
}

/// Decide a pending generation that no guard and no store transaction will
/// decide (its helper died while the guards were armed). A generation that
/// was never switched in changed no live file and no service, so only its
/// record and candidate-only links go; anything that may have reached the
/// daemons gets the full rollback.
pub fn guard_unrecorded(root: &Path, n: u64) -> Result<OrphanOutcome> {
    // One engine-lock acquisition for the check and the decision: no other
    // apply, confirm, rollback or guard can run between them. (The store
    // caller also holds the store writer lock, which excludes new applies.)
    let _lock = lock(root)?;
    let st = read_state(root)?;
    if st.pending != Some(n) {
        return Ok(OrphanOutcome::Gone);
    }
    let never_switched =
        !st.applied && st.restore.is_none() && st.prev.is_some() && active_gen(root) == st.prev;
    if never_switched {
        write_state(
            root,
            &State {
                confirmed: st.prev,
                ..State::default()
            },
        )?;
        reconcile_links(root)?;
        eprintln!("apply: generation {n} was never switched in; dropped its pending record");
        return Ok(OrphanOutcome::Discarded);
    }
    guard_locked(root, n)?;
    Ok(OrphanOutcome::RolledBack)
}

/// Manual rollback of the pending generation.
pub fn rollback(root: &Path) -> Result<String> {
    rollback_generation(root, None)
}

pub fn rollback_generation(root: &Path, expected: Option<u64>) -> Result<String> {
    let _lock = lock(root)?;
    let st = read_state(root)?;
    if let Some(want) = expected {
        if st.pending != Some(want) {
            bail!(
                "generation {want} is not the pending one ({:?})",
                st.pending
            );
        }
    }
    let Some(n) = st.pending else {
        bail!("no pending generation to roll back");
    };
    rollback_locked(root, false)?;
    Ok(format!("generation {n} rolled back"))
}

/// Switch back to `prev` (caller holds the lock, or it is boot).
fn rollback_locked(root: &Path, boot: bool) -> Result<()> {
    let st = read_state(root)?;
    let Some(n) = st.pending else {
        return Ok(());
    };
    let m = st
        .prev
        .with_context(|| format!("pending generation {n} has no rollback target"))?;
    switch(root, m)?;
    let changed = diff_gens(root, m, n);
    let unbound_restart = unbound_restart_for_gens(root, n, m, &changed);
    let restore = (!boot).then(|| Restore {
        paths: changed.clone(),
        services: st.services.clone(),
        sysctls: st.sysctls.clone(),
        unbound_restart,
    });
    write_state(
        root,
        &State {
            confirmed: Some(m),
            restore: restore.clone(),
            ..State::default()
        },
    )?;
    reconcile_links(root)?;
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
    verify_generation(
        root,
        st.confirmed
            .context("restore has no confirmed generation")?,
    )?;
    let services = run_actions(
        root,
        &restore_actions(&r.paths, &r.services, r.unbound_restart),
    );
    // Apply the captured values after sysctl --system. Still attempt them
    // if a firewall or service action failed.
    let sysctls = restore_sysctls(root, &r.sysctls);
    services.and(sysctls).context(
        "the previous generation is active, but restoring services or sysctls failed; retried by the next guard or CLI call",
    )?;
    write_state(
        root,
        &State {
            restore: None,
            ..st
        },
    )
}

/// Keep the pending generation (`expected`, if given): it must be active and
/// fully applied, in the same boot, before its deadline. All checked under
/// the lock that guards the decision.
pub fn confirm(root: &Path, expected: Option<u64>) -> Result<String> {
    let _lock = lock(root)?;
    let st = read_state(root)?;
    if let Some(want) = expected {
        if st.pending != Some(want) {
            bail!(
                "generation {want} is not the pending one ({:?})",
                st.pending
            );
        }
    }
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
    if !st.applied || active_gen(root) != Some(n) {
        bail!("generation {n} is not (fully) active yet; it cannot be confirmed");
    }
    verify_generation(root, n)?;
    let new = State {
        confirmed: Some(n),
        ..State::default()
    };
    write_state(root, &new)?;
    match reconcile_links(root) {
        Ok(()) => gc(root, &new),
        Err(error) => {
            eprintln!("apply: generation {n} confirmed; link cleanup needs retry: {error:#}")
        }
    }
    if is_live(root) {
        let _ = action_status(
            "systemctl",
            &cmd(&["stop", &format!("panoptikon-gw-apply-deadline-{n}-*.timer")]),
            ACTION_TIMEOUT,
        );
    }
    Ok(format!("generation {n} confirmed"))
}

/// Boot, before the gateway services, without any lock (no CLI can run
/// this early): a generation still pending from an earlier boot is switched
/// back to its predecessor, then the marker that the gated services require
/// is created. Any failure leaves the marker absent: those services stay
/// down instead of starting on an unsettled configuration.
pub fn boot(root: &Path) -> Result<()> {
    let marker = root.join(BOOT_OK);
    match std::fs::remove_file(&marker) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).context("clearing the boot marker"),
    }
    let st = read_state(root)?;
    let pending_from_previous_boot =
        st.pending.is_some() && (st.boot_id.is_none() || st.boot_id != boot_id());
    if !pending_from_previous_boot {
        let active = active_gen(root);
        if st.confirmed.is_some() && st.confirmed != active {
            bail!("active generation does not match the confirmed generation");
        }
        if let Some(n) = active {
            verify_generation(root, n)?;
        }
    }
    let mut flipped = false;
    match st.pending {
        Some(n) if pending_from_previous_boot => {
            eprintln!("apply: generation {n} was pending at boot; switching back");
            rollback_locked(root, true)?;
            flipped = true;
        }
        Some(_) => {} // same boot: the guards own it
        None if st.restore.is_some() => {
            // A restore owed by a previous boot is moot: services start fresh.
            write_state(
                root,
                &State {
                    restore: None,
                    ..st
                },
            )?;
        }
        None => {}
    }
    if flipped {
        // PID 1 loaded the unit files of the generation we switched away
        // from: reload them, and start the units of the one now active.
        let mut actions = vec![cmd(&["systemctl", "daemon-reload"])];
        if let Some(m) = active_gen(root) {
            let units: Vec<String> = std::fs::read(gen_path(root, m).join(GEN_UNITS))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default();
            for u in units.iter().filter(|u| !GATED_UNITS.contains(&u.as_str())) {
                actions.push(vec![
                    "systemctl".into(),
                    "start".into(),
                    "--no-block".into(),
                    u.clone(),
                ]);
            }
        }
        run_actions(root, &actions)?;
    }
    write_atomic(&marker, b"1\n", 0o644)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_apply_action_is_terminated() {
        let started = std::time::Instant::now();
        let status = action_status(
            "sh",
            &cmd(&["-c", "sleep 30 & wait"]),
            Duration::from_millis(50),
        )
        .unwrap();
        assert_eq!(status.code(), Some(124));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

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
    fn boot_unit_gates_by_condition_not_dependency() {
        let u = boot_unit_text();
        let before = u.lines().find(|l| l.starts_with("Before=")).unwrap();
        for s in GATED_UNITS {
            assert!(before.contains(s), "{s}");
        }
        assert!(u.contains("\nDefaultDependencies=no\n"));
        assert!(!u.contains("Requires=") && !u.contains("Condition"), "{u}");
        let g = gate_dropin_text();
        assert!(g.contains(&format!("\nAfter={BOOT_UNIT}\n")));
        assert!(g.contains("\nConditionPathExists=/run/panoptikon-gw/boot-ok\n"));
        assert!(!g.contains("Requires="));
    }

    #[test]
    fn apparmor_block_keeps_administrator_rules() {
        let admin = "/srv/dns/extra.conf r,";
        let profile = "usr.sbin.unbound";
        let m = merge_apparmor_local(profile, admin);
        assert!(m.starts_with("/srv/dns/extra.conf r,\n"));
        assert!(m.contains("/var/lib/panoptikon-gw/gen/** r,"));
        assert_eq!(merge_apparmor_local(profile, &m), m, "added once");
    }

    #[test]
    fn old_recovery_cleanup_is_resumable_and_dependents_first() {
        let tmp = std::env::temp_dir().join(format!("panoptikon-gw-oldrec-{}", std::process::id()));
        let sys = tmp.join("system");
        std::fs::create_dir_all(sys.join("nftables.service.d")).unwrap();
        std::fs::create_dir_all(sys.join("unbound.service.d")).unwrap();
        // An interrupted earlier cleanup: the unit is gone, a gate is left.
        std::fs::write(
            sys.join("nftables.service.d/05-panoptikon-gw-recover.conf"),
            "x",
        )
        .unwrap();
        assert!(cleanup_old_recovery(&sys).unwrap());
        assert!(!sys
            .join("nftables.service.d/05-panoptikon-gw-recover.conf")
            .exists());
        // Full set: all gates and the unit go.
        std::fs::write(
            sys.join("unbound.service.d/05-panoptikon-gw-recover.conf"),
            "x",
        )
        .unwrap();
        std::fs::write(sys.join(OLD_RECOVERY_UNIT), "x").unwrap();
        assert!(cleanup_old_recovery(&sys).unwrap());
        assert!(!sys.join(OLD_RECOVERY_UNIT).exists());
        assert!(!cleanup_old_recovery(&sys).unwrap());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn dhcp_actions_are_optional() {
        let paths: BTreeSet<String> =
            ["etc/unbound/unbound.conf.d/panoptikon.conf".to_string()].into();
        let a = restore_actions(&paths, &BTreeMap::new(), true);
        let dhcp: Vec<&Vec<String>> = a
            .iter()
            .filter(|c| c.iter().any(|w| w == "dhcp-names"))
            .collect();
        assert_eq!(dhcp.len(), 2);
        assert!(dhcp.iter().all(|c| c[0].starts_with('-')));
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

    /// Lab review of #945, B2: a change of the API's own unit never
    /// restarts the API inside the request that caused it; a transient timer
    /// does it after the answer went out, on apply and on rollback.
    #[test]
    fn api_unit_change_restarts_the_api_later_never_inline() {
        let paths: BTreeSet<String> = [
            "etc/systemd/system/panoptikon-gw-api.service",
            "etc/unbound/unbound.conf.d/panoptikon.conf",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let services = BTreeMap::new();
        for actions in [
            actions_for(&paths, true),
            restore_actions(&paths, &services, true),
        ] {
            let lines: Vec<String> = actions.iter().map(|v| v.join(" ")).collect();
            let deferred: Vec<&String> = lines
                .iter()
                .filter(|l| l.contains("panoptikon-gw-api.service"))
                .collect();
            assert_eq!(deferred.len(), 1, "{lines:#?}");
            assert!(
                deferred[0].starts_with("systemd-run --on-active="),
                "{lines:#?}"
            );
            assert_eq!(
                lines.last(),
                Some(deferred[0]),
                "the deferred restart is the last action: {lines:#?}"
            );
        }
        let unrelated: BTreeSet<String> = ["etc/unbound/unbound.conf.d/panoptikon.conf"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(actions_for(&unrelated, true)
            .iter()
            .all(|v| !v.join(" ").contains("panoptikon-gw-api")));
    }

    /// #1017 lab (VM 111 image, links down): a blocking ppp@wan restart
    /// timed out and failed the bootstrap. It is queued, on apply and on
    /// rollback, and still ordered last.
    #[test]
    fn ppp_restart_never_blocks_the_apply() {
        let paths: BTreeSet<String> = ["etc/ppp/peers/wan", "etc/nftables.conf"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let services: BTreeMap<String, bool> = [("ppp@wan.service".to_string(), true)].into();
        for actions in [
            actions_for(&paths, true),
            restore_actions(&paths, &services, true),
            restore_actions(&paths, &BTreeMap::new(), true),
        ] {
            let ppp: Vec<String> = actions
                .iter()
                .map(|v| v.join(" "))
                .filter(|l| l.contains("ppp@wan"))
                .collect();
            assert_eq!(ppp.len(), 1, "{ppp:?}");
            assert!(ppp[0].ends_with("ppp@wan.service --no-block"), "{ppp:?}");
        }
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
        let pos = |needle: &str| a.iter().position(|c| c.contains(needle)).unwrap();
        assert!(pos("daemon-reload") < pos("nft -f"));
        assert!(pos("nft -f") < pos("dhcp-names rebuild"));
        assert!(pos("dhcp-names rebuild") < pos("systemctl restart unbound"));
        assert!(pos("systemctl restart unbound") < pos("systemctl restart ppp@wan"));
        assert!(pos("systemctl restart ppp@wan") < pos("dhcp-names settle"));
    }

    #[test]
    fn dhcp_removal_stops_dnsmasq() {
        let paths: BTreeSet<String> = ["etc/dnsmasq.d/panoptikon-dhcp.conf".to_string()].into();
        let a: Vec<String> = actions_for(&paths, true)
            .iter()
            .map(|v| v.join(" "))
            .collect();
        let d = a.iter().find(|c| c.contains("dnsmasq.service")).unwrap();
        assert!(
            d.contains("then exec systemctl restart dnsmasq.service"),
            "{d}"
        );
        assert!(
            d.contains("else exec systemctl stop dnsmasq.service"),
            "{d}"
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
        assert!(!a.iter().any(|c| c == "systemctl restart unbound.service"));
        // Rollback of a data-only change, unbound active before: reload chain.
        let services: BTreeMap<String, bool> = [("unbound.service".to_string(), true)].into();
        let r: Vec<String> = restore_actions(&paths, &services, false)
            .iter()
            .map(|v| v.join(" "))
            .collect();
        assert!(r.iter().any(|c| c.ends_with(UNBOUND_RELOAD_CHAIN)));
        // Reservation-only DHCP change: reload-or-restart (SIGHUP), not restart.
        let paths: BTreeSet<String> = [
            DHCP_HOSTSFILE.to_string(),
            "usr/local/lib/panoptikon-gw/dhcp-event".to_string(),
        ]
        .into();
        let a: Vec<String> = actions_for(&paths, false)
            .iter()
            .map(|v| v.join(" "))
            .collect();
        assert!(a
            .iter()
            .any(|c| c.contains("then exec systemctl reload-or-restart dnsmasq.service")));
        assert!(!a
            .iter()
            .any(|c| c.contains("then exec systemctl restart dnsmasq.service")));
        // Systemd drop-in change or custom-options listening change forces restart.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for g in [1u64, 2] {
            let dir = gen_path(root, g);
            std::fs::create_dir_all(dir.join("etc/unbound/unbound.conf.d")).unwrap();
            std::fs::create_dir_all(dir.join("etc/unbound/panoptikon")).unwrap();
            std::fs::write(dir.join(UNBOUND_MAIN), base).unwrap();
        }
        std::fs::write(gen_path(root, 1).join(UNBOUND_CUSTOM), "# empty\n").unwrap();
        std::fs::write(gen_path(root, 2).join(UNBOUND_CUSTOM), "# empty\n").unwrap();
        let dropin: BTreeSet<String> =
            ["etc/systemd/system/unbound.service.d/10-panoptikon-gw.conf".to_string()].into();
        assert!(unbound_restart_for_gens(root, 1, 2, &dropin));
        let main_only: BTreeSet<String> = [UNBOUND_MAIN.to_string()].into();
        assert!(!unbound_restart_for_gens(root, 1, 2, &main_only));
        std::fs::write(
            gen_path(root, 2).join(UNBOUND_CUSTOM),
            "server:\n\tport: 5353\n",
        )
        .unwrap();
        let custom_only: BTreeSet<String> = [UNBOUND_CUSTOM.to_string()].into();
        assert!(unbound_restart_for_gens(root, 1, 2, &custom_only));
    }

    #[test]
    fn apparmor_block_is_replaced_in_place() {
        let old = format!("admin rule,\n{AA_BEGIN}\n/old/path r,\n{AA_END}\nlater rule,\n");
        let profile = "usr.sbin.chronyd";
        let m = merge_apparmor_local(profile, &old);
        assert!(m.starts_with("admin rule,\n"));
        assert!(m.ends_with("later rule,\n"));
        assert!(!m.contains("/old/path"));
        assert_eq!(m.matches(AA_BEGIN).count(), 1);
        assert_eq!(merge_apparmor_local(profile, &m), m);
    }

    #[test]
    fn backstop_is_anchored_to_the_recorded_uptime_deadline() {
        assert_eq!(backstop_schedule(1730.125), "--on-boot=1790.125s");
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
        assert!(a.contains(&"systemctl restart unbound.service".to_string()));
        assert!(a.contains(&"systemctl stop ppp@wan.service".to_string()));
        assert!(a.contains(&"systemctl try-restart chrony.service".to_string()));
    }

    #[test]
    fn action_timeout_floors_near_zero_deadline() {
        assert_eq!(action_timeout(None, 100.0).unwrap(), ACTION_TIMEOUT);
        assert_eq!(action_timeout(Some(200.0), 100.0).unwrap(), ACTION_TIMEOUT);
        assert_eq!(
            action_timeout(Some(105.0), 100.0).unwrap(),
            Duration::from_secs(5)
        );
        assert_eq!(
            action_timeout(Some(101.0), 100.0).unwrap(),
            MIN_ACTION_TIMEOUT
        );
        assert!(action_timeout(Some(100.5), 100.0).is_err());
        assert!(action_timeout(Some(100.0), 100.0).is_err());
        assert!(action_timeout(Some(99.0), 100.0).is_err());
        assert!(action_timeout(Some(f64::NAN), 100.0).is_err());
    }
}
