//! Write actions: "Fix" (re-apply radio settings on drifted nodes) and the
//! guarded node reboot. Both run as background jobs, one at a time.

use chrono::Utc;
use serde_json::json;
use sqlx::SqlitePool;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::OwnedMutexGuard;

use super::desired::{
    needs_24g_fix, needs_5g_fix, radio_drift, RadioActual, IFACE_24G, IFACE_5G, WIFI_INDEX_24G,
    WIFI_INDEX_5G,
};
use super::guards::{
    check_fix, check_reboot, RebootContext, Refusal, FIX_LOGIN_RESERVE, MIN_UPTIME_S,
    VERIFY_LOGIN_S,
};
use super::{store, MeshConfig, MeshManager, RunningAction};
use crate::api::audit;
use crate::xiaomi::client::{SetWifiRequest, XiaomiClient};
use crate::xiaomi::types::WifiRadioIface;

/// Outcome of a request to start an action.
#[derive(Debug)]
pub enum StartError {
    Refused(Refusal),
    Internal(String),
}

impl From<Refusal> for StartError {
    fn from(r: Refusal) -> Self {
        Self::Refused(r)
    }
}

/// Holds the action lock and clears the "running" marker when dropped.
struct ActionGuard {
    manager: Arc<MeshManager>,
    _lock: OwnedMutexGuard<()>,
}

impl Drop for ActionGuard {
    fn drop(&mut self) {
        *self
            .manager
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }
}

fn acquire(manager: &Arc<MeshManager>, kind: &str, nodes: Vec<String>) -> Option<ActionGuard> {
    let lock = manager.action_lock.clone().try_lock_owned().ok()?;
    *manager.running.lock().unwrap_or_else(|e| e.into_inner()) = Some(RunningAction {
        kind: kind.to_string(),
        nodes,
        started_at: Utc::now(),
    });
    Some(ActionGuard {
        manager: manager.clone(),
        _lock: lock,
    })
}

// ── Fix ─────────────────────────────────────────────────────

/// Start "Fix" for every drifted node of the latest poll (or only `only`).
///
/// Returns the ids of the action rows (one per node touched). An empty list
/// means nothing needed fixing.
pub async fn start_fix(
    db: &SqlitePool,
    manager: &Arc<MeshManager>,
    only: Option<Vec<String>>,
) -> Result<Vec<i64>, StartError> {
    let cfg = MeshConfig::load(db).await;
    check_fix(
        Utc::now(),
        cfg.manage_enabled,
        manager.action_busy(),
        cfg.quiet_window,
    )?;
    let snapshot = manager.snapshot().ok_or(Refusal::NotObserved)?;
    let ledger = manager.clients.ledger();

    let targets: Vec<String> = snapshot
        .nodes
        .iter()
        .filter(|n| !n.ignored && n.api_ok)
        .filter(|n| needs_5g_fix(&n.drift) || needs_24g_fix(&n.drift))
        .filter(|n| only.as_ref().is_none_or(|o| o.contains(&n.ip)))
        .map(|n| n.ip.clone())
        .collect();
    if targets.is_empty() {
        return Ok(Vec::new());
    }

    let mut runnable = Vec::new();
    let mut ids = Vec::new();
    for ip in &targets {
        let remaining = ledger.remaining(ip);
        if remaining < FIX_LOGIN_RESERVE {
            let refusal = Refusal::LoginBudgetLow {
                remaining,
                needed: FIX_LOGIN_RESERVE,
            };
            let id = store::insert_action(db, "fix", ip, "refused", Some(&refusal.to_string()))
                .await
                .map_err(|e| StartError::Internal(e.to_string()))?;
            ids.push(id);
        } else {
            runnable.push(ip.clone());
        }
    }
    if runnable.is_empty() {
        return Ok(ids);
    }

    let guard = acquire(manager, "fix", runnable.clone()).ok_or(Refusal::ActionInProgress)?;
    let mut jobs = Vec::new();
    for ip in runnable {
        let id = store::insert_action(db, "fix", &ip, "running", None)
            .await
            .map_err(|e| StartError::Internal(e.to_string()))?;
        ids.push(id);
        jobs.push((id, ip));
    }

    let db = db.clone();
    let manager = manager.clone();
    tokio::spawn(async move {
        let _guard = guard;
        for (id, ip) in jobs {
            let result = match manager.client_for(&cfg, &ip) {
                Some(client) => fix_node(&manager, &cfg, &client, &ip).await,
                None => Err("no router password configured".to_string()),
            };
            let (state, note) = match &result {
                Ok(note) => ("ok", note.clone()),
                Err(e) => ("failed", e.clone()),
            };
            store::finish_action(&db, id, state, &note).await;
            let desc = format!("Mesh fix {ip}: {note}");
            if result.is_ok() {
                audit::log_success(&db, "mesh_fix", &desc, &[]).await;
            } else {
                audit::log_failure(&db, "mesh_fix", &desc, &[], &note).await;
                store::insert_alert(
                    &db,
                    "mesh_action",
                    "WARNING",
                    &format!("Mesh fix of {ip} failed: {note}"),
                    json!({"node_ip": ip, "action_id": id}),
                )
                .await;
            }
        }
        manager.request_poll();
    });
    Ok(ids)
}

