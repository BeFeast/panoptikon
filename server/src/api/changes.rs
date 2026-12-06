//! One change workflow shared by modules: a change is applied immediately,
//! stays `pending` until the operator confirms it, and is rolled back by the
//! server when it is not confirmed before its deadline or when the
//! controller restarts while it is pending. One pending change at a time.
//!
//! The table holds the module's before-state, so the rollback does not
//! depend on the browser: closing the page does not stop the timer.
//!
//! A mesh rollback that cannot be written (node unreachable, login budget
//! exhausted, management switched off) does not close the change: it stays
//! pending with `restore_state = restore_failed` and the watchdog retries it
//! with a growing delay until it succeeds or an operator confirms the
//! current state.

use std::time::Duration;

use axum::{
    extract::{Path, Query, State},
    Json,
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Row, SqlitePool};
use tracing::{error, info, warn};

use super::{AppError, AppState};

/// How often the server looks for pending changes past their deadline.
const WATCH_INTERVAL: Duration = Duration::from_secs(1);

pub const STATUS_PENDING: &str = "pending";
pub const STATUS_CONFIRMED: &str = "confirmed";
pub const STATUS_ROLLED_BACK: &str = "rolled_back";
pub const STATUS_FAILED: &str = "failed";

/// Who resolved a change.
pub const BY_OPERATOR: &str = "operator";
pub const BY_TIMER: &str = "timer";
pub const BY_RESTART: &str = "restart";
pub const BY_APPLY_FAILED: &str = "apply_failed";

/// `restore_state` of a pending change whose rollback failed and is retried.
pub const RESTORE_FAILED: &str = "restore_failed";
/// First retry delay of a failed rollback; doubles per attempt up to
/// [`RESTORE_RETRY_MAX`].
const RESTORE_RETRY_FIRST: i64 = 60;
const RESTORE_RETRY_MAX: i64 = 30 * 60;

/// Modules whose failed rollback keeps the change pending and is retried.
/// Other modules record the failure and close the change.
fn restore_is_retried(module: &str) -> bool {
    module == "mesh"
}

/// Delay after `attempts` failed rollback attempts. Values below 1 use
/// the first delay, including invalid counts loaded from storage.
fn restore_retry_delay(attempts: i64) -> chrono::Duration {
    let shift = (attempts.max(1) - 1).min(10) as u32;
    chrono::Duration::seconds((RESTORE_RETRY_FIRST << shift).min(RESTORE_RETRY_MAX))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChangeStep {
    pub key: String,
    pub label: String,
    /// `ok` | `warn` | `failed` | `skipped` | `active`
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl ChangeStep {
    pub fn new(key: &str, label: impl Into<String>, state: &str, detail: Option<String>) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            state: state.into(),
            detail,
        }
    }
}

/// One field of one host (or other object) that the change modifies.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FieldChange {
    pub host: String,
    pub field: String,
    pub before: Value,
    pub after: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct Change {
    pub id: String,
    pub module: String,
    pub target: String,
    pub op: String,
    pub title: String,
    pub summary: String,
    pub status: String,
    pub resolved_by: Option<String>,
    pub result: String,
    pub host_ids: Vec<String>,
    pub steps: Vec<ChangeStep>,
    pub fields: Vec<FieldChange>,
    pub diff: String,
    pub confirm_timeout_secs: i64,
    pub created_at: String,
    pub deadline: Option<String>,
    pub resolved_at: Option<String>,
    /// Milliseconds left until the deadline when this was read (pending only).
    pub remaining_ms: Option<i64>,
    pub server_time: String,
    /// `restore_failed` while a failed rollback waits for its next retry.
    pub restore_state: Option<String>,
    /// Why the last rollback attempt failed.
    pub restore_error: Option<String>,
    pub restore_attempts: i64,
    /// When the watchdog retries the rollback.
    pub next_restore_at: Option<String>,
}

