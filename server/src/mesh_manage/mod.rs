//! Xiaomi mesh management (#941).
//!
//! - Desired radio state per mesh with per-node exceptions, drift detection
//!   and alerts ([`desired`], [`poller`]).
//! - "Fix": re-apply radio settings on drifted nodes only ([`actions`]).
//! - Guarded node reboot from the UI ([`guards`], [`actions`]).
//! - Login latency history and a hard per-node daily login budget
//!   ([`crate::xiaomi::ledger`], persisted by [`store`]).
//!
//! Every router call goes through the shared long-lived client of
//! [`XiaomiClients`], so the router sees at most one login per token lifetime
//! (#934). Write actions stay off until `xiaomi_mesh_manage_enabled=1`.

pub mod actions;
pub mod desired;
pub mod guards;
pub mod poller;
pub mod store;

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::SqlitePool;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::Notify;

use crate::xiaomi::client::{XiaomiClient, XiaomiClients};
use crate::xiaomi::ledger::{
    DEFAULT_DAILY_LOGIN_BUDGET, LIMIT_SETTING_KEY, MAX_DAILY_LOGIN_BUDGET, MIN_DAILY_LOGIN_BUDGET,
};
use desired::{DesiredState, DriftItem, RadioActual, RadioTarget};
use guards::{NodeClass, QuietWindow};

// ── Settings keys ───────────────────────────────────────────

pub const KEY_MANAGE_ENABLED: &str = "xiaomi_mesh_manage_enabled";
pub const KEY_MONITOR_ENABLED: &str = "xiaomi_mesh_monitor_enabled";
pub const KEY_POLL_MINUTES: &str = "xiaomi_mesh_health_interval_minutes";
pub const KEY_LOGIN_BUDGET: &str = LIMIT_SETTING_KEY;
pub const KEY_QUIET_WINDOW: &str = "xiaomi_mesh_quiet_window";
pub const KEY_SATELLITE_MACS: &str = "xiaomi_mesh_satellite_macs";
pub const KEY_DESIRED_STATE: &str = "xiaomi_mesh_desired_state";

/// Environment switch for mesh AP writes (Fix, Reboot). Off unless set to
/// exactly `1` (`true`, `on`, `yes` keep it off); separate from the `xiaomi_mesh_manage_enabled` setting and
/// not changeable from the UI. The automatic restore of a pending change is
/// never gated by it.
pub const ENV_WRITES_EXPERIMENTAL: &str = "PANOPTIKON_MESH_WRITES_EXPERIMENTAL";

/// Only the exact value `1` enables AP writes; anything else keeps them off.
fn writes_gate_value(v: &str) -> bool {
    v == "1"
}

fn writes_enabled_from_env() -> bool {
    writes_enabled_for(std::env::var_os(ENV_WRITES_EXPERIMENTAL).as_deref())
}

fn writes_enabled_for(value: Option<&std::ffi::OsStr>) -> bool {
    match value {
        Some(v) if v.to_str().is_some_and(writes_gate_value) => true,
        Some(_) => {
            tracing::warn!(
                variable = ENV_WRITES_EXPERIMENTAL,
                "AP writes disabled: the configured gate value must be exactly 1"
            );
            false
        }
        None => false,
    }
}

pub const DEFAULT_POLL_MINUTES: u32 = 15;
pub const MIN_POLL_MINUTES: u32 = 5;
pub const MAX_POLL_MINUTES: u32 = 120;
pub const MIN_LOGIN_BUDGET: u32 = MIN_DAILY_LOGIN_BUDGET;
pub const MAX_LOGIN_BUDGET: u32 = MAX_DAILY_LOGIN_BUDGET;

/// Primary IP used by the rest of the Xiaomi integration when unset.
const DEFAULT_PRIMARY_IP: &str = "10.10.0.199";

/// Effective mesh-management configuration, read from `settings`.
#[derive(Debug, Clone)]
pub struct MeshConfig {
    pub integration_enabled: bool,
    pub primary_ip: String,
    pub password: Option<String>,
    pub proxy_host: Option<String>,
    pub monitor_enabled: bool,
    pub manage_enabled: bool,
    pub poll_interval_minutes: u32,
    pub login_budget_per_day: u32,
    pub quiet_window: QuietWindow,
    pub desired: DesiredState,
    pub(crate) satellite_macs: BTreeMap<String, String>,
}

