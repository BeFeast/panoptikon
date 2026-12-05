//! Write actions: "Fix" (re-apply radio settings on drifted nodes) and the
//! guarded node reboot. Both run as background jobs, one at a time.
//!
//! Every router write passes [`write_permit`] right before it is sent: the
//! management switch and the quiet window are re-read under the write gate,
//! which the settings endpoint also holds while it changes them.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{MutexGuard, OwnedMutexGuard};

use super::desired::{
    needs_24g_fix, needs_5g_fix, radio_drift, RadioActual, RadioTarget, IFACE_24G, IFACE_5G,
    WIFI_INDEX_24G, WIFI_INDEX_5G,
};
use super::guards::{
    check_fix, check_reboot, check_restore, RebootContext, Refusal, FIX_LOGIN_RESERVE,
    MIN_UPTIME_S, REBOOT_COOLDOWN,
};
use super::{normalize_mac, redact, store, MeshConfig, MeshManager, NodeSnapshot, RunningAction};
use crate::api::audit;
use crate::api::changes::{self, ChangeStep, FieldChange, NewChange};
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
        Err(e) => {
            tracing::warn!("reboot recovery state unreadable: {e}");
            Err(Refusal::StateUnavailable)
        }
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

/// [`write_permit`] for an automatic restore: only the management switch
/// applies (a restore undoes an unconfirmed Fix, the quiet window does not
/// keep it waiting).
async fn restore_write_permit<'a>(
    db: &SqlitePool,
    manager: &'a MeshManager,
) -> Result<MutexGuard<'a, ()>, Refusal> {
    if !manager.timing.before_write.is_zero() {
        tokio::time::sleep(manager.timing.before_write).await;
    }
    let gate = manager.write_gate.lock().await;
    let cfg = MeshConfig::load(db).await;
    check_restore(cfg.manage_enabled)?;
    Ok(gate)
}

