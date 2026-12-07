//! Desired-state store on the gateway: numbered generations, the pending
//! apply transaction, and the audit log.
//!
//! Every change goes one way: validate -> render -> `apply` with a confirm
//! deadline. A generation becomes current only when its transaction is
//! confirmed (or when the rendered files did not change at all). Outcomes
//! decided outside this process (the watcher's rollback at the deadline)
//! are picked up by [`Store::sync`], which every operation runs first.
//!
//! Layout below the root (`/` on the gateway):
//! - `var/lib/panoptikon-gw/store/generations/<n>.json` canonical state
//! - `var/lib/panoptikon-gw/store/generations/<n>.meta.json` [`GenerationMeta`]
//! - `var/lib/panoptikon-gw/store/current` number of the current generation
//! - `var/lib/panoptikon-gw/store/pending.json` [`Pending`]
//! - `var/lib/panoptikon-gw/audit.jsonl` one [`AuditRecord`] per line
//!
//! Files are written by root (the helper or the CLI) with mode 0640 and the
//! API user's group, so the unprivileged API server can read them.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::cmd;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::apply;
use crate::check::{self, normalize_mac};
use crate::model::DesiredState;
use crate::render;

pub const STORE_REL: &str = "var/lib/panoptikon-gw/store";
pub const AUDIT_REL: &str = "var/lib/panoptikon-gw/audit.jsonl";
pub const DEFAULT_CONFIRM_TIMEOUT: u64 = 300;
pub const MIN_CONFIRM_TIMEOUT: u64 = 10;
pub const MAX_CONFIRM_TIMEOUT: u64 = 1800;
/// Cut of the unified diff of rendered files in responses.
pub const RENDERED_DIFF_LIMIT: usize = 256 * 1024;