async fn setting(db: &SqlitePool, key: &str) -> Option<String> {
    sqlx::query_scalar::<_, String>("SELECT value FROM settings WHERE key = ?")
        .bind(key)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
        .filter(|v| !v.trim().is_empty())
}

fn truthy(v: &str) -> bool {
    matches!(v.trim(), "1" | "true" | "on" | "yes")
}

impl MeshConfig {
    pub async fn load(db: &SqlitePool) -> Self {
        let integration_enabled = setting(db, "xiaomi_mesh_enabled")
            .await
            .is_some_and(|v| truthy(&v));
        let primary_ip = setting(db, "xiaomi_mesh_ip")
            .await
            .unwrap_or_else(|| DEFAULT_PRIMARY_IP.to_string());
        let password = setting(db, "xiaomi_mesh_password").await;
        let proxy_host = setting(db, "xiaomi_mesh_proxy_host").await;
        // Read-only monitoring is on by default; write actions are not.
        let monitor_enabled = setting(db, KEY_MONITOR_ENABLED)
            .await
            .map(|v| truthy(&v))
            .unwrap_or(true);
        let manage_enabled = setting(db, KEY_MANAGE_ENABLED)
            .await
            .is_some_and(|v| truthy(&v));
        let poll_interval_minutes = setting(db, KEY_POLL_MINUTES)
            .await
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_POLL_MINUTES)
            .clamp(MIN_POLL_MINUTES, MAX_POLL_MINUTES);
        // Same reading as the reservation SQL: a missing, unparsable or
        // non-positive value means the default.
        let login_budget_per_day = setting(db, KEY_LOGIN_BUDGET)
            .await
            .and_then(|v| v.trim().parse::<i64>().ok())
            .filter(|v| *v > 0)
            .map(|v| v.min(i64::from(MAX_LOGIN_BUDGET)) as u32)
            .unwrap_or(DEFAULT_DAILY_LOGIN_BUDGET)
            .clamp(MIN_LOGIN_BUDGET, MAX_LOGIN_BUDGET);
        let quiet_window = setting(db, KEY_QUIET_WINDOW)
            .await
            .and_then(|v| QuietWindow::parse(&v).ok())
            .unwrap_or_default();
        let desired = setting(db, KEY_DESIRED_STATE)
            .await
            .and_then(|v| serde_json::from_str::<DesiredState>(&v).ok())
            .unwrap_or_default();
        let satellite_macs = setting(db, KEY_SATELLITE_MACS)
            .await
            .map(|value| {
                serde_json::from_str(&value).unwrap_or_else(|_| {
                    tracing::warn!(
                        "Invalid Xiaomi satellite MAC map; using topology identities only"
                    );
                    BTreeMap::new()
                })
            })
            .unwrap_or_default();
        Self {
            integration_enabled,
            primary_ip,
            password,
            proxy_host,
            monitor_enabled,
            manage_enabled,
            poll_interval_minutes,
            login_budget_per_day,
            quiet_window,
            desired,
            satellite_macs,
        }
    }

    /// Ready to talk to the routers at all.
    pub fn can_poll(&self) -> bool {
        self.integration_enabled && self.password.is_some()
    }
}

// ── Snapshot of the latest poll ─────────────────────────────

/// One node in the latest poll.
#[derive(Debug, Clone, Serialize)]
pub struct NodeSnapshot {
    pub ip: String,
    pub mac: Option<String>,
    pub name: Option<String>,
    pub is_primary: bool,
    pub class: NodeClass,
    pub prev_class: Option<NodeClass>,
    pub api_ok: bool,
    pub tcp80: Option<bool>,
    pub status_ms: Option<u64>,
    pub uptime_s: Option<f64>,
    pub backhaul: Option<String>,
    pub radio: Option<RadioActual>,
    pub target: RadioTarget,
    /// Every field a Fix of this node would write (empty: nothing to fix).
    /// The Fix dialog lists these rows and sends them back; the Fix writes
    /// exactly these or nothing.
    pub fix_plan: Vec<actions::PlannedWrite>,
    /// The node's own MAC as reported over its authenticated session. The
    /// manage API exposes it to write dialogs only when writes are enabled.
    #[serde(skip)]
    pub auth_mac: Option<String>,
    pub mlo: Option<String>,
    pub drift: Vec<DriftItem>,
    /// Every setting that can drift was read. Without it an empty `drift`
    /// does not say that the node is in the desired state.
    #[serde(skip)]
    pub drift_complete: bool,
    pub ignored: bool,
    pub last_login_s: Option<f64>,
    pub last_login_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
}