/// Everything needed to insert a change row.
pub struct NewChange {
    pub module: String,
    pub target: String,
    pub op: String,
    pub title: String,
    pub summary: String,
    pub status: String,
    pub resolved_by: Option<String>,
    pub result: String,
    pub host_ids: Vec<String>,
    pub steps: Vec<ChangeStep>,
    pub fields: Vec<FieldChange>,
    pub diff: String,
    /// Module-specific before-state used by the rollback.
    pub before: Value,
    pub confirm_timeout_secs: i64,
}

pub fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn parse_ts(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

fn json_col<T: serde::de::DeserializeOwned + Default>(v: Option<String>) -> T {
    v.and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

const COLUMNS: &str = "id, module, target, op, title, summary, status, resolved_by, result, \
     host_ids, steps, fields, diff, confirm_timeout_secs, created_at, deadline, resolved_at, \
     restore_state, restore_error, restore_attempts, next_restore_at";

fn from_row(r: &sqlx::sqlite::SqliteRow, now: DateTime<Utc>) -> Change {
    let status: String = r.get("status");
    let deadline: Option<String> = r.get("deadline");
    let remaining_ms = if status == STATUS_PENDING {
        deadline
            .as_deref()
            .and_then(parse_ts)
            .map(|d| (d - now).num_milliseconds().max(0))
    } else {
        None
    };
    Change {
        id: r.get("id"),
        module: r.get("module"),
        target: r.get("target"),
        op: r.get("op"),
        title: r.get("title"),
        summary: r.get("summary"),
        status,
        resolved_by: r.get("resolved_by"),
        result: r.get("result"),
        host_ids: json_col(r.get("host_ids")),
        steps: json_col(r.get("steps")),
        fields: json_col(r.get("fields")),
        diff: r.get("diff"),
        confirm_timeout_secs: r.get("confirm_timeout_secs"),
        created_at: r.get("created_at"),
        deadline,
        resolved_at: r.get("resolved_at"),
        remaining_ms,
        server_time: ts(now),
        restore_state: r.get("restore_state"),
        restore_error: r.get("restore_error"),
        restore_attempts: r.get("restore_attempts"),
        next_restore_at: r.get("next_restore_at"),
    }
}

fn db_err(e: sqlx::Error) -> AppError {
    AppError::Internal(e.to_string())
}

pub async fn load(state: &AppState, id: &str) -> Result<Option<Change>, AppError> {
    load_db(&state.db, id).await
}

pub async fn load_db(db: &SqlitePool, id: &str) -> Result<Option<Change>, AppError> {
    let row = sqlx::query(&format!("SELECT {COLUMNS} FROM changes WHERE id = ?"))
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(db_err)?;
    Ok(row.map(|r| from_row(&r, Utc::now())))
}

/// The pending change of any module, if there is one.
pub async fn pending_change(state: &AppState) -> Result<Option<Change>, AppError> {
    pending_change_db(&state.db).await
}

/// [`pending_change`] for callers that only hold the database pool.
pub async fn pending_change_db(db: &SqlitePool) -> Result<Option<Change>, AppError> {
    let row = sqlx::query(&format!(
        "SELECT {COLUMNS} FROM changes WHERE status = 'pending' ORDER BY created_at LIMIT 1"
    ))
    .fetch_optional(db)
    .await
    .map_err(db_err)?;
    Ok(row.map(|r| from_row(&r, Utc::now())))
}

/// The stored before-state of a change (`Null` when missing).
pub async fn load_before_db(db: &SqlitePool, id: &str) -> Value {
    sqlx::query_scalar::<_, String>("SELECT before FROM changes WHERE id = ?")
        .bind(id)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null)
}

/// The stored before-state of a change.
pub async fn load_before(state: &AppState, id: &str) -> Result<Value, AppError> {
    let v: Option<String> = sqlx::query_scalar("SELECT before FROM changes WHERE id = ?")
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .map_err(db_err)?;
    Ok(v.and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null))
}

/// Insert a change. A `pending` change gets `deadline = now + timeout`;
/// the partial unique index refuses a second pending change.
pub async fn insert(state: &AppState, c: NewChange) -> Result<Change, AppError> {
    insert_db(&state.db, c).await
}

