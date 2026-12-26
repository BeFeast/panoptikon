//! Periodic read-only poll of every mesh node: health class, radio state,
//! drift, alerts.
//!
//! Credentials go only to the configured primary and to satellites bound to
//! the primary's topology by their MAC address (see [`trusted_satellites`]).

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::json;
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::desired::{backhaul_drift, mlo_drift, radio_drift, radio_known, DriftItem, RadioActual};
use super::guards::{classify, degraded_twice, NodeClass};
use super::{
    normalize_mac, redact, store, MeshConfig, MeshManager, MeshSnapshot, NodeSnapshot,
    UntrustedNode,
};
use crate::xiaomi::ledger::BudgetExhausted;

/// First poll after startup (lets the rest of the server settle).
const STARTUP_DELAY: Duration = Duration::from_secs(30);
/// A login sample older than this no longer describes the node's state.
const LOGIN_SAMPLE_MAX_AGE_MIN: i64 = 45;
/// History kept in the mesh tables.
const RETENTION_DAYS: i64 = 30;

/// Spawn the poll loop (call [`super::init`] first).
pub fn start(db: SqlitePool, manager: Arc<MeshManager>) {
    tokio::spawn(async move {
        tokio::time::sleep(STARTUP_DELAY).await;
        loop {
            let cfg = MeshConfig::load(&db).await;
            if let Err(e) = poll_once(&db, &manager, &cfg).await {
                tracing::warn!("mesh poll failed: {e}");
            }
            store::prune(&db, RETENTION_DAYS).await;
            let wait = Duration::from_secs(u64::from(cfg.poll_interval_minutes) * 60);
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = manager.poll_now.notified() => {}
            }
        }
    });
}

/// TCP connect to the node's HTTP port. A refused connection still proves
/// the node's network stack is up.
async fn tcp80(target: &str) -> bool {
    let addr = if target.contains(':') {
        target.to_string()
    } else {
        format!("{target}:80")
    };
    match tokio::time::timeout(
        Duration::from_secs(3),
        tokio::net::TcpStream::connect(&addr),
    )
    .await
    {
        Ok(Ok(_)) => true,
        Ok(Err(e)) => e.kind() == std::io::ErrorKind::ConnectionRefused,
        Err(_) => false,
    }
}

struct NodeRef {
    ip: String,
    mac: Option<String>,
    name: Option<String>,
    is_primary: bool,
    backhaul: Option<String>,
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|v| !v.trim().is_empty())
}

fn normalize_backhaul(link: Option<String>) -> Option<String> {
    let l = non_empty(link)?;
    Some(match l.as_str() {
        "wired" | "wire" => "wired".to_string(),
        _ => l,
    })
}