/// Paths of the state the API never changes (CLI only).
pub const PROTECTED: &[&str] = &[
    "schema_version",
    "source",
    "host",
    "management",
    "lan",
    "wan.pfsense_nic",
    "wan.ppp_ifname",
    "wan.pppoe",
    "ddns",
    "dns.custom_options",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeSource {
    Api,
    Cli,
    Restore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GenStatus {
    Pending,
    Confirmed,
    NoChange,
    RolledBack,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerationMeta {
    pub generation: u64,
    pub created: u64,
    pub by: String,
    #[serde(default)]
    pub actor: Option<String>,
    pub source: ChangeSource,
    #[serde(default)]
    pub restored_from: Option<u64>,
    #[serde(default)]
    pub transaction_id: Option<String>,
    #[serde(default)]
    pub change_id: Option<String>,
    #[serde(default)]
    pub deadline: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_at: Option<u64>,
    pub status: GenStatus,
    pub etag: String,
    #[serde(default)]
    pub summary: String,
    /// Why it ended `rolled_back` or `failed`; `None` otherwise.
    #[serde(default)]
    pub reason: Option<String>,
}

/// The transaction waiting for confirm or rollback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub id: String,
    pub generation: u64,
    pub created: u64,
    pub deadline: u64,
    pub by: String,
    #[serde(default)]
    pub actor: Option<String>,
    pub source: ChangeSource,
    /// What waits for confirm (redacted state diff), for clients that
    /// reload while the transaction is pending.
    #[serde(default)]
    pub state_diff: String,
    /// Unified diff of the rendered files (cut at 256 KiB).
    #[serde(default)]
    pub rendered_diff: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditRecord {
    pub time: u64,
    pub by: String,
    #[serde(default)]
    pub actor: Option<String>,
    pub op: String,
    #[serde(default)]
    pub target: Option<String>,
    pub result: String,
    #[serde(default)]
    pub generation: Option<u64>,
    #[serde(default)]
    pub transaction_id: Option<String>,
    #[serde(default)]
    pub diff: Option<String>,
}

/// Who asks, and for what (recorded in metadata and the audit log).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Caller {
    /// Client certificate CN, or `cli:<user>`.
    pub by: String,
    #[serde(default)]
    pub actor: Option<String>,
    /// Operation name for the audit log (`put_desired_state`, `dns_hosts.create`, ...).
    pub op: String,
    #[serde(default)]
    pub target: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyRequest {
    pub state: DesiredState,
    #[serde(default)]
    pub if_match: Option<String>,
    #[serde(default)]
    pub plan_digest: Option<String>,
    pub confirm_timeout: u64,
    pub source: ChangeSource,
    #[serde(default)]
    pub restored_from: Option<u64>,
    /// Refuse changes of [`PROTECTED`] paths (always on for the API).
    pub enforce_protected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyStatus {
    Pending,
    NoChange,
    Unchanged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyOutcome {
    pub status: ApplyStatus,
    pub generation: u64,
    pub etag: String,
    pub transaction: Option<Pending>,
    pub state_diff: String,
    pub files_changed: Vec<String>,
    pub rendered_diff: String,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DryRun {
    pub plan_digest: String,
    pub base_etag: String,
    pub valid: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub protected_fields: Vec<String>,
    pub state_diff: String,
    pub files_changed: Vec<String>,
    pub rendered_diff: String,
    /// Warnings a client shows before Apply and asks the operator to
    /// acknowledge (also in `warnings`). They never block an apply.
    #[serde(default)]
    pub confirm_warnings: Vec<ConfirmWarning>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmWarning {
    /// `outbound_shadowed`, `lease_conflict` or `leases_unreadable`.
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Confirm,
    Rollback,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxOutcome {
    pub transaction_id: String,
    pub generation: u64,
    pub status: String,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerationView {
    #[serde(flatten)]
    pub meta: GenerationMeta,
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxList {
    pub current_generation: Option<u64>,
    pub etag: Option<String>,
    pub pending: Option<Pending>,
    pub generations: Vec<GenerationView>,
}

/// Errors with a stable code and HTTP status (the API maps them 1:1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreError {
    pub status: u16,
    pub error: String,
    pub message: String,
    #[serde(default)]
    pub details: Vec<String>,
    /// Already written to the audit log (so the API does not log it twice).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub audited: bool,
}

impl StoreError {
    pub fn new(status: u16, error: &str, message: impl Into<String>) -> Self {
        StoreError {
            status,
            error: error.into(),
            message: message.into(),
            details: Vec::new(),
            audited: false,
        }
    }
    pub fn with_details(mut self, d: Vec<String>) -> Self {
        self.details = d;
        self
    }
    pub fn internal(e: anyhow::Error) -> Self {
        StoreError::new(500, "internal", format!("{e:#}"))
    }
    pub fn not_found(msg: impl Into<String>) -> Self {
        StoreError::new(404, "not_found", msg)
    }
    pub fn bad_request(msg: impl Into<String>) -> Self {
        StoreError::new(400, "bad_request", msg)
    }
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({}): {}", self.error, self.status, self.message)?;
        for d in &self.details {
            write!(f, "\n  {d}")?;
        }
        Ok(())
    }
}

impl std::error::Error for StoreError {}

impl From<anyhow::Error> for StoreError {
    fn from(e: anyhow::Error) -> Self {
        StoreError::internal(e)
    }
}

pub type SResult<T> = std::result::Result<T, StoreError>;

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Strong ETag of the confirmed revision. Restoring identical content creates
/// a new generation, so a preview against the old revision cannot be reused.
pub fn etag(generation: u64, state: &DesiredState) -> String {
    let content = content_etag(state);
    format!("\"{generation}-{}", &content[1..])
}

/// Pre-binding clients may still send a content-only ETag for unbound writes.
pub fn content_etag(state: &DesiredState) -> String {
    format!(
        "\"{}\"",
        crate::import::sha256_hex(render::canonical_json(state).as_bytes())
    )
}

fn plan_digest(state: &DesiredState, base_etag: &str) -> String {
    crate::import::sha256_hex(format!("{}{base_etag}", render::canonical_json(state)).as_bytes())
}

pub(crate) fn require_strong_etag(tag: Option<&str>) -> SResult<&str> {
    tag.filter(|s| {
        s.len() > 2
            && s.starts_with('"')
            && s.ends_with('"')
            && !s[1..s.len() - 1].contains(['"', ','])
    })
    .ok_or_else(|| {
        StoreError::new(
            428,
            "if_match_required",
            "Supply one strong ETag from GET /desired-state.",
        )
    })
}

/// Compare an `If-Match` header value with an ETag (`*` matches any
/// existing state; `W/` weak prefixes are not accepted).
pub fn if_match_ok(header: &str, current: Option<&str>) -> bool {
    let Some(cur) = current else { return false };
    header
        .split(',')
        .map(str::trim)
        .any(|t| t == "*" || t == cur)
}

/// Sort lists and normalize names the way the importer does, so the same
/// state always has the same ETag regardless of client ordering.
pub fn normalize(state: &mut DesiredState) {
    if let Some(d) = state.dhcp.as_mut() {
        for r in &mut d.reservations {
            if let Some(m) = normalize_mac(&r.mac) {
                r.mac = m;
            }
            r.hostname = r
                .hostname
                .take()
                .map(|h| h.to_ascii_lowercase())
                .filter(|h| !h.is_empty());
            r.description = r.description.take().filter(|x| !x.is_empty());
        }
        d.reservations.sort_by_key(|r| u32::from(r.ip));
    }
    let dns = &mut state.dns;
    for h in &mut dns.host_overrides {
        h.host = h.host.trim_end_matches('.').to_ascii_lowercase();
        h.domain = h.domain.trim_end_matches('.').to_ascii_lowercase();
        for a in &mut h.aliases {
            a.host = a.host.trim_end_matches('.').to_ascii_lowercase();
            a.domain = a.domain.trim_end_matches('.').to_ascii_lowercase();
        }
    }
    dns.host_overrides.sort_by_key(|h| h.fqdn());
    for o in &mut dns.domain_overrides {
        o.domain = o.domain.trim_end_matches('.').to_ascii_lowercase();
    }
    dns.domain_overrides.sort_by(|a, b| a.domain.cmp(&b.domain));
    for z in &mut dns.zones {
        z.name = z.name.trim_end_matches('.').to_ascii_lowercase();
        z.description = z.description.take().filter(|x| !x.is_empty());
    }
    dns.zones.sort_by(|a, b| a.name.cmp(&b.name));
    state
        .nat
        .port_forwards
        .sort_by_key(|p| (p.external_port, p.protocol));
}

fn json_at<'a>(v: &'a Value, path: &str) -> &'a Value {
    let mut cur = v;
    for k in path.split('.') {
        cur = cur.get(k).unwrap_or(&Value::Null);
    }
    cur
}

/// [`PROTECTED`] paths whose value differs between `a` and `b`.
pub fn protected_changes(a: &DesiredState, b: &DesiredState) -> Vec<String> {
    let va = serde_json::to_value(a).expect("state serializes");
    let vb = serde_json::to_value(b).expect("state serializes");
    PROTECTED
        .iter()
        .filter(|p| json_at(&va, p) != json_at(&vb, p))
        .map(|p| p.to_string())
        .collect()
}

/// Stand-in for executable configuration in every remote view.
pub const REDACTED: &str = "<redacted>";

/// Rendered files that carry executable configuration (the WAN monitor
/// alert command); their contents never appear in remote diffs.
const WITHHELD_FILES: &[&str] = &[
    "etc/panoptikon-gw/wan-monitor.conf",
    "etc/panoptikon-gw/lan-monitor.conf",
];

/// The state as remote clients see it: the WAN monitor alert command (a
/// root shell command that may hold a webhook credential) is replaced by
/// [`REDACTED`]. Everything else is unchanged.
pub fn redact(s: &DesiredState) -> DesiredState {
    let mut s = s.clone();
    if let Some(h) = s.host.as_mut() {
        if h.wan_monitor.alert_command.is_some() {
            h.wan_monitor.alert_command = Some(REDACTED.into());
        }
    }
    s
}

/// A redacted value sent back by a client keeps the stored one.
pub fn unredact(incoming: &mut DesiredState, current: &DesiredState) {
    let keep = current
        .host
        .as_ref()
        .and_then(|h| h.wan_monitor.alert_command.clone());
    if let Some(h) = incoming.host.as_mut() {
        if h.wan_monitor.alert_command.as_deref() == Some(REDACTED) {
            h.wan_monitor.alert_command = keep;
        }
    }
}

/// State diff for remote views (audit, responses, generation summaries).
pub fn redacted_diff(a: &DesiredState, b: &DesiredState) -> String {
    crate::diff::diff(&redact(a), &redact(b))
}

/// IPv4 addresses of the host: `(nic, address, prefix)`.
pub type HostAddrs = Vec<(String, std::net::Ipv4Addr, u8)>;
/// Result of reading them; `Err` = verification failed.
pub type AddrCheck = std::result::Result<HostAddrs, String>;

/// Verdict of the LAN check. `addrs`: `None` = check skipped (scratch root
/// without addresses); `Some(Err)` = live verification failed, which refuses
/// (fail closed); `Some(Ok(list))` = the configured IPv4 addresses.
pub fn lan_verdict(addrs: Option<AddrCheck>, s: &DesiredState) -> Option<String> {
    let nic = s.interfaces().lan_nic;
    match addrs? {
        Err(e) => Some(format!(
            "could not verify that lan {}/{} is configured on the LAN NIC {nic} ({e}); refusing",
            s.lan.address, s.lan.prefix
        )),
        Ok(addrs) => {
            let ok = addrs
                .iter()
                .any(|(n, ip, pl)| *n == nic && *ip == s.lan.address && *pl == s.lan.prefix);
            (!ok).then(|| {
                format!(
                    "lan {}/{} is not configured on the LAN NIC {nic}; the gateway would lose LAN DNS and the API",
                    s.lan.address, s.lan.prefix
                )
            })
        }
    }
}

/// Unified diff of the changed files of `rendered` against `root`.
fn rendered_diff(rendered: &Path, root: &Path, changed: &[String]) -> String {
    let mut out = String::new();
    for p in changed {
        if WITHHELD_FILES.contains(&p.as_str()) {
            out.push_str(&format!(
                "--- a/{p}\n+++ b/{p}\n(contents withheld: executable configuration)\n"
            ));
            continue;
        }
        let new = std::fs::read_to_string(rendered.join(p)).unwrap_or_default();
        let old = std::fs::read_to_string(root.join(p)).unwrap_or_default();
        let d = similar::TextDiff::from_lines(&old, &new);
        let text = d
            .unified_diff()
            .context_radius(3)
            .header(&format!("a/{p}"), &format!("b/{p}"))
            .to_string();
        out.push_str(&text);
        if out.len() > RENDERED_DIFF_LIMIT {
            let mut cut = RENDERED_DIFF_LIMIT;
            while !out.is_char_boundary(cut) {
                cut -= 1;
            }
            out.truncate(cut);
            out.push_str("\n... (cut)\n");
            break;
        }
    }
    out
}

/// An error message as a generation reason (one line, at most 500 chars).
fn reason_text(msg: &str) -> String {
    let one: String = msg.split_whitespace().collect::<Vec<_>>().join(" ");
    one.chars().take(500).collect()
}

/// First lines of a state diff, for the generation list.
fn summarize(diff: &str) -> String {
    let lines: Vec<&str> = diff.lines().collect();
    let mut s = lines.iter().take(5).copied().collect::<Vec<_>>().join("\n");
    if lines.len() > 5 {
        s.push_str(&format!("\n... ({} more)", lines.len() - 5));
    }
    s
}

/// Group id of the API user in `<root>/etc/group`, if it exists.
fn api_gid(root: &Path) -> Option<u32> {
    let groups = std::fs::read_to_string(root.join("etc/group")).ok()?;
    groups.lines().find_map(|l| {
        let mut f = l.split(':');
        (f.next()? == render::API_USER).then_some(())?;
        f.nth(1)?.parse().ok()
    })
}

/// `(nic, address, prefix)` triples of the IPv4 addresses configured on the
/// host (`ip -j -4 addr show`).
pub fn parse_ip_addr_json(text: &str) -> Vec<(String, std::net::Ipv4Addr, u8)> {
    let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let mut out = Vec::new();
    for link in v.as_array().into_iter().flatten() {
        let nic = link["ifname"].as_str().unwrap_or_default().to_string();
        for a in link["addr_info"].as_array().into_iter().flatten() {
            let (Some(ip), Some(pl)) = (
                a["local"].as_str().and_then(|x| x.parse().ok()),
                a["prefixlen"].as_u64(),
            ) else {
                continue;
            };
            out.push((nic.clone(), ip, pl as u8));
        }
    }
    out
}

pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Store { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn live(&self) -> bool {
        self.root == Path::new("/")
    }

    pub(crate) fn dir(&self) -> PathBuf {
        self.root.join(STORE_REL)
    }

    fn gen_path(&self, n: u64) -> PathBuf {
        self.dir().join("generations").join(format!("{n}.json"))
    }

    fn meta_path(&self, n: u64) -> PathBuf {
        self.dir()
            .join("generations")
            .join(format!("{n}.meta.json"))
    }

    pub(crate) fn write(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        let dir = path.parent().ok_or_else(|| anyhow!("no parent"))?;
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        self.share_dirs(dir);
        let tmp = dir.join(format!(
            ".{}.tmp-{}",
            path.file_name().unwrap_or_default().to_string_lossy(),
            std::process::id()
        ));
        {
            let mut f = std::fs::File::create(&tmp)
                .with_context(|| format!("writing {}", tmp.display()))?;
            f.write_all(bytes)?;
            f.sync_all()?;
            self.share(&f)?;
        }
        std::fs::rename(&tmp, path)
            .with_context(|| format!("renaming to {}", path.display()))
            .and_then(|()| {
                std::fs::File::open(dir)?
                    .sync_all()
                    .context("syncing store directory")
            })
    }

    /// Mode 0640 and the API user's group (when it exists).
    #[cfg(unix)]
    fn share(&self, f: &std::fs::File) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o640))?;
        if let Some(gid) = api_gid(&self.root) {
            std::os::unix::fs::fchown(f, None, Some(gid)).context("chown to the API group")?;
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn share(&self, _f: &std::fs::File) -> Result<()> {
        Ok(())
    }

    /// Store directories from `dir` up to the store root: mode 0750 and the
    /// API user's group (when it exists), never left to the creator's umask
    /// (a console bootstrap under umask 077 made them root-only, and the
    /// API could not read its own state). The store's parent, which the
    /// rendered tmpfiles entry owns as 0755, stays traversable.
    #[cfg(unix)]
    pub(crate) fn share_dirs(&self, dir: &Path) {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let store = self.dir();
        let gid = api_gid(&self.root);
        let mut next = Some(dir);
        while let Some(d) = next.filter(|d| d.starts_with(&store)) {
            if let Ok(m) = std::fs::symlink_metadata(d) {
                if m.is_dir() {
                    if let Some(g) = gid.filter(|g| m.gid() != *g) {
                        let _ = std::os::unix::fs::lchown(d, None, Some(g));
                    }
                    if m.permissions().mode() & 0o7777 != 0o750 {
                        let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o750));
                    }
                }
            }
            next = if d == store { None } else { d.parent() };
        }
        // Only the store's own parent of the fixed layout
        // (<root>/var/lib/panoptikon-gw, 0755 in the rendered tmpfiles
        // entry); never any other ancestor.
        let parent = self.root.join("var/lib/panoptikon-gw");
        if store.parent() == Some(parent.as_path()) {
            if let Some(m) = std::fs::symlink_metadata(&parent)
                .ok()
                .filter(|m| m.is_dir())
            {
                let mode = m.permissions().mode();
                if mode & 0o055 != 0o055 {
                    let _ = std::fs::set_permissions(
                        &parent,
                        std::fs::Permissions::from_mode((mode & 0o7777) | 0o755),
                    );
                }
            }
        }
    }

    #[cfg(not(unix))]
    pub(crate) fn share_dirs(&self, _dir: &Path) {}

    /// The store's writer lock, for a raw CLI `apply`: a transaction is
    /// only started while no store operation (apply, decision,
    /// reconciliation) runs.
    pub fn writer_lock(&self) -> Result<std::fs::File> {
        self.lock()
    }

    /// Non-blocking attempt to take the store writer lock. Returns `Ok(None)`
    /// if another writer or helper operation currently holds it.
    pub fn try_writer_lock(&self) -> Result<Option<std::fs::File>> {
        std::fs::create_dir_all(self.dir())?;
        self.share_dirs(&self.dir());
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir().join("lock"))
            .context("opening the store lock")?;
        match f.try_lock() {
            Ok(()) => Ok(Some(f)),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e).context("locking the store"),
        }
    }

    /// Exclusive writer lock (one apply/confirm/rollback at a time, across
    /// helper processes and the CLI).
    fn lock(&self) -> Result<std::fs::File> {
        std::fs::create_dir_all(self.dir())?;
        self.share_dirs(&self.dir());
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir().join("lock"))
            .context("opening the store lock")?;
        f.lock().context("locking the store")?;
        Ok(f)
    }

    // ------------------------------------------------------------ reads

    pub fn current_generation(&self) -> Option<u64> {
        std::fs::read_to_string(self.dir().join("current"))
            .ok()
            .and_then(|s| s.trim().parse().ok())
    }

    pub fn load_generation(&self, n: u64) -> Result<DesiredState> {
        let p = self.gen_path(n);
        let raw = std::fs::read(&p).with_context(|| format!("reading {}", p.display()))?;
        serde_json::from_slice(&raw).with_context(|| format!("{} is not a state", p.display()))
    }

    pub fn load_meta(&self, n: u64) -> Result<GenerationMeta> {
        let p = self.meta_path(n);
        let raw = std::fs::read(&p).with_context(|| format!("reading {}", p.display()))?;
        serde_json::from_slice(&raw).with_context(|| format!("{} is not metadata", p.display()))
    }

    pub fn generation_record(&self, n: u64) -> SResult<Value> {
        if let Ok(meta) = self.load_meta(n) {
            return Ok(serde_json::json!({
                "generation": n, "status": meta.status, "change_id": meta.change_id, "created_at": meta.created,
                "restored_from": meta.restored_from, "etag": meta.etag, "has_desired_state": self.gen_path(n).is_file(),
                "summary": meta.summary,
            }));
        }
        if !apply::gen_path(&self.root, n).is_dir() {
            return Err(StoreError::not_found("Unknown generation"));
        }
        let state = apply::read_state(&self.root)?;
        let status = if state.confirmed.or(state.prev) == Some(n) {
            "confirmed"
        } else if state.pending == Some(n) {
            "pending"
        } else {
            "unknown"
        };
        Ok(
            serde_json::json!({"generation": n, "status": status, "change_id": null, "etag": null, "has_desired_state": false}),
        )
    }

    pub fn generation_history(&self, limit: usize) -> SResult<Vec<Value>> {
        let mut ids: std::collections::BTreeSet<_> =
            self.generation_numbers().into_iter().collect();
        ids.extend(
            std::fs::read_dir(self.root.join(apply::GEN_DIR))
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|entry| entry.file_name().to_str()?.parse::<u64>().ok()),
        );
        ids.into_iter()
            .rev()
            .take(limit)
            .map(|n| self.generation_record(n))
            .collect()
    }

    pub fn change_generation(&self, id: &str) -> Option<GenerationMeta> {
        self.generation_numbers().into_iter().rev().find_map(|n| {
            self.load_meta(n)
                .ok()
                .filter(|meta| meta.change_id.as_deref() == Some(id))
        })
    }

    /// Current generation and state.
    pub fn current(&self) -> Result<Option<(u64, DesiredState)>> {
        match self.current_generation() {
            None => Ok(None),
            Some(n) => Ok(Some((n, self.load_generation(n)?))),
        }
    }

    /// Read the settings of the apply generation that is active now.
    pub fn serving_state(&self) -> Result<DesiredState> {
        let active = apply::active_gen(&self.root).context("no active apply generation")?;
        if let Some(p) = self.pending() {
            if p.id.parse::<u64>().ok() == Some(active) {
                return self.load_generation(p.generation);
            }
        }
        let n = self
            .current_generation()
            .context("no registered desired state")?;
        let meta = self.load_meta(n)?;
        if meta
            .transaction_id
            .as_deref()
            .and_then(|id| id.parse().ok())
            != Some(active)
        {
            anyhow::bail!("active apply generation differs from the registered desired state");
        }
        self.load_generation(n)
    }

    pub fn pending(&self) -> Option<Pending> {
        std::fs::read(self.dir().join("pending.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
    }

    fn generation_numbers(&self) -> Vec<u64> {
        let mut v: Vec<u64> = std::fs::read_dir(self.dir().join("generations"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                name.strip_suffix(".meta.json")?.parse().ok()
            })
            .collect();
        v.sort_unstable();
        v
    }

    pub fn list(&self, limit: usize) -> Result<TxList> {
        let current = self.current_generation();
        let mut gens = Vec::new();
        for n in self.generation_numbers().into_iter().rev().take(limit) {
            if let Ok(meta) = self.load_meta(n) {
                gens.push(GenerationView {
                    current: Some(n) == current,
                    meta,
                });
            }
        }
        let etag = match current {
            Some(n) => Some(etag(n, &self.load_generation(n)?)),
            None => None,
        };
        Ok(TxList {
            current_generation: current,
            etag,
            pending: self.pending(),
            generations: gens,
        })
    }

    pub fn audit_tail(&self, lines: usize) -> Vec<AuditRecord> {
        let text = std::fs::read_to_string(self.root.join(AUDIT_REL)).unwrap_or_default();
        let all: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        all[all.len().saturating_sub(lines)..]
            .iter()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    // ------------------------------------------------------------ writes

    pub fn audit(&self, rec: &AuditRecord) -> Result<()> {
        let p = self.root.join(AUDIT_REL);
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        let existed = p.exists();
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&p)
            .with_context(|| format!("opening {}", p.display()))?;
        if !existed {
            self.share(&f)?;
        }
        let mut line = serde_json::to_string(rec)?;
        line.push('\n');
        f.write_all(line.as_bytes())?;
        f.sync_data()?;
        Ok(())
    }

    fn audit_result(
        &self,
        caller: &Caller,
        result: &str,
        generation: Option<u64>,
        tx: Option<String>,
        diff: Option<String>,
    ) {
        let rec = AuditRecord {
            time: now(),
            by: caller.by.clone(),
            actor: caller.actor.clone(),
            op: caller.op.clone(),
            target: caller.target.clone(),
            result: result.into(),
            generation,
            transaction_id: tx,
            diff: diff.filter(|d| !d.is_empty()),
        };
        if let Err(e) = self.audit(&rec) {
            eprintln!("panoptikon-gw: audit write failed: {e:#}");
        }
    }

    /// Audit a refusal and return it.
    fn refuse<T>(&self, caller: &Caller, mut e: StoreError) -> SResult<T> {
        self.audit_result(caller, &e.error, None, None, Some(e.message.clone()));
        e.audited = true;
        Err(e)
    }

    /// Audit a CLI transaction command that did not go through the store.
    pub fn audit_cli<T>(&self, caller: &Caller, tx: Option<String>, r: &Result<T>) {
        let result = match r {
            Ok(_) => "ok".to_string(),
            Err(e) => format!("failed: {e:#}"),
        };
        self.audit_result(caller, &result, None, tx, None);
    }

    /// Audit a refusal decided outside the store (API layer, helper).
    pub fn audit_refusal(&self, caller: &Caller, result: &str, message: &str) {
        self.audit_result(caller, result, None, None, Some(message.to_string()));
    }

    fn save_meta(&self, m: &GenerationMeta) -> Result<()> {
        self.write(
            &self.meta_path(m.generation),
            &serde_json::to_vec_pretty(m)?,
        )
    }

    fn record_export(&self, meta: &GenerationMeta) -> Result<()> {
        let generation = meta.generation;
        let path = self
            .dir()
            .join("exports")
            .join(format!("{generation}.json"));
        if !path.is_file() {
            self.write(
                &path,
                &serde_json::to_vec(&serde_json::json!({
                    "generation": generation,
                    "confirmed_at": meta.confirmed_at.unwrap_or(meta.created),
                    "etag": meta.etag,
                    "state": redact(&self.load_generation(generation)?),
                }))?,
            )?;
        }
        Ok(())
    }

    /// The confirmed metadata is the durable export queue. Fill any gap
    /// before serving a page so a consumer cannot advance past it.
    pub(crate) fn prepare_export_page(&self, after: u64, limit: usize) -> SResult<Vec<u64>> {
        let _lock = self.lock()?;
        self.sync_under_writer_lock()?;
        let mut remaining = limit;
        for generation in self.generation_numbers().into_iter().filter(|n| *n > after) {
            let meta = self.load_meta(generation)?;
            if meta.status == GenStatus::Confirmed {
                self.record_export(&meta).map_err(|error| {
                    eprintln!(
                        "panoptikon-gw: generation {generation} export needs retry: {error:#}"
                    );
                    StoreError::new(
                        503,
                        "unavailable",
                        "The confirmed export is temporarily unavailable.",
                    )
                })?;
                remaining -= 1;
                if remaining == 0 {
                    break;
                }
            }
        }
        Ok(self
            .export_numbers(after)?
            .into_iter()
            .take(limit)
            .collect())
    }

    fn record_firewall_observation(&self, generation: u64) {
        if self.live() {
            if let Some(hash) = crate::privileged::firewall_fingerprint() {
                let path = self.dir().join("observed").join(generation.to_string());
                if let Err(error) = self.write(&path, hash.as_bytes()) {
                    eprintln!(
                        "panoptikon-gw: could not record the applied firewall observation: {error}"
                    );
                }
            }
        }
    }

    pub fn firewall_observation(&self, generation: u64) -> Option<String> {
        std::fs::read_to_string(self.dir().join("observed").join(generation.to_string())).ok()
    }

    pub fn confirmed_exports(&self, after: u64, limit: usize) -> Result<Vec<Value>> {
        self.export_numbers(after)?
            .into_iter()
            .take(limit)
            .map(|n| self.load_export(n))
            .collect()
    }

    pub(crate) fn load_export(&self, generation: u64) -> Result<Value> {
        let path = self
            .dir()
            .join("exports")
            .join(format!("{generation}.json"));
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }

    fn export_numbers(&self, after: u64) -> Result<Vec<u64>> {
        let path = self.dir().join("exports");
        let files = match std::fs::read_dir(&path) {
            Ok(files) => files,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut ids: Vec<u64> = files
            .flatten()
            .filter_map(|f| {
                f.file_name()
                    .to_str()?
                    .strip_suffix(".json")?
                    .parse::<u64>()
                    .ok()
            })
            .filter(|n| *n > after)
            .collect();
        ids.sort_unstable();
        Ok(ids)
    }

    fn set_current(&self, n: u64) -> Result<()> {
        self.write(&self.dir().join("current"), format!("{n}\n").as_bytes())
    }

    /// Remove the pending record, but only if it still names `id` (a newer
    /// transaction's record is never dropped). Callers hold the lock.
    fn clear_pending_if(&self, id: &str) -> Result<()> {
        if self.pending().map(|p| p.id).as_deref() != Some(id) {
            return Ok(());
        }
        self.clear_pending()
    }

    fn clear_pending(&self) -> Result<()> {
        match std::fs::remove_file(self.dir().join("pending.json")) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Give every store file (and the audit log) to the API group. The
    /// first `apply-state` writes its files before that apply creates the
    /// group (sysusers.d), so this runs again on every sync.
    #[cfg(unix)]
    fn reshare(&self) {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let Some(gid) = api_gid(&self.root) else {
            return;
        };
        // The whole store tree: directories get 0750 (share_dirs), files
        // 0640, both in the API group, whichever binary or umask made them.
        let mut paths = vec![self.root.join(AUDIT_REL)];
        let mut stack = vec![self.dir()];
        while let Some(d) = stack.pop() {
            self.share_dirs(&d);
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let name = e.file_name();
                let hidden = name.to_string_lossy().starts_with('.');
                match e.file_type() {
                    // Render scratch (.render-*) stays root-only.
                    Ok(t) if t.is_dir() && !hidden => stack.push(e.path()),
                    Ok(t) if t.is_file() && !hidden => paths.push(e.path()),
                    _ => {}
                }
            }
        }
        for p in paths {
            let Ok(m) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            let lock_file = p.ends_with("lock") || p.extension().is_some_and(|x| x == "lock");
            if !m.is_file() || lock_file {
                continue;
            }
            let group_ok = m.gid() == gid || std::os::unix::fs::lchown(&p, None, Some(gid)).is_ok();
            if group_ok && m.permissions().mode() & 0o777 != 0o640 {
                let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640));
            }
        }
    }

    #[cfg(not(unix))]
    fn reshare(&self) {}

    /// [`Store::sync`] under the store lock: for readers (the API's
    /// `Sync` request, the helper's own checks). Reconciliation is never
    /// interleaved with an apply, confirm or rollback.
    pub fn sync_locked(&self) -> Result<Option<Pending>> {
        let _lock = self.lock()?;
        self.sync_under_writer_lock()
    }

    /// The engine's pending generation is past its deadline plus the
    /// backstop grace (or from an earlier boot): no guard will decide it now.
    fn engine_pending_expired(&self, st: &apply::State) -> bool {
        !st.is_current_boot()
            || apply::uptime()
                >= st.deadline.unwrap_or_default()
                    + if self.live() {
                        apply::BACKSTOP_GRACE_SECS as f64
                    } else {
                        0.0
                    }
    }

    /// An apply whose helper died after it recorded the engine's pending
    /// generation but before the store recorded the transaction (while the
    /// rollback guards were being armed) leaves a pending generation that no
    /// guard and no store record will ever decide. Nothing was switched then,
    /// but every later write would be refused as `transaction_pending`. Once
    /// the deadline and the backstop grace have passed, the next write rolls
    /// it back first, as the backstop would (and as `apply` does for a stale
    /// pending generation). Reads and CLI decisions leave it alone.
    fn reap_unrecorded_pending(&self) -> Result<()> {
        let st = apply::read_state(&self.root)?;
        if let Some(n) = st.pending {
            if self.engine_pending_expired(&st) {
                eprintln!(
                    "panoptikon-gw: generation {n} is pending past its deadline without a store transaction; rolling it back"
                );
                apply::guard_unrecorded(&self.root, n)?;
            }
        }
        Ok(())
    }

    /// Resolve the pending transaction if its outcome is decided. Needs the
    /// apply state (root). Callers hold the store lock (see `sync_locked`).
    /// Returns the pending transaction still open.
    pub fn sync_under_writer_lock(&self) -> Result<Option<Pending>> {
        self.reshare();
        let Some(p) = self.pending() else {
            return Ok(None);
        };
        // Store transaction IDs name an immutable generation in apply.
        // A record from the former file-backup implementation cannot name
        // a generation in the new engine.
        let n = p.id.parse::<u64>().ok();
        let mut st = apply::read_state(&self.root)?;
        if let Some(n) = n.filter(|n| st.pending == Some(*n)) {
            if !self.engine_pending_expired(&st) {
                return Ok(Some(p));
            }
            apply::guard(&self.root, n)?;
            st = apply::read_state(&self.root)?;
        }
        let mut m = self.load_meta(p.generation)?;
        m.transaction_id = Some(p.id.clone());
        m.deadline = Some(p.deadline);
        if n.is_some() && st.confirmed == n {
            m.status = GenStatus::Confirmed;
            m.confirmed_at.get_or_insert_with(now);
            self.save_meta(&m)?;
            self.set_current(p.generation)?;
            if let Err(error) = self.record_export(&m) {
                eprintln!(
                    "panoptikon-gw: generation {} export needs retry: {error:#}",
                    p.generation
                );
            }
        } else {
            if let Some(n) = n {
                if st.restore.is_some() {
                    apply::guard(&self.root, n)?;
                }
                m.status = GenStatus::RolledBack;
                m.reason.get_or_insert_with(|| {
                    if now() >= p.deadline {
                        "confirm deadline expired".into()
                    } else {
                        "rolled back on the gateway".into()
                    }
                });
            } else {
                m.status = GenStatus::Failed;
                m.reason
                    .get_or_insert_with(|| "transaction uses the former apply format".into());
            }
            self.save_meta(&m)?;
        }
        self.clear_pending_if(&p.id)?;
        Ok(None)
    }

    /// IPv4 addresses configured on the host. Live root: `ip -j -4 addr`
    /// (a failure is `Some(Err)`). Scratch root (tests):
    /// `<root>/.panoptikon-gw-lan-addrs` with lines `nic address/prefix`, or
    /// one line `!fail` to simulate a failed verification; without that file
    /// the check is skipped (`None`).
    fn host_addrs(&self) -> Option<AddrCheck> {
        if self.live() {
            let r = cmd::run(
                &cmd::argv(&["ip", "-j", "-4", "addr", "show"]),
                Duration::from_secs(5),
            );
            if !r.success() {
                return Some(Err(format!(
                    "`ip -j -4 addr show` failed: {}",
                    r.output.trim()
                )));
            }
            let v = parse_ip_addr_json(&r.output);
            return Some(if v.is_empty() {
                Err("`ip -j -4 addr show` returned no addresses".into())
            } else {
                Ok(v)
            });
        }
        let text = std::fs::read_to_string(self.root.join(".panoptikon-gw-lan-addrs")).ok()?;
        if text.lines().any(|l| l.trim() == "!fail") {
            return Some(Err("simulated failure".into()));
        }
        Some(Ok(text
            .lines()
            .filter_map(|l| {
                let (nic, cidr) = l.trim().split_once(' ')?;
                let (ip, pl) = crate::model::parse_cidr(cidr.trim())?;
                Some((nic.to_string(), ip, pl))
            })
            .collect()))
    }

    /// The LAN address must already be configured on the LAN NIC: unbound,
    /// chrony and the API bind it, and a wrong address takes LAN DNS and
    /// the API down until the rollback. Fails closed on the live root.
    pub fn lan_check(&self, s: &DesiredState) -> Option<String> {
        lan_verdict(self.host_addrs(), s)
    }

    /// Warnings to acknowledge before Apply: static-port mappings this change
    /// makes lose their static port, and new or moved DHCP reservations on an
    /// address with an active lease of another client. Best effort, dry run
    /// only: apply, restore and rollback never run it, and never read the
    /// lease file (the confirm window and automatic rollback are the net).
    pub fn confirm_warnings(
        &self,
        current: Option<&DesiredState>,
        next: &DesiredState,
    ) -> Vec<ConfirmWarning> {
        let warn = |code: &str, message: String| ConfirmWarning {
            code: code.into(),
            message,
        };
        let mut out: Vec<ConfirmWarning> = check::outbound_shadowing(current, next)
            .into_iter()
            .map(|m| warn("outbound_shadowed", m))
            .collect();
        if check::new_or_moved_reservations(current, next).is_empty() {
            return out;
        }
        let path = self
            .root
            .join(render::DNSMASQ_LEASES.trim_start_matches('/'));
        match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => out.push(warn(
                "leases_unreadable",
                format!("DHCP leases could not be read ({e}); new reservations were not checked against active leases"),
            )),
            Ok(text) => out.extend(
                check::reservation_lease_conflicts(
                    current,
                    next,
                    &check::parse_lease_file(&text),
                    now(),
                )
                .into_iter()
                .map(|m| warn("lease_conflict", m)),
            ),
        }
        out
    }

    /// Evaluate the submitted state against a confirmed snapshot. Legacy
    /// callers that omit If-Match use the current revision.
    pub fn dry_run(
        &self,
        mut state: DesiredState,
        if_match: Option<&str>,
        enforce_protected: bool,
    ) -> SResult<DryRun> {
        let (base, base_etag) = {
            let _lock = self.lock()?;
            let (generation, base) = self
                .current()?
                .ok_or_else(|| StoreError::not_found("no desired state on this gateway yet"))?;
            let base_etag = etag(generation, &base);
            if let Some(tag) = if_match {
                if require_strong_etag(Some(tag))? != base_etag {
                    return Err(StoreError::new(
                        412,
                        "etag_mismatch",
                        "The desired state changed since it was read.",
                    ));
                }
            }
            (base, base_etag)
        };
        let plan_digest = plan_digest(&state, &base_etag);
        normalize(&mut state);
        if enforce_protected {
            unredact(&mut state, &base);
        }
        let mut issues = check::validate_state(&state);
        issues.extend(check::dns_override_addresses(&state, Some(&base)));
        if let Some(e) = self.lan_check(&state) {
            issues.error(e);
        }
        let confirm_warnings = self.confirm_warnings(Some(&base), &state);
        for w in &confirm_warnings {
            issues.warn(w.message.clone());
        }
        let protected_fields = if enforce_protected {
            protected_changes(&base, &state)
        } else {
            Vec::new()
        };
        let mut out = DryRun {
            plan_digest,
            base_etag,
            valid: !issues.has_errors() && protected_fields.is_empty(),
            errors: issues.errors.clone(),
            warnings: issues.warnings.clone(),
            protected_fields,
            state_diff: redacted_diff(&base, &state),
            files_changed: Vec::new(),
            rendered_diff: String::new(),
            confirm_warnings,
        };
        if !out.valid {
            return Ok(out);
        }
        let tmp = tempfile::Builder::new()
            .prefix("panoptikon-gw-dry-run-")
            .tempdir()
            .context("creating a scratch directory")?;
        let tree = tmp.path().join("rendered");
        let files = render::render(&state, None).map_err(|i| anyhow!(i.report()))?;
        render::write_tree(&files, &tree)?;
        out.files_changed = apply::planned_changes(&tree, &self.root)?
            .into_iter()
            .collect();
        out.rendered_diff = rendered_diff(&tree, &self.root, &out.files_changed);
        Ok(out)
    }

    /// The single write path: validate -> render -> apply with a deadline.
    pub fn apply_state(&self, req: ApplyRequest, caller: &Caller) -> SResult<ApplyOutcome> {
        let validation_started = std::time::Instant::now();
        let _lock = self.lock()?;
        if let Some(p) = self.sync_under_writer_lock()? {
            return self.refuse(
                caller,
                StoreError::new(
                    409,
                    "transaction_pending",
                    format!(
                        "transaction {} (generation {}) waits for confirm or rollback until {}",
                        p.id, p.generation, p.deadline
                    ),
                ),
            );
        }
        if !(MIN_CONFIRM_TIMEOUT..=MAX_CONFIRM_TIMEOUT).contains(&req.confirm_timeout) {
            return self.refuse(
                caller,
                StoreError::bad_request(format!(
                    "confirm_timeout {} out of range ({MIN_CONFIRM_TIMEOUT}..{MAX_CONFIRM_TIMEOUT})",
                    req.confirm_timeout
                )),
            );
        }
        if req.enforce_protected && req.if_match.is_none() {
            return self.refuse(
                caller,
                StoreError::new(428, "if_match_required", "remote writes require If-Match"),
            );
        }
        let current = self.current()?;
        self.reap_unrecorded_pending()?;
        let applied = apply::read_state(&self.root)?;
        if applied.pending.is_some() {
            return self.refuse(
                caller,
                StoreError::new(
                    409,
                    "transaction_pending",
                    "a local apply awaits its decision",
                ),
            );
        }
        let store_matches_active = if let Some((generation, _)) = &current {
            let n = self
                .load_meta(*generation)?
                .transaction_id
                .and_then(|id| id.parse::<u64>().ok());
            n.is_some() && applied.confirmed == n && apply::active_gen(&self.root) == n
        } else {
            false
        };
        if req.enforce_protected && current.is_some() && !store_matches_active {
            return self.refuse(
                caller,
                StoreError::new(409, "state_out_of_sync", "the active configuration was changed locally; register it with apply-state on the gateway"),
            );
        }
        let cur_etag = current.as_ref().map(|(n, s)| etag(*n, s));
        if let Some(digest) = &req.plan_digest {
            if !cur_etag.as_deref().is_some_and(|tag| {
                req.if_match.as_deref() == Some(tag) && *digest == plan_digest(&req.state, tag)
            }) {
                return self.refuse(
                    caller,
                    StoreError::new(
                        409,
                        "plan_changed",
                        "The configuration changed. Run Check again.",
                    ),
                );
            }
        }
        if let Some(m) = &req.if_match {
            let legacy_match = req.plan_digest.is_none()
                && current
                    .as_ref()
                    .is_some_and(|(_, s)| if_match_ok(m, Some(&content_etag(s))));
            if !if_match_ok(m, cur_etag.as_deref()) && !legacy_match {
                return self.refuse(
                    caller,
                    StoreError::new(
                        412,
                        "etag_mismatch",
                        "the desired state changed since it was read",
                    ),
                );
            }
        }
        let mut state = req.state;
        normalize(&mut state);
        if let (Some((_, c)), true) = (&current, req.enforce_protected) {
            unredact(&mut state, c);
        }
        if req.enforce_protected {
            match &current {
                None => {
                    return self.refuse(
                        caller,
                        StoreError::not_found(
                            "no desired state on this gateway yet; bootstrap with `panoptikon-gw apply-state`",
                        ),
                    )
                }
                Some((_, c)) => {
                    let p = protected_changes(c, &state);
                    if !p.is_empty() {
                        return self.refuse(
                            caller,
                            StoreError::new(
                                422,
                                "protected_field",
                                "these parts of the state can only be changed with the CLI on the gateway",
                            )
                            .with_details(p),
                        );
                    }
                }
            }
        }
        let mut issues = check::validate_state(&state);
        // Warnings only: never blocks an apply or restore.
        issues.extend(check::dns_override_addresses(
            &state,
            current.as_ref().map(|(_, c)| c),
        ));
        if let Some(e) = self.lan_check(&state) {
            issues.error(e);
        }
        if issues.has_errors() {
            return self.refuse(
                caller,
                StoreError::new(422, "invalid_state", "the desired state is invalid")
                    .with_details(issues.errors),
            );
        }
        let state_diff = match &current {
            Some((_, c)) => redacted_diff(c, &state),
            None => String::new(),
        };
        if let Some((n, c)) = &current {
            if store_matches_active && *c == state {
                self.audit_result(caller, "unchanged", Some(*n), None, None);
                return Ok(ApplyOutcome {
                    status: ApplyStatus::Unchanged,
                    generation: *n,
                    etag: etag(*n, &state),
                    transaction: None,
                    state_diff,
                    files_changed: Vec::new(),
                    rendered_diff: String::new(),
                    warnings: issues.warnings,
                });
            }
        }

        // Render into a root-only scratch directory next to the store.
        crate::changes::step(self, caller, "validate", validation_started)?;
        let render_started = std::time::Instant::now();
        std::fs::create_dir_all(self.dir()).map_err(anyhow::Error::from)?;
        let tmp = tempfile::Builder::new()
            .prefix(".render-")
            .tempdir_in(self.dir())
            .map_err(anyhow::Error::from)?;
        let tree = tmp.path().join("rendered");
        let files = render::render(&state, None).map_err(|i| {
            StoreError::new(422, "invalid_state", "render refused").with_details(i.errors)
        })?;
        render::write_tree(&files, &tree)?;
        let files_changed: Vec<String> = apply::planned_changes(&tree, &self.root)?
            .into_iter()
            .collect();
        let rdiff = rendered_diff(&tree, &self.root, &files_changed);
        crate::changes::step(self, caller, "render", render_started)?;

        let created = now();
        let opts = apply::ApplyOptions {
            root: self.root.clone(),
            confirm_timeout: req.confirm_timeout,
            foreground: false,
        };
        let audit_diff = Some(state_diff.clone());
        let mut staged = None;
        let result = apply::apply_state(&tree, &opts, |generation, deadline| {
            // The apply engine is the only allocator of generation numbers.
            let id = generation.to_string();
            let deadline =
                now().saturating_add((deadline - apply::uptime()).ceil().max(0.0) as u64);
            let pending = Pending {
                id: id.clone(),
                generation,
                created,
                deadline,
                by: caller.by.clone(),
                actor: caller.actor.clone(),
                source: req.source,
                state_diff: state_diff.clone(),
                rendered_diff: rdiff.clone(),
            };
            let meta = GenerationMeta {
                generation,
                created,
                by: caller.by.clone(),
                actor: caller.actor.clone(),
                source: req.source,
                restored_from: req.restored_from,
                transaction_id: Some(id),
                change_id: caller
                    .target
                    .clone()
                    .filter(|_| caller.op == "submitChange"),
                deadline: Some(deadline),
                confirmed_at: None,
                status: GenStatus::Pending,
                etag: etag(generation, &state),
                summary: summarize(&state_diff),
                reason: None,
            };
            staged = Some(pending.clone());
            self.write(
                &self.gen_path(generation),
                render::canonical_json(&state).as_bytes(),
            )?;
            self.save_meta(&meta)?;
            self.write(
                &self.dir().join("pending.json"),
                &serde_json::to_vec_pretty(&pending)?,
            )?;
            crate::changes::stage(self, caller, &pending)?;
            Ok(())
        });
        match result {
            Ok(apply::ApplyResult::Armed(generation)) => {
                let pending = staged.context("apply returned without a staged generation")?;
                let installed = apply::read_state(&self.root)?;
                if installed.pending != Some(generation) || !installed.applied {
                    self.sync_under_writer_lock()?;
                    return self.refuse(caller, StoreError::new(409, "transaction_decided", "the gateway rolled the change back before it could be offered for confirmation"));
                }
                self.record_firewall_observation(generation);
                self.audit_result(
                    caller,
                    "pending",
                    Some(generation),
                    Some(pending.id.clone()),
                    audit_diff,
                );
                Ok(ApplyOutcome {
                    status: ApplyStatus::Pending,
                    generation,
                    etag: etag(generation, &state),
                    transaction: Some(pending),
                    state_diff,
                    files_changed,
                    rendered_diff: rdiff,
                    warnings: issues.warnings,
                })
            }
            Ok(other) => Err(StoreError::internal(anyhow!(
                "unexpected apply result {other:?}"
            ))),
            Err(e) => {
                let message = format!("{e:#}");
                let code = if message.contains("could not record the candidate") {
                    "store_write_failed"
                } else {
                    "apply_failed"
                };
                if let Some(pending) = staged.as_ref() {
                    if let Ok(mut meta) = self.load_meta(pending.generation) {
                        meta.status = GenStatus::Failed;
                        meta.reason = Some(reason_text(&message));
                        let _ = self.save_meta(&meta);
                    }
                    let _ = self.clear_pending_if(&pending.id);
                }
                self.audit_result(
                    caller,
                    code,
                    staged.as_ref().map(|p| p.generation),
                    None,
                    audit_diff,
                );
                let mut error = StoreError::new(502, code, message);
                error.audited = true;
                Err(error)
            }
        }
    }

    /// Local (CLI) confirm of the pending transaction.
    pub fn confirm(&self, caller: &Caller) -> SResult<TxOutcome> {
        self.decide(Decision::Confirm, None, false, caller)
    }

    /// Local (CLI) rollback of the pending transaction.
    pub fn rollback(&self, caller: &Caller) -> SResult<TxOutcome> {
        self.decide(Decision::Rollback, None, false, caller)
    }

    /// Keep the CLI decision serialized with store and raw apply operations.
    pub fn decide_cli(
        &self,
        what: Decision,
        expected: Option<u64>,
        caller: &Caller,
    ) -> Result<String> {
        let _lock = self.lock()?;
        let had_store_pending = self.pending().is_some();
        let pending = self.sync_under_writer_lock()?;
        if had_store_pending || pending.is_some() {
            let id = expected.map(|n| n.to_string());
            let out = self.decide_under_lock(what, id.as_deref(), false, caller, pending)?;
            return Ok(format!(
                "transaction {} {}",
                out.transaction_id,
                out.status.replace('_', " ")
            ));
        }
        let result = match what {
            Decision::Confirm => apply::confirm(&self.root, expected),
            Decision::Rollback => apply::rollback_generation(&self.root, expected),
        };
        self.audit_cli(caller, expected.map(|n| n.to_string()), &result);
        result
    }

    /// Confirm or roll back the pending transaction, under the store lock.
    ///
    /// `tx`: the transaction the caller reviewed; when given it must be the
    /// pending one. `remote` (the API): `tx` is required, and a transaction
    /// started locally (CLI, may change protected sections) is never decided
    /// remotely; its operator confirms or rolls it back on the gateway.
    pub fn decide(
        &self,
        what: Decision,
        tx: Option<&str>,
        remote: bool,
        caller: &Caller,
    ) -> SResult<TxOutcome> {
        let _lock = self.lock()?;
        let pending = self.sync_under_writer_lock()?;
        self.decide_under_lock(what, tx, remote, caller, pending)
    }

    fn decide_under_lock(
        &self,
        what: Decision,
        tx: Option<&str>,
        remote: bool,
        caller: &Caller,
        pending: Option<Pending>,
    ) -> SResult<TxOutcome> {
        if remote && tx.is_none() {
            return self.refuse(
                caller,
                StoreError::bad_request(
                    "transaction_id is required: name the transaction you reviewed",
                ),
            );
        }
        let Some(p) = pending else {
            return self.refuse(
                caller,
                StoreError::new(409, "no_pending_transaction", "no transaction is pending"),
            );
        };
        if let Some(want) = tx.filter(|t| *t != p.id) {
            return self.refuse(
                caller,
                StoreError::new(
                    409,
                    "transaction_mismatch",
                    format!("transaction {want} is not the pending one ({})", p.id),
                ),
            );
        }
        if remote && p.source == ChangeSource::Cli {
            return self.refuse(
                caller,
                StoreError::new(
                    409,
                    "local_transaction",
                    format!(
                        "transaction {} was started on the gateway ({}); confirm or roll it back there",
                        p.id, p.by
                    ),
                ),
            );
        }
        let n =
            p.id.parse::<u64>()
                .map_err(|e| StoreError::internal(e.into()))?;
        let (result, status) = match what {
            // The validated id goes down to the apply layer, which refuses
            // if another transaction became current in the meantime.
            Decision::Confirm => (apply::confirm(&self.root, Some(n)).map(|_| ()), "confirmed"),
            Decision::Rollback => (
                apply::rollback_generation(&self.root, Some(n)).map(|_| ()),
                "rolled_back",
            ),
        };
        if let Err(e) = result {
            let msg = format!("{e:#}");
            let _ = self.sync_under_writer_lock();
            let e = match what {
                Decision::Confirm => StoreError::new(409, "transaction_decided", msg),
                Decision::Rollback if msg.contains("confirmed") => {
                    StoreError::new(409, "transaction_decided", msg)
                }
                Decision::Rollback => StoreError::new(502, "rollback_failed", msg),
            };
            return self.refuse(caller, e);
        }
        if what == Decision::Rollback {
            if let Ok(mut m) = self.load_meta(p.generation) {
                let who = match &caller.actor {
                    Some(a) => format!("{a} ({})", caller.by),
                    None => caller.by.clone(),
                };
                m.reason = Some(format!("rolled back by {who}"));
                let _ = self.save_meta(&m);
            }
        }
        self.sync_under_writer_lock()?;
        self.audit_result(caller, "ok", Some(p.generation), Some(p.id.clone()), None);
        Ok(TxOutcome {
            transaction_id: p.id,
            generation: p.generation,
            status: status.into(),
            message: None,
        })
    }

    /// Apply generation `n` again as a new generation.
    pub fn restore(
        &self,
        n: u64,
        if_match: Option<String>,
        confirm_timeout: u64,
        caller: &Caller,
    ) -> SResult<ApplyOutcome> {
        if !self.gen_path(n).exists() {
            return self.refuse(
                caller,
                StoreError::not_found(format!("generation {n} does not exist")),
            );
        }
        let state = self.load_generation(n)?;
        self.apply_state(
            ApplyRequest {
                state,
                if_match,
                plan_digest: None,
                confirm_timeout,
                source: ChangeSource::Restore,
                restored_from: Some(n),
                enforce_protected: true,
            },
            caller,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn if_match_parsing() {
        assert!(if_match_ok("\"a\"", Some("\"a\"")));
        assert!(if_match_ok("\"b\", \"a\"", Some("\"a\"")));
        assert!(if_match_ok("*", Some("\"a\"")));
        assert!(!if_match_ok("*", None));
        assert!(!if_match_ok("W/\"a\"", Some("\"a\"")));
        assert!(!if_match_ok("\"b\"", Some("\"a\"")));
    }

    #[test]
    fn an_old_plan_is_rejected_after_confirm_and_restore() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path());
        let caller = Caller::default();
        let base: DesiredState =
            serde_json::from_str(include_str!("../tests/golden/desired-state.json")).unwrap();
        let local = ApplyRequest {
            state: base,
            if_match: None,
            plan_digest: None,
            confirm_timeout: 60,
            source: ChangeSource::Cli,
            restored_from: None,
            enforce_protected: false,
        };
        let first = store.apply_state(local.clone(), &caller).unwrap();
        store.confirm(&caller).unwrap();
        let (_, base) = store.current().unwrap().unwrap();
        let mut candidate = base.clone();
        let reservation = &mut candidate.dhcp.as_mut().unwrap().reservations[0];
        reservation.ip = "10.99.0.44".parse().unwrap();
        let preview = store
            .dry_run(candidate.clone(), Some(&first.etag), true)
            .unwrap();
        assert!(preview.valid, "{preview:?}");
        assert!(preview.confirm_warnings.is_empty(), "{preview:?}");

        let mut intermediate = local.clone();
        intermediate
            .state
            .dhcp
            .as_mut()
            .unwrap()
            .reservations
            .remove(0);
        let second = store.apply_state(intermediate, &caller).unwrap();
        store.confirm(&caller).unwrap();
        let stale = store
            .dry_run(candidate.clone(), Some(&first.etag), true)
            .unwrap_err();
        assert_eq!((stale.status, stale.error.as_str()), (412, "etag_mismatch"));

        let leases = root.path().join("var/lib/misc/dnsmasq.leases");
        std::fs::create_dir_all(leases.parent().unwrap()).unwrap();
        std::fs::write(
            leases,
            format!("{} 02:00:00:00:00:99 10.99.0.44 other *\n", now() + 3600),
        )
        .unwrap();
        let restored = store
            .restore(first.generation, Some(second.etag), 60, &caller)
            .unwrap();
        store.confirm(&caller).unwrap();
        assert_eq!(store.current().unwrap().unwrap().1, base);
        assert_ne!(first.etag, restored.etag);

        let mut request = ApplyRequest {
            state: candidate,
            if_match: Some(first.etag),
            plan_digest: Some(preview.plan_digest),
            source: ChangeSource::Api,
            enforce_protected: true,
            ..local
        };
        let error = store.apply_state(request.clone(), &caller).unwrap_err();
        assert_eq!((error.status, error.error.as_str()), (409, "plan_changed"));
        assert!(store.pending().is_none());

        // Changing only the submit header cannot reuse the old preview.
        request.if_match = Some(restored.etag.clone());
        let error = store.apply_state(request.clone(), &caller).unwrap_err();
        assert_eq!((error.status, error.error.as_str()), (409, "plan_changed"));
        let preview = store
            .dry_run(request.state.clone(), Some(&restored.etag), true)
            .unwrap();
        assert!(preview
            .confirm_warnings
            .iter()
            .any(|warning| warning.code == "lease_conflict"));
        request.plan_digest = Some(preview.plan_digest);
        store.apply_state(request, &caller).unwrap();
        store.rollback(&caller).unwrap();
        assert_eq!(store.current_generation(), Some(restored.generation));
    }

    #[test]
    fn summary_is_cut() {
        let d = (0..8).map(|i| format!("+ x{i}\n")).collect::<String>();
        let s = summarize(&d);
        assert!(s.ends_with("... (3 more)"));
    }
}

/// Review r1 of #945, finding 8: the LAN check fails closed.
#[cfg(test)]
mod lan_check_tests {
    use super::*;

    fn state() -> DesiredState {
        serde_json::from_str(include_str!("../tests/golden/desired-state.json")).unwrap()
    }

    #[test]
    fn unverifiable_lan_is_refused() {
        let s = state();
        let nic = s.interfaces().lan_nic;
        let ok = vec![(nic.clone(), s.lan.address, s.lan.prefix)];
        assert_eq!(lan_verdict(Some(Ok(ok)), &s), None);
        assert!(lan_verdict(Some(Ok(vec![])), &s)
            .unwrap()
            .contains("not configured"));
        let e = lan_verdict(Some(Err("ip: timed out".into())), &s).unwrap();
        assert!(e.contains("could not verify"), "{e}");
        // Only a scratch root without the test file skips the check.
        assert_eq!(lan_verdict(None, &s), None);
    }
}