/// [`insert`] for callers that only hold the database pool.
pub async fn insert_db(db: &SqlitePool, c: NewChange) -> Result<Change, AppError> {
    let id = uuid::Uuid::new_v4().to_string();
    let mut conn = db.acquire().await.map_err(db_err)?;
    insert_row(&mut conn, &id, &c).await?;
    drop(conn);
    load_db(db, &id).await?.ok_or(AppError::NotFound)
}

/// Insert a pending mesh change together with the login reservation its
/// automatic restore needs, in one transaction: either both exist or
/// neither does. `Conflict` when the node has no login slot left for it.
pub async fn insert_with_restore_reservation(
    db: &SqlitePool,
    c: NewChange,
    node: &str,
) -> Result<Change, AppError> {
    let id = uuid::Uuid::new_v4().to_string();
    let mut tx = db.begin().await.map_err(db_err)?;
    insert_row(&mut tx, &id, &c).await?;
    let reserved = crate::xiaomi::ledger::reserve_restore_slot(&mut tx, node, &id)
        .await
        .map_err(db_err)?;
    if !reserved {
        return Err(AppError::Conflict(
            "no login slot left for the automatic restore of this change".into(),
        ));
    }
    tx.commit().await.map_err(db_err)?;
    load_db(db, &id).await?.ok_or(AppError::NotFound)
}

async fn insert_row(
    conn: &mut sqlx::SqliteConnection,
    id: &str,
    c: &NewChange,
) -> Result<(), AppError> {
    let now = Utc::now();
    let pending = c.status == STATUS_PENDING;
    let deadline = pending.then(|| ts(now + chrono::Duration::seconds(c.confirm_timeout_secs)));
    let resolved_at = (!pending).then(|| ts(now));
    sqlx::query(
        "INSERT INTO changes (id, module, target, op, title, summary, status, resolved_by, result, \
           host_ids, steps, fields, diff, before, confirm_timeout_secs, created_at, deadline, resolved_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(&c.module)
    .bind(&c.target)
    .bind(&c.op)
    .bind(&c.title)
    .bind(&c.summary)
    .bind(&c.status)
    .bind(&c.resolved_by)
    .bind(&c.result)
    .bind(serde_json::to_string(&c.host_ids).unwrap_or_default())
    .bind(serde_json::to_string(&c.steps).unwrap_or_default())
    .bind(serde_json::to_string(&c.fields).unwrap_or_default())
    .bind(&c.diff)
    .bind(serde_json::to_string(&c.before).unwrap_or_default())
    .bind(c.confirm_timeout_secs)
    .bind(ts(now))
    .bind(deadline)
    .bind(resolved_at)
    .execute(conn)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(ref d) if d.message().contains("UNIQUE") => {
            AppError::Conflict("another change is pending: confirm or roll it back first".into())
        }
        e => db_err(e),
    })?;
    Ok(())
}

/// Record what a pending change actually applied, once the module finished
/// applying it: rows, diff, steps, the before-state the rollback restores,
/// and a fresh confirm window from now. Only touches a still-pending change.
#[allow(clippy::too_many_arguments)]
pub async fn update_applied_db(
    db: &SqlitePool,
    id: &str,
    summary: &str,
    steps: &[ChangeStep],
    fields: &[FieldChange],
    diff: &str,
    before: &Value,
    confirm_timeout_secs: i64,
) -> Result<Change, AppError> {
    let deadline = ts(Utc::now() + chrono::Duration::seconds(confirm_timeout_secs));
    let res = sqlx::query(
        "UPDATE changes SET summary = ?, steps = ?, fields = ?, diff = ?, before = ?, deadline = ? \
         WHERE id = ? AND status = 'pending' AND restore_state IS NULL",
    )
    .bind(summary)
    .bind(serde_json::to_string(steps).unwrap_or_default())
    .bind(serde_json::to_string(fields).unwrap_or_default())
    .bind(diff)
    .bind(serde_json::to_string(before).unwrap_or_default())
    .bind(deadline)
    .bind(id)
    .execute(db)
    .await
    .map_err(db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::Conflict(
            "the change is no longer pending (rolled back meanwhile)".into(),
        ));
    }
    load_db(db, id).await?.ok_or(AppError::NotFound)
}

