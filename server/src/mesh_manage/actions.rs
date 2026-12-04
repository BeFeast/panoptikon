//! Write actions: "Fix" (re-apply radio settings on drifted nodes) and the
//! guarded node reboot. Both run as background jobs, one at a time.
//!
//! Every router write passes [`write_permit`] right before it is sent: the
//! management switch and the quiet window are re-read under the write gate,
//! which the settings endpoint also holds while it changes them.

use chrono::{DateTime, Utc};
use serde_json::json;
use sqlx::SqlitePool;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{MutexGuard, OwnedMutexGuard};

use super::desired::{
    needs_24g_fix, needs_5g_fix, radio_drift, RadioActual, IFACE_24G, IFACE_5G, WIFI_INDEX_24G,
    WIFI_INDEX_5G,
};
use super::guards::{
    check_fix, check_reboot, RebootContext, Refusal, FIX_LOGIN_RESERVE, MIN_UPTIME_S,
    REBOOT_COOLDOWN,
};
use super::{normalize_mac, redact, store, MeshConfig, MeshManager, NodeSnapshot, RunningAction};
use crate::api::audit;
use crate::xiaomi::client::{CheckFuture, DispatchRefused, SetWifiRequest, XiaomiClient};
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

async fn protect_reboot_recovery(db: &SqlitePool, manager: &MeshManager) -> Result<(), Refusal> {
    let deadline = chrono::Duration::seconds(manager.timing.reboot_deadline.as_secs() as i64);
    match store::unverified_reboot_in_progress(db, Utc::now() - deadline).await {
        Ok(false) => Ok(()),
        Ok(true) => Err(Refusal::ActionInProgress),
        Err(_) => Err(Refusal::StateUnavailable),
    }
}

/// Re-check, right before a router write, that writes are still allowed.
///
/// Returns the write gate, to be held while the request is sent: the
/// settings endpoint takes the same gate to change the management switch or
/// the quiet window, so disabling management and sending a write are
/// serialized.
pub(crate) async fn write_permit<'a>(
    db: &SqlitePool,
    manager: &'a MeshManager,
) -> Result<MutexGuard<'a, ()>, Refusal> {
    if !manager.timing.before_write.is_zero() {
        tokio::time::sleep(manager.timing.before_write).await;
    }
    let gate = manager.write_gate.lock().await;
    let cfg = MeshConfig::load(db).await;
    check_fix(Utc::now(), cfg.manage_enabled, false, cfg.quiet_window)?;
    Ok(gate)
}

/// Validate the snapshot used for admission against the current configuration.
fn check_snapshot(manager: &MeshManager, cfg: &MeshConfig) -> Result<super::MeshSnapshot, Refusal> {
    if !cfg.can_poll() || !cfg.monitor_enabled {
        return Err(Refusal::StateUnavailable);
    }
    let snapshot = manager.snapshot().ok_or(Refusal::NotObserved)?;
    if snapshot.primary_ip != cfg.primary_ip || !snapshot.topology_ok {
        return Err(Refusal::TargetChanged);
    }
    let age = Utc::now() - snapshot.polled_at;
    let max_age = i64::from(cfg.poll_interval_minutes) + super::guards::OBSERVATION_GRACE_MIN;
    if age > chrono::Duration::minutes(max_age) {
        return Err(Refusal::StaleObservation {
            age_min: age.num_minutes(),
        });
    }
    Ok(snapshot)
}

fn confirmed_node(
    manager: &MeshManager,
    cfg: &MeshConfig,
    ip: &str,
    observed_at: DateTime<Utc>,
) -> Result<NodeSnapshot, Refusal> {
    let snapshot = check_snapshot(manager, cfg)?;
    if snapshot.polled_at != observed_at {
        return Err(Refusal::TargetChanged);
    }
    snapshot.node(ip).cloned().ok_or(Refusal::UnknownNode)
}

/// Check the identity captured at admission, including the current neighbour
/// entry for a satellite. This also runs before the job's first authenticated read.
fn check_identity(
    manager: &MeshManager,
    cfg: &MeshConfig,
    node: &NodeSnapshot,
) -> Result<(), Refusal> {
    let snap = check_snapshot(manager, cfg)?;
    let current = snap.node(&node.ip).ok_or(Refusal::TargetChanged)?;
    if current.is_primary != node.is_primary || current.mac != node.mac {
        return Err(Refusal::TargetChanged);
    }
    if !node.is_primary {
        let expected = node.mac.as_deref().and_then(normalize_mac);
        if expected.is_none() || manager.mac_lookup.mac_of(&node.ip) != expected {
            return Err(Refusal::TargetChanged);
        }
    }
    Ok(())
}

/// Run right before each write leaves, including after a session renewal.
fn dispatch_check(
    db: &SqlitePool,
    manager: &Arc<MeshManager>,
    planned: &MeshConfig,
    node: &NodeSnapshot,
    reboot: bool,
) -> impl Fn() -> CheckFuture + Send + Sync + 'static {
    let db = db.clone();
    let manager = manager.clone();
    let planned = planned.clone();
    let node = node.clone();
    move || {
        let (db, manager, planned, node) =
            (db.clone(), manager.clone(), planned.clone(), node.clone());
        Box::pin(async move {
            let cfg = MeshConfig::load(&db).await;
            let check = check_fix(Utc::now(), cfg.manage_enabled, false, cfg.quiet_window)
                .and_then(|()| {
                    if cfg.primary_ip != planned.primary_ip
                        || cfg.password != planned.password
                        || cfg.proxy_host != planned.proxy_host
                        || cfg.satellite_macs != planned.satellite_macs
                        || cfg.desired != planned.desired
                    {
                        return Err(Refusal::TargetChanged);
                    }
                    check_identity(&manager, &cfg, &node)
                });
            check.map_err(|r| DispatchRefused(r.to_string()))?;
            if reboot {
                check_reboot_login_capacity(&manager, &node.ip)
                    .await
                    .map_err(|r| DispatchRefused(r.to_string()))?;
                // Keep the final time check after the capacity query.
                check_fix(Utc::now(), cfg.manage_enabled, false, cfg.quiet_window)
                    .map_err(|r| DispatchRefused(r.to_string()))?;
            }
            Ok(())
        })
    }
}

