//! Xiaomi mesh management endpoints (#941).
//!
//! - `GET  /mesh/manage/state`              desired vs actual, guards, budget
//! - `GET  /mesh/manage/config`             management settings
//! - `PUT  /mesh/manage/config`             save management settings
//! - `GET  /mesh/manage/latency?hours=24`   login latency history per node
//! - `GET  /mesh/manage/actions`            recent actions
//! - `POST /mesh/manage/fix`                re-apply radio settings (drifted nodes only)
//! - `POST /mesh/manage/nodes/{ip}/reboot`  guarded reboot of one node

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

use super::{AppError, AppState};
use crate::mesh_manage::{
    actions::{self, StartError},
    desired::DesiredState,
    guards::{QuietWindow, Refusal, REBOOT_COOLDOWN},
    store, MeshConfig, MeshSnapshot, NodeSnapshot, RunningAction, KEY_DESIRED_STATE,
    KEY_LOGIN_BUDGET, KEY_MANAGE_ENABLED, KEY_MONITOR_ENABLED, KEY_POLL_MINUTES, KEY_QUIET_WINDOW,
    MAX_LOGIN_BUDGET, MAX_POLL_MINUTES, MIN_LOGIN_BUDGET, MIN_POLL_MINUTES,
};

// ── Roles ───────────────────────────────────────────────────

/// Server-side role check for the mutating mesh endpoints. Configuration
/// (including the management switch) needs `admin`; Fix and Reboot need
/// `admin` or `operator`. `read-only` sessions get 403.
async fn require_role(
    state: &AppState,
    headers: &HeaderMap,
    allowed: &[&str],
) -> Result<(), Response> {
    super::auth::require_role(&state.db, headers, allowed, "change mesh management").await
}

const CONFIG_ROLES: &[&str] = &["admin"];
const ACTION_ROLES: &[&str] = &["admin", "operator"];

// ── Config ──────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct MeshManageConfig {
    pub manage_enabled: bool,
    pub monitor_enabled: bool,
    pub poll_interval_minutes: u32,
    pub login_budget_per_day: u32,
    pub quiet_window: String,
    pub desired: DesiredState,
}

impl From<&MeshConfig> for MeshManageConfig {
    fn from(c: &MeshConfig) -> Self {
        Self {
            manage_enabled: c.manage_enabled,
            monitor_enabled: c.monitor_enabled,
            poll_interval_minutes: c.poll_interval_minutes,
            login_budget_per_day: c.login_budget_per_day,
            quiet_window: c.quiet_window.to_string(),
            desired: c.desired.clone(),
        }
    }
}

/// Partial update; omitted fields keep their value.
#[derive(Debug, Deserialize)]
pub struct UpdateMeshManageConfig {
    pub manage_enabled: Option<bool>,
    pub monitor_enabled: Option<bool>,
    pub poll_interval_minutes: Option<u32>,
    pub login_budget_per_day: Option<u32>,
    pub quiet_window: Option<String>,
    pub desired: Option<DesiredState>,
}

fn flag(v: bool) -> &'static str {
    if v {
        "1"
    } else {
        "0"
    }
}

/// GET /api/v1/mesh/manage/config
pub async fn get_config(State(state): State<AppState>) -> Json<MeshManageConfig> {
    Json(MeshManageConfig::from(&MeshConfig::load(&state.db).await))
}