/// Result of one poll of the whole mesh.
#[derive(Debug, Clone, Serialize)]
pub struct MeshSnapshot {
    pub polled_at: DateTime<Utc>,
    pub primary_ip: String,
    pub topology_ok: bool,
    pub topology_error: Option<String>,
    pub expected_satellites: u32,
    pub satellites_seen: u32,
    /// Mesh-level drift (missing satellites).
    pub mesh_drift: Vec<DriftItem>,
    pub nodes: Vec<NodeSnapshot>,
    /// Topology entries that failed the identity check (no credentials sent).
    pub untrusted: Vec<UntrustedNode>,
}

/// A topology entry that is not treated as a mesh node.
#[derive(Debug, Clone, Serialize)]
pub struct UntrustedNode {
    pub ip: String,
    pub reason: String,
}

impl MeshSnapshot {
    pub fn node(&self, ip: &str) -> Option<&NodeSnapshot> {
        self.nodes.iter().find(|n| n.ip == ip)
    }
}

/// Delays of the action jobs (shortened in tests).
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// Wait after the reboot request before the first check.
    pub reboot_first_check: Duration,
    /// Interval between checks after a reboot.
    pub reboot_step: Duration,
    /// Give up verifying a reboot after this long.
    pub reboot_deadline: Duration,
    /// Bound one restore attempt's wait for the action lock. The pending
    /// change blocks new reboots while failed restores are retried.
    pub restore_lock_wait: Duration,
    /// Pause between two `set_wifi` calls on one node (Wi-Fi restarts).
    pub fix_band_gap: Duration,
    /// Wait after `set_wifi` before reading the result back.
    pub fix_settle: Duration,
    /// Pause right before each router write (tests only; 0 in production).
    pub before_write: Duration,
    /// A login faster than this confirms a recovered node.
    pub verify_login_s: f64,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            reboot_first_check: Duration::from_secs(75),
            reboot_step: Duration::from_secs(20),
            // Login backoff after failed logins while the node boots can
            // stretch the checks; 10 min still bounds it.
            reboot_deadline: Duration::from_secs(10 * 60),
            restore_lock_wait: Duration::from_secs(180),
            fix_band_gap: Duration::from_secs(5),
            fix_settle: Duration::from_secs(10),
            before_write: Duration::ZERO,
            verify_login_s: guards::VERIFY_LOGIN_S,
        }
    }
}

/// Action currently running (at most one).
#[derive(Debug, Clone, Serialize)]
pub struct RunningAction {
    pub kind: String,
    pub nodes: Vec<String>,
    pub started_at: DateTime<Utc>,
}

/// Resolves the link-layer address currently answering for an IP.
pub trait MacLookup: Send + Sync {
    /// MAC for `ip` (lowercase, `:`-separated), if known.
    fn mac_of(&self, ip: &str) -> Option<String>;
}

/// The host's ARP table (`/proc/net/arp`).
pub struct ArpTable;

impl MacLookup for ArpTable {
    fn mac_of(&self, ip: &str) -> Option<String> {
        let table = std::fs::read_to_string("/proc/net/arp").ok()?;
        parse_arp_table(&table, ip)
    }
}

/// MAC of `ip` in the text of `/proc/net/arp`; incomplete entries (flags
/// `0x0`) and zero addresses do not count.
fn parse_arp_table(table: &str, ip: &str) -> Option<String> {
    table.lines().skip(1).find_map(|line| {
        let cols: Vec<&str> = line.split_whitespace().collect();
        // IP address, HW type, Flags, HW address, Mask, Device
        if cols.len() >= 4 && cols[0] == ip && cols[2] != "0x0" {
            normalize_mac(cols[3])
        } else {
            None
        }
    })
}

