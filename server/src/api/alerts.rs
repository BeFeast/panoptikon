use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use sqlx::Row;

use super::{AppError, AppState};

/// An alert as returned by the API.
#[derive(Debug, Serialize, Deserialize)]
pub struct Alert {
    pub id: String,
    #[serde(rename = "type")]
    pub alert_type: String,
    pub device_id: Option<String>,
    pub agent_id: Option<String>,
    pub message: String,
    pub details: Option<String>,
    pub is_read: bool,
    pub severity: String,
    pub acknowledged_at: Option<String>,
    pub acknowledged_by: Option<String>,
    pub created_at: String,
    /// When the problem of this alert was over; `None` while it is open and
    /// for alerts that report no problem.
    pub resolved_at: Option<String>,
}

/// Query parameters for listing alerts.
#[derive(Debug, Deserialize)]
pub struct ListAlertsQuery {
    /// If true, only return unread alerts.
    pub unread_only: Option<bool>,
    /// Maximum number of alerts to return.
    pub limit: Option<i64>,
    /// Filter by status: active, acknowledged, all (default: all).
    pub status: Option<String>,
    /// Filter by severity: INFO, WARNING, CRITICAL.
    pub severity: Option<String>,
    /// Filter by alert type: new_device, device_online, device_offline, agent_offline, high_bandwidth.
    #[serde(rename = "type")]
    pub alert_type: Option<String>,
    /// Only alerts of this device.
    pub device_id: Option<String>,
}

/// Request body for acknowledging an alert.
#[derive(Debug, Deserialize)]
pub struct AcknowledgeBody {
    pub note: Option<String>,
}

impl Alert {
    fn from_row(row: sqlx::sqlite::SqliteRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            alert_type: row.try_get("type")?,
            device_id: row.try_get("device_id")?,
            agent_id: row.try_get("agent_id")?,
            message: row.try_get("message")?,
            details: row.try_get("details")?,
            is_read: row.try_get::<i32, _>("is_read").unwrap_or(0) != 0,
            severity: row
                .try_get::<String, _>("severity")
                .unwrap_or_else(|_| "WARNING".to_string()),
            acknowledged_at: row.try_get("acknowledged_at").unwrap_or(None),
            acknowledged_by: row.try_get("acknowledged_by").unwrap_or(None),
            created_at: row.try_get("created_at")?,
            resolved_at: row.try_get("resolved_at")?,
        })
    }
}

/// GET /api/v1/alerts — list alerts.
pub async fn list(
    State(state): State<AppState>,
    Query(params): Query<ListAlertsQuery>,
) -> Result<Json<Vec<Alert>>, AppError> {
    let limit = params.limit.unwrap_or(50);
    let unread_only = params.unread_only.unwrap_or(false);

    // Build dynamic query with filters
    let mut conditions: Vec<String> = Vec::new();

    if unread_only {
        conditions.push("is_read = 0".to_string());
    }

    // Status filter
    match params.status.as_deref() {
        Some("active") => conditions.push("acknowledged_at IS NULL".to_string()),
        Some("acknowledged") => conditions.push("acknowledged_at IS NOT NULL".to_string()),
        _ => {} // "all" or default — no filter
    }

    // Severity filter
    if let Some(ref sev) = params.severity {
        let sev_upper = sev.to_uppercase();
        if matches!(sev_upper.as_str(), "INFO" | "WARNING" | "CRITICAL") {
            conditions.push(format!("severity = '{sev_upper}'"));
        }
    }

    // Alert type filter
    if let Some(ref alert_type) = params.alert_type {
        let t = alert_type.to_lowercase();
        if matches!(
            t.as_str(),
            "new_device"
                | "device_online"
                | "device_offline"
                | "agent_offline"
                | "high_bandwidth"
                | "certificate_expiring"
        ) {
            conditions.push(format!("type = '{t}'"));
        }
    }

    let device_id = params.device_id.as_deref().filter(|d| !d.is_empty());
    if device_id.is_some() {
        conditions.push("device_id = ?".to_string());
    }

    let where_clause = if conditions.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conditions.join(" AND "))
    };

    let query_str = format!(
        r#"SELECT id, type, device_id, agent_id, message, details, is_read, severity, acknowledged_at, acknowledged_by, created_at, resolved_at
         FROM alerts {where_clause} ORDER BY created_at DESC LIMIT ?"#
    );

    let mut query = sqlx::query(&query_str);
    if let Some(d) = device_id {
        query = query.bind(d);
    }
    let rows = query.bind(limit).fetch_all(&state.db).await.map_err(|e| {
        tracing::error!("Failed to list alerts: {e}");
        AppError::Internal(e.to_string())
    })?;

    let alerts: Vec<Alert> = rows
        .into_iter()
        .filter_map(|r| Alert::from_row(r).ok())
        .collect();

    Ok(Json(alerts))
}