/// Keep a refused request in the action history and the audit log.
pub(crate) async fn record_refusal(
    db: &SqlitePool,
    kind: &str,
    node: &str,
    refusal: &Refusal,
) -> Option<i64> {
    let note = refusal.to_string();
    let id = store::insert_action(db, kind, node, "refused", Some(&note))
        .await
        .ok();
    audit::log_failure(
        db,
        &format!("mesh_{kind}"),
        &format!("Mesh {kind} {node} refused"),
        &[],
        &note,
    )
    .await;
    id
}

// ── Fix ─────────────────────────────────────────────────────

/// Start a Fix for the operator-selected node. No work is queued for healthy nodes.
pub async fn start_fix(
    db: &SqlitePool,
    manager: &Arc<MeshManager>,
    ip: &str,
    observed_at: DateTime<Utc>,
) -> Result<Option<i64>, StartError> {
    let cfg = MeshConfig::load(db).await;
    let admitted = check_fix(
        Utc::now(),
        cfg.manage_enabled,
        manager.action_busy(),
        cfg.quiet_window,
    )
    .and_then(|()| confirmed_node(manager, &cfg, ip, observed_at));
    let node = match admitted {
        Ok(node) => node,
        Err(refusal) => {
            record_refusal(db, "fix", ip, &refusal).await;
            return Err(refusal.into());
        }
    };
    if node.ignored || !node.api_ok || !(needs_5g_fix(&node.drift) || needs_24g_fix(&node.drift)) {
        return Ok(None);
    }

    let remaining = manager.clients.ledger().remaining(ip);
    if remaining < FIX_LOGIN_RESERVE {
        let refusal = Refusal::LoginBudgetLow {
            remaining,
            needed: FIX_LOGIN_RESERVE,
        };
        record_refusal(db, "fix", ip, &refusal).await;
        return Err(refusal.into());
    }
    let Some(guard) = acquire(manager, "fix", vec![ip.to_string()]) else {
        record_refusal(db, "fix", ip, &Refusal::ActionInProgress).await;
        return Err(Refusal::ActionInProgress.into());
    };
    if let Err(refusal) = protect_reboot_recovery(db, manager).await {
        record_refusal(db, "fix", ip, &refusal).await;
        return Err(refusal.into());
    }
    match store::fix_on_cooldown(db, ip, Utc::now()).await {
        Ok(Some(until)) => {
            let refusal = Refusal::FixCooldown { until };
            record_refusal(db, "fix", ip, &refusal).await;
            return Err(refusal.into());
        }
        Ok(None) => {}
        Err(_) => return Err(Refusal::StateUnavailable.into()),
    }
    let id = store::insert_action(db, "fix", ip, "running", None)
        .await
        .map_err(|e| StartError::Internal(e.to_string()))?;

    let db = db.clone();
    let manager = manager.clone();
    tokio::spawn(async move {
        let _guard = guard;
        let ip = &node.ip;
        let result = match (
            check_identity(&manager, &cfg, &node),
            manager.client_for(&cfg, ip),
        ) {
            (Err(refusal), _) => Err(FixError::Stopped(refusal.to_string())),
            (Ok(()), Some(client)) => fix_node(&db, &manager, &cfg, &client, &node).await,
            (Ok(()), None) => Err(FixError::Failed("no router password configured".into())),
        };
        let (state, note) = match &result {
            Ok(note) => ("ok", redact(note)),
            Err(FixError::Stopped(reason)) => ("skipped", redact(reason)),
            Err(FixError::Failed(e)) => ("failed", redact(e)),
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
                &format!("Mesh fix of {ip} {state}: {note}"),
                json!({"node_ip": ip, "action_id": id}),
            )
            .await;
        }
        manager.request_poll();
    });
    Ok(Some(id))
}

/// Why a node's fix did not succeed.
enum FixError {
    /// Writes were disabled (switch off or quiet window) before a send.
    Stopped(String),
    Failed(String),
}

impl From<String> for FixError {
    fn from(s: String) -> Self {
        Self::Failed(s)
    }
}

fn iface<'a>(ifaces: &'a [WifiRadioIface], name: &str) -> Option<&'a WifiRadioIface> {
    ifaces.iter().find(|i| i.ifname.as_deref() == Some(name))
}

/// SSID, password and encryption to send back unchanged. Any of them missing
/// means the band is not touched (a default could change the security mode).
fn credentials(i: &WifiRadioIface, band: &str) -> Result<(String, String, String), String> {
    let non_empty = |v: &Option<String>| v.clone().filter(|s| !s.trim().is_empty());
    match (
        non_empty(&i.ssid),
        non_empty(&i.password),
        non_empty(&i.encryption),
    ) {
        (Some(s), Some(p), Some(e)) => Ok((s, p, e)),
        _ => Err(format!(
            "could not read the current SSID, password and encryption of {band}; not touching it"
        )),
    }
}