/// Lowercase `aa:bb:cc:dd:ee:ff`, or `None` for an empty/zero address.
pub fn normalize_mac(mac: &str) -> Option<String> {
    let m = mac.trim().to_ascii_lowercase().replace('-', ":");
    let ok = m.len() == 17
        && m.split(':')
            .all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()));
    (ok && m != "00:00:00:00:00:00").then_some(m)
}

/// Shared runtime state of mesh management.
pub struct MeshManager {
    pub clients: Arc<XiaomiClients>,
    action_lock: Arc<tokio::sync::Mutex<()>>,
    /// Held while a router write is sent and while the management switch or
    /// quiet window is changed, so the two are serialized.
    write_gate: tokio::sync::Mutex<()>,
    running: Mutex<Option<RunningAction>>,
    poll_now: Notify,
    snapshot: RwLock<Option<MeshSnapshot>>,
    alerts: Mutex<poller::AlertTracker>,
    timing: Timing,
    mac_lookup: Arc<dyn MacLookup>,
    /// [`ENV_WRITES_EXPERIMENTAL`], read once at startup.
    writes_enabled: bool,
}

impl MeshManager {
    pub fn new(clients: Arc<XiaomiClients>) -> Self {
        Self::with_timing(clients, Timing::default())
    }

    pub fn with_timing(clients: Arc<XiaomiClients>, timing: Timing) -> Self {
        Self {
            clients,
            action_lock: Arc::new(tokio::sync::Mutex::new(())),
            write_gate: tokio::sync::Mutex::new(()),
            running: Mutex::new(None),
            poll_now: Notify::new(),
            snapshot: RwLock::new(None),
            alerts: Mutex::new(poller::AlertTracker::default()),
            timing,
            mac_lookup: Arc::new(ArpTable),
            writes_enabled: writes_enabled_from_env(),
        }
    }

    /// Override [`ENV_WRITES_EXPERIMENTAL`] (tests).
    pub fn with_writes_enabled(mut self, enabled: bool) -> Self {
        self.writes_enabled = enabled;
        self
    }

    /// Whether Fix and Reboot may write to an AP at all.
    pub fn writes_enabled(&self) -> bool {
        self.writes_enabled
    }

    /// [`Self::writes_enabled`] as a guard.
    pub fn check_writes_enabled(&self) -> Result<(), guards::Refusal> {
        if self.writes_enabled {
            Ok(())
        } else {
            Err(guards::Refusal::WritesDisabled)
        }
    }

    /// Replace the MAC resolver (tests).
    pub fn with_mac_lookup(mut self, lookup: Arc<dyn MacLookup>) -> Self {
        self.mac_lookup = lookup;
        self
    }