/// One group of alerts: same type for the same device (or agent).
#[derive(Debug, Serialize, Deserialize, PartialEq, sqlx::FromRow)]
pub struct AlertGroup {
    /// Stable key: `type:device:<id>`, `type:agent:<id>` or `type:none`.
    pub key: String,
    #[serde(rename = "type")]
    pub alert_type: String,
    pub device_id: Option<String>,
    pub device_name: Option<String>,
    pub agent_id: Option<String>,
    /// Highest severity of the open problems in the group, else `INFO`.
    pub severity: String,
    /// The group had problems, and all of them are over.
    pub solved: bool,
    pub count: i64,
    pub unread: i64,
    pub first_at: String,
    pub last_at: String,
    /// Id and message of the newest open problem, else of the newest alert.
    pub latest_id: String,
    pub latest_message: String,
}

/// `GET /api/v1/alerts/groups` response.
#[derive(Debug, Serialize, Deserialize)]
pub struct AlertGroups {
    /// Alerts considered (after the status filter).
    pub total: i64,
    pub groups: Vec<AlertGroup>,
}

#[derive(Debug, Deserialize)]
pub struct AlertGroupsQuery {
    /// active (default): not acknowledged; all: every alert.
    pub status: Option<String>,
}

/// Group in SQLite and look up only the labels referenced by the result.
pub async fn load_alert_groups(
    db: &sqlx::SqlitePool,
    status: Option<&str>,
) -> Result<AlertGroups, sqlx::Error> {
    let filter = if status == Some("all") {
        ""
    } else {
        "WHERE acknowledged_at IS NULL"
    };
    let groups: Vec<AlertGroup> = sqlx::query_as(&format!(
        r#"
        WITH ranked AS (
            SELECT id, type, device_id, agent_id, created_at, is_read,
                   resolved_at IS NOT NULL AND severity <> 'INFO' AS is_over,
                   CASE WHEN resolved_at IS NOT NULL THEN 1
                        WHEN severity = 'CRITICAL' THEN 3
                        WHEN severity = 'WARNING' THEN 2
                        ELSE 1 END AS severity_rank,
                   row_number() OVER (
                       PARTITION BY type, device_id, CASE WHEN device_id IS NULL THEN agent_id END
                       ORDER BY resolved_at IS NULL AND severity <> 'INFO' DESC, created_at DESC,
                                -- the report of an end, when it has the time of its problem
                                severity = 'INFO' DESC, id DESC
                   ) AS newest
            FROM alerts {filter}
        ), grouped AS (
            SELECT type, device_id, CASE WHEN device_id IS NULL THEN agent_id END AS group_agent,
                   count(*) AS count, sum(CASE WHEN is_read = 0 THEN 1 ELSE 0 END) AS unread,
                   min(created_at) AS first_at, max(created_at) AS last_at,
                   max(severity_rank) AS severity_rank, max(is_over) AS any_over,
                   max(CASE WHEN newest = 1 THEN id END) AS latest_id
            FROM ranked
            GROUP BY type, device_id, group_agent
        )
        SELECT g.type || CASE
                   WHEN g.device_id IS NOT NULL THEN ':device:' || g.device_id
                   WHEN g.group_agent IS NOT NULL THEN ':agent:' || g.group_agent
                   ELSE ':none'
               END AS key,
               g.type AS alert_type, g.device_id, a.agent_id,
               COALESCE(NULLIF(d.custom_name, ''), NULLIF(d.name, ''), d.hostname) AS device_name,
               CASE g.severity_rank WHEN 3 THEN 'CRITICAL' WHEN 2 THEN 'WARNING' ELSE 'INFO' END AS severity,
               g.severity_rank = 1 AND g.any_over AS solved,
               g.count, g.unread, g.first_at, g.last_at, g.latest_id, a.message AS latest_message
        FROM grouped g
        JOIN alerts a ON a.id = g.latest_id
        LEFT JOIN devices d ON d.id = g.device_id
        ORDER BY g.severity_rank DESC, g.last_at DESC, key
        "#
    ))
    .fetch_all(db)
    .await?;
    Ok(AlertGroups {
        total: groups.iter().map(|g| g.count).sum(),
        groups,
    })
}

/// GET /api/v1/alerts/groups — alerts folded by type and device.
pub async fn groups(
    State(state): State<AppState>,
    Query(params): Query<AlertGroupsQuery>,
) -> Result<Json<AlertGroups>, AppError> {
    load_alert_groups(&state.db, params.status.as_deref())
        .await
        .map(Json)
        .map_err(|e| {
            tracing::error!("Failed to group alerts: {e}");
            AppError::Internal(e.to_string())
        })
}

/// `GET /api/v1/alerts/counts` response: every alert of the filter is in
/// exactly one of the numbers below `total`.
#[derive(Debug, Serialize, Deserialize, PartialEq, sqlx::FromRow)]
pub struct AlertCounts {
    pub total: i64,
    /// Open problems: not acknowledged and not over.
    pub critical: i64,
    pub warning: i64,
    pub info: i64,
    /// Problems that are over and were not acknowledged.
    pub solved: i64,
    pub acknowledged: i64,
}

#[derive(Debug, Deserialize)]
pub struct AlertCountsQuery {
    /// Only alerts of this device.
    pub device_id: Option<String>,
}

