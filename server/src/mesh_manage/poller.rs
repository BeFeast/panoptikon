//! Periodic read-only poll of every mesh node: health class, radio state,
//! drift, alerts.
//!
//! Credentials go only to the configured primary and to satellites that
//! prove to be mesh routers (see [`trusted_satellites`]).

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::json;
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::desired::{backhaul_drift, mlo_drift, radio_drift, DriftItem, RadioActual};
use super::guards::{classify, degraded_twice, NodeClass};
use super::{redact, store, MeshConfig, MeshManager, MeshSnapshot, NodeSnapshot, UntrustedNode};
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
    /// Hardware model the topology reports for this node.
    hardware: Option<String>,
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
        mlo: None,
        drift: Vec::new(),
        ignored,
        last_login_s: None,
        last_login_at: None,
        error: None,
    };
    let Some(client) = manager.client_for(cfg, &node.ip) else {
        snap.error = Some("no router password configured".into());
        return snap;
    };

    let started = Instant::now();
    match client.system_status().await {
        Ok(st) => {
            snap.api_ok = true;
            snap.status_ms = Some(started.elapsed().as_millis() as u64);
            snap.uptime_s = st.uptime.as_deref().and_then(|u| u.trim().parse().ok());
            match client.wifi_radios().await {
                Ok(ifaces) => snap.radio = Some(RadioActual::from_ifaces(&ifaces)),
                Err(e) => snap.error = Some(redact(&format!("radio state: {e}"))),
            }
            if node.is_primary {
                match client.hostap_mlo().await {
                    Ok(v) => snap.mlo = v,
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
                hardware: graph.as_ref().and_then(|g| non_empty(g.hardware.clone())),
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
                    hardware: non_empty(leaf.hardware),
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
                hardware: None,
            });
            // Keep checking the satellites seen recently (they still have to
            // pass the identity check below).
            for (ip, mac, name) in store::recent_satellites(db, &cfg.primary_ip).await {
                refs.push(NodeRef {
                    ip,
                    mac,
                    name,
                    is_primary: false,
                    backhaul: None,
                    hardware: None,
                });
            }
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

/// Keep the primary and only those satellites that prove to be routers of
/// this mesh before any credential is sent to them: the unauthenticated
/// `xqsystem/init_info` of the satellite must report the same hardware model
/// as the primary's (and as the topology says, when it says). An ordinary,
/// stale or reassigned address does not answer that way and is skipped.
async fn trusted_satellites(
    manager: &MeshManager,
    cfg: &MeshConfig,
    refs: Vec<NodeRef>,
) -> (Vec<NodeRef>, Vec<UntrustedNode>) {
    let mut trusted = Vec::new();
    let mut untrusted = Vec::new();
    let hardware_of = |ip: &str| {
        let client = manager.client_for(cfg, ip);
        async move {
            let info = client?.init_info_no_auth().await.ok()?;
            non_empty(info.hardware)
        }
    };
    let primary_hw = hardware_of(&cfg.primary_ip).await;
    for r in refs {
        if r.is_primary {
            trusted.push(r);
            continue;
        }
        let reason = match (&primary_hw, hardware_of(&r.ip).await) {
            (None, _) => Some("primary did not report its hardware model".to_string()),
            (Some(_), None) => Some("does not identify as a mesh router".to_string()),
            (Some(p), Some(h)) if &h != p => {
                Some(format!("hardware {h} differs from the primary ({p})"))
            }
            (Some(_), Some(h)) if r.hardware.as_ref().is_some_and(|t| t != &h) => {
                Some(format!("hardware {h} differs from the topology entry"))
            }
            _ => None,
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

// ── Alerts ──────────────────────────────────────────────────

/// Edge-triggered alert state: a condition must hold `confirm` polls in a row
/// before it alerts once; its end produces one "resolved" alert.
#[derive(Debug, Default)]
pub struct AlertTracker {
    streak: HashMap<String, u32>,
    alerted: HashMap<String, bool>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Edge {
    Fire,
    Resolve,
    None,
}

impl AlertTracker {
    pub fn update(&mut self, key: &str, active: bool, confirm: u32) -> Edge {
        if active {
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
            if self.alerted.remove(key).unwrap_or(false) {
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

async fn raise_alerts(db: &SqlitePool, manager: &MeshManager, snap: &MeshSnapshot) {
    let ledger = manager.clients.ledger();
    let mut pending: Vec<(&'static str, &'static str, String, serde_json::Value)> = Vec::new();
    {
        let mut tracker = manager.alerts.lock().unwrap_or_else(|e| e.into_inner());
        for n in &snap.nodes {
            let label = node_label(n);
            // Drift must persist for two polls (radio settings flap during a
            // Wi-Fi restart).
            match tracker.update(&format!("drift:{}", n.ip), !n.drift.is_empty(), 2) {
                Edge::Fire => pending.push((
                    "mesh_drift",
                    "WARNING",
                    format!("Mesh node {label} drifted: {}", drift_text(&n.drift)),
                    json!({"node_ip": n.ip, "drift": n.drift}),
                )),
                Edge::Resolve => pending.push((
                    "mesh_drift",
                    "INFO",
                    format!("Mesh node {label} is back in the desired state"),
                    json!({"node_ip": n.ip}),
                )),
                Edge::None => {}
            }
            let degraded = degraded_twice(n.class, n.prev_class);
            match tracker.update(&format!("degraded:{}", n.ip), degraded, 1) {
                Edge::Fire => pending.push((
                    "mesh_node_degraded",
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
                )),
                Edge::Resolve => pending.push((
                    "mesh_node_degraded",
                    "INFO",
                    format!("Mesh node {label} recovered"),
                    json!({"node_ip": n.ip}),
                )),
                Edge::None => {}
            }
            let refused = ledger.usage(&n.ip).refused > 0;
            if tracker.update(&format!("budget:{}", n.ip), refused, 1) == Edge::Fire {
                pending.push((
                    "mesh_login_budget",
                    "CRITICAL",
                    format!(
                        "Daily MiWiFi login budget used up for {label} ({} logins); \
                         further logins refused until 00:00 UTC",
                        ledger.limit()
                    ),
                    json!({"node_ip": n.ip, "limit": ledger.limit()}),
                ));
            }
        }
        match tracker.update("satellites", !snap.mesh_drift.is_empty(), 2) {
            Edge::Fire => pending.push((
                "mesh_drift",
                "CRITICAL",
                format!(
                    "Mesh topology shows {} of {} satellites",
                    snap.satellites_seen, snap.expected_satellites
                ),
                json!({"drift": snap.mesh_drift}),
            )),
            Edge::Resolve => pending.push((
                "mesh_drift",
                "INFO",
                "All mesh satellites are back in the topology".to_string(),
                json!({}),
            )),
            Edge::None => {}
        }
    }
    for (kind, severity, message, details) in pending {
        tracing::warn!(kind, severity, "{message}");
        store::insert_alert(db, kind, severity, &message, details).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_confirms_then_alerts_once_and_resolves_once() {
        let mut t = AlertTracker::default();
        assert_eq!(t.update("k", true, 2), Edge::None);
        assert_eq!(t.update("k", true, 2), Edge::Fire);
        assert_eq!(t.update("k", true, 2), Edge::None);
        assert_eq!(t.update("k", false, 2), Edge::Resolve);
        assert_eq!(t.update("k", false, 2), Edge::None);
        // A single blip does not alert and does not resolve anything.
        assert_eq!(t.update("k", true, 2), Edge::None);
        assert_eq!(t.update("k", false, 2), Edge::None);
    }
}