/// Read one node. Uses the node's shared client: no login unless its token
/// expired, and none at all once the daily budget is used up.
async fn observe(
    manager: &MeshManager,
    cfg: &MeshConfig,
    node: &NodeRef,
    now: DateTime<Utc>,
) -> NodeSnapshot {
    let target = cfg.desired.radio_for(&node.ip);
    let ignored = cfg.desired.is_ignored(&node.ip);
    let mut snap = NodeSnapshot {
        ip: node.ip.clone(),
        mac: node.mac.clone(),
        name: node.name.clone(),
        is_primary: node.is_primary,
        class: NodeClass::Unknown,
        prev_class: None,
        api_ok: false,
        tcp80: None,
        status_ms: None,
        uptime_s: None,
        backhaul: node.backhaul.clone(),
        radio: None,
        target,
        fix_plan: Vec::new(),
        auth_mac: None,
        mlo: None,
        drift: Vec::new(),
        drift_complete: false,
        ignored,
        last_login_s: None,
        last_login_at: None,
        error: None,
    };
    let Some(client) = manager.client_for(cfg, &node.ip) else {
        snap.error = Some("no router password configured".into());
        return snap;
    };

    let mut mlo_read = false;
    let started = Instant::now();
    match client.system_status().await {
        Ok(st) => {
            snap.api_ok = true;
            snap.status_ms = Some(started.elapsed().as_millis() as u64);
            snap.uptime_s = st.uptime.as_deref().and_then(|u| u.trim().parse().ok());
            snap.auth_mac = st
                .hardware
                .and_then(|h| h.mac)
                .and_then(|m| normalize_mac(&m));
            match client.wifi_radios().await {
                Ok(ifaces) => {
                    snap.radio = Some(RadioActual::from_ifaces(&ifaces));
                    if !ignored {
                        snap.fix_plan = super::actions::fix_plan(&snap.target, &ifaces);
                    }
                }
                Err(e) => snap.error = Some(redact(&format!("radio state: {e}"))),
            }
            if node.is_primary {
                match client.hostap_mlo().await {
                    Ok(v) => {
                        snap.mlo = v;
                        mlo_read = true;
                    }
                    Err(e) => tracing::debug!(node = %node.ip, "MLO state unavailable: {e}"),
                }
            }
        }
        Err(e) => {
            if e.downcast_ref::<BudgetExhausted>().is_some() {
                snap.error = Some(redact(&e.to_string()));
                return snap;
            }
            snap.error = Some(redact(&e.to_string()));
            let probe_target = if node.is_primary {
                cfg.proxy_host.clone().unwrap_or_else(|| node.ip.clone())
            } else {
                node.ip.clone()
            };
            snap.tcp80 = Some(tcp80(&probe_target).await);
        }
    }

    let ledger = manager.clients.ledger();
    if let Some((at, dur)) = ledger.last_login(&node.ip) {
        snap.last_login_at = Some(at);
        if now - at <= ChronoDuration::minutes(LOGIN_SAMPLE_MAX_AGE_MIN) {
            snap.last_login_s = Some(dur.as_secs_f64());
        }
    }
    snap.class = classify(snap.api_ok, snap.last_login_s, snap.tcp80);

    if !ignored {
        if let Some(radio) = &snap.radio {
            snap.drift = radio_drift(&snap.target, radio);
        }
        if !node.is_primary {
            snap.drift.extend(backhaul_drift(
                cfg.desired.require_wired_backhaul,
                snap.backhaul.as_deref(),
            ));
        } else {
            snap.drift.extend(mlo_drift(
                cfg.desired.mlo_off_on_primary,
                snap.mlo.as_deref(),
            ));
        }
        let link_known = if node.is_primary {
            mlo_read || !cfg.desired.mlo_off_on_primary
        } else {
            snap.backhaul.is_some() || !cfg.desired.require_wired_backhaul
        };
        snap.drift_complete = link_known
            && snap
                .radio
                .as_ref()
                .is_some_and(|radio| radio_known(&snap.target, radio));
    }
    snap
}