/// Close a pending change whose apply sent nothing: there is nothing to
/// confirm or restore.
pub async fn close_unapplied_db(
    db: &SqlitePool,
    id: &str,
    result: &str,
    steps: &[ChangeStep],
) -> Result<(), AppError> {
    let mut tx = db.begin().await.map_err(db_err)?;
    sqlx::query(
        "UPDATE changes SET status = ?, resolved_by = ?, result = ?, steps = ?, resolved_at = ? \
         WHERE id = ? AND status = 'pending'",
    )
    .bind(STATUS_FAILED)
    .bind(BY_APPLY_FAILED)
    .bind(result)
    .bind(serde_json::to_string(steps).unwrap_or_default())
    .bind(ts(Utc::now()))
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(db_err)?;
    release_login_reservation(&mut tx, id).await?;
    tx.commit().await.map_err(db_err)?;
    Ok(())
}

/// Keep a change pending after a failed rollback and schedule the retry.
async fn mark_restore_failed(
    state: &AppState,
    c: &Change,
    by: &str,
    error: &str,
    result: &str,
    steps: &[ChangeStep],
) -> Result<Change, AppError> {
    let attempts = c.restore_attempts.saturating_add(1);
    // Counted from this attempt. A timer attempt that ran before the
    // deadline (an early timer in tests, clock skew) counts from the
    // deadline; an operator's Roll back always from now.
    let now = Utc::now();
    let base = if by == BY_OPERATOR {
        now
    } else {
        c.deadline
            .as_deref()
            .and_then(parse_ts)
            .map_or(now, |d| d.max(now))
    };
    let next = ts(base + restore_retry_delay(attempts));
    sqlx::query(
        "UPDATE changes SET restore_state = ?, restore_error = ?, restore_attempts = ?, \
           next_restore_at = ?, result = ?, steps = ? \
         WHERE id = ? AND status = 'pending'",
    )
    .bind(RESTORE_FAILED)
    .bind(error)
    .bind(attempts)
    .bind(&next)
    .bind(result)
    .bind(serde_json::to_string(steps).unwrap_or_default())
    .bind(&c.id)
    .execute(&state.db)
    .await
    .map_err(db_err)?;
    load(state, &c.id).await?.ok_or(AppError::NotFound)
}

/// A step other than "awaiting confirm" is still running: the module is
/// still applying the change.
fn still_applying(c: &Change) -> bool {
    c.steps
        .iter()
        .any(|s| s.state == "active" && s.key != "confirm")
}

/// Record the outcome of a pending change. A change that is no longer
/// pending keeps its outcome: a terminal status is never overwritten.
pub async fn resolve(
    state: &AppState,
    id: &str,
    status: &str,
    by: &str,
    result: &str,
    steps: &[ChangeStep],
) -> Result<Change, AppError> {
    // The terminal status and the release of the restore's reserved login
    // commit together: no window where a closed change still holds the slot
    // or a pending one has lost it.
    let mut tx = state.db.begin().await.map_err(db_err)?;
    sqlx::query(
        "UPDATE changes SET status = ?, resolved_by = ?, result = ?, steps = ?, resolved_at = ?, \
           restore_state = NULL, next_restore_at = NULL \
         WHERE id = ? AND status = 'pending'",
    )
    .bind(status)
    .bind(by)
    .bind(result)
    .bind(serde_json::to_string(steps).unwrap_or_default())
    .bind(ts(Utc::now()))
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(db_err)?;
    release_login_reservation(&mut tx, id).await?;
    tx.commit().await.map_err(db_err)?;
    load(state, id).await?.ok_or(AppError::NotFound)
}

/// A resolved mesh change no longer needs the login slot its Fix reserved
/// for the restore. Runs inside the transaction that closes the change, so
/// a failure here rolls the status update back too.
async fn release_login_reservation(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    id: &str,
) -> Result<(), AppError> {
    sqlx::query(
        "DELETE FROM mesh_restore_reservations WHERE change_id = ? \
           AND (SELECT status FROM changes WHERE id = mesh_restore_reservations.change_id) != 'pending'",
    )
    .bind(id)
    .execute(&mut **tx)
    .await
    .map_err(db_err)?;
    Ok(())
}

