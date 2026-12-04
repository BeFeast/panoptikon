//! SQLite persistence for mesh management.

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use sqlx::{Row, SqlitePool};

use super::guards::NodeClass;
use super::{ts, NodeSnapshot};
use crate::xiaomi::ledger::{LoginLedger, NodeUsage};

fn parse_ts(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// Write the ledger's pending login events to `mesh_login_events`.
pub async fn flush_ledger(db: &SqlitePool, ledger: &LoginLedger) {
    let events = ledger.drain_events();
    if events.is_empty() {
        return;
    }
    let mut tx = match db.begin().await {
        Ok(tx) => tx,
        Err(e) => {
            tracing::warn!("mesh login events not saved: {e}");
            return;
        }
    };
    for e in &events {
        let res = sqlx::query(
            "INSERT INTO mesh_login_events (at, node_ip, outcome, duration_ms) VALUES (?, ?, ?, ?)",
        )
        .bind(ts(e.at))
        .bind(&e.node)
        .bind(e.outcome.as_str())
        .bind(e.duration.map(|d| d.as_millis() as i64))
        .execute(&mut *tx)
        .await;
        if let Err(err) = res {
            tracing::warn!("mesh login event not saved: {err}");
        }
    }
    if let Err(e) = tx.commit().await {
        tracing::warn!("mesh login events not committed: {e}");
    }
}

/// Restore today's login counters (so a restart does not reset the budget).
pub async fn seed_ledger(db: &SqlitePool, ledger: &LoginLedger) {
    let today = Utc::now().date_naive();
    let since = format!("{}T00:00:00Z", today.format("%Y-%m-%d"));
    let rows = sqlx::query(
        "SELECT node_ip, \
                SUM(CASE WHEN outcome != 'refused' THEN 1 ELSE 0 END) AS attempts, \
                SUM(CASE WHEN outcome = 'refused' THEN 1 ELSE 0 END) AS refused \
         FROM mesh_login_events WHERE at >= ? GROUP BY node_ip",
    )
    .bind(&since)
    .fetch_all(db)
    .await
    .unwrap_or_default();
    for row in rows {
        let node: String = row.get("node_ip");
        let attempts: i64 = row.try_get("attempts").unwrap_or(0);
        let refused: i64 = row.try_get("refused").unwrap_or(0);
        ledger.seed(
            &node,
            today,
            NodeUsage {
                attempts: attempts as u32,
                refused: refused as u32,
            },
        );
    }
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

/// Satellites seen in the last day (used when the topology is unreadable).
pub async fn recent_satellites(
    db: &SqlitePool,
    primary_ip: &str,
) -> Vec<(String, Option<String>, Option<String>)> {
    let since = ts(Utc::now() - Duration::days(1));
    sqlx::query(
        "SELECT node_ip, MAX(node_mac) AS node_mac, MAX(node_name) AS node_name \
         FROM mesh_node_observations WHERE is_primary = 0 AND observed_at >= ? AND node_ip != ? \
         GROUP BY node_ip ORDER BY node_ip",
    )
    .bind(since)
    .bind(primary_ip)
    .fetch_all(db)
    .await
    .unwrap_or_default()
    .into_iter()
    .map(|r| (r.get("node_ip"), r.get("node_mac"), r.get("node_name")))
    .collect()
}

/// Start an action row; returns its id.
pub async fn insert_action(
    db: &SqlitePool,
    kind: &str,
    node_ip: &str,
    state: &str,
    note: Option<&str>,
) -> Result<i64, sqlx::Error> {
    let now = ts(Utc::now());
    let finished = if state == "running" {
        None
    } else {
        Some(now.clone())
    };
    let res = sqlx::query(
        "INSERT INTO mesh_actions (kind, node_ip, requested_at, finished_at, state, note) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(kind)
    .bind(node_ip)
    .bind(&now)
    .bind(finished)
    .bind(state)
    .bind(note)
    .execute(db)
    .await?;
    Ok(res.last_insert_rowid())
}

/// Mark that the reboot request of an action was (possibly) sent.
pub async fn mark_reboot_sent(db: &SqlitePool, id: i64) {
    if let Err(e) = sqlx::query("UPDATE mesh_actions SET reboot_sent = 1 WHERE id = ?")
        .bind(id)
        .execute(db)
        .await
    {
        tracing::error!(id, "mesh action not updated: {e}");
    }
}

pub async fn finish_action(db: &SqlitePool, id: i64, state: &str, note: &str) {
    if let Err(e) =
        sqlx::query("UPDATE mesh_actions SET state = ?, note = ?, finished_at = ? WHERE id = ?")
            .bind(state)
            .bind(note)
            .bind(ts(Utc::now()))
            .bind(id)
            .execute(db)
            .await
    {
        tracing::error!(id, "mesh action not finished: {e}");
    }
}

/// Close actions a restart interrupted.
pub async fn mark_interrupted(db: &SqlitePool) {
    let _ = sqlx::query(
        "UPDATE mesh_actions SET state = 'failed', finished_at = ?, \
         note = COALESCE(note || '; ', '') || 'interrupted by a server restart' \
         WHERE state = 'running'",
    )
    .bind(ts(Utc::now()))
    .execute(db)
    .await;
}

/// When a reboot request was last sent to the node (cooldown start).
pub async fn last_reboot_sent(db: &SqlitePool, ip: &str) -> Option<DateTime<Utc>> {
    let at: Option<String> = sqlx::query_scalar(
        "SELECT MAX(requested_at) FROM mesh_actions \
         WHERE kind = 'reboot' AND node_ip = ? AND reboot_sent = 1",
    )
    .bind(ip)
    .fetch_one(db)
    .await
    .ok()
    .flatten();
    at.as_deref().and_then(parse_ts)
}

#[derive(Debug, Clone, Serialize)]
pub struct ActionRow {
    pub id: i64,
    pub kind: String,
    pub node_ip: String,
    pub requested_at: String,
    pub finished_at: Option<String>,
    pub state: String,
    pub reboot_sent: bool,
    pub note: Option<String>,
}

fn action_row(r: sqlx::sqlite::SqliteRow) -> ActionRow {
    ActionRow {
        id: r.get("id"),
        kind: r.get("kind"),
        node_ip: r.get("node_ip"),
        requested_at: r.get("requested_at"),
        finished_at: r.get("finished_at"),
        state: r.get("state"),
        reboot_sent: r.get::<i64, _>("reboot_sent") != 0,
        note: r.get("note"),
    }
}

const ACTION_COLUMNS: &str =
    "id, kind, node_ip, requested_at, finished_at, state, reboot_sent, note";

pub async fn recent_actions(db: &SqlitePool, limit: i64) -> Vec<ActionRow> {
    sqlx::query(&format!(
        "SELECT {ACTION_COLUMNS} FROM mesh_actions ORDER BY id DESC LIMIT ?"
    ))
    .bind(limit)
    .fetch_all(db)
    .await
    .unwrap_or_default()
    .into_iter()
    .map(action_row)
    .collect()
}

pub async fn action(db: &SqlitePool, id: i64) -> Option<ActionRow> {
    sqlx::query(&format!(
        "SELECT {ACTION_COLUMNS} FROM mesh_actions WHERE id = ?"
    ))
    .bind(id)
    .fetch_optional(db)
    .await
    .ok()
    .flatten()
    .map(action_row)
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
         WHERE at >= ? AND outcome != 'refused' ORDER BY at",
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