/// Count all alerts (of one device).
pub async fn load_alert_counts(
    db: &sqlx::SqlitePool,
    device_id: Option<&str>,
) -> Result<AlertCounts, sqlx::Error> {
    sqlx::query_as(
        r#"
        WITH a AS (
            SELECT CASE
                WHEN acknowledged_at IS NOT NULL THEN 'acknowledged'
                WHEN severity NOT IN ('CRITICAL', 'WARNING') THEN 'info'
                WHEN resolved_at IS NOT NULL THEN 'solved'
                ELSE lower(severity)
            END AS bucket
            FROM alerts WHERE ?1 IS NULL OR device_id = ?1
        )
        SELECT count(*) AS total,
               count(CASE WHEN bucket = 'critical' THEN 1 END) AS critical,
               count(CASE WHEN bucket = 'warning' THEN 1 END) AS warning,
               count(CASE WHEN bucket = 'info' THEN 1 END) AS info,
               count(CASE WHEN bucket = 'solved' THEN 1 END) AS solved,
               count(CASE WHEN bucket = 'acknowledged' THEN 1 END) AS acknowledged
        FROM a
        "#,
    )
    .bind(device_id)
    .fetch_one(db)
    .await
}

/// GET /api/v1/alerts/counts — numbers per severity over all alerts.
pub async fn counts(
    State(state): State<AppState>,
    Query(params): Query<AlertCountsQuery>,
) -> Result<Json<AlertCounts>, AppError> {
    let device_id = params.device_id.as_deref().filter(|d| !d.is_empty());
    load_alert_counts(&state.db, device_id)
        .await
        .map(Json)
        .map_err(|e| {
            tracing::error!("Failed to count alerts: {e}");
            AppError::Internal(e.to_string())
        })
}

/// What an offline alert is about.
#[derive(Debug, Clone, Copy)]
pub enum OfflineAlert {
    Device,
    Agent,
}

impl OfflineAlert {
    /// Condition for the offline alerts of one device or agent (bind: its id).
    fn condition(self) -> &'static str {
        match self {
            Self::Device => "type = 'device_offline' AND device_id = ?",
            Self::Agent => "type = 'agent_offline' AND agent_id = ?",
        }
    }
}

/// The device or agent is online again: its offline alerts are over.
pub async fn end_offline_alerts<'e, E>(
    executor: E,
    kind: OfflineAlert,
    id: &str,
    now: &str,
) -> Result<(), sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    let condition = kind.condition();
    sqlx::query(&format!(
        "UPDATE alerts SET resolved_at = ? WHERE {condition} AND resolved_at IS NULL"
    ))
    .bind(now)
    .bind(id)
    .execute(executor)
    .await?;
    Ok(())
}

/// The device or agent is offline and gets no new alert (muted, or one was
/// written a short time ago): its last offline alert is a problem again.
/// Without this a device that flaps would look solved while it is offline.
pub async fn reopen_offline_alert<'e, E>(
    executor: E,
    kind: OfflineAlert,
    id: &str,
) -> Result<(), sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    let condition = kind.condition();
    sqlx::query(&format!(
        "UPDATE alerts SET resolved_at = NULL WHERE id = (
             SELECT id FROM alerts WHERE {condition}
             ORDER BY acknowledged_at IS NULL DESC, created_at DESC, id DESC LIMIT 1)"
    ))
    .bind(id)
    .execute(executor)
    .await?;
    Ok(())
}