/// Mark the "awaiting confirm" step with its outcome.
pub fn settle_confirm_step(steps: &mut [ChangeStep], state: &str, label: &str) {
    if let Some(s) = steps.iter_mut().find(|s| s.key == "confirm") {
        s.state = state.into();
        s.label = label.into();
    }
}

// ─── Transitions ────────────────────────────────────────────

/// Confirm the pending change `id`. Refused once the deadline has passed:
/// the timer owns the change then.
pub async fn confirm_change(state: &AppState, id: &str) -> Result<Change, AppError> {
    let _guard = state.change_lock.lock().await;
    let c = load(state, id).await?.ok_or(AppError::NotFound)?;
    if c.status != STATUS_PENDING {
        return Err(AppError::Conflict(format!(
            "change is already {}",
            c.status.replace('_', " ")
        )));
    }
    // The rollback failed and is being retried: Confirm stops the retries
    // and keeps the settings the node has now. Always available, whatever
    // the steps say (an apply interrupted by a restart never finishes).
    if c.restore_state.as_deref() == Some(RESTORE_FAILED) {
        let mut steps = c.steps.clone();
        if let Some(s) = steps.iter_mut().find(|s| s.key == "rollback") {
            s.state = "skipped".into();
            s.label = "Roll back stopped".into();
        }
        let out = resolve(
            state,
            id,
            STATUS_CONFIRMED,
            BY_OPERATOR,
            "confirmed by operator after the automatic restore failed: the node keeps its current settings",
            &steps,
        )
        .await?;
        info!(change = %id, title = %c.title, "Change confirmed after a failed restore");
        return Ok(out);
    }
    if still_applying(&c) {
        return Err(AppError::Conflict(
            "the change is still being applied; confirm once it is done".into(),
        ));
    }
    if c.remaining_ms == Some(0) {
        drop(_guard);
        let _ = rollback_change(state, id, BY_TIMER).await;
        return Err(AppError::Conflict(
            "the confirm deadline has passed; the change was rolled back".into(),
        ));
    }
    let mut steps = c.steps.clone();
    settle_confirm_step(&mut steps, "ok", "Confirmed");
    let out = resolve(
        state,
        id,
        STATUS_CONFIRMED,
        BY_OPERATOR,
        "confirmed by operator",
        &steps,
    )
    .await?;
    info!(change = %id, title = %c.title, "Change confirmed");
    Ok(out)
}

/// Roll back the pending change `id` (operator, timer or restart).
pub async fn rollback_change(state: &AppState, id: &str, by: &str) -> Result<Change, AppError> {
    rollback_change_due(state, id, by, None).await
}