    pub fn snapshot(&self) -> Option<MeshSnapshot> {
        self.snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn set_snapshot(&self, snap: Option<MeshSnapshot>) {
        *self.snapshot.write().unwrap_or_else(|e| e.into_inner()) = snap;
    }

    pub fn running_action(&self) -> Option<RunningAction> {
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn action_busy(&self) -> bool {
        self.action_lock.try_lock().is_err()
    }

    /// Take the write gate (see [`actions::write_permit`]). The settings
    /// endpoint holds it while it changes the switch or the quiet window.
    pub async fn lock_writes(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.write_gate.lock().await
    }

    /// Ask the poller for an immediate poll (after an action).
    pub fn request_poll(&self) {
        self.poll_now.notify_one();
    }

    /// Shared client of a mesh node. The proxy host only applies to the
    /// primary; satellites are reached directly.
    pub fn client_for(&self, cfg: &MeshConfig, ip: &str) -> Option<XiaomiClient> {
        let password = cfg.password.as_deref()?;
        let proxy = if ip == cfg.primary_ip {
            cfg.proxy_host.as_deref()
        } else {
            None
        };
        Some(self.clients.client_for(ip, password, proxy))
    }
}

/// RFC 3339 timestamp as stored in the mesh tables (sortable as text).
pub fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Prepare mesh management before any router client is used: make SQLite
/// the login budget store, apply the configured daily limit and close
/// actions a restart interrupted. Call before the scanner starts.
pub async fn init(db: &SqlitePool, manager: &MeshManager) {
    let ledger = manager.clients.ledger();
    let cfg = MeshConfig::load(db).await;
    ledger.set_limit(cfg.login_budget_per_day);
    ledger.attach_store(db.clone()).await;
    store::mark_interrupted(db).await;
    // A reservation lives only as long as its change is pending.
    crate::xiaomi::ledger::drop_orphan_reservations(db).await;
}

/// Start the background poller.
pub fn start(db: SqlitePool, manager: Arc<MeshManager>) {
    poller::start(db, manager);
}

/// Strip what must never reach the API, logs or action history from an
/// error text: URLs (they can carry the session token) and `stok=` values.
pub fn redact(text: &str) -> String {
    let mut out = Vec::new();
    for word in text.split(' ') {
        let lower = word.to_ascii_lowercase();
        if lower.contains("://") {
            out.push("<url>".to_string());
        } else if let Some(pos) = lower.find("stok=") {
            out.push(format!("{}stok=<redacted>", &word[..pos]));
        } else if lower.contains("token=") || lower.contains("password=") || lower.contains("pwd=")
        {
            out.push("<redacted>".to_string());
        } else {
            out.push(word.to_string());
        }
    }
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::{parse_arp_table, redact, writes_enabled_for, writes_gate_value};

    /// Gate review #6: only the exact value "1" opens the AP writes gate.
    #[test]
    fn mesh_writes_gate_warns_when_set_to_an_invalid_value() {
        use std::{
            ffi::OsStr,
            io::{Read, Seek},
        };

        let mut output = tempfile::tempfile().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(output.try_clone().unwrap())
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            assert!(!writes_enabled_for(None));
            assert!(writes_enabled_for(Some(OsStr::new("1"))));
            assert_eq!(output.metadata().unwrap().len(), 0);
            assert!(!writes_enabled_for(Some(OsStr::new("true"))));
        });
        output.rewind().unwrap();
        let mut log = String::new();
        output.read_to_string(&mut log).unwrap();
        assert!(log.contains("WARN"), "{log}");
        assert!(log.contains(super::ENV_WRITES_EXPERIMENTAL), "{log}");
    }

    #[test]
    fn writes_gate_accepts_only_one() {
        assert!(writes_gate_value("1"));
        for v in ["", "0", "true", "on", "yes", " 1", "1 ", "TRUE"] {
            assert!(!writes_gate_value(v), "{v:?}");
        }
    }

    #[test]
    fn parses_proc_net_arp() {
        let table = "IP address       HW type     Flags       HW address            Mask     Device
192.0.2.52       0x1         0x2         02:00:00:00:00:52     *        eth0
192.0.2.53       0x1         0x0         00:00:00:00:00:00     *        eth0
192.0.2.54       0x1         0x2         02:00:00:00:00:5A     *        eth0
";
        assert_eq!(
            parse_arp_table(table, "192.0.2.52").as_deref(),
            Some("02:00:00:00:00:52")
        );
        // Incomplete entry: not usable as identity.
        assert_eq!(parse_arp_table(table, "192.0.2.53"), None);
        // Normalized to lowercase.
        assert_eq!(
            parse_arp_table(table, "192.0.2.54").as_deref(),
            Some("02:00:00:00:00:5a")
        );
        // Prefix of another address does not match.
        assert_eq!(parse_arp_table(table, "192.0.2.5"), None);
        assert_eq!(parse_arp_table(table, "192.0.2.99"), None);
    }

    #[test]
    fn redact_strips_urls_and_session_tokens() {
        let s = redact(
            "HTTP 500 at http://192.0.2.1/cgi-bin/luci/;stok=SECRET123/api/x body /;stok=SECRET456/api token=abc pwd=xyz",
        );
        assert!(!s.contains("SECRET"), "{s}");
        assert!(!s.contains("abc") && !s.contains("xyz"), "{s}");
        assert!(s.contains("HTTP 500"));
    }
}