/// POST /api/v1/alerts/:id/read — mark an alert as read.
pub async fn mark_read(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, AppError> {
    let result = sqlx::query("UPDATE alerts SET is_read = 1 WHERE id = ?")
        .bind(&id)
        .execute(&state.db)
        .await
        .map_err(|e| {
            tracing::error!("Failed to mark alert {id} as read: {e}");
            AppError::Internal(e.to_string())
        })?;

    if result.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }

    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/v1/alerts/:id/unread — mark an alert as unread.
pub async fn mark_unread(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, AppError> {
    let result = sqlx::query("UPDATE alerts SET is_read = 0 WHERE id = ?")
        .bind(&id)
        .execute(&state.db)
        .await
        .map_err(|e| {
            tracing::error!("Failed to mark alert {id} as unread: {e}");
            AppError::Internal(e.to_string())
        })?;

    if result.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }

    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/v1/alerts/mark-all-read — mark all unread alerts as read.
pub async fn mark_all_read(State(state): State<AppState>) -> Result<StatusCode, AppError> {
    sqlx::query("UPDATE alerts SET is_read = 1 WHERE is_read = 0")
        .execute(&state.db)
        .await
        .map_err(|e| {
            tracing::error!("Failed to mark all alerts as read: {e}");
            AppError::Internal(e.to_string())
        })?;

    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/v1/alerts/:id/acknowledge — acknowledge an alert with an optional note.
pub async fn acknowledge(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<AcknowledgeBody>,
) -> Result<StatusCode, AppError> {
    let result = sqlx::query(
        r#"UPDATE alerts SET acknowledged_at = datetime('now'), acknowledged_by = ?, is_read = 1 WHERE id = ?"#,
    )
    .bind(&body.note)
    .bind(&id)
    .execute(&state.db)
    .await
    .map_err(|e| {
        tracing::error!("Failed to acknowledge alert {id}: {e}");
        AppError::Internal(e.to_string())
    })?;

    if result.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }

    Ok(StatusCode::NO_CONTENT)
}

/// DELETE /api/v1/alerts/:id — delete a single alert.
pub async fn delete_one(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, AppError> {
    let result = sqlx::query("DELETE FROM alerts WHERE id = ?")
        .bind(&id)
        .execute(&state.db)
        .await
        .map_err(|e| {
            tracing::error!("Failed to delete alert {id}: {e}");
            AppError::Internal(e.to_string())
        })?;

    if result.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }

    Ok(StatusCode::NO_CONTENT)
}

/// DELETE /api/v1/alerts — delete all alerts.
pub async fn delete_all(State(state): State<AppState>) -> Result<StatusCode, AppError> {
    sqlx::query("DELETE FROM alerts")
        .execute(&state.db)
        .await
        .map_err(|e| {
            tracing::error!("Failed to delete all alerts: {e}");
            AppError::Internal(e.to_string())
        })?;

    Ok(StatusCode::NO_CONTENT)
}

/// Query parameters for muting a device.
#[derive(Debug, Deserialize)]
pub struct MuteQuery {
    /// Hours to mute: 1, 8, 24, or 0 to unmute.
    pub hours: Option<i64>,
}

/// POST /api/v1/devices/:id/mute?hours=N — mute a device for N hours (0 to unmute).
pub async fn mute_device(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(params): Query<MuteQuery>,
) -> Result<StatusCode, AppError> {
    let hours = params.hours.unwrap_or(1);

    let result = if hours <= 0 {
        // Unmute
        sqlx::query(r#"UPDATE devices SET muted_until = NULL WHERE id = ?"#)
            .bind(&id)
            .execute(&state.db)
            .await
    } else {
        sqlx::query(
            r#"UPDATE devices SET muted_until = datetime('now', '+' || ? || ' hours') WHERE id = ?"#,
        )
        .bind(hours)
        .bind(&id)
        .execute(&state.db)
        .await
    }
    .map_err(|e| {
        tracing::error!("Failed to mute device {id}: {e}");
        AppError::Internal(e.to_string())
    })?;

    if result.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }

    Ok(StatusCode::NO_CONTENT)
}

/// Check if a device is currently muted (muted_until > now).
/// Returns true if the device is muted and alerts should be suppressed.
///
/// Accepts any sqlx executor — `&SqlitePool`, `&mut SqliteConnection`, or a
/// transaction reference (`&mut *tx`), so callers inside a transaction don't
/// need a separate pool connection.
pub async fn is_device_muted<'e, E>(executor: E, device_id: &str) -> bool
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    let result: Option<i64> = sqlx::query_scalar(
        r#"SELECT 1 FROM devices WHERE id = ? AND muted_until IS NOT NULL AND muted_until > datetime('now')"#,
    )
    .bind(device_id)
    .fetch_optional(executor)
    .await
    .unwrap_or(None);

    result.is_some()
}

/// Check if a recent alert of the same type already exists for a device
/// within the given cooldown window (in seconds). Used to deduplicate
/// alerts from device state flapping (e.g. repeated online/offline cycles).
pub async fn recent_alert_exists<'e, E>(
    executor: E,
    device_id: &str,
    alert_type: &str,
    cooldown_secs: i64,
) -> bool
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    let result: Option<i64> = sqlx::query_scalar(
        r#"SELECT 1 FROM alerts
           WHERE device_id = ? AND type = ?
             AND created_at > datetime('now', '-' || ? || ' seconds')
           LIMIT 1"#,
    )
    .bind(device_id)
    .bind(alert_type)
    .bind(cooldown_secs)
    .fetch_optional(executor)
    .await
    .unwrap_or(None);

    result.is_some()
}

/// Check if a recent alert of the same type already exists for an agent
/// within the given cooldown window (in seconds). Used to deduplicate
/// alerts from agent connection flapping (e.g. repeated connect/disconnect cycles).
pub async fn recent_agent_alert_exists<'e, E>(
    executor: E,
    agent_id: &str,
    alert_type: &str,
    cooldown_secs: i64,
) -> bool
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    let result: Option<i64> = sqlx::query_scalar(
        r#"SELECT 1 FROM alerts
           WHERE agent_id = ? AND type = ?
             AND datetime(created_at) > datetime('now', '-' || ? || ' seconds')
           LIMIT 1"#,
    )
    .bind(agent_id)
    .bind(alert_type)
    .bind(cooldown_secs)
    .fetch_optional(executor)
    .await
    .unwrap_or(None);

    result.is_some()
}