/// PUT /api/v1/mesh/manage/config
pub async fn update_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<UpdateMeshManageConfig>,
) -> Response {
    if let Err(resp) = require_role(&state, &headers, CONFIG_ROLES).await {
        return resp;
    }
    match save_config(&state, body).await {
        Ok(cfg) => Json(cfg).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn save_config(
    state: &AppState,
    body: UpdateMeshManageConfig,
) -> Result<MeshManageConfig, AppError> {
    // Validate everything before writing anything.
    if let Some(m) = body.poll_interval_minutes {
        if !(MIN_POLL_MINUTES..=MAX_POLL_MINUTES).contains(&m) {
            return Err(AppError::Validation(format!(
                "poll_interval_minutes must be between {MIN_POLL_MINUTES} and {MAX_POLL_MINUTES}"
            )));
        }
    }
    if let Some(b) = body.login_budget_per_day {
        if !(MIN_LOGIN_BUDGET..=MAX_LOGIN_BUDGET).contains(&b) {
            return Err(AppError::Validation(format!(
                "login_budget_per_day must be between {MIN_LOGIN_BUDGET} and {MAX_LOGIN_BUDGET}"
            )));
        }
    }
    let window = match &body.quiet_window {
        Some(w) => Some(QuietWindow::parse(w).map_err(AppError::Validation)?),
        None => None,
    };
    if let Some(d) = &body.desired {
        d.validate().map_err(AppError::Validation)?;
    }

    let mut writes: Vec<(&str, String)> = Vec::new();
    if let Some(v) = body.manage_enabled {
        writes.push((KEY_MANAGE_ENABLED, flag(v).to_string()));
    }
    if let Some(w) = window {
        writes.push((KEY_QUIET_WINDOW, w.to_string()));
    }
    if let Some(v) = body.monitor_enabled {
        writes.push((KEY_MONITOR_ENABLED, flag(v).to_string()));
    }
    if let Some(m) = body.poll_interval_minutes {
        writes.push((KEY_POLL_MINUTES, m.to_string()));
    }
    if let Some(b) = body.login_budget_per_day {
        writes.push((KEY_LOGIN_BUDGET, b.to_string()));
    }
    if let Some(d) = &body.desired {
        let json = serde_json::to_string(d).map_err(|e| AppError::Internal(e.to_string()))?;
        writes.push((KEY_DESIRED_STATE, json));
    }

    // All values in one transaction, under the write gate: no router write
    // runs while they change, and a failure part-way changes nothing (in
    // particular it cannot leave writes enabled with the old desired state).
    let gate = state.mesh_manager.lock_writes().await;
    let mut tx = state.db.begin().await.map_err(AppError::Database)?;
    for (key, value) in &writes {
        sqlx::query(
            "INSERT INTO settings (key, value) VALUES (?, ?) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(key)
        .bind(value)
        .execute(&mut *tx)
        .await
        .map_err(AppError::Database)?;
    }
    tx.commit().await.map_err(AppError::Database)?;
    drop(gate);
    if let Some(v) = body.manage_enabled {
        tracing::info!(manage_enabled = v, "Mesh management toggled");
    }
    if let Some(b) = body.login_budget_per_day {
        state.xiaomi_clients.ledger().set_limit(b);
    }
    Ok(MeshManageConfig::from(&MeshConfig::load(&state.db).await))
}

// ── State ───────────────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct LoginBudgetView {
    pub used: u32,
    pub limit: u32,
    pub remaining: u32,
    pub refused: u32,
}

#[derive(Debug, Serialize)]
pub struct RebootGuardView {
    pub allowed: bool,
    pub code: Option<String>,
    pub reason: Option<String>,
    pub cooldown_until: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
pub struct NodeView {
    #[serde(flatten)]
    pub node: NodeSnapshot,
    pub login_budget: LoginBudgetView,
    pub reboot: RebootGuardView,
    pub last_reboot_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
pub struct MeshManageState {
    pub configured: bool,
    pub config: MeshManageConfig,
    pub polled_at: Option<DateTime<Utc>>,
    pub topology_ok: Option<bool>,
    pub topology_error: Option<String>,
    pub expected_satellites: u32,
    pub satellites_seen: Option<u32>,
    pub mesh_drift: Vec<crate::mesh_manage::desired::DriftItem>,
    pub nodes: Vec<NodeView>,
    pub fixable_nodes: Vec<String>,
    /// Topology entries that failed the identity check (never polled).
    pub untrusted_nodes: Vec<crate::mesh_manage::UntrustedNode>,
    pub fix: RebootGuardView,
    pub running_action: Option<RunningAction>,
    pub recent_actions: Vec<store::ActionRow>,
}

fn guard_view(result: Result<(), Refusal>) -> RebootGuardView {
    match result {
        Ok(()) => RebootGuardView {
            allowed: true,
            code: None,
            reason: None,
            cooldown_until: None,
        },
        Err(r) => RebootGuardView {
            allowed: false,
            code: Some(r.code().to_string()),
            reason: Some(r.to_string()),
            cooldown_until: match r {
                Refusal::Cooldown { until } => Some(until),
                _ => None,
            },
        },
    }
}

/// GET /api/v1/mesh/manage/state
pub async fn get_state(State(state): State<AppState>) -> Json<MeshManageState> {
    let cfg = MeshConfig::load(&state.db).await;
    let manager = &state.mesh_manager;
    let ledger = state.xiaomi_clients.ledger();
    let snapshot: Option<MeshSnapshot> = manager.snapshot();
    let busy = manager.action_busy();

    let mut nodes = Vec::new();
    let mut fixable_nodes = Vec::new();
    for n in snapshot.iter().flat_map(|s| s.nodes.iter()) {
        let usage = ledger.usage(&n.ip);
        let guard = actions::reboot_guard(&state.db, manager, &cfg, &n.ip, busy).await;
        let last_reboot_at = store::last_reboot_sent(&state.db, &n.ip)
            .await
            .ok()
            .flatten();
        // Show the cooldown even when another refusal comes first.
        let mut view = guard_view(guard);
        if view.cooldown_until.is_none() {
            view.cooldown_until = last_reboot_at
                .map(|t| t + REBOOT_COOLDOWN)
                .filter(|until| *until > Utc::now());
        }
        if !n.ignored && n.api_ok && n.drift.iter().any(|d| d.fixable) {
            fixable_nodes.push(n.ip.clone());
        }
        nodes.push(NodeView {
            node: n.clone(),
            login_budget: LoginBudgetView {
                used: usage.attempts,
                limit: ledger.limit(),
                remaining: ledger.limit().saturating_sub(usage.attempts),
                refused: usage.refused,
            },
            reboot: view,
            last_reboot_at,
        });
    }

    let fix = guard_view(crate::mesh_manage::guards::check_fix(
        Utc::now(),
        cfg.manage_enabled,
        busy,
        cfg.quiet_window,
    ));

    Json(MeshManageState {
        configured: cfg.can_poll(),
        config: MeshManageConfig::from(&cfg),
        polled_at: snapshot.as_ref().map(|s| s.polled_at),
        topology_ok: snapshot.as_ref().map(|s| s.topology_ok),
        topology_error: snapshot.as_ref().and_then(|s| s.topology_error.clone()),
        expected_satellites: cfg.desired.expected_satellites,
        satellites_seen: snapshot.as_ref().map(|s| s.satellites_seen),
        mesh_drift: snapshot
            .as_ref()
            .map(|s| s.mesh_drift.clone())
            .unwrap_or_default(),
        nodes,
        fixable_nodes,
        untrusted_nodes: snapshot
            .as_ref()
            .map(|s| s.untrusted.clone())
            .unwrap_or_default(),
        fix,
        running_action: manager.running_action(),
        recent_actions: store::recent_actions(&state.db, 20).await,
    })
}

// ── History ─────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct LatencyQuery {
    pub hours: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct LatencyResponse {
    pub hours: i64,
    pub nodes: std::collections::BTreeMap<String, Vec<store::LoginSample>>,
}

/// GET /api/v1/mesh/manage/latency
pub async fn latency(
    State(state): State<AppState>,
    Query(q): Query<LatencyQuery>,
) -> Json<LatencyResponse> {
    let hours = q.hours.unwrap_or(24).clamp(1, 24 * 30);
    Json(LatencyResponse {
        hours,
        nodes: store::latency_history(&state.db, hours).await,
    })
}

/// GET /api/v1/mesh/manage/actions
pub async fn list_actions(State(state): State<AppState>) -> Json<Vec<store::ActionRow>> {
    Json(store::recent_actions(&state.db, 100).await)
}

// ── Actions ─────────────────────────────────────────────────

#[derive(Debug, Serialize)]
struct RefusalBody {
    code: &'static str,
    message: String,
    refusal: Refusal,
}

fn start_error(e: StartError) -> Response {
    match e {
        StartError::Refused(r) => {
            let status = match r {
                Refusal::ManagementDisabled => StatusCode::FORBIDDEN,
                _ => StatusCode::CONFLICT,
            };
            (
                status,
                Json(RefusalBody {
                    code: r.code(),
                    message: r.to_string(),
                    refusal: r,
                }),
            )
                .into_response()
        }
        StartError::Internal(msg) => AppError::Internal(msg).into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct FixRequest {
    pub node: IpAddr,
    pub confirmed: bool,
    pub observed_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
pub struct RebootRequest {
    pub confirmed: bool,
    pub observed_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub struct ActionStarted {
    pub action_ids: Vec<i64>,
    pub message: String,
}

/// POST /api/v1/mesh/manage/fix
pub async fn fix(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<FixRequest>,
) -> Response {
    if let Err(resp) = require_role(&state, &headers, ACTION_ROLES).await {
        return resp;
    }
    if !body.confirmed {
        return AppError::Validation("Explicit confirmation is required.".into()).into_response();
    }
    match actions::start_fix(
        &state.db,
        &state.mesh_manager,
        &body.node.to_string(),
        body.observed_at,
    )
    .await
    {
        Ok(None) => (
            StatusCode::OK,
            Json(ActionStarted {
                action_ids: Vec::new(),
                message: "No node needs a fix.".to_string(),
            }),
        )
            .into_response(),
        Ok(Some(id)) => (
            StatusCode::ACCEPTED,
            Json(ActionStarted {
                message: format!("Fix started for {}.", body.node),
                action_ids: vec![id],
            }),
        )
            .into_response(),
        Err(e) => start_error(e),
    }
}

/// POST /api/v1/mesh/manage/nodes/{ip}/reboot
pub async fn reboot(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(ip): Path<IpAddr>,
    Json(body): Json<RebootRequest>,
) -> Response {
    if let Err(resp) = require_role(&state, &headers, ACTION_ROLES).await {
        return resp;
    }
    if !body.confirmed {
        return AppError::Validation("Explicit confirmation is required.".into()).into_response();
    }
    let ip = ip.to_string();
    let known = state
        .mesh_manager
        .snapshot()
        .is_some_and(|s| s.node(&ip).is_some());
    if !known {
        actions::record_refusal(
            &state.db,
            "reboot",
            &ip,
            &crate::mesh_manage::guards::Refusal::UnknownNode,
        )
        .await;
        return AppError::NotFound.into_response();
    }
    match actions::start_reboot(&state.db, &state.mesh_manager, &ip, body.observed_at).await {
        Ok(id) => (
            StatusCode::ACCEPTED,
            Json(ActionStarted {
                action_ids: vec![id],
                message: format!("Reboot of {ip} requested; verification takes up to 10 minutes."),
            }),
        )
            .into_response(),
        Err(e) => start_error(e),
    }
}