/// [`rollback_change`]; the watchdog passes its clock, so a failed restore
/// whose retry time moved meanwhile is re-checked under the change lock.
async fn rollback_change_due(
    state: &AppState,
    id: &str,
    by: &str,
    due_at: Option<DateTime<Utc>>,
) -> Result<Change, AppError> {
    let _guard = state.change_lock.lock().await;
    let c = load(state, id).await?.ok_or(AppError::NotFound)?;
    if c.status != STATUS_PENDING {
        return Err(AppError::Conflict(format!(
            "change is already {}",
            c.status.replace('_', " ")
        )));
    }
    if let Some(now) = due_at {
        let not_yet = c
            .next_restore_at
            .as_deref()
            .and_then(parse_ts)
            .is_some_and(|t| t > now);
        if not_yet {
            return Err(AppError::Conflict("restore retry not due yet".into()));
        }
    }
    let before = load_before(state, id).await?;
    let mut steps = c.steps.clone();
    // A rollback ends any apply still marked as running (e.g. one cut off
    // by a restart): it never finishes now.
    for s in steps
        .iter_mut()
        .filter(|s| s.state == "active" && s.key != "confirm")
    {
        s.state = "warn".into();
        s.label = format!("{} (interrupted)", s.label);
    }
    settle_confirm_step(
        &mut steps,
        "skipped",
        match by {
            BY_OPERATOR => "Rolled back",
            BY_RESTART => "Controller restarted",
            _ => "Not confirmed in time",
        },
    );
    let restore = match c.module.as_str() {
        "ingress" => super::ingress::restore(state, &before, by).await,
        "cutover" => super::cutover::restore(&before),
        // Reads the change again under the mesh action lock: a Fix still
        // applying may have narrowed or closed it meanwhile.
        "mesh" => {
            crate::mesh_manage::actions::restore_fix(&state.db, &state.mesh_manager, id, by).await
        }
        other => Err(format!("no rollback handler for module {other}")),
    };
    let (step, mut result) = match &restore {
        Ok(detail) => (
            ChangeStep::new("rollback", "Roll back", "ok", Some(detail.clone())),
            String::new(),
        ),
        Err(e) if restore_is_retried(&c.module) => (
            ChangeStep::new(
                "rollback",
                "Roll back failed, retrying",
                "failed",
                Some(e.clone()),
            ),
            String::new(),
        ),
        Err(e) => (
            ChangeStep::new("rollback", "Roll back", "failed", Some(e.clone())),
            format!(" (rollback error: {e})"),
        ),
    };
    // The change may have been closed while the restore waited (e.g. the
    // Fix sent nothing and closed it as failed): keep that outcome.
    let now_row = load(state, id).await?.ok_or(AppError::NotFound)?;
    if now_row.status != STATUS_PENDING {
        return Ok(now_row);
    }
    // A retried rollback replaces the step of the previous attempt.
    steps.retain(|s| s.key != "rollback");
    steps.push(step);
    if let Err(e) = &restore {
        if restore_is_retried(&c.module) {
            let attempts = c.restore_attempts.saturating_add(1);
            let result = format!(
                "restore failed (attempt {attempts}): {e}. The previous settings are written back \
                 automatically once possible; Roll back retries now, Confirm keeps the current settings."
            );
            let out = mark_restore_failed(state, &c, by, e, &result, &steps).await?;
            warn!(change = %id, title = %c.title, by, attempts, "Change rollback failed; retry scheduled");
            return Ok(out);
        }
    }
    let why = match by {
        BY_OPERATOR => "rolled back by operator".to_string(),
        BY_RESTART => {
            "rolled back automatically: the controller restarted while the change was pending"
                .into()
        }
        _ => format!(
            "rolled back automatically: not confirmed within {}",
            human_secs(c.confirm_timeout_secs)
        ),
    };
    result.insert_str(0, &why);
    if c.restore_attempts > 0 && restore.is_ok() {
        result.push_str(&format!(
            " (restored after {} failed attempt(s))",
            c.restore_attempts
        ));
    }
    let out = resolve(state, id, STATUS_ROLLED_BACK, by, &result, &steps).await?;
    warn!(change = %id, title = %c.title, by, "Change rolled back");
    Ok(out)
}

pub fn human_secs(s: i64) -> String {
    if s >= 60 && s % 60 == 0 {
        format!("{} min", s / 60)
    } else {
        format!("{s} s")
    }
}

/// Roll back every pending change whose deadline is at or before `now`.
pub async fn expire_due(state: &AppState, now: DateTime<Utc>) -> usize {
    let pending: Vec<(String, Option<String>, Option<String>)> = match sqlx::query_as(
        "SELECT id, deadline, next_restore_at FROM changes WHERE status = 'pending'",
    )
    .fetch_all(&state.db)
    .await
    {
        Ok(v) => v,
        Err(e) => {
            error!("change watchdog: {e}");
            return 0;
        }
    };
    let mut n = 0;
    for (id, deadline, next_restore) in pending {
        let due = deadline
            .as_deref()
            .and_then(parse_ts)
            .is_none_or(|d| d <= now)
            // A failed rollback waits for its retry time.
            && next_restore
                .as_deref()
                .and_then(parse_ts)
                .is_none_or(|t| t <= now);
        if due
            && rollback_change_due(state, &id, BY_TIMER, Some(now))
                .await
                .is_ok()
        {
            n += 1;
        }
    }
    n
}

