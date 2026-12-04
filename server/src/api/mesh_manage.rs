//! Xiaomi mesh health endpoints (#941). Read-only: nothing here writes to a
//! router or changes settings.
//!
//! - `GET /mesh/manage/state`             desired vs actual, health, login budget
//! - `GET /mesh/manage/config`            effective monitoring configuration
//! - `GET /mesh/manage/latency?hours=24`  login latency history per node

use axum::{
    extract::{Query, State},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::AppState;
use crate::mesh_manage::{
    desired::{DesiredState, DriftItem},
    store, MeshConfig, MeshSnapshot, NodeSnapshot, UntrustedNode,
};

// ── Config ──────────────────────────────────────────────────

/// Effective monitoring configuration (from `settings`, defaults applied).
#[derive(Debug, Serialize)]
pub struct MeshHealthConfig {
    pub monitor_enabled: bool,
    pub poll_interval_minutes: u32,
    pub login_budget_per_day: u32,
    pub desired: DesiredState,
}

impl From<&MeshConfig> for MeshHealthConfig {
    fn from(c: &MeshConfig) -> Self {
        Self {
            monitor_enabled: c.monitor_enabled,
            poll_interval_minutes: c.poll_interval_minutes,
            login_budget_per_day: c.login_budget_per_day,
            desired: c.desired.clone(),
        }
    }
}

/// GET /api/v1/mesh/manage/config
pub async fn get_config(State(state): State<AppState>) -> Json<MeshHealthConfig> {
    Json(MeshHealthConfig::from(&MeshConfig::load(&state.db).await))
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
pub struct NodeView {
    #[serde(flatten)]
    pub node: NodeSnapshot,
    pub login_budget: LoginBudgetView,
}

#[derive(Debug, Serialize)]
pub struct MeshHealthState {
    pub configured: bool,
    pub config: MeshHealthConfig,
    pub polled_at: Option<DateTime<Utc>>,
    pub topology_ok: Option<bool>,
    pub topology_error: Option<String>,
    pub expected_satellites: u32,
    pub satellites_seen: Option<u32>,
    pub mesh_drift: Vec<DriftItem>,
    pub nodes: Vec<NodeView>,
    /// Topology entries that failed the identity check (never polled).
    pub untrusted_nodes: Vec<UntrustedNode>,
}

/// GET /api/v1/mesh/manage/state
///
/// Reads the poller's cache and SQLite only; no router traffic.
pub async fn get_state(State(state): State<AppState>) -> Json<MeshHealthState> {
    let cfg = MeshConfig::load(&state.db).await;
    let ledger = state.xiaomi_clients.ledger();
    let snapshot: Option<MeshSnapshot> = state.mesh_manager.snapshot();

    let nodes = snapshot
        .iter()
        .flat_map(|s| s.nodes.iter())
        .map(|n| {
            let usage = ledger.usage(&n.ip);
            let limit = ledger.limit();
            NodeView {
                node: n.clone(),
                login_budget: LoginBudgetView {
                    used: usage.attempts,
                    limit,
                    remaining: limit.saturating_sub(usage.attempts),
                    refused: usage.refused,
                },
            }
        })
        .collect();

    Json(MeshHealthState {
        configured: cfg.can_poll(),
        config: MeshHealthConfig::from(&cfg),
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
        untrusted_nodes: snapshot
            .as_ref()
            .map(|s| s.untrusted.clone())
            .unwrap_or_default(),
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