/// Compare the device answering on a node's address right now with the MAC
/// recorded for the node. The primary reports its own MAC in the
/// unauthenticated topology; a satellite is looked up in the neighbour table
/// after an unauthenticated request. No credentials are sent.
async fn live_identity(
    manager: &MeshManager,
    cfg: &MeshConfig,
    client: &XiaomiClient,
    ip: &str,
    is_primary: bool,
    recorded_mac: Option<&str>,
) -> Result<(), String> {
    if is_primary && cfg.primary_ip != ip {
        return Err("node identity check failed: the primary node address changed".into());
    }
    if !is_primary && cfg.primary_ip == ip {
        return Err("node identity check failed: the node is now the primary".into());
    }
    let Some(expected) = recorded_mac.and_then(normalize_mac) else {
        return Err("node identity check failed: no MAC address recorded for this node".into());
    };
    let live = if is_primary {
        client
            .topo_graph()
            .await
            .ok()
            .and_then(|t| t.graph)
            .and_then(|g| g.mac)
            .and_then(|m| normalize_mac(&m))
    } else {
        // Makes the node answer, which refreshes its neighbour entry.
        let _ = client.init_info_no_auth().await;
        manager
            .mac_lookup
            .mac_of(ip)
            .and_then(|m| normalize_mac(&m))
    };
    match live {
        Some(mac) if mac == expected => Ok(()),
        Some(mac) => Err(format!(
            "node identity check failed: the device on {ip} answers with MAC {mac}, expected {expected}"
        )),
        None => Err(format!(
            "node identity check failed: the MAC address of the device on {ip} could not be read"
        )),
    }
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

/// Refuse while a change of any module waits for Confirm: one action at a
/// time, and the automatic restore of a pending Fix must find the action
/// lock free at its deadline.
pub(crate) async fn check_no_pending_change(db: &SqlitePool) -> Result<(), Refusal> {
    match changes::pending_change_db(db).await {
        Ok(None) => Ok(()),
        Ok(Some(c)) => Err(Refusal::ChangePending { title: c.title }),
        Err(e) => {
            tracing::warn!("pending change lookup failed: {e}");
            Err(Refusal::StateUnavailable)
        }
    }
}

// ── Fix ─────────────────────────────────────────────────────

/// Seconds the operator has to confirm a Fix before the previous radio
/// settings are written back.
pub const FIX_CONFIRM_SECS: i64 = 300;
/// How long an automatic restore waits for a running mesh action.
const RESTORE_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(180);

/// Start a Fix for the operator-selected node. No work is queued for healthy nodes.
///
/// `expected` is the radio target the operator saw in the dialog: the Fix is
/// refused when the desired settings changed since (or since the poll whose
/// drift the dialog showed).
pub async fn start_fix(
    db: &SqlitePool,
    manager: &Arc<MeshManager>,
    ip: &str,
    observed_at: DateTime<Utc>,
    expected: &RadioTarget,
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
    let current = cfg.desired.radio_for(ip);
    if *expected != current || node.target != current {
        let refusal = Refusal::DesiredChanged;
        record_refusal(db, "fix", ip, &refusal).await;
        return Err(refusal.into());
    }
    if node.ignored || !node.api_ok || !(needs_5g_fix(&node.drift) || needs_24g_fix(&node.drift)) {
        return Ok(None);
    }
    if let Err(refusal) = check_no_pending_change(db).await {
        record_refusal(db, "fix", ip, &refusal).await;
        return Err(refusal.into());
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
        Err(e) => {
            tracing::warn!("fix cooldown state unreadable: {e}");
            return Err(Refusal::StateUnavailable.into());
        }
    }
    // The automatic restore must find a login slot in the rolling hour, on
    // top of the Fix's own login when its session has expired.
    let needs_login = match manager.client_for(&cfg, ip) {
        Some(c) => !c.has_fresh_session().await,
        None => true,
    };
    let logins = 1 + u32::from(needs_login);
    match manager.clients.ledger().hourly_usage(ip).await {
        Ok((used, cap)) if used + logins <= cap => {}
        Ok(_) => {
            let refusal = Refusal::RestoreLoginCapacity;
            record_refusal(db, "fix", ip, &refusal).await;
            return Err(refusal.into());
        }
        Err(e) => {
            tracing::warn!("hourly login budget unreadable: {e}");
            let refusal = Refusal::StateUnavailable;
            record_refusal(db, "fix", ip, &refusal).await;
            return Err(refusal.into());
        }
    }
    let id = store::insert_action(db, "fix", ip, "running", None)
        .await
        .map_err(|e| StartError::Internal(e.to_string()))?;

    let db = db.clone();
    let manager = manager.clone();
    tokio::spawn(async move {
        let _guard = guard;
        let ip = &node.ip;
        let mut applied: Vec<AppliedBand> = Vec::new();
        let mut change_id: Option<String> = None;
        let result = match (
            check_identity(&manager, &cfg, &node),
            manager.client_for(&cfg, ip),
        ) {
            (Err(refusal), _) => Err(FixError::Stopped(refusal.to_string())),
            (Ok(()), Some(client)) => {
                match live_identity(
                    &manager,
                    &cfg,
                    &client,
                    ip,
                    node.is_primary,
                    node.mac.as_deref(),
                )
                .await
                {
                    Err(e) => Err(FixError::Stopped(format!("{e}; nothing sent"))),
                    Ok(()) => {
                        fix_node(
                            &db,
                            &manager,
                            &cfg,
                            &client,
                            &node,
                            &mut applied,
                            &mut change_id,
                        )
                        .await
                    }
                }
            }
            (Ok(()), None) => Err(FixError::Failed("no router password configured".into())),
        };
        let (state, mut note) = match &result {
            Ok(note) => ("ok", redact(note)),
            Err(FixError::Stopped(reason)) => ("skipped", redact(reason)),
            Err(FixError::Failed(e)) => ("failed", redact(e)),
        };
        // The pending change and its restore snapshot were recorded before
        // the first write. Anything sent keeps it open, verified or not:
        // without Confirm the previous radio settings are written back.
        match (&change_id, applied.is_empty()) {
            (Some(cid), false) => {
                let restore = FixRestore {
                    node_ip: ip.clone(),
                    is_primary: node.is_primary,
                    mac: node.mac.clone(),
                    bands: applied.iter().map(|a| a.before.clone()).collect(),
                };
                match finish_fix_window(&db, cid, &node, &applied, &restore, &result).await {
                    Ok(c) => {
                        note.push_str(&format!(
                            "; awaiting confirm until {} (restores automatically)",
                            c.deadline.as_deref().unwrap_or("?")
                        ));
                    }
                    Err(e) => {
                        tracing::warn!(node = %ip, "confirm window not updated: {e}");
                        note.push_str(&redact(&format!(
                            "; confirm window not updated ({e}); the snapshot taken before the write restores the node"
                        )));
                    }
                }
            }
            (Some(cid), true) => {
                let steps = vec![
                    ChangeStep::new("snapshot", "Snapshot radio settings", "ok", None),
                    ChangeStep::new("apply", "Nothing sent", "skipped", Some(note.clone())),
                ];
                if let Err(e) =
                    changes::close_unapplied_db(&db, cid, &format!("nothing sent: {note}"), &steps)
                        .await
                {
                    // Still pending: the watchdog finds the node unchanged
                    // and closes it without a write.
                    tracing::warn!(node = %ip, "unapplied fix not closed: {e:?}");
                }
            }
            (None, false) => {
                // Not reached: fix_node records the change before any write.
                tracing::error!(node = %ip, "fix wrote without a pending change");
            }
            (None, true) => {}
        }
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
    /// The band as it was before the write (restored without Confirm).
    previous: BandSettings,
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
    /// The band before and after this plan.
    fn applied(&self) -> AppliedBand {
        AppliedBand {
            before: self.previous.clone(),
            after: BandSettings {
                wifi_index: self.wifi_index,
                on: self.on,
                channel: self.channel.clone(),
                bandwidth: self.bandwidth.clone(),
                txpwr: self.txpwr.clone(),
            },
        }
    }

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
    applied_out: &mut Vec<AppliedBand>,
    change_out: &mut Option<String>,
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
    // Write only what the operator confirmed: a field that drifted after
    // the poll the dialog showed is not part of this Fix.
    let unconfirmed: Vec<&str> = drift
        .iter()
        .filter(|d| d.fixable)
        .filter(|d| {
            !node
                .drift
                .iter()
                .any(|s| s.fixable && s.field == d.field && s.want == d.want)
        })
        .map(|d| d.field.as_str())
        .collect();
    if !unconfirmed.is_empty() {
        return Err(FixError::Failed(format!(
            "{} drifted after the confirmed poll; nothing sent. Refresh and try again",
            unconfirmed.join(", ")
        )));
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
                    let previous = BandSettings::read(w5, WIFI_INDEX_5G, "5 GHz")?;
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
                        previous,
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
                    let previous = BandSettings::read(w2, WIFI_INDEX_24G, "2.4 GHz")?;
                    let (channel, bandwidth, txpwr) = existing_radio_parameters(w2, "2.4 GHz")?;
                    Ok(BandPlan {
                        label: format!("2.4 GHz {}", if target.band24_on { "on" } else { "off" }),
                        previous,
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

    // Record the pending change with the restore snapshot before the first
    // write: a controller crash between the bands or during the read-back
    // still leaves a record that the startup watchdog restores.
    let planned: Vec<AppliedBand> = plans
        .iter()
        .filter_map(|p| p.as_ref().ok())
        .map(BandPlan::applied)
        .collect();
    if !planned.is_empty() {
        let restore = FixRestore {
            node_ip: ip.clone(),
            is_primary: node.is_primary,
            mac: node.mac.clone(),
            bands: planned.iter().map(|a| a.before.clone()).collect(),
        };
        let change = record_pending_fix(db, node, &planned, &restore)
            .await
            .map_err(|e| {
                FixError::Failed(format!(
                    "could not record the restore snapshot ({e}); nothing sent"
                ))
            })?;
        *change_out = Some(change.id);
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
            Ok(()) => {
                applied_out.push(plan.applied());
                applied.push(plan)
            }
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
                // the connection: keep it under the confirm window, so the
                // previous settings come back unless the operator confirms.
                // Do not start another radio restart.
                applied_out.push(plan.applied());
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

// ── Confirm window and automatic restore ────────────────────

/// Radio parameters of one band, as sent with `set_wifi`. No secrets: the
/// SSID, password and encryption are read from the node again when the
/// settings are written back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BandSettings {
    pub wifi_index: u8,
    pub on: bool,
    pub channel: String,
    pub bandwidth: String,
    pub txpwr: String,
}

impl BandSettings {
    /// Current parameters of a band. A band whose settings cannot be read
    /// completely is not touched: there would be nothing to restore.
    fn read(i: &WifiRadioIface, wifi_index: u8, band: &str) -> Result<Self, String> {
        let on = i.status.as_deref().map(|s| s.trim() == "1");
        match (on, &i.channel, &i.bandwidth, &i.txpwr) {
            (Some(on), Some(channel), Some(bandwidth), Some(txpwr)) => Ok(Self {
                wifi_index,
                on,
                channel: channel.clone(),
                bandwidth: bandwidth.clone(),
                txpwr: txpwr.clone(),
            }),
            _ => Err(format!(
                "could not read the current settings of {band}; not touching it (nothing to restore)"
            )),
        }
    }

    fn band(&self) -> &'static str {
        if self.wifi_index == WIFI_INDEX_5G {
            "5 GHz"
        } else {
            "2.4 GHz"
        }
    }

    fn ifname(&self) -> &'static str {
        if self.wifi_index == WIFI_INDEX_5G {
            IFACE_5G
        } else {
            IFACE_24G
        }
    }

    pub fn label(&self) -> String {
        match (self.on, self.wifi_index == WIFI_INDEX_5G) {
            (false, _) => format!("{} off", self.band()),
            (true, true) => format!(
                "5 GHz {} MHz ch {} txpwr {}",
                self.bandwidth, self.channel, self.txpwr
            ),
            (true, false) => "2.4 GHz on".to_string(),
        }
    }

    /// Fields of these settings that the read-back does not confirm.
    fn unconfirmed(&self, ifaces: &[WifiRadioIface]) -> Vec<String> {
        let Some(i) = iface(ifaces, self.ifname()) else {
            return vec![format!("{} interface missing", self.band())];
        };
        let mut out = Vec::new();
        let on = i.status.as_deref().map(|s| s.trim() == "1");
        if on != Some(self.on) {
            out.push(format!("{} on/off", self.band()));
        }
        if self.on && self.wifi_index == WIFI_INDEX_5G {
            let mut check = |field: &str, want: &str, got: Option<&str>| {
                if got.map(str::trim) != Some(want.trim()) {
                    out.push(format!(
                        "{field}={} (want {want})",
                        got.unwrap_or("unknown")
                    ));
                }
            };
            check("band5_bandwidth", &self.bandwidth, i.bandwidth.as_deref());
            check("band5_txpwr", &self.txpwr, i.txpwr.as_deref());
            // Channel 0 is "auto": the configured value is what was sent.
            check("band5_channel", &self.channel, i.channel.as_deref());
        }
        out
    }

    /// Display rows (field, value) used for the change diff.
    fn rows(&self) -> Vec<(String, String)> {
        let b = self.band();
        let mut rows = vec![(
            format!("{b} radio"),
            if self.on { "on" } else { "off" }.to_string(),
        )];
        if self.wifi_index == WIFI_INDEX_5G {
            rows.push((format!("{b} width"), format!("{} MHz", self.bandwidth)));
            rows.push((format!("{b} channel"), self.channel.clone()));
            rows.push((format!("{b} TX power"), self.txpwr.clone()));
        }
        rows
    }
}

/// One band a Fix wrote: before (restored without Confirm) and after.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedBand {
    pub before: BandSettings,
    pub after: BandSettings,
}

/// Before-state of a mesh Fix, stored with the pending change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixRestore {
    pub node_ip: String,
    pub is_primary: bool,
    /// Identity of a satellite at Fix time (never sent to the browser).
    pub mac: Option<String>,
    pub bands: Vec<BandSettings>,
}

/// Field rows and a line diff for the change record.
fn fix_fields(host: &str, applied: &[AppliedBand]) -> (Vec<FieldChange>, String) {
    let mut fields = Vec::new();
    let mut diff = String::new();
    for a in applied {
        for ((field, before), (_, after)) in a.before.rows().into_iter().zip(a.after.rows()) {
            if before == after {
                diff.push_str(&format!(" {field}: {before}\n"));
                continue;
            }
            diff.push_str(&format!("-{field}: {before}\n+{field}: {after}\n"));
            fields.push(FieldChange {
                host: host.to_string(),
                field,
                before: Value::String(before),
                after: Value::String(after),
            });
        }
    }
    (fields, diff)
}

fn snapshot_step(restore: &FixRestore) -> ChangeStep {
    ChangeStep::new(
        "snapshot",
        "Snapshot radio settings",
        "ok",
        Some(
            restore
                .bands
                .iter()
                .map(BandSettings::label)
                .collect::<Vec<_>>()
                .join("; "),
        ),
    )
}

fn after_labels(bands: &[AppliedBand]) -> String {
    bands
        .iter()
        .map(|a| a.after.label())
        .collect::<Vec<_>>()
        .join("; ")
}

fn fix_summary(labels: &str) -> String {
    format!(
        "{labels}. Unless confirmed within {}, the previous radio settings are written back.",
        changes::human_secs(FIX_CONFIRM_SECS)
    )
}

/// Record the pending change of a Fix with its restore snapshot, before
/// anything is sent. The "apply" step stays active (Confirm is refused)
/// until [`finish_fix_window`] records what was actually written.
async fn record_pending_fix(
    db: &SqlitePool,
    node: &NodeSnapshot,
    planned: &[AppliedBand],
    restore: &FixRestore,
) -> Result<changes::Change, String> {
    let ip = &node.ip;
    let place = store::node_labels(db).await.remove(ip);
    let who = place.clone().unwrap_or_else(|| ip.clone());
    let (fields, diff) = fix_fields(&who, planned);
    let labels = after_labels(planned);
    let steps = vec![
        ChangeStep::new("budget", "Check login budget", "ok", None),
        snapshot_step(restore),
        ChangeStep::new("apply", format!("Set {labels}"), "active", None),
        ChangeStep::new("confirm", "Awaiting confirm", "active", None),
    ];
    let title = match &place {
        Some(p) => format!("Fix radio drift on {p} ({ip})"),
        None => format!("Fix radio drift on {ip}"),
    };
    changes::insert_db(
        db,
        NewChange {
            module: "mesh".into(),
            target: ip.clone(),
            op: "fix".into(),
            title,
            summary: fix_summary(&labels),
            status: changes::STATUS_PENDING.into(),
            resolved_by: None,
            result: String::new(),
            host_ids: vec![ip.clone()],
            steps,
            fields,
            diff,
            before: serde_json::to_value(restore).map_err(|e| e.to_string())?,
            confirm_timeout_secs: FIX_CONFIRM_SECS,
        },
    )
    .await
    .map_err(|e| e.to_string())
}

/// Narrow the pending change to the bands actually sent and open the full
/// confirm window from now.
async fn finish_fix_window(
    db: &SqlitePool,
    change_id: &str,
    node: &NodeSnapshot,
    applied: &[AppliedBand],
    restore: &FixRestore,
    result: &Result<String, FixError>,
) -> Result<changes::Change, String> {
    let ip = &node.ip;
    let who = store::node_labels(db)
        .await
        .remove(ip)
        .unwrap_or_else(|| ip.clone());
    let (fields, diff) = fix_fields(&who, applied);
    let labels = after_labels(applied);
    let verify = match result {
        Ok(detail) => ChangeStep::new("verify", "Verify read-back", "ok", Some(redact(detail))),
        Err(FixError::Stopped(e)) | Err(FixError::Failed(e)) => {
            ChangeStep::new("verify", "Verify read-back", "warn", Some(redact(e)))
        }
    };
    let steps = vec![
        ChangeStep::new("budget", "Check login budget", "ok", None),
        snapshot_step(restore),
        ChangeStep::new("apply", format!("Set {labels}"), "ok", None),
        verify,
        ChangeStep::new("confirm", "Awaiting confirm", "active", None),
    ];
    changes::update_applied_db(
        db,
        change_id,
        &fix_summary(&labels),
        &steps,
        &fields,
        &diff,
        &serde_json::to_value(restore).map_err(|e| e.to_string())?,
        FIX_CONFIRM_SECS,
    )
    .await
    .map_err(|e| e.to_string())
}

/// Rollback handler of a mesh change (shared change workflow): write the
/// radio settings from before the Fix back. Waits for a running mesh action,
/// and passes the same write gate, management switch and quiet window as
/// every other write.
pub async fn restore_fix(
    db: &SqlitePool,
    manager: &Arc<MeshManager>,
    before: &Value,
    by: &str,
) -> Result<String, String> {
    let snap: FixRestore =
        serde_json::from_value(before.clone()).map_err(|e| format!("bad snapshot: {e}"))?;
    let lock = tokio::time::timeout(RESTORE_LOCK_WAIT, manager.action_lock.clone().lock_owned())
        .await
        .map_err(|_| {
            "another mesh action kept running; previous radio settings not restored".to_string()
        })?;
    *manager.running.lock().unwrap_or_else(|e| e.into_inner()) = Some(RunningAction {
        kind: "restore".to_string(),
        nodes: vec![snap.node_ip.clone()],
        started_at: Utc::now(),
    });
    let _guard = ActionGuard {
        manager: manager.clone(),
        _lock: lock,
    };
    let res = restore_node(db, manager, &snap)
        .await
        .map_err(|e| redact(&e));
    let desc = format!(
        "Mesh restore {} ({by}): {}",
        snap.node_ip,
        match &res {
            Ok(d) => d.clone(),
            Err(e) => e.clone(),
        }
    );
    match &res {
        Ok(_) => audit::log_success(db, "mesh_restore", &desc, &[]).await,
        Err(e) => {
            audit::log_failure(db, "mesh_restore", &desc, &[], e).await;
            store::insert_alert(
                db,
                "mesh_action",
                "WARNING",
                &format!("Mesh restore of {} failed: {e}", snap.node_ip),
                json!({"node_ip": snap.node_ip}),
            )
            .await;
        }
    }
    manager.request_poll();
    res
}

/// Dispatch check of a restore write: the management switch is on (the
/// quiet window does not apply to a restore) and it is the same node.
fn restore_check(
    db: &SqlitePool,
    manager: &Arc<MeshManager>,
    planned: &MeshConfig,
    snap: &FixRestore,
) -> impl Fn() -> CheckFuture + Send + Sync + 'static {
    let (db, manager, planned, snap) = (db.clone(), manager.clone(), planned.clone(), snap.clone());
    move || {
        let (db, manager, planned, snap) =
            (db.clone(), manager.clone(), planned.clone(), snap.clone());
        Box::pin(async move {
            let cfg = MeshConfig::load(&db).await;
            check_restore(cfg.manage_enabled).map_err(|r| DispatchRefused(r.to_string()))?;
            if cfg.primary_ip != planned.primary_ip
                || cfg.password != planned.password
                || cfg.proxy_host != planned.proxy_host
            {
                return Err(DispatchRefused(Refusal::TargetChanged.to_string()).into());
            }
            if !snap.is_primary {
                let expected = snap.mac.as_deref().and_then(normalize_mac);
                if expected.is_none() || manager.mac_lookup.mac_of(&snap.node_ip) != expected {
                    return Err(DispatchRefused(Refusal::TargetChanged.to_string()).into());
                }
            }
            Ok(())
        })
    }
}

/// Write the saved band settings back and read them back. The caller holds
/// the action lock. Idempotent: a band that already has its saved settings
/// is not written again (e.g. a restore retried after a controller restart,
/// or a Fix that crashed before it reached that band).
async fn restore_node(
    db: &SqlitePool,
    manager: &Arc<MeshManager>,
    snap: &FixRestore,
) -> Result<String, String> {
    let ip = &snap.node_ip;
    let timing = manager.timing;
    let cfg = MeshConfig::load(db).await;
    check_restore(cfg.manage_enabled)
        .map_err(|r| format!("previous radio settings not restored: {r}"))?;
    let client = manager
        .client_for(&cfg, ip)
        .ok_or_else(|| "no router password configured".to_string())?;
    live_identity(
        manager,
        &cfg,
        &client,
        ip,
        snap.is_primary,
        snap.mac.as_deref(),
    )
    .await
    .map_err(|e| format!("{e}; previous radio settings not restored"))?;
    let ifaces = client
        .wifi_radios()
        .await
        .map_err(|e| format!("reading radio state: {e:#}"))?;
    let (matching, to_write): (Vec<&BandSettings>, Vec<&BandSettings>) = snap
        .bands
        .iter()
        .partition(|b| b.unconfirmed(&ifaces).is_empty());
    let matching_labels = matching
        .iter()
        .map(|b| b.label())
        .collect::<Vec<_>>()
        .join("; ");
    if to_write.is_empty() {
        return Ok(format!(
            "radio settings already match the snapshot ({matching_labels}); nothing sent"
        ));
    }
    let mut done: Vec<&BandSettings> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    for band in to_write {
        if !done.is_empty() {
            tokio::time::sleep(timing.fix_band_gap).await;
        }
        let Some(i) = iface(&ifaces, band.ifname()) else {
            errors.push(format!("{} interface not found", band.band()));
            continue;
        };
        let (ssid, password, encryption) = match credentials(i, band.band()) {
            Ok(c) => c,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        let gate = match restore_write_permit(db, manager).await {
            Ok(g) => g,
            Err(r) => {
                errors.push(format!("not sent: {r}"));
                break;
            }
        };
        let check = restore_check(db, manager, &cfg, snap);
        let res = client
            .set_wifi(
                &SetWifiRequest {
                    wifi_index: band.wifi_index,
                    on: band.on,
                    ssid: &ssid,
                    password: &password,
                    encryption: &encryption,
                    channel: &band.channel,
                    bandwidth: &band.bandwidth,
                    txpwr: &band.txpwr,
                },
                &check,
            )
            .await;
        drop(gate);
        match res {
            Ok(()) => done.push(band),
            Err(e) => {
                errors.push(format!("set_wifi {}: {e}", band.label()));
                break;
            }
        }
    }
    if done.is_empty() {
        return Err(format!(
            "previous radio settings not restored: {}",
            errors.join("; ")
        ));
    }
    let mut labels = done
        .iter()
        .map(|b| b.label())
        .collect::<Vec<_>>()
        .join("; ");
    if !matching.is_empty() {
        labels.push_str(&format!("; already matching: {matching_labels}"));
    }
    let mut last_err = String::new();
    for _ in 0..3 {
        tokio::time::sleep(timing.fix_settle).await;
        match client.wifi_radios().await {
            Ok(after) => {
                let open: Vec<String> = done.iter().flat_map(|b| b.unconfirmed(&after)).collect();
                if open.is_empty() {
                    if errors.is_empty() {
                        return Ok(format!("previous radio settings restored ({labels})"));
                    }
                    return Err(format!(
                        "restored {labels}; not restored: {}",
                        errors.join("; ")
                    ));
                }
                last_err = format!("restored {labels} but not confirmed: {}", open.join(", "));
            }
            Err(e) => last_err = format!("restored {labels}; read-back failed: {e}"),
        }
    }
    if !errors.is_empty() {
        last_err = format!("{last_err}; not restored: {}", errors.join("; "));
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
    let check = match check_no_pending_change(db).await {
        Ok(()) => reboot_guard(db, manager, &cfg, ip, manager.action_busy()).await,
        Err(refusal) => Err(refusal),
    };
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
    if let Err(e) = live_identity(
        manager,
        cfg,
        client,
        ip,
        node.is_primary,
        node.mac.as_deref(),
    )
    .await
    {
        return ("refused", format!("not sent: {e}"));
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
        let target = MeshConfig::load(db).await.desired.radio_for(ip);
        super::start_fix(db, manager, ip, latest_observation(manager), &target).await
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
            super::start_fix(
                &m.db,
                &m.manager,
                &m.sat_b.addr,
                first.polled_at,
                &first.node(&m.sat_b.addr).unwrap().target
            )
            .await,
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
        // Refused as running, or as pending once the Fix recorded its
        // change (before its first write).
        assert!(matches!(
            start_reboot(&m.db, &m.manager, &m.primary.addr).await,
            Err(StartError::Refused(
                Refusal::ActionInProgress | Refusal::ChangePending { .. }
            ))
        ));
        assert_eq!(wait_finished(&m, id).await.state, "ok");
        // The snapshot still reports drift. A fresh request cannot immediately resend.
        // The Fix waits for Confirm: nothing else starts meanwhile.
        assert!(matches!(
            start_fix(&m.db, &m.manager, &m.sat_b.addr).await,
            Err(StartError::Refused(Refusal::ChangePending { .. }))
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

    // ── Confirm window and automatic restore ────────────────

    fn app_state(m: &Mesh) -> crate::api::AppState {
        let mut state =
            crate::api::AppState::new(m.db.clone(), crate::config::AppConfig::default());
        state.mesh_manager = m.manager.clone();
        state
    }

    /// Drift sat B to 80 MHz, Fix it and return the pending change.
    async fn fixed_and_pending(m: &Mesh) -> changes::Change {
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        poll(m).await;
        let id = start_fix(&m.db, &m.manager, &m.sat_b.addr)
            .await
            .unwrap()
            .expect("fix starts");
        let row = wait_finished(m, id).await;
        assert_eq!(row.state, "ok", "{:?}", row.note);
        assert!(row
            .note
            .as_deref()
            .unwrap_or("")
            .contains("awaiting confirm"));
        assert_eq!(m.sat_b.radio("wl0", "bandwidth").as_deref(), Some("160"));
        changes::pending_change_db(&m.db)
            .await
            .unwrap()
            .expect("the fix opened a confirm window")
    }

    #[tokio::test]
    async fn mesh_fix_opens_a_five_minute_window_with_the_previous_radio() {
        let m = mesh(true).await;
        let c = fixed_and_pending(&m).await;
        assert_eq!(c.module, "mesh");
        assert_eq!(c.target, m.sat_b.addr);
        assert_eq!(c.confirm_timeout_secs, FIX_CONFIRM_SECS);
        assert_eq!(c.host_ids, vec![m.sat_b.addr.clone()]);
        let remaining = c.remaining_ms.unwrap();
        assert!(remaining > 290_000 && remaining <= 300_000, "{remaining}");
        assert!(c
            .fields
            .iter()
            .any(|f| f.field == "5 GHz width" && f.before == "80 MHz" && f.after == "160 MHz"));
        let before = changes::load_before_db(&m.db, &c.id).await;
        let snap: FixRestore = serde_json::from_value(before.clone()).unwrap();
        assert_eq!(snap.bands.len(), 1);
        assert_eq!(snap.bands[0].bandwidth, "80");
        // The stored snapshot never holds the Wi-Fi password or SSID.
        let raw = before.to_string();
        assert!(
            !raw.contains("mock-psk") && !raw.contains("Mock Mesh"),
            "{raw}"
        );
    }

    #[tokio::test]
    async fn mesh_fix_restores_the_previous_radio_when_the_window_expires() {
        let m = mesh(true).await;
        let state = app_state(&m);
        let c = fixed_and_pending(&m).await;
        // Not due yet: nothing happens.
        assert_eq!(changes::expire_due(&state, Utc::now()).await, 0);
        assert_eq!(m.sat_b.set_wifi_calls().len(), 1);

        let due = Utc::now() + chrono::Duration::seconds(FIX_CONFIRM_SECS + 1);
        assert_eq!(changes::expire_due(&state, due).await, 1);
        let done = changes::load_db(&m.db, &c.id).await.unwrap().unwrap();
        assert_eq!(done.status, changes::STATUS_ROLLED_BACK);
        assert_eq!(done.resolved_by.as_deref(), Some(changes::BY_TIMER));
        let rollback = done.steps.iter().find(|s| s.key == "rollback").unwrap();
        assert_eq!(rollback.state, "ok", "{:?}", rollback.detail);
        // The previous width is back; credentials were sent back unchanged.
        assert_eq!(m.sat_b.radio("wl0", "bandwidth").as_deref(), Some("80"));
        let calls = m.sat_b.set_wifi_calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1]["bandwidth"], "80");
        assert_eq!(calls[1]["pwd"], "mock-psk");
        // Fix and restore reuse the poll's session: one login in total.
        assert_eq!(m.sat_b.logins(), 1);
        assert!(m.primary.set_wifi_calls().is_empty());
        assert!(m.sat_a.set_wifi_calls().is_empty());
        assert!(!m.manager.action_busy());
    }

    #[tokio::test]
    async fn mesh_fix_confirm_keeps_the_new_radio() {
        let m = mesh(true).await;
        let state = app_state(&m);
        let c = fixed_and_pending(&m).await;
        let done = changes::confirm_change(&state, &c.id).await.unwrap();
        assert_eq!(done.status, changes::STATUS_CONFIRMED);
        let due = Utc::now() + chrono::Duration::seconds(FIX_CONFIRM_SECS + 1);
        assert_eq!(changes::expire_due(&state, due).await, 0);
        assert_eq!(m.sat_b.radio("wl0", "bandwidth").as_deref(), Some("160"));
        assert_eq!(m.sat_b.set_wifi_calls().len(), 1);
    }

    #[tokio::test]
    async fn mesh_fix_restored_after_a_controller_restart() {
        let m = mesh(true).await;
        let c = fixed_and_pending(&m).await;
        // New process: fresh manager and sessions on the same database.
        let mut state = app_state(&m);
        state.mesh_manager = restarted(m.macs.clone());
        crate::mesh_manage::init(&m.db, &state.mesh_manager).await;
        assert_eq!(
            changes::rollback_all_pending(&state, changes::BY_RESTART).await,
            1
        );
        let done = changes::load_db(&m.db, &c.id).await.unwrap().unwrap();
        assert_eq!(done.resolved_by.as_deref(), Some(changes::BY_RESTART));
        assert_eq!(m.sat_b.radio("wl0", "bandwidth").as_deref(), Some("80"));
        // One new login for the new process, within the budget.
        assert_eq!(m.sat_b.logins(), 2);
    }

    #[tokio::test]
    async fn mesh_restore_respects_the_management_switch() {
        let m = mesh(true).await;
        let state = app_state(&m);
        let c = fixed_and_pending(&m).await;
        set(&m.db, KEY_MANAGE_ENABLED, "0").await;
        let due = Utc::now() + chrono::Duration::seconds(FIX_CONFIRM_SECS + 1);
        assert_eq!(changes::expire_due(&state, due).await, 1);
        let done = changes::load_db(&m.db, &c.id).await.unwrap().unwrap();
        let rollback = done.steps.iter().find(|s| s.key == "rollback").unwrap();
        assert_eq!(rollback.state, "failed");
        // Not closed: the restore is retried once writes are allowed again.
        assert_eq!(done.status, changes::STATUS_PENDING);
        assert_eq!(done.restore_state.as_deref(), Some(changes::RESTORE_FAILED));
        assert!(done.result.contains("restore failed"), "{}", done.result);
        // Nothing was written while writes are disabled.
        assert_eq!(m.sat_b.set_wifi_calls().len(), 1);
    }

    #[tokio::test]
    async fn mesh_restore_refuses_a_node_with_another_identity() {
        let m = mesh(true).await;
        let state = app_state(&m);
        let c = fixed_and_pending(&m).await;
        m.macs.set(&m.sat_b.addr, "02:00:00:00:00:99");
        let due = Utc::now() + chrono::Duration::seconds(FIX_CONFIRM_SECS + 1);
        assert_eq!(changes::expire_due(&state, due).await, 1);
        let done = changes::load_db(&m.db, &c.id).await.unwrap().unwrap();
        assert!(done.result.contains("identity"), "{}", done.result);
        assert_eq!(done.restore_state.as_deref(), Some(changes::RESTORE_FAILED));
        assert_eq!(m.sat_b.set_wifi_calls().len(), 1);
    }

    #[tokio::test]
    async fn mesh_pending_fix_blocks_every_other_action() {
        let m = mesh(true).await;
        m.sat_a.set_radio("wl0", "bandwidth", "80");
        let _c = fixed_and_pending(&m).await;
        poll(&m).await;
        assert!(matches!(
            start_fix(&m.db, &m.manager, &m.sat_a.addr).await,
            Err(StartError::Refused(Refusal::ChangePending { .. }))
        ));
        assert!(matches!(
            start_reboot(&m.db, &m.manager, &m.primary.addr).await,
            Err(StartError::Refused(Refusal::ChangePending { .. }))
        ));
        assert!(m.sat_a.set_wifi_calls().is_empty());
        assert_eq!(m.primary.reboots(), 0);
    }

    #[tokio::test]
    async fn mesh_fix_refused_when_the_login_budget_is_too_low() {
        let m = mesh(true).await;
        set(&m.db, KEY_LOGIN_BUDGET, "10").await;
        let ledger = m.manager.clients.ledger();
        ledger.set_limit(10);
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        poll(&m).await;
        // The poll used one login; leave one, the Fix needs two.
        ledger.consume_for_test(&m.sat_b.addr, 8).await;
        ledger.refresh_usage().await;
        assert_eq!(ledger.remaining(&m.sat_b.addr), 1);
        assert!(matches!(
            start_fix(&m.db, &m.manager, &m.sat_b.addr).await,
            Err(StartError::Refused(Refusal::LoginBudgetLow {
                remaining: 1,
                needed: FIX_LOGIN_RESERVE
            }))
        ));
        assert!(m.sat_b.set_wifi_calls().is_empty());
        assert!(changes::pending_change_db(&m.db).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn mesh_place_labels_round_trip() {
        let m = mesh(false).await;
        store::set_node_label(&m.db, &m.sat_b.addr, "Salon")
            .await
            .unwrap();
        assert_eq!(
            store::node_labels(&m.db)
                .await
                .get(&m.sat_b.addr)
                .map(String::as_str),
            Some("Salon")
        );
        store::set_node_label(&m.db, &m.sat_b.addr, "")
            .await
            .unwrap();
        assert!(store::node_labels(&m.db).await.is_empty());
    }

    // ── Review r4 (PR #954 cross-family review) ─────────────

    fn due_after_window() -> DateTime<Utc> {
        Utc::now() + chrono::Duration::seconds(FIX_CONFIRM_SECS + 1)
    }

    /// r4 #1: the pending change and its restore snapshot are on disk before
    /// the first set_wifi. A controller that dies between the two bands
    /// still leaves a record the startup watchdog restores.
    #[tokio::test]
    async fn mesh_snapshot_recorded_before_the_first_write_survives_a_crash() {
        let m = mesh(true).await;
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        m.sat_b.set_radio("wl1", "status", "0");
        poll(&m).await;
        m.sat_b.hold_path("xqnetwork/set_wifi");
        start_fix(&m.db, &m.manager, &m.sat_b.addr)
            .await
            .unwrap()
            .expect("fix starts");
        // The 5 GHz write is on the wire, not answered yet.
        wait_held(&m.sat_b, 1).await;
        let c = changes::pending_change_db(&m.db)
            .await
            .unwrap()
            .expect("pending change recorded before the write");
        let snap: FixRestore =
            serde_json::from_value(changes::load_before_db(&m.db, &c.id).await).unwrap();
        assert_eq!(snap.bands.len(), 2);
        assert_eq!(snap.bands[0].bandwidth, "80");
        assert!(!snap.bands[1].on);
        // Confirm is refused while the Fix is still writing.
        let state = app_state(&m);
        assert!(changes::confirm_change(&state, &c.id).await.is_err());
        // The 5 GHz write lands; the controller dies during the 2.4 GHz one.
        m.sat_b.release(0);
        wait_held(&m.sat_b, 2).await;
        m.sat_b.stop_holding();
        assert_eq!(m.sat_b.radio("wl0", "bandwidth").as_deref(), Some("160"));

        let mut after = app_state(&m);
        after.mesh_manager = restarted(m.macs.clone());
        crate::mesh_manage::init(&m.db, &after.mesh_manager).await;
        assert_eq!(
            changes::rollback_all_pending(&after, changes::BY_RESTART).await,
            1
        );
        let done = changes::load_db(&m.db, &c.id).await.unwrap().unwrap();
        assert_eq!(done.status, changes::STATUS_ROLLED_BACK, "{}", done.result);
        assert_eq!(m.sat_b.radio("wl0", "bandwidth").as_deref(), Some("80"));
        // The 2.4 GHz band never changed: restored without a write.
        assert_eq!(m.sat_b.radio("wl1", "status").as_deref(), Some("0"));
        let calls = m.sat_b.set_wifi_calls();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[1]["wifiIndex"], "2");
        assert_eq!(calls[1]["bandwidth"], "80");
    }

    /// r4 #1: a Fix that sends nothing closes its pre-recorded change.
    #[tokio::test]
    async fn mesh_fix_that_sends_nothing_closes_its_change() {
        let m = mesh(true).await;
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        poll(&m).await;
        set(&m.db, KEY_MANAGE_ENABLED, "1").await;
        m.sat_b.hold_path("xqnetwork/wifi_detail_all");
        let id = start_fix(&m.db, &m.manager, &m.sat_b.addr)
            .await
            .unwrap()
            .expect("fix starts");
        wait_held(&m.sat_b, 1).await;
        // The quiet window starts before the first write.
        let now = Utc::now();
        let window = format!(
            "{}-{}",
            now.format("%H:%M"),
            (now + chrono::Duration::minutes(5)).format("%H:%M")
        );
        set(&m.db, KEY_QUIET_WINDOW, &window).await;
        m.sat_b.release_all();
        let row = wait_finished(&m, id).await;
        assert_eq!(row.state, "skipped", "{:?}", row.note);
        assert!(m.sat_b.set_wifi_calls().is_empty());
        assert!(changes::pending_change_db(&m.db).await.unwrap().is_none());
        let closed: String =
            sqlx::query_scalar("SELECT status FROM changes ORDER BY created_at DESC LIMIT 1")
                .fetch_one(&m.db)
                .await
                .unwrap();
        assert_eq!(closed, changes::STATUS_FAILED);
    }

    /// r4 #2: a failed restore stays pending as restore_failed, waits for
    /// its retry time, and is written back once the constraint lifts.
    #[tokio::test]
    async fn mesh_failed_restore_stays_pending_and_is_retried() {
        let m = mesh(true).await;
        let state = app_state(&m);
        let c = fixed_and_pending(&m).await;
        set(&m.db, KEY_MANAGE_ENABLED, "0").await;
        assert_eq!(changes::expire_due(&state, due_after_window()).await, 1);
        let failed = changes::load_db(&m.db, &c.id).await.unwrap().unwrap();
        assert_eq!(failed.status, changes::STATUS_PENDING);
        assert_eq!(
            failed.restore_state.as_deref(),
            Some(changes::RESTORE_FAILED)
        );
        assert_eq!(failed.restore_attempts, 1);
        assert!(failed.restore_error.is_some());
        assert!(failed.next_restore_at.is_some());
        // Still the one pending change: nothing else may start.
        poll(&m).await;
        assert!(matches!(
            start_reboot(&m.db, &m.manager, &m.sat_a.addr).await,
            Err(StartError::Refused(Refusal::ChangePending { .. }))
        ));
        // Not retried before its retry time.
        assert_eq!(changes::expire_due(&state, due_after_window()).await, 0);
        assert_eq!(
            changes::load_db(&m.db, &c.id)
                .await
                .unwrap()
                .unwrap()
                .restore_attempts,
            1
        );
        // Writes allowed again: the next watchdog pass restores.
        set(&m.db, KEY_MANAGE_ENABLED, "1").await;
        let later = Utc::now() + chrono::Duration::hours(1);
        assert_eq!(changes::expire_due(&state, later).await, 1);
        let done = changes::load_db(&m.db, &c.id).await.unwrap().unwrap();
        assert_eq!(done.status, changes::STATUS_ROLLED_BACK, "{}", done.result);
        assert!(done.restore_state.is_none());
        assert!(done.result.contains("1 failed attempt"), "{}", done.result);
        assert_eq!(m.sat_b.radio("wl0", "bandwidth").as_deref(), Some("80"));
        assert_eq!(m.sat_b.set_wifi_calls().len(), 2);
    }

    /// r4 #2: an unreachable node or an exhausted login budget leaves the
    /// change pending too; Confirm then keeps the current settings.
    #[tokio::test]
    async fn mesh_restore_failure_on_an_exhausted_budget_can_be_confirmed() {
        let m = mesh(true).await;
        let c = fixed_and_pending(&m).await;
        // New process without a session, and no login left this hour.
        let mut state = app_state(&m);
        state.mesh_manager = restarted(m.macs.clone());
        crate::mesh_manage::init(&m.db, &state.mesh_manager).await;
        state
            .mesh_manager
            .clients
            .ledger()
            .consume_for_test(&m.sat_b.addr, 1)
            .await;
        assert_eq!(changes::expire_due(&state, due_after_window()).await, 1);
        let failed = changes::load_db(&m.db, &c.id).await.unwrap().unwrap();
        assert_eq!(failed.status, changes::STATUS_PENDING);
        assert_eq!(
            failed.restore_state.as_deref(),
            Some(changes::RESTORE_FAILED)
        );
        assert!(
            failed
                .restore_error
                .as_deref()
                .unwrap_or("")
                .contains("budget"),
            "{:?}",
            failed.restore_error
        );
        assert_eq!(m.sat_b.set_wifi_calls().len(), 1);
        let kept = changes::confirm_change(&state, &c.id).await.unwrap();
        assert_eq!(kept.status, changes::STATUS_CONFIRMED);
        assert!(kept.restore_state.is_none());
        assert_eq!(m.sat_b.radio("wl0", "bandwidth").as_deref(), Some("160"));
    }

    /// r4 #2: the restore is not held back by the quiet window.
    #[tokio::test]
    async fn mesh_restore_runs_inside_the_quiet_window() {
        let m = mesh(true).await;
        let state = app_state(&m);
        let c = fixed_and_pending(&m).await;
        let now = Utc::now();
        let window = format!(
            "{}-{}",
            now.format("%H:%M"),
            (now + chrono::Duration::minutes(10)).format("%H:%M")
        );
        set(&m.db, KEY_QUIET_WINDOW, &window).await;
        assert_eq!(changes::expire_due(&state, due_after_window()).await, 1);
        let done = changes::load_db(&m.db, &c.id).await.unwrap().unwrap();
        assert_eq!(done.status, changes::STATUS_ROLLED_BACK, "{}", done.result);
        assert_eq!(m.sat_b.radio("wl0", "bandwidth").as_deref(), Some("80"));
    }

    /// r4 #2: a Fix is refused when the rolling hour has no login left for
    /// its automatic restore.
    #[tokio::test]
    async fn mesh_fix_refused_without_an_hourly_login_for_its_restore() {
        let m = mesh(true).await;
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        poll(&m).await;
        // The poll used one of the two logins of the rolling hour.
        m.manager
            .clients
            .ledger()
            .consume_for_test(&m.sat_b.addr, 1)
            .await;
        assert!(matches!(
            start_fix(&m.db, &m.manager, &m.sat_b.addr).await,
            Err(StartError::Refused(Refusal::RestoreLoginCapacity))
        ));
        assert!(m.sat_b.set_wifi_calls().is_empty());
        assert!(changes::pending_change_db(&m.db).await.unwrap().is_none());
    }

    /// r4 #4: Fix of the primary reads the primary's MAC from the device
    /// and refuses another device on its address.
    #[tokio::test]
    async fn mesh_fix_refuses_a_primary_with_another_mac() {
        let m = mesh(true).await;
        m.primary.set_radio("wl0", "bandwidth", "80");
        poll(&m).await;
        m.primary.set_topology(serde_json::json!({
            "ip": m.primary.addr, "mac": "02:00:00:00:00:99", "name": "Primary",
            "leafs": [
                {"ip": m.sat_a.addr, "mac": "02:00:00:00:00:02", "link_type": "wired"},
                {"ip": m.sat_b.addr, "mac": "02:00:00:00:00:03", "link_type": "wired"}
            ]
        }));
        let id = start_fix(&m.db, &m.manager, &m.primary.addr)
            .await
            .unwrap()
            .expect("admitted on the last poll");
        let row = wait_finished(&m, id).await;
        assert_ne!(row.state, "ok");
        assert!(
            row.note.as_deref().unwrap_or("").contains("identity"),
            "{:?}",
            row.note
        );
        assert!(m.primary.set_wifi_calls().is_empty());
        assert!(changes::pending_change_db(&m.db).await.unwrap().is_none());
    }

    /// r4 #4: the primary's live MAC is checked before a reboot is sent.
    #[tokio::test]
    async fn mesh_reboot_refuses_a_primary_with_another_mac() {
        let m = mesh(true).await;
        poll(&m).await;
        m.primary.set_topology(serde_json::json!({
            "ip": m.primary.addr, "mac": "02:00:00:00:00:99",
            "leafs": [
                {"ip": m.sat_a.addr, "mac": "02:00:00:00:00:02", "link_type": "wired"},
                {"ip": m.sat_b.addr, "mac": "02:00:00:00:00:03", "link_type": "wired"}
            ]
        }));
        let id = start_reboot(&m.db, &m.manager, &m.primary.addr)
            .await
            .expect("admitted on the last poll");
        let row = wait_finished(&m, id).await;
        assert_eq!(row.state, "refused", "{:?}", row.note);
        assert!(
            row.note.as_deref().unwrap_or("").contains("identity"),
            "{:?}",
            row.note
        );
        assert!(!row.reboot_sent);
        assert_eq!(m.primary.reboots(), 0);
    }

    /// r4 #4: the restore of a primary Fix checks the primary's live MAC.
    #[tokio::test]
    async fn mesh_restore_refuses_a_primary_with_another_mac() {
        let m = mesh(true).await;
        let state = app_state(&m);
        m.primary.set_radio("wl0", "bandwidth", "80");
        poll(&m).await;
        let id = start_fix(&m.db, &m.manager, &m.primary.addr)
            .await
            .unwrap()
            .expect("fix starts");
        assert_eq!(wait_finished(&m, id).await.state, "ok");
        let c = changes::pending_change_db(&m.db).await.unwrap().unwrap();
        m.primary.set_topology(serde_json::json!({
            "ip": m.primary.addr, "mac": "02:00:00:00:00:99", "leafs": []
        }));
        assert_eq!(changes::expire_due(&state, due_after_window()).await, 1);
        let done = changes::load_db(&m.db, &c.id).await.unwrap().unwrap();
        assert_eq!(done.restore_state.as_deref(), Some(changes::RESTORE_FAILED));
        assert!(done.result.contains("identity"), "{}", done.result);
        assert_eq!(m.primary.set_wifi_calls().len(), 1);
    }

    /// r4 #5: the Fix is refused when the desired settings differ from the
    /// target the dialog showed, or changed after the poll it showed.
    #[tokio::test]
    async fn mesh_fix_refused_when_the_desired_target_changed() {
        let m = mesh(true).await;
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        let snap = poll(&m).await;
        let shown = snap.node(&m.sat_b.addr).unwrap().target.clone();
        let mut other = shown.clone();
        other.band5_channel = "36".into();
        assert!(matches!(
            super::start_fix(&m.db, &m.manager, &m.sat_b.addr, snap.polled_at, &other).await,
            Err(StartError::Refused(Refusal::DesiredChanged))
        ));
        // The desired channel changes after the poll the dialog showed.
        let mut desired = MeshConfig::load(&m.db).await.desired;
        desired.radio.band5_channel = "36".into();
        set(
            &m.db,
            KEY_DESIRED_STATE,
            &serde_json::to_string(&desired).unwrap(),
        )
        .await;
        assert!(matches!(
            super::start_fix(&m.db, &m.manager, &m.sat_b.addr, snap.polled_at, &shown).await,
            Err(StartError::Refused(Refusal::DesiredChanged))
        ));
        // Even a dialog that already knows the new target: the poll's drift
        // was computed against the old one.
        let new_target = MeshConfig::load(&m.db)
            .await
            .desired
            .radio_for(&m.sat_b.addr);
        assert!(matches!(
            super::start_fix(
                &m.db,
                &m.manager,
                &m.sat_b.addr,
                snap.polled_at,
                &new_target
            )
            .await,
            Err(StartError::Refused(Refusal::DesiredChanged))
        ));
        assert!(m.sat_b.set_wifi_calls().is_empty());
    }

    /// r4 #5: a field that drifted after the confirmed poll is not written.
    #[tokio::test]
    async fn mesh_fix_writes_only_the_drift_the_operator_saw() {
        let m = mesh(true).await;
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        poll(&m).await;
        m.sat_b.set_radio("wl0", "channel", "149");
        let id = start_fix(&m.db, &m.manager, &m.sat_b.addr)
            .await
            .unwrap()
            .expect("fix starts");
        let row = wait_finished(&m, id).await;
        assert_eq!(row.state, "failed", "{:?}", row.note);
        assert!(
            row.note.as_deref().unwrap_or("").contains("band5_channel"),
            "{:?}",
            row.note
        );
        assert!(m.sat_b.set_wifi_calls().is_empty());
    }

    /// r4 #6: a restore finds the node already on its saved settings and
    /// sends nothing.
    #[tokio::test]
    async fn mesh_restore_is_idempotent() {
        let m = mesh(true).await;
        let state = app_state(&m);
        let c = fixed_and_pending(&m).await;
        // Someone already put the old width back.
        m.sat_b.set_radio("wl0", "bandwidth", "80");
        assert_eq!(changes::expire_due(&state, due_after_window()).await, 1);
        let done = changes::load_db(&m.db, &c.id).await.unwrap().unwrap();
        assert_eq!(done.status, changes::STATUS_ROLLED_BACK, "{}", done.result);
        let rollback = done.steps.iter().find(|s| s.key == "rollback").unwrap();
        assert!(
            rollback
                .detail
                .as_deref()
                .unwrap_or("")
                .contains("nothing sent"),
            "{:?}",
            rollback.detail
        );
        assert_eq!(m.sat_b.set_wifi_calls().len(), 1);
    }
}
