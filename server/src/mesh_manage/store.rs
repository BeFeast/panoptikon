//! SQLite persistence for mesh management.

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use sqlx::{Row, SqlitePool};

use super::guards::NodeClass;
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

/// Mark that the reboot request of an action is about to be sent. The
/// caller must not send it when this fails (the cooldown would be lost).
pub async fn mark_reboot_sent(db: &SqlitePool, id: i64) -> Result<(), sqlx::Error> {
    let now = Utc::now();
    let res = sqlx::query(
        "UPDATE mesh_actions AS action SET reboot_sent = 1, reboot_sent_at = ?
         WHERE id = ? AND reboot_sent = 0 AND NOT EXISTS (
             SELECT 1 FROM mesh_actions AS recent WHERE recent.kind = 'reboot'
             AND recent.node_ip = action.node_ip AND recent.reboot_sent = 1
             AND COALESCE(recent.reboot_sent_at, recent.requested_at) >= ?
         )",
    )
    .bind(ts(now))
    .bind(id)
    .bind(ts(now - super::guards::REBOOT_COOLDOWN))
    .execute(db)
    .await?;
    if res.rows_affected() != 1 {
        return Err(sqlx::Error::RowNotFound);
    }
    Ok(())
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
/// An error must be treated as "unknown", never as "no reboot".
pub async fn last_reboot_sent(
    db: &SqlitePool,
    ip: &str,
) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    let at: Option<String> = sqlx::query_scalar(
        "SELECT MAX(COALESCE(reboot_sent_at, requested_at)) FROM mesh_actions \
         WHERE kind = 'reboot' AND node_ip = ? AND reboot_sent = 1",
    )
    .bind(ip)
    .fetch_one(db)
    .await?;
    match at {
        None => Ok(None),
        Some(s) => parse_ts(&s)
            .map(Some)
            .ok_or_else(|| sqlx::Error::Decode("bad reboot timestamp".into())),
    }
}

pub async fn fix_on_cooldown(
    db: &SqlitePool,
    ip: &str,
    now: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    let after = now - super::guards::FIX_COOLDOWN;
    let at: Option<String> = sqlx::query_scalar(
        "SELECT MAX(requested_at) FROM mesh_actions
         WHERE kind = 'fix' AND node_ip = ? AND requested_at >= ? AND state != 'refused'",
    )
    .bind(ip)
    .bind(ts(after))
    .fetch_one(db)
    .await?;
    at.map(|s| {
        parse_ts(&s)
            .map(|t| t + super::guards::FIX_COOLDOWN)
            .ok_or_else(|| sqlx::Error::Decode("bad fix timestamp".into()))
    })
    .transpose()
}

/// Retain the mesh-wide reboot guard through a restart or an uncertain result.
pub async fn unverified_reboot_in_progress(
    db: &SqlitePool,
    since: DateTime<Utc>,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM mesh_actions WHERE kind = 'reboot' AND reboot_sent = 1 \
         AND state != 'ok' AND COALESCE(reboot_sent_at, requested_at) >= ?)",
    )
    .bind(ts(since))
    .fetch_one(db)
    .await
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
/// Longest place label accepted.
pub const MAX_PLACE_LEN: usize = 80;

/// Operator place labels of the nodes, by address.
pub async fn node_labels(db: &SqlitePool) -> std::collections::HashMap<String, String> {
    sqlx::query_as::<_, (String, String)>("SELECT node_ip, place FROM mesh_node_labels")
        .fetch_all(db)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect()
}

/// Save (or, when empty, remove) the place label of one node.
pub async fn set_node_label(db: &SqlitePool, ip: &str, place: &str) -> Result<(), sqlx::Error> {
    if place.is_empty() {
        sqlx::query("DELETE FROM mesh_node_labels WHERE node_ip = ?")
            .bind(ip)
            .execute(db)
            .await?;
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO mesh_node_labels (node_ip, place, updated_at) VALUES (?, ?, ?) \
         ON CONFLICT(node_ip) DO UPDATE SET place = excluded.place, updated_at = excluded.updated_at",
    )
    .bind(ip)
    .bind(place)
    .bind(ts(Utc::now()))
    .execute(db)
    .await?;
    Ok(())
}

pub async fn insert_alert(
    db: &SqlitePool,
    alert_type: &str,
    severity: &str,
    message: &str,
    details: serde_json::Value,
) {
    insert_problem(db, None, alert_type, severity, message, details).await;
}

/// Save an alert; `problem` names the problem that [`end_problem`] can end.
pub async fn insert_problem(
    db: &SqlitePool,
    problem: Option<&str>,
    alert_type: &str,
    severity: &str,
    message: &str,
    details: serde_json::Value,
) {
    let res = sqlx::query(
        "INSERT INTO alerts (id, problem_key, type, message, details, severity, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, datetime('now'))",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(problem)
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

/// Mark the open alerts of `problem` as over. Returns whether there were any.
pub async fn end_problem(db: &SqlitePool, problem: &str) -> bool {
    let res = sqlx::query(
        "UPDATE alerts SET resolved_at = datetime('now') \
         WHERE problem_key = ? AND resolved_at IS NULL",
    )
    .bind(problem)
    .execute(db)
    .await;
    match res {
        Ok(r) => r.rows_affected() > 0,
        Err(e) => {
            tracing::error!("end of a mesh problem not saved: {e}");
            false
        }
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