fn iface<'a>(ifaces: &'a [WifiRadioIface], name: &str) -> Option<&'a WifiRadioIface> {
    ifaces.iter().find(|i| i.ifname.as_deref() == Some(name))
}

/// SSID/password/encryption to send back unchanged.
fn credentials(i: &WifiRadioIface, band: &str) -> Result<(String, String, String), String> {
    let ssid = i.ssid.clone().filter(|s| !s.is_empty());
    let pwd = i.password.clone().filter(|s| !s.is_empty());
    match (ssid, pwd) {
        (Some(s), Some(p)) => Ok((
            s,
            p,
            i.encryption.clone().unwrap_or_else(|| "psk2".to_string()),
        )),
        _ => Err(format!(
            "could not read the current SSID/password of {band}; not touching it"
        )),
    }
}

/// One `set_wifi` call to make. Holds the Wi-Fi password: no `Debug`.
struct BandPlan {
    label: String,
    wifi_index: u8,
    on: bool,
    ssid: String,
    password: String,
    encryption: String,
    channel: String,
    bandwidth: String,
    txpwr: String,
}

/// Re-apply the desired radio settings on one node, then read them back.
async fn fix_node(
    manager: &MeshManager,
    cfg: &MeshConfig,
    client: &XiaomiClient,
    ip: &str,
) -> Result<String, String> {
    let timing = manager.timing;
    let ifaces = client
        .wifi_radios()
        .await
        .map_err(|e| format!("reading radio state: {e}"))?;
    let target = cfg.desired.radio_for(ip);
    let drift = radio_drift(&target, &RadioActual::from_ifaces(&ifaces));
    if drift.is_empty() {
        return Ok("already in the desired state; nothing sent".to_string());
    }

    // Plan each band on its own: a band we cannot read must not stop the
    // fix of the other one.
    let mut plans: Vec<Result<BandPlan, String>> = Vec::new();
    if needs_5g_fix(&drift) {
        plans.push(
            iface(&ifaces, IFACE_5G)
                .ok_or_else(|| "5 GHz interface not found".to_string())
                .and_then(|w5| {
                    let (ssid, password, encryption) = credentials(w5, "5 GHz")?;
                    let (channel, bandwidth, txpwr) = if target.band5_on {
                        (
                            target.band5_channel.clone(),
                            target.band5_bandwidth.clone(),
                            target.band5_txpwr.clone(),
                        )
                    } else {
                        (
                            w5.channel.clone().unwrap_or_else(|| "0".into()),
                            w5.bandwidth.clone().unwrap_or_else(|| "0".into()),
                            w5.txpwr.clone().unwrap_or_else(|| "max".into()),
                        )
                    };
                    let label = if target.band5_on {
                        format!("5 GHz {bandwidth} MHz ch {channel} txpwr {txpwr}")
                    } else {
                        "5 GHz off".to_string()
                    };
                    Ok(BandPlan {
                        label,
                        wifi_index: WIFI_INDEX_5G,
                        on: target.band5_on,
                        ssid,
                        password,
                        encryption,
                        channel,
                        bandwidth,
                        txpwr,
                    })
                }),
        );
    }
    if needs_24g_fix(&drift) {
        plans.push(
            iface(&ifaces, IFACE_24G)
                .ok_or_else(|| "2.4 GHz interface not found".to_string())
                .and_then(|w2| {
                    let (ssid, password, encryption) = credentials(w2, "2.4 GHz")?;
                    Ok(BandPlan {
                        label: format!("2.4 GHz {}", if target.band24_on { "on" } else { "off" }),
                        wifi_index: WIFI_INDEX_24G,
                        on: target.band24_on,
                        ssid,
                        password,
                        encryption,
                        channel: w2.channel.clone().unwrap_or_else(|| "0".into()),
                        bandwidth: w2.bandwidth.clone().unwrap_or_else(|| "0".into()),
                        txpwr: w2.txpwr.clone().unwrap_or_else(|| "max".into()),
                    })
                }),
        );
    }

    let mut applied: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    for plan in plans {
        let plan = match plan {
            Ok(p) => p,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        if !applied.is_empty() {
            // The router restarts Wi-Fi after each set_wifi.
            tokio::time::sleep(timing.fix_band_gap).await;
        }
        let res = client
            .set_wifi(&SetWifiRequest {
                wifi_index: plan.wifi_index,
                on: plan.on,
                ssid: &plan.ssid,
                password: &plan.password,
                encryption: &plan.encryption,
                channel: &plan.channel,
                bandwidth: &plan.bandwidth,
                txpwr: &plan.txpwr,
            })
            .await;
        match res {
            Ok(()) => applied.push(plan.label),
            Err(e) => errors.push(format!("set_wifi {}: {e}", plan.label)),
        }
    }
    if applied.is_empty() {
        return Err(errors.join("; "));
    }

    // Read back; the Wi-Fi restart can make the first read fail.
    let mut last_err = String::new();
    for _ in 0..3 {
        tokio::time::sleep(timing.fix_settle).await;
        match client.wifi_radios().await {
            Ok(after) => {
                let left = radio_drift(&target, &RadioActual::from_ifaces(&after));
                if left.is_empty() {
                    return Ok(format!("applied {}", applied.join("; ")));
                }
                if !errors.is_empty() {
                    return Err(format!(
                        "applied {}; not applied: {}",
                        applied.join("; "),
                        errors.join("; ")
                    ));
                }
                last_err = format!(
                    "applied {} but still drifted: {}",
                    applied.join("; "),
                    left.iter()
                        .map(|d| format!("{}={} (want {})", d.field, d.got, d.want))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            Err(e) => last_err = format!("applied {}; read-back failed: {e}", applied.join("; ")),
        }
    }
    Err(last_err)
}

// ── Reboot ──────────────────────────────────────────────────

/// Evaluate the reboot guards for `ip` against the latest poll.
pub async fn reboot_guard(
    db: &SqlitePool,
    manager: &MeshManager,
    cfg: &MeshConfig,
    ip: &str,
    action_running: bool,
) -> Result<(), Refusal> {
    let snapshot = manager.snapshot();
    let node = snapshot.as_ref().and_then(|s| s.node(ip));
    let mut others_degraded: Vec<String> = snapshot
        .as_ref()
        .map(|s| {
            s.nodes
                .iter()
                .filter(|n| n.ip != ip && n.class.is_degraded())
                .map(|n| n.ip.clone())
                .collect()
        })
        .unwrap_or_default();
    // A satellite reboot while the topology is incomplete or unreadable
    // could hide the real problem; the primary is exempt (a sick primary is
    // the usual cause of "missing" satellites).
    if let (Some(s), Some(n)) = (&snapshot, node) {
        if !n.is_primary && (!s.topology_ok || !s.mesh_drift.is_empty()) {
            others_degraded.push("topology".to_string());
        }
    }
    let ctx = RebootContext {
        now: Utc::now(),
        management_enabled: cfg.manage_enabled,
        action_running,
        quiet: cfg.quiet_window,
        last_reboot_at: store::last_reboot_sent(db, ip).await,
        target_class: node.map(|n| n.class),
        target_prev_class: node.and_then(|n| n.prev_class),
        target_uptime_s: node.and_then(|n| n.uptime_s),
        others_degraded,
        login_budget_remaining: manager.clients.ledger().remaining(ip),
    };
    check_reboot(&ctx)
}

/// Start a guarded reboot of one node. Refusals are recorded too.
pub async fn start_reboot(
    db: &SqlitePool,
    manager: &Arc<MeshManager>,
    ip: &str,
) -> Result<i64, StartError> {
    let cfg = MeshConfig::load(db).await;
    // Check the guards first, so a refused reboot never holds the action
    // lock (and never blocks a concurrent Fix). Taking the lock afterwards
    // can still fail if another action started in between: refuse then.
    let check = reboot_guard(db, manager, &cfg, ip, manager.action_busy()).await;
    let guard = check.and_then(|()| {
        acquire(manager, "reboot", vec![ip.to_string()]).ok_or(Refusal::ActionInProgress)
    });
    let guard = match guard {
        Ok(g) => g,
        Err(refusal) => {
            let note = refusal.to_string();
            let _ = store::insert_action(db, "reboot", ip, "refused", Some(&note)).await;
            return Err(refusal.into());
        }
    };
    let id = store::insert_action(db, "reboot", ip, "running", None)
        .await
        .map_err(|e| StartError::Internal(e.to_string()))?;

    let db = db.clone();
    let manager = manager.clone();
    let ip = ip.to_string();
    tokio::spawn(async move {
        let _guard = guard;
        let (state, note) = match manager.client_for(&cfg, &ip) {
            Some(client) => reboot_job(&db, &manager, &client, &ip, id).await,
            None => ("failed", "no router password configured".to_string()),
        };
        store::finish_action(&db, id, state, &note).await;
        let desc = format!("Mesh reboot {ip}: {state} ({note})");
        let severity = match state {
            "ok" => {
                audit::log_success(&db, "mesh_reboot", &desc, &[]).await;
                "INFO"
            }
            "skipped" => {
                audit::log_success(&db, "mesh_reboot", &desc, &[]).await;
                "INFO"
            }
            _ => {
                audit::log_failure(&db, "mesh_reboot", &desc, &[], &note).await;
                "WARNING"
            }
        };
        store::insert_alert(
            &db,
            "mesh_action",
            severity,
            &format!("Mesh node {ip} reboot {state}: {note}"),
            json!({"node_ip": ip, "action_id": id}),
        )
        .await;
        manager.request_poll();
    });
    Ok(id)
}

fn parse_uptime(v: Option<&str>) -> Option<f64> {
    v.and_then(|u| u.trim().parse().ok())
}

const NO_API_REBOOT: &str = "API reboot impossible, power-cycle by hand";

/// Pre-check, reboot request, verification. Returns (state, note).
async fn reboot_job(
    db: &SqlitePool,
    manager: &MeshManager,
    client: &XiaomiClient,
    ip: &str,
    id: i64,
) -> (&'static str, String) {
    let timing = manager.timing;
    let ledger = manager.clients.ledger();

    // Pre-check also makes sure we hold a valid token, so the reboot request
    // itself cannot fail on login.
    let pre = match client.system_status().await {
        Ok(st) => st,
        Err(e) => {
            let note = format!("cannot log in before the reboot ({e}); {NO_API_REBOOT}");
            return ("failed", note);
        }
    };
    let pre_up = parse_uptime(pre.uptime.as_deref());
    if let Some(up) = pre_up {
        if up < MIN_UPTIME_S {
            return (
                "skipped",
                format!(
                    "node booted {} min ago; no reboot sent",
                    (up / 60.0).floor()
                ),
            );
        }
    }

    // Count the cooldown from now on even if the process dies mid-way.
    store::mark_reboot_sent(db, id).await;
    let sent_at = Utc::now();
    let sent = Instant::now();
    match client.reboot().await {
        Ok(v) => {
            let code = v.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
            if code != 0 {
                return ("failed", format!("reboot API answered code {code}"));
            }
        }
        // The router may drop the connection while going down: verify anyway.
        Err(e) => tracing::info!(node = %ip, "reboot response lost ({e}); verifying"),
    }
    client.invalidate_session().await;

    tokio::time::sleep(timing.reboot_first_check).await;
    let mut last = "no answer yet".to_string();
    while sent.elapsed() < timing.reboot_deadline {
        match client.system_status().await {
            Ok(st) => {
                let up = parse_uptime(st.uptime.as_deref());
                let login = ledger
                    .last_login(ip)
                    .filter(|(at, _)| *at >= sent_at)
                    .map(|(_, d)| d.as_secs_f64());
                last = format!(
                    "login {}, uptime {}",
                    login.map_or("n/a".into(), |s| format!("{s:.2} s")),
                    up.map_or("n/a".into(), |u| format!("{u:.0} s"))
                );
                if login.is_some_and(|s| s < VERIFY_LOGIN_S) {
                    // Rebooted: uptime is below the time since the request, or at
                    // least went down compared to the pre-check.
                    let since = sent.elapsed().as_secs_f64();
                    let reset =
                        up.is_some_and(|u| u < since + 60.0 || pre_up.is_some_and(|p| u < p));
                    return if reset {
                        (
                            "ok",
                            format!("back after {} s ({last})", sent.elapsed().as_secs()),
                        )
                    } else {
                        (
                            "failed",
                            format!("node answers ({last}) but uptime did not reset; reboot not confirmed"),
                        )
                    };
                }
            }
            Err(e) => last = e.to_string(),
        }
        tokio::time::sleep(timing.reboot_step).await;
    }
    (
        "failed",
        format!(
            "node did not recover within {} min (last: {last}); power-cycle by hand",
            timing.reboot_deadline.as_secs() / 60
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh_manage::guards::NodeClass;
    use crate::mesh_manage::{
        poller, Timing, KEY_DESIRED_STATE, KEY_LOGIN_BUDGET, KEY_MANAGE_ENABLED, KEY_QUIET_WINDOW,
    };
    use crate::xiaomi::client::XiaomiClients;
    use crate::xiaomi::mock::MockMiwifi;
    use std::time::Duration;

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

    /// A quiet window 12 h away from now, so tests never run inside it.
    fn far_quiet_window() -> String {
        let t = Utc::now() + chrono::Duration::hours(12);
        let end = t + chrono::Duration::minutes(5);
        format!("{}-{}", t.format("%H:%M"), end.format("%H:%M"))
    }

    async fn mesh(manage_enabled: bool) -> Mesh {
        let db_path =
            std::env::temp_dir().join(format!("panoptikon-mesh-test-{}.db", uuid::Uuid::new_v4()));
        let db = crate::db::init(db_path.to_str().unwrap()).await.unwrap();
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
        set(
            &db,
            KEY_MANAGE_ENABLED,
            if manage_enabled { "1" } else { "0" },
        )
        .await;
        set(&db, KEY_QUIET_WINDOW, &far_quiet_window()).await;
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
        let timing = Timing {
            reboot_first_check: Duration::from_millis(10),
            reboot_step: Duration::from_millis(20),
            reboot_deadline: Duration::from_secs(5),
            fix_band_gap: Duration::from_millis(1),
            fix_settle: Duration::from_millis(1),
        };
        let manager = Arc::new(MeshManager::with_timing(
            Arc::new(XiaomiClients::new()),
            timing,
        ));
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
        poller::poll_once(&m.db, &m.manager, &cfg)
            .await
            .unwrap()
            .expect("snapshot")
    }

    /// Wait until the action row is closed and the job released the lock.
    async fn wait_finished(m: &Mesh, id: i64) -> store::ActionRow {
        for _ in 0..250 {
            let a = store::action(&m.db, id).await.expect("action row");
            if a.state != "running" && !m.manager.action_busy() {
                return a;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("action {id} did not finish");
    }

    #[tokio::test]
    async fn poll_reports_drift_only_where_it_is() {
        let m = mesh(false).await;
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
        assert!(!p.drift[0].fixable);
        // One login per node, however many endpoints were read.
        assert_eq!(m.primary.logins(), 1);
        assert_eq!(m.sat_a.logins(), 1);
        assert_eq!(m.sat_b.logins(), 1);
    }

    #[tokio::test]
    async fn fix_touches_only_drifted_nodes() {
        let m = mesh(true).await;
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        m.sat_b.set_radio("wl0", "channel", "149");
        m.sat_b.set_radio("wl1", "status", "0");
        poll(&m).await;

        let ids = start_fix(&m.db, &m.manager, None)
            .await
            .expect("fix starts");
        assert_eq!(ids.len(), 1);
        let row = wait_finished(&m, ids[0]).await;
        assert_eq!(row.state, "ok", "{:?}", row.note);
        assert_eq!(row.node_ip, m.sat_b.addr);

        assert!(m.primary.set_wifi_calls().is_empty());
        assert!(m.sat_a.set_wifi_calls().is_empty());
        let calls = m.sat_b.set_wifi_calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["wifiIndex"], "2");
        assert_eq!(calls[0]["bandwidth"], "160");
        assert_eq!(calls[0]["channel"], "40");
        assert_eq!(calls[0]["txpwr"], "max");
        assert_eq!(calls[0]["on"], "1");
        // SSID and password are sent back unchanged.
        assert_eq!(calls[0]["ssid"], "Mock Mesh");
        assert_eq!(calls[0]["pwd"], "mock-psk");
        assert_eq!(calls[1]["wifiIndex"], "1");
        assert_eq!(calls[1]["on"], "1");
        assert_eq!(m.sat_b.radio("wl0", "bandwidth").as_deref(), Some("160"));
        // Still one login per node: the fix reuses the poll's session.
        assert_eq!(m.sat_b.logins(), 1);
        assert!(!m.manager.action_busy());
    }

    #[tokio::test]
    async fn unreadable_band_does_not_block_the_other_band() {
        let m = mesh(true).await;
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        m.sat_b.set_radio("wl1", "status", "0");
        m.sat_b.set_radio("wl1", "password", "");
        poll(&m).await;

        let ids = start_fix(&m.db, &m.manager, None)
            .await
            .expect("fix starts");
        let row = wait_finished(&m, ids[0]).await;
        assert_eq!(row.state, "failed");
        let note = row.note.unwrap_or_default();
        assert!(note.contains("2.4 GHz"), "{note}");
        // The 5 GHz band was still fixed; 2.4 GHz was not touched.
        let calls = m.sat_b.set_wifi_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["wifiIndex"], "2");
        assert_eq!(m.sat_b.radio("wl0", "bandwidth").as_deref(), Some("160"));
    }

    #[tokio::test]
    async fn fix_and_reboot_refused_while_management_disabled() {
        let m = mesh(false).await;
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        poll(&m).await;
        assert!(matches!(
            start_fix(&m.db, &m.manager, None).await,
            Err(StartError::Refused(Refusal::ManagementDisabled))
        ));
        assert!(matches!(
            start_reboot(&m.db, &m.manager, &m.sat_a.addr).await,
            Err(StartError::Refused(Refusal::ManagementDisabled))
        ));
        assert!(m.sat_b.set_wifi_calls().is_empty());
        assert_eq!(m.sat_a.reboots(), 0);
    }

    #[tokio::test]
    async fn reboot_runs_verifies_and_starts_cooldown() {
        let m = mesh(true).await;
        poll(&m).await;

        let id = start_reboot(&m.db, &m.manager, &m.sat_a.addr)
            .await
            .expect("reboot starts");
        let row = wait_finished(&m, id).await;
        assert_eq!(row.state, "ok", "{:?}", row.note);
        assert!(row.reboot_sent);
        assert_eq!(m.sat_a.reboots(), 1);
        // One login before, one after the reboot.
        assert_eq!(m.sat_a.logins(), 2);

        // Second reboot of the same node within 12 h is refused.
        match start_reboot(&m.db, &m.manager, &m.sat_a.addr).await {
            Err(StartError::Refused(Refusal::Cooldown { .. })) => {}
            other => panic!("expected cooldown, got {other:?}"),
        }
        assert_eq!(m.sat_a.reboots(), 1);
    }

    #[tokio::test]
    async fn reboot_refused_for_recently_booted_node() {
        let m = mesh(true).await;
        m.sat_a.set_uptime(600.0);
        poll(&m).await;
        match start_reboot(&m.db, &m.manager, &m.sat_a.addr).await {
            Err(StartError::Refused(Refusal::RecentlyBooted { .. })) => {}
            other => panic!("expected recently booted, got {other:?}"),
        }
        assert_eq!(m.sat_a.reboots(), 0);
        let rows = store::recent_actions(&m.db, 5).await;
        assert_eq!(rows[0].state, "refused");
    }

    #[tokio::test]
    async fn reboot_refused_when_two_other_nodes_degraded() {
        let m = mesh(true).await;
        m.sat_a.reject_logins();
        m.sat_b.reject_logins();
        let snap = poll(&m).await;
        assert_eq!(snap.node(&m.sat_a.addr).unwrap().class, NodeClass::Alive);
        match start_reboot(&m.db, &m.manager, &m.primary.addr).await {
            Err(StartError::Refused(Refusal::MultiDegraded { .. })) => {}
            other => panic!("expected multi-degraded, got {other:?}"),
        }
        assert_eq!(m.primary.reboots(), 0);
    }

    #[tokio::test]
    async fn exhausted_budget_stops_logins_and_marks_node_unknown() {
        let m = mesh(false).await;
        set(&m.db, KEY_LOGIN_BUDGET, "10").await;
        let ledger = m.manager.clients.ledger();
        ledger.set_limit(10);
        for _ in 0..10 {
            ledger.try_acquire(&m.sat_a.addr).unwrap();
        }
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
        let m = mesh(false).await;
        poll(&m).await;
        let fresh = crate::xiaomi::ledger::LoginLedger::new(60);
        store::seed_ledger(&m.db, &fresh).await;
        assert_eq!(fresh.usage(&m.sat_a.addr).attempts, 1);
    }

    #[tokio::test]
    async fn drift_alert_needs_two_polls() {
        let m = mesh(false).await;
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
}