/// Determine the severity level for an alert type.
pub fn severity_for_alert_type(alert_type: &str) -> &'static str {
    match alert_type {
        "new_device" => "INFO",
        "device_online" => "INFO",
        "device_offline" | "agent_offline" | "high_bandwidth" | "certificate_expiring" => "WARNING",
        _ => "WARNING",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    /// Helper: create a fresh in-memory database with all migrations applied.
    async fn test_db() -> sqlx::SqlitePool {
        db::init(":memory:")
            .await
            .expect("in-memory DB init failed")
    }

    /// Helper: insert a test device and return its id.
    async fn insert_test_device(pool: &sqlx::SqlitePool, mac: &str) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            r#"INSERT INTO devices (id, mac, name, first_seen_at, last_seen_at)
               VALUES (?, ?, 'test-device', ?, ?)"#,
        )
        .bind(&id)
        .bind(mac)
        .bind(&now)
        .bind(&now)
        .execute(pool)
        .await
        .unwrap();
        id
    }

    /// Helper: insert a test alert and return its id.
    async fn insert_test_alert(
        pool: &sqlx::SqlitePool,
        device_id: &str,
        alert_type: &str,
        severity: &str,
    ) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            r#"INSERT INTO alerts (id, type, device_id, message, severity, created_at)
               VALUES (?, ?, ?, 'Test alert', ?, datetime('now'))"#,
        )
        .bind(&id)
        .bind(alert_type)
        .bind(device_id)
        .bind(severity)
        .execute(pool)
        .await
        .unwrap();
        id
    }

    #[tokio::test]
    async fn test_acknowledge_alert() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:01").await;
        let alert_id = insert_test_alert(&pool, &device_id, "device_offline", "WARNING").await;

        // Acknowledge the alert
        sqlx::query(
            r#"UPDATE alerts SET acknowledged_at = datetime('now'), acknowledged_by = ? WHERE id = ?"#,
        )
        .bind("Fixed the issue")
        .bind(&alert_id)
        .execute(&pool)
        .await
        .unwrap();

        // Verify
        let row =
            sqlx::query(r#"SELECT acknowledged_at, acknowledged_by FROM alerts WHERE id = ?"#)
                .bind(&alert_id)
                .fetch_one(&pool)
                .await
                .unwrap();

        let ack_at: Option<String> = row.try_get("acknowledged_at").unwrap();
        let ack_by: Option<String> = row.try_get("acknowledged_by").unwrap();

        assert!(
            ack_at.is_some(),
            "acknowledged_at should be set after acknowledge"
        );
        assert_eq!(
            ack_by.as_deref(),
            Some("Fixed the issue"),
            "acknowledged_by should contain the note"
        );
    }

    #[tokio::test]
    async fn test_mute_device_suppresses_alerts() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:02").await;

        // Mute the device for 1 hour
        sqlx::query(r#"UPDATE devices SET muted_until = datetime('now', '+1 hours') WHERE id = ?"#)
            .bind(&device_id)
            .execute(&pool)
            .await
            .unwrap();

        // Check if device is muted
        let muted = is_device_muted(&pool, &device_id).await;
        assert!(
            muted,
            "Device should be muted after setting muted_until in the future"
        );
    }

    #[tokio::test]
    async fn test_mute_expired_allows_alerts() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:03").await;

        // Set muted_until in the past (expired)
        sqlx::query(r#"UPDATE devices SET muted_until = datetime('now', '-1 hours') WHERE id = ?"#)
            .bind(&device_id)
            .execute(&pool)
            .await
            .unwrap();

        // Check if device is muted — should NOT be
        let muted = is_device_muted(&pool, &device_id).await;
        assert!(
            !muted,
            "Device should NOT be muted when muted_until is in the past"
        );
    }

    #[tokio::test]
    async fn test_alert_severity_default() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:04").await;

        // Insert alert without specifying severity (uses DB default)
        let alert_id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            r#"INSERT INTO alerts (id, type, device_id, message, created_at)
               VALUES (?, 'device_offline', ?, 'Test', datetime('now'))"#,
        )
        .bind(&alert_id)
        .bind(&device_id)
        .execute(&pool)
        .await
        .unwrap();

        let severity: String = sqlx::query_scalar(r#"SELECT severity FROM alerts WHERE id = ?"#)
            .bind(&alert_id)
            .fetch_one(&pool)
            .await
            .unwrap();

        assert_eq!(severity, "WARNING", "Default severity should be 'WARNING'");
    }

    #[tokio::test]
    async fn test_delete_single_alert() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:10").await;
        let alert_id = insert_test_alert(&pool, &device_id, "device_offline", "WARNING").await;

        // Delete the alert
        let result = sqlx::query("DELETE FROM alerts WHERE id = ?")
            .bind(&alert_id)
            .execute(&pool)
            .await
            .unwrap();

        assert_eq!(result.rows_affected(), 1, "Should delete exactly one alert");

        // Verify it's gone
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM alerts WHERE id = ?")
            .bind(&alert_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0, "Alert should no longer exist");
    }

    #[tokio::test]
    async fn test_delete_all_alerts() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:11").await;
        insert_test_alert(&pool, &device_id, "device_offline", "WARNING").await;
        insert_test_alert(&pool, &device_id, "new_device", "INFO").await;
        insert_test_alert(&pool, &device_id, "device_online", "INFO").await;

        // Delete all
        sqlx::query("DELETE FROM alerts")
            .execute(&pool)
            .await
            .unwrap();

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM alerts")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0, "All alerts should be deleted");
    }

    #[tokio::test]
    async fn test_mark_all_read() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:12").await;
        insert_test_alert(&pool, &device_id, "device_offline", "WARNING").await;
        insert_test_alert(&pool, &device_id, "new_device", "INFO").await;

        // Verify both are unread
        let unread: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM alerts WHERE is_read = 0")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(unread, 2, "Both alerts should start as unread");

        // Mark all as read
        sqlx::query("UPDATE alerts SET is_read = 1 WHERE is_read = 0")
            .execute(&pool)
            .await
            .unwrap();

        let unread_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM alerts WHERE is_read = 0")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(unread_after, 0, "No unread alerts should remain");
    }

    #[tokio::test]
    async fn test_mark_unread() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:13").await;
        let alert_id = insert_test_alert(&pool, &device_id, "device_offline", "WARNING").await;

        // Mark the alert as read first
        sqlx::query("UPDATE alerts SET is_read = 1 WHERE id = ?")
            .bind(&alert_id)
            .execute(&pool)
            .await
            .unwrap();

        // Verify it's read
        let is_read: i32 = sqlx::query_scalar("SELECT is_read FROM alerts WHERE id = ?")
            .bind(&alert_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(is_read, 1, "Alert should be marked as read");

        // Mark as unread
        sqlx::query("UPDATE alerts SET is_read = 0 WHERE id = ?")
            .bind(&alert_id)
            .execute(&pool)
            .await
            .unwrap();

        // Verify it's unread
        let is_read: i32 = sqlx::query_scalar("SELECT is_read FROM alerts WHERE id = ?")
            .bind(&alert_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(is_read, 0, "Alert should be marked as unread");
    }

    #[tokio::test]
    async fn test_filter_by_alert_type() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:14").await;
        insert_test_alert(&pool, &device_id, "device_offline", "WARNING").await;
        insert_test_alert(&pool, &device_id, "new_device", "INFO").await;
        insert_test_alert(&pool, &device_id, "device_online", "INFO").await;

        // Query only device_offline alerts
        let rows = sqlx::query("SELECT id FROM alerts WHERE type = ? AND device_id = ?")
            .bind("device_offline")
            .bind(&device_id)
            .fetch_all(&pool)
            .await
            .unwrap();

        assert_eq!(rows.len(), 1, "Only one device_offline alert should match");

        // Query new_device alerts
        let rows = sqlx::query("SELECT id FROM alerts WHERE type = ? AND device_id = ?")
            .bind("new_device")
            .bind(&device_id)
            .fetch_all(&pool)
            .await
            .unwrap();

        assert_eq!(rows.len(), 1, "Only one new_device alert should match");
    }

    /// Helper: insert a test agent and return its id.
    async fn insert_test_agent(pool: &sqlx::SqlitePool, name: &str) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let key_hash = "$2b$12$dummyhashfortest000000000000000000000000000000000000";
        sqlx::query(
            r#"INSERT INTO agents (id, api_key_hash, name, created_at)
               VALUES (?, ?, ?, datetime('now'))"#,
        )
        .bind(&id)
        .bind(key_hash)
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
        id
    }

    #[tokio::test]
    async fn test_recent_agent_alert_exists_within_cooldown() {
        let pool = test_db().await;
        let agent_id = insert_test_agent(&pool, "mac-mini").await;

        // Insert a recent agent_offline alert using RFC 3339 format (as the production
        // code does via chrono::Utc::now().to_rfc3339()).
        let id = uuid::Uuid::new_v4().to_string();
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            r#"INSERT INTO alerts (id, type, agent_id, message, severity, created_at)
               VALUES (?, 'agent_offline', ?, 'Test agent alert', 'WARNING', ?)"#,
        )
        .bind(&id)
        .bind(&agent_id)
        .bind(&now)
        .execute(&pool)
        .await
        .unwrap();

        // Should detect the recent alert within a 600-second cooldown.
        let exists = recent_agent_alert_exists(&pool, &agent_id, "agent_offline", 600).await;
        assert!(
            exists,
            "Should detect a recent agent_offline alert within the cooldown window"
        );
    }

    #[tokio::test]
    async fn test_recent_agent_alert_not_exists_outside_cooldown() {
        let pool = test_db().await;
        let agent_id = insert_test_agent(&pool, "mac-mini-2").await;

        // Insert an old agent_offline alert (20 minutes ago) using SQLite datetime.
        let id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            r#"INSERT INTO alerts (id, type, agent_id, message, severity, created_at)
               VALUES (?, 'agent_offline', ?, 'Test agent alert', 'WARNING', datetime('now', '-1200 seconds'))"#,
        )
        .bind(&id)
        .bind(&agent_id)
        .execute(&pool)
        .await
        .unwrap();

        // Should NOT detect it within a 600-second cooldown.
        let exists = recent_agent_alert_exists(&pool, &agent_id, "agent_offline", 600).await;
        assert!(
            !exists,
            "Should NOT detect an agent_offline alert outside the cooldown window"
        );
    }

    #[tokio::test]
    async fn test_recent_agent_alert_different_agent() {
        let pool = test_db().await;
        let agent_a = insert_test_agent(&pool, "agent-a").await;
        let agent_b = insert_test_agent(&pool, "agent-b").await;

        // Insert a recent alert for agent A using SQLite datetime.
        let id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            r#"INSERT INTO alerts (id, type, agent_id, message, severity, created_at)
               VALUES (?, 'agent_offline', ?, 'Test agent alert', 'WARNING', datetime('now'))"#,
        )
        .bind(&id)
        .bind(&agent_a)
        .execute(&pool)
        .await
        .unwrap();

        // Should NOT find it when querying for agent B.
        let exists = recent_agent_alert_exists(&pool, &agent_b, "agent_offline", 600).await;
        assert!(
            !exists,
            "Alert for agent A should not affect dedup check for agent B"
        );
    }

    #[tokio::test]
    async fn test_filter_active_alerts() {
        let pool = test_db().await;
        let device_id = insert_test_device(&pool, "AA:BB:CC:DD:EE:05").await;

        // Create two alerts
        let alert1 = insert_test_alert(&pool, &device_id, "device_offline", "WARNING").await;
        let _alert2 = insert_test_alert(&pool, &device_id, "new_device", "INFO").await;

        // Acknowledge alert1
        sqlx::query(
            r#"UPDATE alerts SET acknowledged_at = datetime('now'), acknowledged_by = 'test' WHERE id = ?"#,
        )
        .bind(&alert1)
        .execute(&pool)
        .await
        .unwrap();

        // Query active alerts (not acknowledged)
        let rows =
            sqlx::query(r#"SELECT id FROM alerts WHERE acknowledged_at IS NULL AND device_id = ?"#)
                .bind(&device_id)
                .fetch_all(&pool)
                .await
                .unwrap();

        assert_eq!(
            rows.len(),
            1,
            "Only one active (unacknowledged) alert should remain"
        );
        let active_id: String = rows[0].try_get("id").unwrap();
        assert_ne!(
            active_id, alert1,
            "The acknowledged alert should not appear in active filter"
        );
    }

    #[tokio::test]
    async fn load_alert_groups_counts_old_critical_alert_beyond_recent_rows() {
        let pool = test_db().await;
        let device = insert_test_device(&pool, "02:00:5e:00:00:71").await;
        sqlx::query(
            "INSERT INTO alerts (id, type, device_id, message, severity, created_at)
             VALUES ('old', 'device_offline', ?, 'Old critical', 'CRITICAL', '2026-12-01T09:00:00Z')",
        )
        .bind(&device)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n < 20001)
             INSERT INTO alerts (id, type, device_id, message, severity, created_at, is_read)
             SELECT printf('recent-%05d', n), 'device_offline', ?, 'Recent', 'WARNING', '2026-12-01T10:00:00Z', n % 2
             FROM seq",
        )
        .bind(&device)
        .execute(&pool)
        .await
        .unwrap();

        let result = load_alert_groups(&pool, None).await.unwrap();
        assert_eq!(result.total, 20002);
        let [group] = result.groups.as_slice() else {
            panic!("expected one group")
        };
        assert_eq!(group.key, format!("device_offline:device:{device}"));
        assert_eq!(group.count, 20002);
        assert_eq!(group.unread, 10001);
        assert_eq!(group.severity, "CRITICAL");
        assert_eq!(group.first_at, "2026-12-01T09:00:00Z");
        assert_eq!(group.last_at, "2026-12-01T10:00:00Z");
        assert_eq!(group.latest_id, "recent-20001");
        assert_eq!(group.latest_message, "Recent");
    }

    #[tokio::test]
    async fn load_alert_groups_skips_acknowledged_unless_all() {
        let pool = test_db().await;
        let d1 = insert_test_device(&pool, "AA:BB:CC:DD:EE:71").await;
        let d2 = insert_test_device(&pool, "AA:BB:CC:DD:EE:72").await;
        sqlx::query("UPDATE devices SET custom_name = 'printer' WHERE id = ?")
            .bind(&d2)
            .execute(&pool)
            .await
            .unwrap();
        for _ in 0..5 {
            insert_test_alert(&pool, &d1, "device_offline", "WARNING").await;
        }
        let acked = insert_test_alert(&pool, &d2, "new_device", "INFO").await;
        sqlx::query("UPDATE alerts SET acknowledged_at = datetime('now') WHERE id = ?")
            .bind(&acked)
            .execute(&pool)
            .await
            .unwrap();

        let active = load_alert_groups(&pool, None).await.unwrap();
        assert_eq!(active.total, 5);
        assert_eq!(active.groups.len(), 1);
        assert_eq!(active.groups[0].count, 5);
        assert_eq!(active.groups[0].device_name.as_deref(), Some("test-device"));

        let all = load_alert_groups(&pool, Some("all")).await.unwrap();
        assert_eq!(all.total, 6);
        assert_eq!(all.groups.len(), 2);
        let printer = all
            .groups
            .iter()
            .find(|g| g.device_id.as_deref() == Some(d2.as_str()))
            .unwrap();
        assert_eq!(printer.device_name.as_deref(), Some("printer"));
    }

    /// One alert with a fixed time; `resolved` marks its problem as over.
    async fn insert_at(
        pool: &sqlx::SqlitePool,
        id: &str,
        device: Option<&str>,
        severity: &str,
        at: &str,
        resolved: bool,
    ) {
        sqlx::query(
            "INSERT INTO alerts (id, type, device_id, message, severity, created_at, resolved_at)
             VALUES (?1, 'mesh_drift', ?2, ?1, ?3, ?4, CASE WHEN ?5 THEN '2026-12-02 00:00:00' END)",
        )
        .bind(id)
        .bind(device)
        .bind(severity)
        .bind(at)
        .bind(resolved)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn counts_cover_all_alerts_and_the_device_filter() {
        let pool = test_db().await;
        let device = insert_test_device(&pool, "02:00:5e:00:00:81").await;
        let other = insert_test_device(&pool, "02:00:5e:00:00:82").await;
        let d = Some(device.as_str());
        insert_at(&pool, "old", d, "CRITICAL", "2026-12-01 09:00:00", false).await;
        insert_at(&pool, "over", d, "CRITICAL", "2026-12-01 09:00:00", true).await;
        insert_at(&pool, "acked", d, "CRITICAL", "2026-12-01 09:00:00", false).await;
        sqlx::query("UPDATE alerts SET acknowledged_at = datetime('now') WHERE id = 'acked'")
            .execute(&pool)
            .await
            .unwrap();
        for i in 0..250 {
            let id = format!("new-{i}");
            insert_at(
                &pool,
                &id,
                Some(&other),
                "INFO",
                "2026-12-01 10:00:00",
                false,
            )
            .await;
        }
        let all = AlertCounts {
            total: 253,
            critical: 1,
            warning: 0,
            info: 250,
            solved: 1,
            acknowledged: 1,
        };
        assert_eq!(load_alert_counts(&pool, None).await.unwrap(), all);
        let one = AlertCounts {
            total: 3,
            info: 0,
            ..all
        };
        assert_eq!(load_alert_counts(&pool, d).await.unwrap(), one);
    }

    #[tokio::test]
    async fn a_group_is_solved_only_when_every_problem_is_over() {
        let pool = test_db().await;
        let group = || async {
            let mut groups = load_alert_groups(&pool, None).await.unwrap().groups;
            assert_eq!(groups.len(), 1);
            groups.remove(0)
        };
        insert_at(&pool, "a", None, "CRITICAL", "2026-12-01 09:00:00", false).await;
        insert_at(&pool, "b", None, "WARNING", "2026-12-01 09:10:00", true).await;
        insert_at(&pool, "b-end", None, "INFO", "2026-12-01 09:20:00", false).await;
        // B is over, A is not: A gives the severity and the text.
        let g = group().await;
        assert_eq!((g.severity.as_str(), g.solved), ("CRITICAL", false));
        assert_eq!(g.latest_message, "a");
        assert_eq!(g.last_at, "2026-12-01 09:20:00");

        sqlx::query("UPDATE alerts SET resolved_at = datetime('now') WHERE id = 'a'")
            .execute(&pool)
            .await
            .unwrap();
        let g = group().await;
        assert_eq!((g.severity.as_str(), g.solved, g.count), ("INFO", true, 3));
        assert_eq!(g.latest_message, "b-end");

        // A new problem after the end.
        insert_at(&pool, "c", None, "WARNING", "2026-12-01 09:30:00", false).await;
        let g = group().await;
        assert_eq!((g.severity.as_str(), g.solved), ("WARNING", false));
        assert_eq!(g.latest_message, "c");
    }

    #[tokio::test]
    async fn offline_alerts_end_and_reopen_per_agent() {
        let pool = test_db().await;
        let a = insert_test_agent(&pool, "agent-a").await;
        let b = insert_test_agent(&pool, "agent-b").await;
        for id in [&a, &b] {
            sqlx::query(
                "INSERT INTO alerts (id, type, agent_id, message, severity, created_at)
                 VALUES (?1, 'agent_offline', ?1, 'm', 'WARNING', datetime('now'))",
            )
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        }
        let warnings = || async { load_alert_counts(&pool, None).await.unwrap().warning };
        end_offline_alerts(&pool, OfflineAlert::Agent, &a, "2026-12-02T00:00:00+00:00")
            .await
            .unwrap();
        assert_eq!(warnings().await, 1);
        reopen_offline_alert(&pool, OfflineAlert::Agent, &a)
            .await
            .unwrap();
        assert_eq!(warnings().await, 2);
    }
}