/// Poll the whole mesh once and publish the snapshot.
pub async fn poll_once(
    db: &SqlitePool,
    manager: &MeshManager,
    cfg: &MeshConfig,
) -> anyhow::Result<Option<MeshSnapshot>> {
    let ledger = manager.clients.ledger();
    ledger.set_limit(cfg.login_budget_per_day);
    if !cfg.can_poll() || !cfg.monitor_enabled {
        manager.set_snapshot(None);
        return Ok(None);
    }
    let now = Utc::now();
    let primary = manager
        .client_for(cfg, &cfg.primary_ip)
        .ok_or_else(|| anyhow::anyhow!("no router password configured"))?;

    // topo_graph needs no login.
    let mut refs = Vec::new();
    let (topology_ok, topology_error) = match primary.topo_graph().await {
        Ok(topo) => {
            let graph = topo.graph;
            refs.push(NodeRef {
                // Keep the configured address as the primary's key so it
                // matches the client registry (and the proxy setting).
                ip: cfg.primary_ip.clone(),
                mac: graph.as_ref().and_then(|g| non_empty(g.mac.clone())),
                name: graph.as_ref().and_then(|g| non_empty(g.name.clone())),
                is_primary: true,
                backhaul: None,
            });
            for leaf in graph.map(|g| g.leafs).unwrap_or_default() {
                let Some(ip) = non_empty(leaf.ip.clone()) else {
                    continue;
                };
                // Only satellites carry a backhaul link type; every other
                // leaf is a client device and never gets credentials.
                if ip == cfg.primary_ip || non_empty(leaf.link_type.clone()).is_none() {
                    continue;
                }
                refs.push(NodeRef {
                    ip,
                    mac: non_empty(leaf.mac),
                    name: non_empty(leaf.name),
                    is_primary: false,
                    backhaul: normalize_backhaul(leaf.link_type),
                });
            }
            (true, None)
        }
        Err(e) => {
            refs.push(NodeRef {
                ip: cfg.primary_ip.clone(),
                mac: None,
                name: None,
                is_primary: true,
                backhaul: None,
            });
            // Without the primary's topology there is no trusted list of
            // satellites: none is polled (and none gets credentials) until it
            // is readable again. Remembered addresses may have been reused.
            (false, Some(redact(&e.to_string())))
        }
    };
    let (refs, untrusted) = trusted_satellites(manager, cfg, refs).await;

    let max_gap = ChronoDuration::minutes(i64::from(cfg.poll_interval_minutes) * 3)
        .max(ChronoDuration::minutes(45));
    let mut nodes = Vec::with_capacity(refs.len());
    for r in &refs {
        let mut snap = observe(manager, cfg, r, now).await;
        snap.prev_class = store::previous_class(db, &r.ip, now, max_gap).await;
        store::insert_observation(db, now, &snap).await;
        nodes.push(snap);
    }

    let satellites_seen = refs.iter().filter(|r| !r.is_primary).count() as u32;
    let mut mesh_drift = Vec::new();
    if topology_ok && satellites_seen < cfg.desired.expected_satellites {
        mesh_drift.push(DriftItem {
            field: "satellites".into(),
            want: cfg.desired.expected_satellites.to_string(),
            got: satellites_seen.to_string(),
            fixable: false,
        });
    }

    let snapshot = MeshSnapshot {
        polled_at: now,
        primary_ip: cfg.primary_ip.clone(),
        topology_ok,
        topology_error,
        expected_satellites: cfg.desired.expected_satellites,
        satellites_seen,
        mesh_drift,
        nodes,
        untrusted,
    };

    raise_alerts(db, manager, &snapshot).await;
    ledger.refresh_usage().await;
    manager.set_snapshot(Some(snapshot.clone()));
    Ok(Some(snapshot))
}

/// Keep the primary and only those satellites bound to this mesh.
///
/// The primary (configured, credentialed) is the trust anchor: its topology
/// names each satellite by IP. The expected MAC comes from topology or an
/// operator pin. A satellite gets credentials only when the device answering
/// on that IP right now has that MAC, so a
/// stale entry, a reassigned address or another router of the same model is
/// skipped. The unauthenticated `init_info` request refreshes the neighbour
/// entry before the lookup; nothing secret is sent to an unverified address.
async fn trusted_satellites(
    manager: &MeshManager,
    cfg: &MeshConfig,
    refs: Vec<NodeRef>,
) -> (Vec<NodeRef>, Vec<UntrustedNode>) {
    let mut trusted = Vec::new();
    let mut untrusted = Vec::new();
    for mut r in refs {
        if r.is_primary {
            trusted.push(r);
            continue;
        }
        let reason = match expected_satellite_mac(cfg, &r) {
            Err(reason) => Some(reason.to_string()),
            Ok(expected) => {
                if let Some(client) = manager.client_for(cfg, &r.ip) {
                    // No credentials: only makes the node answer (ARP entry).
                    let _ = client.init_info_no_auth().await;
                }
                match manager.mac_lookup.mac_of(&r.ip) {
                    None => Some("MAC address of this IP is unknown".to_string()),
                    Some(actual) if actual != expected => {
                        Some(format!("answers with MAC {actual}, expected {expected}"))
                    }
                    Some(_) => {
                        r.mac = Some(expected);
                        None
                    }
                }
            }
        };
        match reason {
            None => trusted.push(r),
            Some(reason) => {
                tracing::warn!(node = %r.ip, "{reason}; not polled, no credentials sent");
                untrusted.push(UntrustedNode { ip: r.ip, reason });
            }
        }
    }
    (trusted, untrusted)
}

/// A pin fills in missing firmware data. A conflicting identity refuses polling.
fn expected_satellite_mac(cfg: &MeshConfig, node: &NodeRef) -> Result<String, &'static str> {
    let reported = node.mac.as_deref().and_then(super::normalize_mac);
    let Some(pin) = cfg.satellite_macs.get(&node.ip) else {
        return reported.ok_or("topology entry has no MAC address and no pin is configured");
    };
    let pin = super::normalize_mac(pin).ok_or("configured MAC pin is invalid")?;
    if reported.is_some_and(|mac| mac != pin) {
        return Err("topology MAC does not match the configured pin");
    }
    Ok(pin)
}