/// Roll back every pending change (controller start). A failed rollback
/// keeps its retry time: the watchdog picks it up then, not right away.
pub async fn rollback_all_pending(state: &AppState, by: &str) -> usize {
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM changes WHERE status = 'pending' \
           AND (next_restore_at IS NULL OR next_restore_at <= ?)",
    )
    .bind(ts(Utc::now()))
    .fetch_all(&state.db)
    .await
    .unwrap_or_default();
    let mut n = 0;
    for id in ids {
        if rollback_change(state, &id, by).await.is_ok() {
            n += 1;
        }
    }
    n
}

/// Poll for due changes every `interval` (spawned by `start_change_watchdog`).
pub async fn watch_loop(state: AppState, interval: Duration) {
    loop {
        tokio::time::sleep(interval).await;
        expire_due(&state, Utc::now()).await;
    }
}

/// On start, a change left pending by the previous process is rolled back
/// (nobody can confirm it in time any more); then the deadline timer runs.
pub fn start_change_watchdog(state: AppState) {
    tokio::spawn(async move {
        let n = rollback_all_pending(&state, BY_RESTART).await;
        if n > 0 {
            warn!(
                count = n,
                "Rolled back changes left pending by the previous run"
            );
        }
        watch_loop(state, WATCH_INTERVAL).await;
    });
}

// ─── Handlers ───────────────────────────────────────────────

#[derive(Debug, Deserialize, Default)]
pub struct ListQuery {
    pub module: Option<String>,
    pub host_id: Option<String>,
    pub limit: Option<i64>,
}

/// GET /api/v1/changes — newest first.
pub async fn list(
    State(state): State<AppState>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Vec<Change>>, AppError> {
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let mut sql = format!("SELECT {COLUMNS} FROM changes WHERE 1 = 1");
    if q.module.is_some() {
        sql.push_str(" AND module = ?");
    }
    if q.host_id.is_some() {
        sql.push_str(" AND instr(host_ids, ?) > 0");
    }
    sql.push_str(" ORDER BY created_at DESC LIMIT ?");
    let mut query = sqlx::query(&sql);
    if let Some(m) = &q.module {
        query = query.bind(m);
    }
    if let Some(h) = &q.host_id {
        query = query.bind(format!("\"{h}\""));
    }
    let rows = query
        .bind(limit)
        .fetch_all(&state.db)
        .await
        .map_err(db_err)?;
    let now = Utc::now();
    Ok(Json(rows.iter().map(|r| from_row(r, now)).collect()))
}

#[derive(Debug, Serialize)]
pub struct PendingResponse {
    pub change: Option<Change>,
    pub server_time: String,
}

/// GET /api/v1/changes/pending
pub async fn pending(State(state): State<AppState>) -> Result<Json<PendingResponse>, AppError> {
    Ok(Json(PendingResponse {
        change: pending_change(&state).await?,
        server_time: ts(Utc::now()),
    }))
}

/// GET /api/v1/changes/{id}
pub async fn get_one(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Change>, AppError> {
    load(&state, &id).await?.ok_or(AppError::NotFound).map(Json)
}

/// POST /api/v1/changes/{id}/confirm
///
/// Read-only sessions are refused by `auth_middleware` (every non-GET
/// request), so Confirm and Roll back need the operator or admin role.
pub async fn confirm(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Change>, AppError> {
    confirm_change(&state, &id).await.map(Json)
}

/// POST /api/v1/changes/{id}/rollback
pub async fn rollback(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Change>, AppError> {
    rollback_change(&state, &id, BY_OPERATOR).await.map(Json)
}

#[cfg(test)]
mod retry_tests {
    use super::restore_retry_delay;

    #[test]
    fn restore_retries_double_from_one_minute_and_cap_at_thirty() {
        for (attempts, seconds) in [
            (i64::MIN, 60),
            (0, 60),
            (1, 60),
            (2, 120),
            (3, 240),
            (4, 480),
            (5, 960),
            (6, 1800),
            (i64::MAX, 1800),
        ] {
            assert_eq!(restore_retry_delay(attempts).num_seconds(), seconds);
        }
    }
}
