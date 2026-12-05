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

use super::desired::{backhaul_drift, mlo_drift, radio_drift, DriftItem, RadioActual};
use super::health::{classify, degraded_twice, NodeClass};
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
            tokio::time::sleep(wait).await;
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
        // An unreadable topology cannot confirm that missing nodes returned.
        let edge = if snap.topology_ok {
            let missing_or_unverified = !snap.mesh_drift.is_empty() || !snap.untrusted.is_empty();
            tracker.update("satellites", missing_or_unverified, 2)
        } else {
            tracker.streak.remove("satellites");
            Edge::None
        };
        match edge {
            Edge::Fire => pending.push((
                "mesh_drift",
                "CRITICAL",
                format!(
                    "Xiaomi mesh has {} verified satellites ({} expected, {} unverified)",
                    snap.satellites_seen,
                    snap.expected_satellites,
                    snap.untrusted.len()
                ),
                json!({"drift": snap.mesh_drift, "untrusted_nodes": snap.untrusted}),
            )),
            Edge::Resolve => pending.push((
                "mesh_drift",
                "INFO",
                "All expected Xiaomi mesh satellites are verified".to_string(),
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

#[cfg(test)]
mod mesh_tests {
    //! Poll-level tests against in-process MiWiFi mocks.

    use super::*;
    use crate::mesh_manage::{KEY_DESIRED_STATE, KEY_LOGIN_BUDGET};
    use crate::xiaomi::client::XiaomiClients;
    use crate::xiaomi::mock::MockMiwifi;
    use sqlx::sqlite::SqlitePoolOptions;

    /// MAC table for mocks (they all live on 127.0.0.1 with their own port).
    #[derive(Clone, Default)]
    struct FakeMacs(Arc<std::sync::Mutex<std::collections::HashMap<String, String>>>);

    impl FakeMacs {
        fn set(&self, ip: &str, mac: &str) {
            self.0
                .lock()
                .unwrap()
                .insert(ip.to_string(), mac.to_string());
        }
    }

    impl crate::mesh_manage::MacLookup for FakeMacs {
        fn mac_of(&self, ip: &str) -> Option<String> {
            self.0.lock().unwrap().get(ip).cloned()
        }
    }

    struct Mesh {
        db: SqlitePool,
        db_path: std::path::PathBuf,
        manager: Arc<MeshManager>,
        primary: MockMiwifi,
        sat_a: MockMiwifi,
        sat_b: MockMiwifi,
    }

    impl Drop for Mesh {
        fn drop(&mut self) {
            for suffix in ["", "-wal", "-shm"] {
                let mut p = self.db_path.clone().into_os_string();
                p.push(suffix);
                let _ = std::fs::remove_file(p);
            }
        }
    }

    async fn set(db: &SqlitePool, key: &str, value: &str) {
        sqlx::query(
            "INSERT INTO settings (key, value) VALUES (?, ?) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(key)
        .bind(value)
        .execute(db)
        .await
        .unwrap();
    }

    async fn test_db() -> (SqlitePool, std::path::PathBuf) {
        let db_path =
            std::env::temp_dir().join(format!("panoptikon-mesh-test-{}.db", uuid::Uuid::new_v4()));
        // Each fixture owns its database. Reuse one SQLite worker and allow
        // extra time for opening and checking the connection on busy CI hosts.
        let pool_options = SqlitePoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(120));
        let db = crate::db::init_with_pool_options(db_path.to_str().unwrap(), pool_options)
            .await
            .expect("initialize mesh test database");
        (db, db_path)
    }

    async fn mesh() -> Mesh {
        let (db, db_path) = test_db().await;
        let primary = MockMiwifi::start().await;
        let sat_a = MockMiwifi::start().await;
        let sat_b = MockMiwifi::start().await;
        primary.set_topology(serde_json::json!({
            "ip": primary.addr, "mac": "02:00:00:00:00:01", "name": "Primary",
            "leafs": [
                {"ip": sat_a.addr, "mac": "02:00:00:00:00:02", "name": "Sat A", "link_type": "wired"},
                {"ip": sat_b.addr, "mac": "02:00:00:00:00:03", "name": "Sat B", "link_type": "wired"}
            ]
        }));
        set(&db, "xiaomi_mesh_enabled", "1").await;
        set(&db, "xiaomi_mesh_ip", &primary.addr).await;
        set(&db, "xiaomi_mesh_password", "pw").await;
        let desired = crate::mesh_manage::desired::DesiredState {
            expected_satellites: 2,
            ..Default::default()
        };
        set(
            &db,
            KEY_DESIRED_STATE,
            &serde_json::to_string(&desired).unwrap(),
        )
        .await;
        let macs = FakeMacs::default();
        macs.set(&sat_a.addr, "02:00:00:00:00:02");
        macs.set(&sat_b.addr, "02:00:00:00:00:03");
        let manager = Arc::new(
            MeshManager::new(Arc::new(XiaomiClients::new()))
                .with_mac_lookup(Arc::new(macs.clone())),
        );
        crate::mesh_manage::init(&db, &manager).await;
        Mesh {
            db,
            db_path,
            manager,
            primary,
            sat_a,
            sat_b,
        }
    }

    async fn poll(m: &Mesh) -> crate::mesh_manage::MeshSnapshot {
        let cfg = MeshConfig::load(&m.db).await;
        poll_once(&m.db, &m.manager, &cfg)
            .await
            .unwrap()
            .expect("snapshot")
    }

    #[tokio::test]
    async fn poll_reports_drift_only_where_it_is() {
        let m = mesh().await;
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        m.primary.set_mlo("1");
        let snap = poll(&m).await;

        assert!(snap.topology_ok);
        assert_eq!(snap.satellites_seen, 2);
        assert!(snap.mesh_drift.is_empty());
        let a = snap.node(&m.sat_a.addr).unwrap();
        assert!(a.drift.is_empty());
        assert_eq!(a.class, NodeClass::Ok);
        assert_eq!(a.backhaul.as_deref(), Some("wired"));
        let b = snap.node(&m.sat_b.addr).unwrap();
        assert_eq!(b.drift.len(), 1);
        assert_eq!(b.drift[0].field, "band5_bandwidth");
        let p = snap.node(&m.primary.addr).unwrap();
        assert!(p.is_primary);
        assert_eq!(p.drift[0].field, "mlo");
        // One login per node, however many endpoints were read.
        assert_eq!(m.primary.logins(), 1);
        assert_eq!(m.sat_a.logins(), 1);
        assert_eq!(m.sat_b.logins(), 1);
    }

    #[tokio::test]
    async fn exhausted_budget_stops_logins_and_marks_node_unknown() {
        let m = mesh().await;
        set(&m.db, KEY_LOGIN_BUDGET, "10").await;
        let ledger = m.manager.clients.ledger();
        ledger.set_limit(10);
        ledger.consume_for_test(&m.sat_a.addr, 10).await;
        let snap = poll(&m).await;
        let a = snap.node(&m.sat_a.addr).unwrap();
        assert_eq!(a.class, NodeClass::Unknown);
        assert!(a.error.as_deref().unwrap_or("").contains("budget"));
        assert_eq!(m.sat_a.login_attempts(), 0, "no login past the budget");
        assert_eq!(m.sat_b.logins(), 1);

        // Refusals are persisted and alerted.
        let refused: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM mesh_login_events WHERE outcome = 'refused' AND node_ip = ?",
        )
        .bind(&m.sat_a.addr)
        .fetch_one(&m.db)
        .await
        .unwrap();
        assert!(refused >= 1);
        let alerts: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM alerts WHERE type = 'mesh_login_budget'")
                .fetch_one(&m.db)
                .await
                .unwrap();
        assert_eq!(alerts, 1);
    }

    #[tokio::test]
    async fn persisted_login_events_survive_a_restart() {
        let m = mesh().await;
        poll(&m).await;
        let fresh = crate::xiaomi::ledger::LoginLedger::new(60);
        fresh.attach_store(m.db.clone()).await;
        assert_eq!(fresh.usage(&m.sat_a.addr).attempts, 1);
    }

    #[tokio::test]
    async fn drift_alert_needs_two_polls() {
        let m = mesh().await;
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        poll(&m).await;
        let count = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM alerts WHERE type = 'mesh_drift'")
                .fetch_one(&m.db)
                .await
                .unwrap()
        };
        assert_eq!(count().await, 0);
        poll(&m).await;
        assert_eq!(count().await, 1);
        poll(&m).await;
        assert_eq!(count().await, 1, "alert once per episode");
    }

    /// r1 #2: the configured limit applies before any caller logs in.
    #[tokio::test]
    async fn init_applies_configured_limit_before_any_login() {
        let (db, db_path) = test_db().await;
        set(&db, KEY_LOGIN_BUDGET, "12").await;
        let manager = MeshManager::new(Arc::new(XiaomiClients::new()));
        crate::mesh_manage::init(&db, &manager).await;
        let ledger = manager.clients.ledger();
        assert_eq!(ledger.limit(), 12);
        assert!(ledger.has_store());
        drop(db);
        for suffix in ["", "-wal", "-shm"] {
            let mut p = db_path.clone().into_os_string();
            p.push(suffix);
            let _ = std::fs::remove_file(p);
        }
    }

    /// r1 #3: credentials only go to nodes that prove to be mesh routers.
    #[tokio::test]
    async fn no_credentials_for_unverified_topology_entries() {
        let m = mesh().await;
        let impostor = MockMiwifi::start().await; // claims to be a satellite
        impostor.set_hardware(Some("OTHER"));
        let client_dev = MockMiwifi::start().await; // ordinary client leaf
        m.primary.set_topology(serde_json::json!({
            "ip": m.primary.addr, "hardware": "RD15",
            "leafs": [
                {"ip": m.sat_a.addr, "mac": "02:00:00:00:00:02", "link_type": "wired", "hardware": "RD15"},
                {"ip": m.sat_b.addr, "mac": "02:00:00:00:00:03", "link_type": "wired"},
                {"ip": impostor.addr, "link_type": "wired"},
                {"ip": client_dev.addr, "name": "Laptop", "onlines": 1}
            ]
        }));
        let snap = poll(&m).await;
        assert_eq!(impostor.login_attempts(), 0);
        assert_eq!(client_dev.login_attempts(), 0);
        assert!(snap.node(&impostor.addr).is_none());
        assert!(snap.node(&client_dev.addr).is_none());
        assert!(snap.untrusted.iter().any(|u| u.ip == impostor.addr));
        assert_eq!(snap.satellites_seen, 2);
        assert_eq!(m.sat_a.logins(), 1);
    }

    /// r1 #4: string and numeric `onlines` on leafs both parse.
    #[tokio::test]
    async fn poll_accepts_string_online_counts() {
        let m = mesh().await;
        m.primary.set_topology(serde_json::json!({
            "ip": m.primary.addr, "onlines": "8",
            "leafs": [
                {"ip": m.sat_a.addr, "mac": "02:00:00:00:00:02", "link_type": "wired", "onlines": "5"},
                {"ip": m.sat_b.addr, "mac": "02:00:00:00:00:03", "link_type": "wired", "onlines": 3}
            ]
        }));
        let snap = poll(&m).await;
        assert!(snap.topology_ok, "{:?}", snap.topology_error);
        assert_eq!(snap.satellites_seen, 2);
        assert!(snap.node(&m.sat_a.addr).is_some());
    }

    /// r1 #10: router error text with a session token never reaches the
    /// API snapshot or the stored observation.
    #[tokio::test]
    async fn router_error_body_is_not_exposed() {
        let m = mesh().await;
        m.sat_a.fail_path_with_body(
            "misystem/status",
            "<html>error at /cgi-bin/luci/;stok=SECRETMARKER42/api/misystem/status</html>",
        );
        let snap = poll(&m).await;
        let err = snap.node(&m.sat_a.addr).unwrap().error.clone().unwrap();
        assert!(!err.contains("SECRETMARKER42"), "{err}");
        let stored: Vec<Option<String>> =
            sqlx::query_scalar("SELECT error FROM mesh_node_observations")
                .fetch_all(&m.db)
                .await
                .unwrap();
        assert!(stored
            .iter()
            .flatten()
            .all(|e| !e.contains("SECRETMARKER42")));
        let state_json = serde_json::to_string(&snap).unwrap();
        assert!(!state_json.contains("SECRETMARKER42"));
    }

    // ── Review r2 (read path), written before the fixes ─────

    #[tokio::test]
    async fn mesh_rd15_satellites_without_topology_macs_use_verified_pins() {
        let m = mesh().await;
        let client = MockMiwifi::start().await;
        m.primary.set_topology(json!({
            "ip": m.primary.addr, "hardware": "RD15", "mode": 2, "onlines": "5",
            "leafs": [
                {"ip": m.sat_a.addr, "hardware": "RD15", "mode": 3, "link_type": "wired", "onlines": 2},
                {"ip": m.sat_b.addr, "hardware": "RD15", "mode": 3, "link_type": "wired", "onlines": 3},
                {"ip": client.addr, "name": "Client"}
            ]
        }));
        for _ in 0..2 {
            let snap = poll(&m).await;
            assert_eq!(snap.satellites_seen, 0);
            assert_eq!(snap.untrusted.len(), 2);
        }
        assert_eq!(m.sat_a.login_attempts(), 0);
        assert_eq!(m.sat_b.login_attempts(), 0);
        let unverified_alerts: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM alerts WHERE type = 'mesh_drift' AND severity = 'CRITICAL'
             AND message LIKE '%2 unverified%'",
        )
        .fetch_one(&m.db)
        .await
        .unwrap();
        assert_eq!(unverified_alerts, 1);

        set(
            &m.db,
            crate::mesh_manage::KEY_SATELLITE_MACS,
            &json!({
                m.sat_a.addr.clone(): "02-00-00-00-00-02",
                m.sat_b.addr.clone(): "02:00:00:00:00:03",
                client.addr.clone(): "02:00:00:00:00:04"
            })
            .to_string(),
        )
        .await;

        let snap = poll(&m).await;
        assert_eq!(snap.satellites_seen, 2);
        assert!(snap.untrusted.is_empty());
        for satellite in [&m.sat_a, &m.sat_b] {
            let node = snap.node(&satellite.addr).unwrap();
            assert!(node.api_ok);
            assert_eq!(node.backhaul.as_deref(), Some("wired"));
            let recorded: String =
                sqlx::query_scalar("SELECT node_mac FROM mesh_node_observations WHERE node_ip = ?")
                    .bind(&satellite.addr)
                    .fetch_one(&m.db)
                    .await
                    .unwrap();
            assert_eq!(node.mac.as_deref(), Some(recorded.as_str()));
        }
        assert_eq!(client.login_attempts(), 0);
    }

    #[tokio::test]
    async fn mesh_unverified_satellites_do_not_get_credentials_and_raise_an_alert() {
        let m = mesh().await;
        m.primary.set_topology(json!({
            "ip": m.primary.addr,
            "leafs": [
                {"ip": m.sat_a.addr, "link_type": "wired"},
                {"ip": m.sat_b.addr, "link_type": "wired", "mac": "02:00:00:00:00:03"}
            ]
        }));
        set(&m.db, KEY_DESIRED_STATE, r#"{"expected_satellites":0}"#).await;
        set(
            &m.db,
            crate::mesh_manage::KEY_SATELLITE_MACS,
            &json!({
                m.sat_a.addr.clone(): "02:00:00:00:00:99",
                m.sat_b.addr.clone(): "02:00:00:00:00:98"
            })
            .to_string(),
        )
        .await;
        for _ in 0..3 {
            let snap = poll(&m).await;
            assert!(snap.topology_ok);
            assert_eq!(snap.satellites_seen, 0);
            assert_eq!(snap.untrusted.len(), 2);
        }
        assert_eq!(m.sat_a.login_attempts(), 0);
        assert_eq!(m.sat_b.login_attempts(), 0);
        let messages: Vec<String> = sqlx::query_scalar(
            "SELECT message FROM alerts WHERE type = 'mesh_drift' AND severity = 'CRITICAL'",
        )
        .fetch_all(&m.db)
        .await
        .unwrap();
        assert_eq!(messages.len(), 1);
        assert!(messages[0].contains("2 unverified"));
    }

    /// A second manager on the same DB, as after a restart (empty tokens).
    fn restarted(macs: FakeMacs) -> Arc<MeshManager> {
        Arc::new(MeshManager::new(Arc::new(XiaomiClients::new())).with_mac_lookup(Arc::new(macs)))
    }

    /// r2 B3: when the topology is unreadable, satellites remembered from
    /// history are not sent credentials.
    #[tokio::test]
    async fn no_credentials_from_history_when_topology_fails() {
        let m = mesh().await;
        poll(&m).await;
        m.primary.clear_topology();
        let macs = FakeMacs::default();
        macs.set(&m.sat_a.addr, "02:00:00:00:00:02");
        macs.set(&m.sat_b.addr, "02:00:00:00:00:03");
        let after_restart = restarted(macs);
        crate::mesh_manage::init(&m.db, &after_restart).await;
        let before = m.sat_a.login_attempts();
        let cfg = MeshConfig::load(&m.db).await;
        poll_once(&m.db, &after_restart, &cfg).await.unwrap();
        assert_eq!(
            m.sat_a.login_attempts(),
            before,
            "no login to a remembered IP"
        );
    }

    /// r2 B3: a device of the same model now answering on a satellite's IP
    /// (different MAC than the topology entry) gets no credentials.
    #[tokio::test]
    async fn no_credentials_for_a_same_model_device_on_a_satellite_ip() {
        let m = mesh().await;
        let macs = FakeMacs::default();
        macs.set(&m.sat_a.addr, "02:00:00:00:00:99"); // not the topology's MAC
        macs.set(&m.sat_b.addr, "02:00:00:00:00:03");
        let manager = restarted(macs);
        crate::mesh_manage::init(&m.db, &manager).await;
        let cfg = MeshConfig::load(&m.db).await;
        let snap = poll_once(&m.db, &manager, &cfg)
            .await
            .unwrap()
            .expect("snapshot");
        assert_eq!(m.sat_a.login_attempts(), 0);
        assert!(snap.node(&m.sat_a.addr).is_none());
        assert!(snap.untrusted.iter().any(|u| u.ip == m.sat_a.addr));
        assert!(snap.node(&m.sat_b.addr).is_some());
    }
}
