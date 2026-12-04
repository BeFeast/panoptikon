//! SQLite persistence for mesh management.

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use sqlx::{Row, SqlitePool};

use super::health::NodeClass;
use super::{ts, NodeSnapshot};

fn parse_ts(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

pub async fn insert_observation(db: &SqlitePool, at: DateTime<Utc>, n: &NodeSnapshot) {
    let res = sqlx::query(
        "INSERT INTO mesh_node_observations \
         (observed_at, node_ip, node_mac, node_name, is_primary, class, api_ok, tcp80, \
          status_ms, uptime_s, backhaul, radio, drift, error) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(ts(at))
    .bind(&n.ip)
    .bind(&n.mac)
    .bind(&n.name)
    .bind(n.is_primary)
    .bind(n.class.as_str())
    .bind(n.api_ok)
    .bind(n.tcp80)
    .bind(n.status_ms.map(|v| v as i64))
    .bind(n.uptime_s)
    .bind(&n.backhaul)
    .bind(n.radio.as_ref().and_then(|r| serde_json::to_string(r).ok()))
    .bind(serde_json::to_string(&n.drift).ok())
    .bind(&n.error)
    .execute(db)
    .await;
    if let Err(e) = res {
        tracing::warn!(node = %n.ip, "mesh observation not saved: {e}");
    }
}

/// Class of the node's previous observation, if it is recent enough to count
/// as "the one before".
pub async fn previous_class(
    db: &SqlitePool,
    ip: &str,
    before: DateTime<Utc>,
    max_age: Duration,
) -> Option<NodeClass> {
    let row = sqlx::query(
        "SELECT class, observed_at FROM mesh_node_observations \
         WHERE node_ip = ? AND observed_at < ? ORDER BY observed_at DESC, id DESC LIMIT 1",
    )
    .bind(ip)
    .bind(ts(before))
    .fetch_optional(db)
    .await
    .ok()
    .flatten()?;
    let at = parse_ts(&row.get::<String, _>("observed_at"))?;
    if before - at > max_age {
        return None;
    }
    Some(NodeClass::parse(&row.get::<String, _>("class")))
}

/// One login sample for the latency chart.
#[derive(Debug, Clone, Serialize)]
pub struct LoginSample {
    pub at: String,
    pub ok: bool,
    pub ms: Option<i64>,
}

/// Login samples per node since `hours` ago (refusals excluded).
pub async fn latency_history(
    db: &SqlitePool,
    hours: i64,
) -> std::collections::BTreeMap<String, Vec<LoginSample>> {
    let since = ts(Utc::now() - Duration::hours(hours));
    let mut out: std::collections::BTreeMap<String, Vec<LoginSample>> = Default::default();
    let rows = sqlx::query(
        "SELECT at, node_ip, outcome, duration_ms FROM mesh_login_events \
         WHERE at >= ? AND outcome IN ('ok', 'failed') ORDER BY at",
    )
    .bind(since)
    .fetch_all(db)
    .await
    .unwrap_or_default();
    for r in rows {
        out.entry(r.get("node_ip")).or_default().push(LoginSample {
            at: r.get("at"),
            ok: r.get::<String, _>("outcome") == "ok",
            ms: r.get("duration_ms"),
        });
    }
    out
}

/// Raise an alert row (shown on the Alerts page).
pub async fn insert_alert(
    db: &SqlitePool,
    alert_type: &str,
    severity: &str,
    message: &str,
    details: serde_json::Value,
) {
    let res = sqlx::query(
        "INSERT INTO alerts (id, type, message, details, severity, created_at) \
         VALUES (?, ?, ?, ?, ?, datetime('now'))",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(alert_type)
    .bind(message)
    .bind(details.to_string())
    .bind(severity)
    .execute(db)
    .await;
    if let Err(e) = res {
        tracing::error!("mesh alert not saved: {e}");
    }
}

/// Drop history older than `days`.
pub async fn prune(db: &SqlitePool, days: i64) {
    let cutoff = ts(Utc::now() - Duration::days(days));
    let _ = sqlx::query("DELETE FROM mesh_node_observations WHERE observed_at < ?")
        .bind(&cutoff)
        .execute(db)
        .await;
    let _ = sqlx::query("DELETE FROM mesh_login_events WHERE at < ?")
        .bind(&cutoff)
        .execute(db)
        .await;
}