// ── Alerts ──────────────────────────────────────────────────

/// Edge-triggered alert state: a condition must hold `confirm` polls in a row
/// before it alerts once; its end produces one "resolved" alert.
#[derive(Debug, Default)]
pub struct AlertTracker {
    streak: HashMap<String, u32>,
    alerted: HashMap<String, bool>,
}

/// What one poll says about a condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    Problem,
    /// Checked, and there is no problem.
    Fine,
    /// Not checked (node silent, ignored, value missing). Never an end.
    Unknown,
}

impl Seen {
    fn new(problem: bool, checked: bool) -> Self {
        match (problem, checked) {
            (true, _) => Self::Problem,
            (false, true) => Self::Fine,
            (false, false) => Self::Unknown,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Edge {
    Fire,
    Resolve,
    None,
}

impl AlertTracker {
    pub fn update(&mut self, key: &str, seen: Seen, confirm: u32) -> Edge {
        if seen == Seen::Problem {
            let n = self.streak.entry(key.to_string()).or_default();
            *n += 1;
            let alerted = self.alerted.entry(key.to_string()).or_default();
            if *n >= confirm && !*alerted {
                *alerted = true;
                return Edge::Fire;
            }
            Edge::None
        } else {
            self.streak.remove(key);
            if seen == Seen::Fine && self.alerted.remove(key).unwrap_or(false) {
                Edge::Resolve
            } else {
                Edge::None
            }
        }
    }
}

fn node_label(n: &NodeSnapshot) -> String {
    match &n.name {
        Some(name) => format!("{name} ({})", n.ip),
        None => n.ip.clone(),
    }
}

fn drift_text(drift: &[DriftItem]) -> String {
    drift
        .iter()
        .map(|d| format!("{} {} (want {})", d.field, d.got, d.want))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Name of a node in a problem key. A satellite is its MAC address (the
/// identity check gives every polled one), because addresses move between
/// nodes; the primary is the configured address.
fn node_identity(n: &NodeSnapshot) -> String {
    match &n.mac {
        Some(mac) if !n.is_primary => mac.clone(),
        _ => n.ip.clone(),
    }
}

/// A change to write after one poll.
enum Change {
    Fire {
        problem: String,
        kind: &'static str,
        severity: &'static str,
        message: String,
        details: serde_json::Value,
    },
    /// The poll checked `problem` and it is not there. Alerts written before
    /// a restart end here too, so this does not depend on the tracker.
    Fine {
        problem: String,
        kind: &'static str,
        /// Text of the INFO alert that reports the end, if there is one.
        message: Option<String>,
        details: serde_json::Value,
        /// This process wrote the alert of the problem.
        resolved: bool,
    },
}

async fn raise_alerts(db: &SqlitePool, manager: &MeshManager, snap: &MeshSnapshot) {
    let ledger = manager.clients.ledger();
    let mut pending = Vec::new();
    {
        let mut tracker = manager.alerts.lock().unwrap_or_else(|e| e.into_inner());
        // `fire` and `fine` give the severity and texts for the two outcomes.
        let mut check = |problem: String,
                         kind: &'static str,
                         seen: Seen,
                         confirm: u32,
                         fire: (&'static str, String, serde_json::Value),
                         fine: (Option<String>, serde_json::Value)| {
            let edge = tracker.update(&problem, seen, confirm);
            if edge == Edge::Fire {
                let (severity, message, details) = fire;
                pending.push(Change::Fire {
                    problem,
                    kind,
                    severity,
                    message,
                    details,
                });
            } else if seen == Seen::Fine {
                let (message, details) = fine;
                pending.push(Change::Fine {
                    problem,
                    kind,
                    message,
                    details,
                    resolved: edge == Edge::Resolve,
                });
            }
        };
        for n in &snap.nodes {
            let label = node_label(n);
            let id = node_identity(n);
            // Drift must persist for two polls (radio settings flap during a
            // Wi-Fi restart).
            check(
                format!("mesh_drift:{id}"),
                "mesh_drift",
                Seen::new(!n.drift.is_empty(), n.drift_complete),
                2,
                (
                    "WARNING",
                    format!("Mesh node {label} drifted: {}", drift_text(&n.drift)),
                    json!({"node_ip": n.ip, "drift": n.drift}),
                ),
                (
                    Some(format!("Mesh node {label} is back in the desired state")),
                    json!({"node_ip": n.ip}),
                ),
            );
            // Only an answer with a recent fast login shows a healthy node.
            let healthy = n.class == NodeClass::Ok && n.last_login_s.is_some();
            check(
                format!("mesh_node_degraded:{id}"),
                "mesh_node_degraded",
                Seen::new(degraded_twice(n.class, n.prev_class), healthy),
                1,
                (
                    if n.class == NodeClass::Dead {
                        "CRITICAL"
                    } else {
                        "WARNING"
                    },
                    format!(
                        "Mesh node {label} degraded two polls in a row ({}){}",
                        n.class.as_str(),
                        n.last_login_s
                            .map(|s| format!(", login {s:.1} s"))
                            .unwrap_or_default()
                    ),
                    json!({"node_ip": n.ip, "class": n.class, "prev_class": n.prev_class}),
                ),
                (
                    Some(format!("Mesh node {label} recovered")),
                    json!({"node_ip": n.ip}),
                ),
            );
            // The budget is per address and day.
            check(
                format!("mesh_login_budget:{}", n.ip),
                "mesh_login_budget",
                Seen::new(ledger.usage(&n.ip).refused > 0, n.api_ok),
                1,
                (
                    "CRITICAL",
                    format!(
                        "MiWiFi login budget reached for {label}. New logins resume as budget becomes available."
                    ),
                    json!({"node_ip": n.ip, "limit": ledger.limit()}),
                ),
                (None, json!({})),
            );
        }
        // An unreadable topology cannot confirm that missing nodes returned.
        let missing_or_unverified = !snap.mesh_drift.is_empty() || !snap.untrusted.is_empty();
        check(
            format!("mesh_satellites:{}", snap.primary_ip),
            "mesh_drift",
            Seen::new(snap.topology_ok && missing_or_unverified, snap.topology_ok),
            2,
            (
                "CRITICAL",
                format!(
                    "Xiaomi mesh has {} verified satellites ({} expected, {} unverified)",
                    snap.satellites_seen,
                    snap.expected_satellites,
                    snap.untrusted.len()
                ),
                json!({"drift": snap.mesh_drift, "untrusted_nodes": snap.untrusted}),
            ),
            (
                Some("All expected Xiaomi mesh satellites are verified".to_string()),
                json!({}),
            ),
        );
    }
    for change in pending {
        match change {
            Change::Fire {
                problem,
                kind,
                severity,
                message,
                details,
            } => {
                tracing::warn!(kind, severity, "{message}");
                store::insert_problem(db, Some(&problem), kind, severity, &message, details).await;
            }
            Change::Fine {
                problem,
                kind,
                message,
                details,
                resolved,
            } => {
                let ended = store::end_problem(db, &problem).await;
                if let Some(message) = message.filter(|_| ended || resolved) {
                    tracing::info!(kind, "{message}");
                    store::insert_alert(db, kind, "INFO", &message, details).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_confirms_then_alerts_once_and_resolves_once() {
        let mut t = AlertTracker::default();
        assert_eq!(t.update("k", Seen::Problem, 2), Edge::None);
        assert_eq!(t.update("k", Seen::Problem, 2), Edge::Fire);
        assert_eq!(t.update("k", Seen::Problem, 2), Edge::None);
        assert_eq!(t.update("k", Seen::Fine, 2), Edge::Resolve);
        assert_eq!(t.update("k", Seen::Fine, 2), Edge::None);
        // A poll that could not look is not an end.
        assert_eq!(t.update("k", Seen::Problem, 1), Edge::Fire);
        assert_eq!(t.update("k", Seen::Unknown, 1), Edge::None);
        assert_eq!(t.update("k", Seen::Problem, 1), Edge::None);
        assert_eq!(t.update("k", Seen::Fine, 1), Edge::Resolve);
        // A single blip does not alert and does not resolve anything.
        assert_eq!(t.update("k", Seen::Problem, 2), Edge::None);
        assert_eq!(t.update("k", Seen::Fine, 2), Edge::None);
    }
}