fn existing_radio_parameters(
    iface: &WifiRadioIface,
    band: &str,
) -> Result<(String, String, String), String> {
    match (&iface.channel, &iface.bandwidth, &iface.txpwr) {
        (Some(channel), Some(bandwidth), Some(txpwr)) => {
            Ok((channel.clone(), bandwidth.clone(), txpwr.clone()))
        }
        _ => Err(format!(
            "could not read the current channel, bandwidth and power of {band}"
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

impl BandPlan {
    /// Fields of this plan that the read-back does not positively confirm.
    fn unconfirmed(&self, actual: &RadioActual) -> Vec<String> {
        let mut out = Vec::new();
        let mut check = |field: &str, want: &str, got: Option<&str>| {
            if got.map(str::trim) != Some(want.trim()) {
                out.push(format!(
                    "{field}={} (want {want})",
                    got.unwrap_or("unknown")
                ));
            }
        };
        let on_off = |v: bool| if v { "on" } else { "off" };
        if self.wifi_index == WIFI_INDEX_5G {
            check("band5_on", on_off(self.on), actual.band5_on.map(on_off));
            if self.on {
                check(
                    "band5_bandwidth",
                    &self.bandwidth,
                    actual.band5_bandwidth.as_deref(),
                );
                check(
                    "band5_channel",
                    &self.channel,
                    actual.band5_channel.as_deref(),
                );
                check("band5_txpwr", &self.txpwr, actual.band5_txpwr.as_deref());
            }
        } else {
            check("band24_on", on_off(self.on), actual.band24_on.map(on_off));
        }
        out
    }
}

/// Re-apply the desired radio settings on one node, then read them back.
async fn fix_node(
    db: &SqlitePool,
    manager: &Arc<MeshManager>,
    cfg: &MeshConfig,
    client: &XiaomiClient,
    node: &NodeSnapshot,
) -> Result<String, FixError> {
    let ip = &node.ip;
    let timing = manager.timing;
    let ifaces = client
        .wifi_radios()
        .await
        .map_err(|e| format!("reading radio state: {e}"))?;
    let target = cfg.desired.radio_for(ip);
    let actual = RadioActual::from_ifaces(&ifaces);
    if actual == RadioActual::default() {
        return Err(FixError::Failed(
            "radio state unreadable (no 2.4/5 GHz interface reported); nothing sent".into(),
        ));
    }
    // Every field the poll saw drifted must be readable now: a partial
    // answer is no evidence that it was fixed meanwhile.
    let unreadable: Vec<&str> = node
        .drift
        .iter()
        .filter(|d| d.fixable)
        .map(|d| d.field.as_str())
        .filter(|f| !actual.reports(f))
        .collect();
    if !unreadable.is_empty() {
        return Err(FixError::Failed(format!(
            "drifted field(s) {} not reported by the node now; nothing sent",
            unreadable.join(", ")
        )));
    }
    let drift = radio_drift(&target, &actual);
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
                        existing_radio_parameters(w5, "5 GHz")?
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
                    let (channel, bandwidth, txpwr) = existing_radio_parameters(w2, "2.4 GHz")?;
                    Ok(BandPlan {
                        label: format!("2.4 GHz {}", if target.band24_on { "on" } else { "off" }),
                        wifi_index: WIFI_INDEX_24G,
                        on: target.band24_on,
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

    let mut applied: Vec<BandPlan> = Vec::new();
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
        let gate = match write_permit(db, manager).await {
            Ok(gate) => gate,
            Err(r) if applied.is_empty() => return Err(FixError::Stopped(r.to_string())),
            Err(r) => {
                errors.push(r.to_string());
                break;
            }
        };
        let check = dispatch_check(db, manager, cfg, node, false);
        let res = client
            .set_wifi(
                &SetWifiRequest {
                    wifi_index: plan.wifi_index,
                    on: plan.on,
                    ssid: &plan.ssid,
                    password: &plan.password,
                    encryption: &plan.encryption,
                    channel: &plan.channel,
                    bandwidth: &plan.bandwidth,
                    txpwr: &plan.txpwr,
                },
                &check,
            )
            .await;
        drop(gate);
        match res {
            Ok(()) => applied.push(plan),
            Err(e) if e.downcast_ref::<DispatchRefused>().is_some() => {
                if applied.is_empty() {
                    return Err(FixError::Stopped(e.to_string()));
                }
                errors.push(e.to_string());
                break;
            }
            Err(e) => {
                errors.push(format!("set_wifi {}: {e}", plan.label));
                // The router could have applied the settings before dropping
                // the connection. Do not start another radio restart.
                break;
            }
        }
    }
    if applied.is_empty() {
        return Err(FixError::Failed(errors.join("; ")));
    }
    let labels = applied
        .iter()
        .map(|p| p.label.as_str())
        .collect::<Vec<_>>()
        .join("; ");

    // Read back until every changed field is positively confirmed; the
    // Wi-Fi restart can make the first reads fail or come back empty.
    let mut last_err = String::new();
    for _ in 0..3 {
        tokio::time::sleep(timing.fix_settle).await;
        match client.wifi_radios().await {
            Ok(after) => {
                let actual = RadioActual::from_ifaces(&after);
                let open: Vec<String> = applied
                    .iter()
                    .flat_map(|p| p.unconfirmed(&actual))
                    .collect();
                if open.is_empty() {
                    if errors.is_empty() {
                        return Ok(format!("applied {labels}"));
                    }
                    return Err(FixError::Failed(format!(
                        "applied {labels}; not applied: {}",
                        errors.join("; ")
                    )));
                }
                last_err = format!("applied {labels} but not confirmed: {}", open.join(", "));
            }
            Err(e) => last_err = format!("applied {labels}; read-back failed: {e}"),
        }
    }
    if !errors.is_empty() {
        last_err = format!("{last_err}; not applied: {}", errors.join("; "));
    }
    Err(FixError::Failed(last_err))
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
    let others = || {
        snapshot
            .iter()
            .flat_map(|s| s.nodes.iter())
            .filter(|n| n.ip != ip)
    };
    let others_degraded: Vec<String> = others()
        .filter(|n| n.class.is_degraded())
        .map(|n| n.ip.clone())
        .collect();
    let others_unknown: Vec<String> = others()
        .filter(|n| n.class == super::guards::NodeClass::Unknown)
        .map(|n| n.ip.clone())
        .collect();
    // Every expected peer must be present and verified, for any target
    // (the primary included): a node that dropped out of the topology or
    // failed the identity check is not evidence that the mesh is fine.
    let mut missing_peers = Vec::new();
    if let Some(s) = &snapshot {
        if !s.topology_ok {
            missing_peers.push("topology unreadable".to_string());
        }
        if s.satellites_seen < s.expected_satellites {
            missing_peers.push(format!(
                "{} of {} satellites present",
                s.satellites_seen, s.expected_satellites
            ));
        }
        missing_peers.extend(s.untrusted.iter().map(|u| format!("{} unverified", u.ip)));
    }
    // Cooldown state must be readable: fail closed.
    let last_reboot_at = store::last_reboot_sent(db, ip)
        .await
        .map_err(|_| Refusal::StateUnavailable)?;
    let now = Utc::now();
    let ctx = RebootContext {
        now,
        management_enabled: cfg.manage_enabled,
        action_running,
        quiet: cfg.quiet_window,
        last_reboot_at,
        observation_age: snapshot.as_ref().map(|s| now - s.polled_at),
        max_observation_age: chrono::Duration::minutes(
            i64::from(cfg.poll_interval_minutes) + super::guards::OBSERVATION_GRACE_MIN,
        ),
        target_class: node.map(|n| n.class),
        target_prev_class: node.and_then(|n| n.prev_class),
        target_uptime_s: node.and_then(|n| n.uptime_s),
        others_degraded,
        others_unknown,
        missing_peers,
        login_budget_remaining: manager.clients.ledger().remaining(ip),
    };
    check_reboot(&ctx)?;
    check_reboot_login_capacity(manager, ip).await
}

async fn check_reboot_login_capacity(manager: &MeshManager, ip: &str) -> Result<(), Refusal> {
    match manager.clients.ledger().has_hourly_capacity(ip).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(Refusal::RebootLoginCapacity),
        Err(_) => Err(Refusal::StateUnavailable),
    }
}

/// Start a guarded reboot of one node. Refusals are recorded too.
pub async fn start_reboot(
    db: &SqlitePool,
    manager: &Arc<MeshManager>,
    ip: &str,
    observed_at: DateTime<Utc>,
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
            record_refusal(db, "reboot", ip, &refusal).await;
            return Err(refusal.into());
        }
    };
    if let Err(refusal) = protect_reboot_recovery(db, manager).await {
        record_refusal(db, "reboot", ip, &refusal).await;
        return Err(refusal.into());
    }
    let node = match confirmed_node(manager, &cfg, ip, observed_at) {
        Ok(node) => node,
        Err(refusal) => {
            record_refusal(db, "reboot", ip, &refusal).await;
            return Err(refusal.into());
        }
    };
    let id = store::insert_action(db, "reboot", ip, "running", None)
        .await
        .map_err(|e| StartError::Internal(e.to_string()))?;

    let db = db.clone();
    let manager = manager.clone();
    tokio::spawn(async move {
        let _guard = guard;
        let ip = &node.ip;
        let (state, note) = match manager.client_for(&cfg, ip) {
            Some(client) => reboot_job(&db, &manager, &cfg, &client, &node, id).await,
            None => ("failed", "no router password configured".to_string()),
        };
        let note = redact(&note);
        store::finish_action(&db, id, state, &note).await;
        let desc = format!("Mesh reboot {ip}: {state} ({note})");
        let severity = match state {
            "ok" | "skipped" => {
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

/// Uptime in seconds, only when the router reported a finite number.
fn parse_uptime(v: Option<&str>) -> Option<f64> {
    v.and_then(|u| u.trim().parse::<f64>().ok())
        .filter(|u| u.is_finite() && *u >= 0.0)
}

const NO_API_REBOOT: &str = "API reboot impossible, power-cycle by hand";

/// Every other node must answer right now: the last poll may be minutes old.
async fn peers_answer_now(manager: &MeshManager, cfg: &MeshConfig, ip: &str) -> Result<(), String> {
    let Some(snapshot) = manager.snapshot() else {
        return Err("no observation of the mesh".into());
    };
    let mut silent = Vec::new();
    for peer in snapshot.nodes.iter().filter(|n| n.ip != ip) {
        let ok = match (
            check_identity(manager, cfg, peer),
            manager.client_for(cfg, &peer.ip),
        ) {
            (Ok(()), Some(c)) => c
                .system_status()
                .await
                .ok()
                .and_then(|status| parse_uptime(status.uptime.as_deref()))
                .is_some_and(|uptime| uptime >= MIN_UPTIME_S),
            _ => false,
        };
        if !ok {
            silent.push(peer.ip.clone());
        }
    }
    if silent.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "other node(s) did not answer just now ({}); not rebooting",
            silent.join(", ")
        ))
    }
}

/// Peer check, pre-check, reboot request, verification. Returns (state, note).
async fn reboot_job(
    db: &SqlitePool,
    manager: &Arc<MeshManager>,
    cfg: &MeshConfig,
    client: &XiaomiClient,
    node: &NodeSnapshot,
    id: i64,
) -> (&'static str, String) {
    let timing = manager.timing;
    let ledger = manager.clients.ledger();
    let ip = &node.ip;

    if let Err(r) = check_identity(manager, cfg, node) {
        return ("refused", format!("not sent: {r}"));
    }

    if let Err(note) = peers_answer_now(manager, cfg, ip).await {
        return ("refused", note);
    }

    // Pre-check also makes sure we hold a valid token, so the reboot request
    // itself cannot fail on login.
    let pre = match client.system_status().await {
        Ok(st) => st,
        Err(e) => {
            let note = format!("cannot log in before the reboot ({e}); {NO_API_REBOOT}");
            return ("failed", note);
        }
    };
    let pre_up = match parse_uptime(pre.uptime.as_deref()) {
        Some(up) if up >= MIN_UPTIME_S => up,
        Some(up) => {
            let note = format!(
                "node booted {} min ago; no reboot sent",
                (up / 60.0).floor()
            );
            return ("skipped", note);
        }
        None => {
            return (
                "refused",
                "node did not report its uptime; no reboot sent".into(),
            )
        }
    };

    // Writes still allowed? Hold the gate while recording and sending.
    let gate = match write_permit(db, manager).await {
        Ok(g) => g,
        Err(r) => return ("refused", format!("not sent: {r}")),
    };
    if let Err(r) = check_reboot_login_capacity(manager, ip).await {
        return ("refused", format!("not sent: {r}"));
    }
    // Read the cooldown again, now that this job holds the action lock and
    // the write gate: another reboot may have been recorded since admission.
    match store::last_reboot_sent(db, ip).await {
        Err(_) => {
            return (
                "refused",
                format!("not sent: {}", Refusal::StateUnavailable),
            )
        }
        Ok(Some(last)) if Utc::now() < last + REBOOT_COOLDOWN => {
            let refusal = Refusal::Cooldown {
                until: last + REBOOT_COOLDOWN,
            };
            return ("refused", format!("not sent: {refusal}"));
        }
        Ok(_) => {}
    }
    // The cooldown must be on disk before the request leaves.
    if let Err(e) = store::mark_reboot_sent(db, id).await {
        return (
            "failed",
            format!("could not record the reboot ({e}); not sent"),
        );
    }
    let sent_at = Utc::now();
    let sent = Instant::now();
    let check = dispatch_check(db, manager, cfg, node, true);
    let answer = client.reboot(&check).await;
    drop(gate);
    match answer {
        Ok(v) => {
            let code = v.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
            if code != 0 {
                return ("failed", format!("reboot API answered code {code}"));
            }
        }
        // Stopped by the clock check: nothing reached the router. The marker
        // stays (a cooldown without a reboot errs on the safe side).
        Err(e) if e.downcast_ref::<DispatchRefused>().is_some() => {
            return ("refused", e.to_string());
        }
        // The router may drop the connection while going down: verify anyway.
        Err(e) => tracing::info!(node = %ip, "reboot response lost ({e}); verifying"),
    }
    client.invalidate_session().await;

    // Verify until both signals are present (fast login after the request,
    // uptime reset) or the deadline passes.
    tokio::time::sleep(timing.reboot_first_check).await;
    let mut last = "no answer yet".to_string();
    while sent.elapsed() < timing.reboot_deadline {
        if let Err(r) = check_identity(manager, cfg, node) {
            last = format!("waiting for current node identity: {r}");
            tokio::time::sleep(timing.reboot_step).await;
            continue;
        }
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
                let since = sent.elapsed().as_secs_f64();
                let fast = login.is_some_and(|s| s < timing.verify_login_s);
                let reset = up.is_some_and(|u| u < since + 60.0 && u < pre_up);
                if fast && reset {
                    return (
                        "ok",
                        format!("back after {} s ({last})", sent.elapsed().as_secs()),
                    );
                }
                if reset && login.is_some() {
                    return (
                        "failed",
                        format!("reboot confirmed, but login remains slow ({last})"),
                    );
                }
            }
            Err(e) => last = e.to_string(),
        }
        tokio::time::sleep(timing.reboot_step).await;
    }
    (
        "failed",
        format!(
            "reboot not confirmed within {} min (last: {last}); check the node, power-cycle by hand if it is down",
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
        macs: FakeMacs,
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
        mesh_timed(manage_enabled, Duration::ZERO).await
    }

    /// Mesh whose jobs pause `before_write` right before each router write.
    async fn mesh_timed(manage_enabled: bool, before_write: Duration) -> Mesh {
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
            before_write,
            verify_login_s: crate::mesh_manage::guards::VERIFY_LOGIN_S,
        };
        let macs = FakeMacs::default();
        macs.set(&sat_a.addr, "02:00:00:00:00:02");
        macs.set(&sat_b.addr, "02:00:00:00:00:03");
        let manager = Arc::new(
            MeshManager::with_timing(Arc::new(XiaomiClients::new()), timing)
                .with_mac_lookup(Arc::new(macs.clone())),
        );
        crate::mesh_manage::init(&db, &manager).await;
        Mesh {
            db,
            db_path,
            manager,
            macs,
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

    fn latest_observation(manager: &MeshManager) -> DateTime<Utc> {
        manager
            .snapshot()
            .map(|snapshot| snapshot.polled_at)
            .unwrap_or_default()
    }

    async fn start_fix(
        db: &SqlitePool,
        manager: &Arc<MeshManager>,
        ip: &str,
    ) -> Result<Option<i64>, StartError> {
        super::start_fix(db, manager, ip, latest_observation(manager)).await
    }

    async fn start_reboot(
        db: &SqlitePool,
        manager: &Arc<MeshManager>,
        ip: &str,
    ) -> Result<i64, StartError> {
        super::start_reboot(db, manager, ip, latest_observation(manager)).await
    }

    #[tokio::test]
    async fn mesh_actions_refuse_confirmation_of_a_previous_poll() {
        let m = mesh(true).await;
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        let first = poll(&m).await;
        let mut replacement = first.clone();
        replacement.polled_at += chrono::Duration::seconds(1);
        m.manager.set_snapshot(Some(replacement));
        assert!(matches!(
            super::start_fix(&m.db, &m.manager, &m.sat_b.addr, first.polled_at).await,
            Err(StartError::Refused(Refusal::TargetChanged))
        ));
        assert!(matches!(
            super::start_reboot(&m.db, &m.manager, &m.sat_b.addr, first.polled_at).await,
            Err(StartError::Refused(Refusal::TargetChanged))
        ));
        assert!(m.sat_b.set_wifi_calls().is_empty());
        assert_eq!(m.sat_b.reboots(), 0);
    }

    #[tokio::test]
    async fn mesh_reboot_marker_rejects_a_second_dispatch_atomically() {
        let m = mesh(true).await;
        let first = store::insert_action(&m.db, "reboot", &m.primary.addr, "running", None)
            .await
            .unwrap();
        let second = store::insert_action(&m.db, "reboot", &m.primary.addr, "running", None)
            .await
            .unwrap();
        store::mark_reboot_sent(&m.db, first).await.unwrap();
        assert!(store::mark_reboot_sent(&m.db, second).await.is_err());
        assert!(!store::action(&m.db, second).await.unwrap().reboot_sent);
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

        let id = start_fix(&m.db, &m.manager, &m.sat_b.addr)
            .await
            .unwrap()
            .expect("fix starts");
        let row = wait_finished(&m, id).await;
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

        let id = start_fix(&m.db, &m.manager, &m.sat_b.addr)
            .await
            .unwrap()
            .expect("fix starts");
        let row = wait_finished(&m, id).await;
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
            start_fix(&m.db, &m.manager, &m.sat_b.addr).await,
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
    async fn mesh_reboot_requires_a_login_slot_for_verification() {
        let m = mesh(true).await;
        poll(&m).await;
        m.manager
            .clients
            .ledger()
            .consume_for_test(&m.primary.addr, 1)
            .await;
        assert!(matches!(
            start_reboot(&m.db, &m.manager, &m.primary.addr).await,
            Err(StartError::Refused(Refusal::RebootLoginCapacity))
        ));
        assert_eq!(m.primary.reboots(), 0);
        assert_eq!(m.primary.login_attempts(), 1);
    }

    #[tokio::test]
    async fn mesh_unverified_reboot_blocks_a_fix_after_restart() {
        let m = mesh(true).await;
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        let snap = poll(&m).await;
        let id = store::insert_action(&m.db, "reboot", &m.primary.addr, "running", None)
            .await
            .unwrap();
        store::mark_reboot_sent(&m.db, id).await.unwrap();
        let manager = restarted(m.macs.clone());
        crate::mesh_manage::init(&m.db, &manager).await;
        manager.set_snapshot(Some(snap));
        assert!(matches!(
            start_fix(&m.db, &manager, &m.sat_b.addr).await,
            Err(StartError::Refused(Refusal::ActionInProgress))
        ));
        assert!(m.sat_b.set_wifi_calls().is_empty());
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
        let m = mesh(false).await;
        poll(&m).await;
        let fresh = crate::xiaomi::ledger::LoginLedger::new(60);
        fresh.attach_store(m.db.clone()).await;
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

    // ── Review r1 regressions ───────────────────────────────

    async fn wait_idle(m: &Mesh) {
        for _ in 0..250 {
            if !m.manager.action_busy() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("action did not finish");
    }

    async fn audit_rows(db: &SqlitePool, action: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = ?")
            .bind(action)
            .fetch_one(db)
            .await
            .unwrap()
    }

    /// r1 #2: the configured limit applies before any caller logs in.
    #[tokio::test]
    async fn init_applies_configured_limit_before_any_login() {
        let db_path =
            std::env::temp_dir().join(format!("panoptikon-mesh-test-{}.db", uuid::Uuid::new_v4()));
        let db = crate::db::init(db_path.to_str().unwrap()).await.unwrap();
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
        let m = mesh(false).await;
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
        let m = mesh(false).await;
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

    #[tokio::test]
    async fn mesh_fix_refuses_concurrent_reboot_and_repeated_fix() {
        let m = mesh_timed(true, Duration::from_millis(300)).await;
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        poll(&m).await;
        let id = start_fix(&m.db, &m.manager, &m.sat_b.addr)
            .await
            .unwrap()
            .expect("fix starts");
        assert!(matches!(
            start_reboot(&m.db, &m.manager, &m.primary.addr).await,
            Err(StartError::Refused(Refusal::ActionInProgress))
        ));
        assert_eq!(wait_finished(&m, id).await.state, "ok");
        // The snapshot still reports drift. A fresh request cannot immediately resend.
        assert!(matches!(
            start_fix(&m.db, &m.manager, &m.sat_b.addr).await,
            Err(StartError::Refused(Refusal::FixCooldown { .. }))
        ));
        assert_eq!(m.sat_b.set_wifi_calls().len(), 1);
        assert_eq!(m.primary.reboots(), 0);
    }

    #[tokio::test]
    async fn mesh_fix_refuses_a_changed_neighbour_before_dispatch() {
        let m = mesh_timed(true, Duration::from_millis(300)).await;
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        poll(&m).await;
        let id = start_fix(&m.db, &m.manager, &m.sat_b.addr)
            .await
            .unwrap()
            .expect("fix starts");
        m.macs.set(&m.sat_b.addr, "02:00:00:00:00:99");
        let row = wait_finished(&m, id).await;
        assert_eq!(row.state, "skipped", "{:?}", row.note);
        assert!(m.sat_b.set_wifi_calls().is_empty());
    }

    /// r1 #6: the quiet window is checked when the reboot is sent.
    #[tokio::test]
    async fn quiet_window_is_checked_at_send_time() {
        let m = mesh_timed(true, Duration::from_millis(300)).await;
        poll(&m).await;
        let id = start_reboot(&m.db, &m.manager, &m.sat_a.addr)
            .await
            .expect("admitted outside the window");
        // The window starts while the job is on its way to the router.
        let now = Utc::now();
        let window = format!(
            "{}-{}",
            now.format("%H:%M"),
            (now + chrono::Duration::minutes(5)).format("%H:%M")
        );
        set(&m.db, KEY_QUIET_WINDOW, &window).await;
        let row = wait_finished(&m, id).await;
        assert_eq!(row.state, "refused", "{:?}", row.note);
        assert!(!row.reboot_sent);
        assert_eq!(m.sat_a.reboots(), 0);
    }

    /// r1 #7: a peer that stopped answering after the last poll blocks the
    /// reboot.
    #[tokio::test]
    async fn reboot_needs_peers_answering_now() {
        let m = mesh(true).await;
        poll(&m).await;
        m.sat_b.fail_path_with_body("misystem/status", "down");
        let id = start_reboot(&m.db, &m.manager, &m.primary.addr)
            .await
            .expect("admitted on the last poll");
        let row = wait_finished(&m, id).await;
        assert_eq!(row.state, "refused", "{:?}", row.note);
        assert_eq!(m.primary.reboots(), 0);
    }

    /// r1 #7: a peer with unknown health (budget used up) blocks the reboot.
    #[tokio::test]
    async fn reboot_refused_when_a_peer_was_not_polled() {
        let m = mesh(true).await;
        m.manager
            .clients
            .ledger()
            .consume_for_test(&m.sat_b.addr, 60)
            .await;
        let snap = poll(&m).await;
        assert_eq!(snap.node(&m.sat_b.addr).unwrap().class, NodeClass::Unknown);
        match start_reboot(&m.db, &m.manager, &m.sat_a.addr).await {
            Err(StartError::Refused(Refusal::PeerHealthUnknown { .. })) => {}
            other => panic!("expected peer health unknown, got {other:?}"),
        }
        assert_eq!(m.sat_a.reboots(), 0);
    }

    /// r1 #7: an old snapshot is not evidence.
    #[tokio::test]
    async fn reboot_refused_on_a_stale_snapshot() {
        let m = mesh(true).await;
        let mut snap = poll(&m).await;
        snap.polled_at -= chrono::Duration::hours(2);
        m.manager.set_snapshot(Some(snap));
        match start_reboot(&m.db, &m.manager, &m.sat_a.addr).await {
            Err(StartError::Refused(Refusal::StaleObservation { .. })) => {}
            other => panic!("expected stale observation, got {other:?}"),
        }
    }

    /// r1 #8: an unreadable reboot history refuses instead of ignoring it.
    #[tokio::test]
    async fn cooldown_lookup_error_refuses() {
        let m = mesh(true).await;
        poll(&m).await;
        sqlx::query("ALTER TABLE mesh_actions RENAME TO mesh_actions_gone")
            .execute(&m.db)
            .await
            .unwrap();
        match start_reboot(&m.db, &m.manager, &m.sat_a.addr).await {
            Err(StartError::Refused(Refusal::StateUnavailable)) => {}
            other => panic!("expected state unavailable, got {other:?}"),
        }
        assert_eq!(m.sat_a.reboots(), 0);
    }

    /// r1 #8: no reboot goes out when its cooldown marker cannot be saved.
    #[tokio::test]
    async fn reboot_not_sent_when_cooldown_cannot_be_recorded() {
        let m = mesh_timed(true, Duration::from_millis(300)).await;
        poll(&m).await;
        start_reboot(&m.db, &m.manager, &m.sat_a.addr)
            .await
            .expect("admitted");
        sqlx::query(
            "CREATE TRIGGER block_marker BEFORE UPDATE OF reboot_sent ON mesh_actions \
             BEGIN SELECT RAISE(ABORT, 'blocked'); END",
        )
        .execute(&m.db)
        .await
        .unwrap();
        wait_idle(&m).await;
        assert_eq!(m.sat_a.reboots(), 0);
    }

    /// r1 #9: unknown uptime does not pass the 30-minute guard.
    #[tokio::test]
    async fn reboot_refused_when_uptime_unknown() {
        let m = mesh(true).await;
        m.sat_a.omit_uptime();
        poll(&m).await;
        match start_reboot(&m.db, &m.manager, &m.sat_a.addr).await {
            Err(StartError::Refused(Refusal::UptimeUnknown)) => {}
            other => panic!("expected uptime unknown, got {other:?}"),
        }
        assert_eq!(m.sat_a.reboots(), 0);
    }

    /// r1 #9: a stale uptime right after boot does not end verification.
    #[tokio::test]
    async fn verification_waits_for_the_uptime_reset() {
        let m = mesh(true).await;
        poll(&m).await;
        m.sat_a.stale_uptime_after_reboot(2);
        let id = start_reboot(&m.db, &m.manager, &m.sat_a.addr)
            .await
            .expect("reboot starts");
        let row = wait_finished(&m, id).await;
        assert_eq!(row.state, "ok", "{:?}", row.note);
        assert_eq!(m.sat_a.reboots(), 1);
    }

    /// r1 #10: router error text with a session token never reaches the
    /// API snapshot or the stored observation.
    #[tokio::test]
    async fn router_error_body_is_not_exposed() {
        let m = mesh(false).await;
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

    /// r1 #11: an empty read-back is not proof that the fix worked.
    #[tokio::test]
    async fn fix_needs_positive_read_back() {
        let m = mesh(true).await;
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        poll(&m).await;
        m.sat_b.empty_radios_after_set(10);
        let id = start_fix(&m.db, &m.manager, &m.sat_b.addr)
            .await
            .unwrap()
            .expect("fix starts");
        let row = wait_finished(&m, id).await;
        assert_eq!(row.state, "failed", "{:?}", row.note);
        assert!(row.note.unwrap_or_default().contains("not confirmed"));
    }

    /// r1 #11: a missing encryption mode is not replaced with a default.
    #[tokio::test]
    async fn fix_does_not_default_the_encryption() {
        let m = mesh(true).await;
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        m.sat_b.set_radio("wl0", "encryption", "");
        poll(&m).await;
        let id = start_fix(&m.db, &m.manager, &m.sat_b.addr)
            .await
            .unwrap()
            .expect("fix starts");
        let row = wait_finished(&m, id).await;
        assert_eq!(row.state, "failed");
        assert!(m.sat_b.set_wifi_calls().is_empty());
    }

    #[tokio::test]
    async fn mesh_fix_does_not_default_unmanaged_radio_settings() {
        let m = mesh(true).await;
        m.sat_b.set_radio("wl1", "status", "0");
        m.sat_b.set_radio("wl1", "bandwidth", "");
        poll(&m).await;
        let id = start_fix(&m.db, &m.manager, &m.sat_b.addr)
            .await
            .unwrap()
            .expect("fix starts");
        let row = wait_finished(&m, id).await;
        assert_eq!(row.state, "failed", "{:?}", row.note);
        assert!(m.sat_b.set_wifi_calls().is_empty());
    }

    /// r1 non-blocking: refusals reach the audit log, not only the history.
    #[tokio::test]
    async fn refusals_reach_the_audit_log() {
        let m = mesh(false).await;
        poll(&m).await;
        assert!(start_fix(&m.db, &m.manager, &m.sat_b.addr).await.is_err());
        assert!(start_reboot(&m.db, &m.manager, &m.sat_a.addr)
            .await
            .is_err());
        assert_eq!(audit_rows(&m.db, "mesh_fix").await, 1);
        assert_eq!(audit_rows(&m.db, "mesh_reboot").await, 1);
    }

    // ── Review r2 (read path), written before the fixes ─────

    #[tokio::test]
    async fn mesh_rd15_satellites_without_topology_macs_use_verified_pins() {
        let m = mesh(false).await;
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
        let m = mesh(false).await;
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
        let m = mesh(false).await;
        poll(&m).await;
        m.primary.clear_topology();
        let macs = FakeMacs::default();
        macs.set(&m.sat_a.addr, "02:00:00:00:00:02");
        macs.set(&m.sat_b.addr, "02:00:00:00:00:03");
        let after_restart = restarted(macs);
        crate::mesh_manage::init(&m.db, &after_restart).await;
        let before = m.sat_a.login_attempts();
        let cfg = MeshConfig::load(&m.db).await;
        poller::poll_once(&m.db, &after_restart, &cfg)
            .await
            .unwrap();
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
        let m = mesh(false).await;
        let macs = FakeMacs::default();
        macs.set(&m.sat_a.addr, "02:00:00:00:00:99"); // not the topology's MAC
        macs.set(&m.sat_b.addr, "02:00:00:00:00:03");
        let manager = restarted(macs);
        crate::mesh_manage::init(&m.db, &manager).await;
        let cfg = MeshConfig::load(&m.db).await;
        let snap = poller::poll_once(&m.db, &manager, &cfg)
            .await
            .unwrap()
            .expect("snapshot");
        assert_eq!(m.sat_a.login_attempts(), 0);
        assert!(snap.node(&m.sat_a.addr).is_none());
        assert!(snap.untrusted.iter().any(|u| u.ip == m.sat_a.addr));
        assert!(snap.node(&m.sat_b.addr).is_some());
    }

    // ── Review r2 (write path), written before the fixes ────

    /// Wait until the mock has held `n` requests.
    async fn wait_held(mock: &MockMiwifi, n: usize) {
        for _ in 0..500 {
            if mock.held_count() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("mock never held {n} request(s)");
    }

    /// r2 B6: the quiet window is checked again right before the reboot POST
    /// leaves, after any session renewal the send needed.
    #[tokio::test]
    async fn quiet_window_checked_after_session_renewal() {
        let m = mesh_timed(true, Duration::from_millis(300)).await;
        poll(&m).await;
        start_reboot(&m.db, &m.manager, &m.sat_a.addr)
            .await
            .expect("admitted outside the window");
        // Let the peer check and pre-check finish; the job then waits before
        // the write gate.
        tokio::time::sleep(Duration::from_millis(100)).await;
        // The session expires and the renewal login will be held.
        m.sat_a.revoke_token();
        m.sat_a.hold_path("xqsystem/login");
        wait_held(&m.sat_a, 1).await;
        // The window starts during the renewal.
        let now = Utc::now();
        let window = format!(
            "{}-{}",
            now.format("%H:%M"),
            (now + chrono::Duration::minutes(5)).format("%H:%M")
        );
        set(&m.db, KEY_QUIET_WINDOW, &window).await;
        m.sat_a.release_all();
        wait_idle(&m).await;
        assert_eq!(m.sat_a.reboots(), 0, "no reboot inside the window");
    }

    /// r2 B7: a primary reboot needs every expected satellite present.
    #[tokio::test]
    async fn reboot_refused_when_expected_peers_are_missing() {
        let m = mesh(true).await;
        m.primary.set_topology(serde_json::json!({
            "ip": m.primary.addr, "mac": "02:00:00:00:00:01",
            "leafs": [
                {"ip": m.sat_a.addr, "mac": "02:00:00:00:00:02", "link_type": "wired"}
            ]
        }));
        let snap = poll(&m).await;
        assert_eq!(snap.satellites_seen, 1);
        let _ = start_reboot(&m.db, &m.manager, &m.primary.addr).await;
        wait_idle(&m).await;
        assert_eq!(m.primary.reboots(), 0);
    }

    /// r2 B8: the cooldown is read again under the action lock before the
    /// reboot is sent.
    #[tokio::test]
    async fn cooldown_rechecked_under_the_action_lock() {
        let m = mesh_timed(true, Duration::from_millis(300)).await;
        poll(&m).await;
        start_reboot(&m.db, &m.manager, &m.sat_a.addr)
            .await
            .expect("admitted with a clean history");
        // Another reboot of the node was recorded meanwhile.
        sqlx::query(
            "INSERT INTO mesh_actions (kind, node_ip, requested_at, state, reboot_sent) \
             VALUES ('reboot', ?, ?, 'ok', 1)",
        )
        .bind(&m.sat_a.addr)
        .bind(crate::mesh_manage::ts(Utc::now()))
        .execute(&m.db)
        .await
        .unwrap();
        wait_idle(&m).await;
        assert_eq!(m.sat_a.reboots(), 0);
    }

    /// r2 B11: a pre-read missing the drifted band is not "already fixed".
    #[tokio::test]
    async fn fix_needs_evidence_for_the_drifted_band() {
        let m = mesh(true).await;
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        poll(&m).await;
        m.sat_b.remove_iface("wl0");
        let id = start_fix(&m.db, &m.manager, &m.sat_b.addr)
            .await
            .unwrap()
            .expect("fix starts");
        let row = wait_finished(&m, id).await;
        assert_eq!(row.state, "failed", "{:?}", row.note);
        assert!(m.sat_b.set_wifi_calls().is_empty());
    }

    #[tokio::test]
    async fn mesh_verification_reports_slow_recovery_without_extra_login() {
        let db_m = mesh(true).await;
        poll(&db_m).await;
        let timing = Timing {
            reboot_first_check: Duration::from_millis(10),
            reboot_step: Duration::from_millis(20),
            reboot_deadline: Duration::from_secs(3),
            fix_band_gap: Duration::from_millis(1),
            fix_settle: Duration::from_millis(1),
            before_write: Duration::ZERO,
            verify_login_s: 0.1,
        };
        let manager = Arc::new(
            MeshManager::with_timing(db_m.manager.clients.clone(), timing)
                .with_mac_lookup(Arc::new(db_m.macs.clone())),
        );
        manager.set_snapshot(db_m.manager.snapshot());
        db_m.sat_a.slow_logins_after_reboot(1, 250);
        let id = start_reboot(&db_m.db, &manager, &db_m.sat_a.addr)
            .await
            .expect("reboot starts");
        let mut row = None;
        for _ in 0..250 {
            let a = store::action(&db_m.db, id).await.unwrap();
            if a.state != "running" {
                row = Some(a);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let row = row.expect("finished");
        assert_eq!(row.state, "failed", "{:?}", row.note);
        assert!(row
            .note
            .unwrap()
            .contains("reboot confirmed, but login remains slow"));
        assert_eq!(db_m.sat_a.login_attempts(), 2);
    }
}
