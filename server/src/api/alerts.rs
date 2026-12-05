use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::collections::HashMap;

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
        r#"SELECT id, type, device_id, agent_id, message, details, is_read, severity, acknowledged_at, acknowledged_by, created_at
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
#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct AlertGroup {
    /// Stable key: `type:device:<id>`, `type:agent:<id>` or `type:none`.
    pub key: String,
    #[serde(rename = "type")]
    pub alert_type: String,
    pub device_id: Option<String>,
    pub device_name: Option<String>,
    pub agent_id: Option<String>,
    /// Highest severity in the group.
    pub severity: String,
    pub count: i64,
    pub unread: i64,
    pub first_at: String,
    pub last_at: String,
    /// Id and message of the newest alert of the group.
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

fn severity_rank(s: &str) -> u8 {
    match s {
        "CRITICAL" => 3,
        "WARNING" => 2,
        _ => 1,
    }
}

/// Fold alerts (any order) into groups by type and device (or agent).
/// Groups are sorted by severity, then by the newest alert.
pub fn group_alerts(alerts: &[Alert], device_names: &HashMap<String, String>) -> Vec<AlertGroup> {
    let mut groups: Vec<AlertGroup> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for a in alerts {
        let key = match (&a.device_id, &a.agent_id) {
            (Some(d), _) => format!("{}:device:{d}", a.alert_type),
            (None, Some(g)) => format!("{}:agent:{g}", a.alert_type),
            (None, None) => format!("{}:none", a.alert_type),
        };
        let unread = i64::from(!a.is_read);
        match index.get(&key) {
            Some(&i) => {
                let g = &mut groups[i];
                g.count += 1;
                g.unread += unread;
                if severity_rank(&a.severity) > severity_rank(&g.severity) {
                    g.severity = a.severity.clone();
                }
                if a.created_at < g.first_at {
                    g.first_at = a.created_at.clone();
                }
                if a.created_at > g.last_at {
                    g.last_at = a.created_at.clone();
                    g.latest_id = a.id.clone();
                    g.latest_message = a.message.clone();
                }
            }
            None => {
                index.insert(key.clone(), groups.len());
                groups.push(AlertGroup {
                    key,
                    alert_type: a.alert_type.clone(),
                    device_id: a.device_id.clone(),
                    device_name: a
                        .device_id
                        .as_ref()
                        .and_then(|d| device_names.get(d).cloned()),
                    agent_id: a.agent_id.clone(),
                    severity: a.severity.clone(),
                    count: 1,
                    unread,
                    first_at: a.created_at.clone(),
                    last_at: a.created_at.clone(),
                    latest_id: a.id.clone(),
                    latest_message: a.message.clone(),
                });
            }
        }
    }
    groups.sort_by(|a, b| {
        severity_rank(&b.severity)
            .cmp(&severity_rank(&a.severity))
            .then_with(|| b.last_at.cmp(&a.last_at))
            .then_with(|| a.key.cmp(&b.key))
    });
    groups
}

/// Most recent alerts considered for grouping.
const GROUP_SCAN_LIMIT: i64 = 20_000;

/// Load alerts and fold them into groups (see [`group_alerts`]).
pub async fn load_alert_groups(
    db: &sqlx::SqlitePool,
    status: Option<&str>,
) -> Result<AlertGroups, sqlx::Error> {
    let filter = match status {
        Some("all") => "",
        _ => "WHERE acknowledged_at IS NULL",
    };
    let rows = sqlx::query(&format!(
        r#"SELECT id, type, device_id, agent_id, message, details, is_read, severity, acknowledged_at, acknowledged_by, created_at
         FROM alerts {filter} ORDER BY created_at DESC LIMIT ?"#
    ))
    .bind(GROUP_SCAN_LIMIT)
    .fetch_all(db)
    .await?;
    let alerts: Vec<Alert> = rows
        .into_iter()
        .filter_map(|r| Alert::from_row(r).ok())
        .collect();
    let names: HashMap<String, String> = sqlx::query(
        "SELECT id, COALESCE(NULLIF(custom_name, ''), NULLIF(name, ''), hostname) AS label FROM devices",
    )
    .fetch_all(db)
    .await?
    .into_iter()
    .filter_map(|r| {
        let id: String = r.try_get("id").ok()?;
        let label: Option<String> = r.try_get("label").ok()?;
        label.map(|l| (id, l))
    })
    .collect();
    Ok(AlertGroups {
        total: alerts.len() as i64,
        groups: group_alerts(&alerts, &names),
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

    fn alert(id: &str, t: &str, device: Option<&str>, sev: &str, at: &str, read: bool) -> Alert {
        Alert {
            id: id.into(),
            alert_type: t.into(),
            device_id: device.map(Into::into),
            agent_id: None,
            message: format!("{t} {id}"),
            details: None,
            is_read: read,
            severity: sev.into(),
            acknowledged_at: None,
            acknowledged_by: None,
            created_at: at.into(),
        }
    }

    #[test]
    fn group_alerts_folds_by_type_and_device() {
        let alerts = vec![
            alert(
                "1",
                "device_offline",
                Some("d1"),
                "WARNING",
                "2026-12-01T10:00:00Z",
                false,
            ),
            alert(
                "2",
                "device_online",
                Some("d1"),
                "INFO",
                "2026-12-01T10:05:00Z",
                true,
            ),
            alert(
                "3",
                "device_offline",
                Some("d1"),
                "WARNING",
                "2026-12-01T11:00:00Z",
                false,
            ),
            alert(
                "4",
                "device_offline",
                Some("d2"),
                "CRITICAL",
                "2026-12-01T09:00:00Z",
                true,
            ),
            alert(
                "5",
                "certificate_expiring",
                None,
                "WARNING",
                "2026-12-01T08:00:00Z",
                false,
            ),
            alert(
                "6",
                "device_offline",
                Some("d1"),
                "WARNING",
                "2026-12-01T10:30:00Z",
                false,
            ),
        ];
        let names = HashMap::from([("d1".to_string(), "nas".to_string())]);
        let groups = group_alerts(&alerts, &names);
        assert_eq!(groups.len(), 4, "6 alerts fold into 4 groups");
        // Critical first, then by newest alert.
        assert_eq!(groups[0].key, "device_offline:device:d2");
        assert_eq!(groups[0].severity, "CRITICAL");
        let nas = &groups[1];
        assert_eq!(nas.key, "device_offline:device:d1");
        assert_eq!(nas.count, 3);
        assert_eq!(nas.unread, 3);
        assert_eq!(nas.device_name.as_deref(), Some("nas"));
        assert_eq!(nas.first_at, "2026-12-01T10:00:00Z");
        assert_eq!(nas.last_at, "2026-12-01T11:00:00Z");
        assert_eq!(nas.latest_id, "3");
        assert_eq!(groups[2].key, "certificate_expiring:none");
        assert_eq!(groups[3].alert_type, "device_online");
        assert_eq!(groups[3].unread, 0);
        assert_eq!(groups[3].severity, "INFO");
    }

    #[test]
    fn group_alerts_raises_severity_to_the_highest_member() {
        let alerts = vec![
            alert(
                "1",
                "high_bandwidth",
                Some("d1"),
                "INFO",
                "2026-12-01T10:00:00Z",
                false,
            ),
            alert(
                "2",
                "high_bandwidth",
                Some("d1"),
                "CRITICAL",
                "2026-12-01T09:00:00Z",
                false,
            ),
        ];
        let groups = group_alerts(&alerts, &HashMap::new());
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].severity, "CRITICAL");
        assert_eq!(groups[0].latest_id, "1", "latest is by time, not severity");
        assert!(group_alerts(&[], &HashMap::new()).is_empty());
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
}
