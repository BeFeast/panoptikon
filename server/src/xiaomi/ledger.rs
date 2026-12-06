//! Per-node daily login budget for Xiaomi MiWiFi routers.
//!
//! Every login **POST** against a router needs a permit from
//! [`LoginLedger::reserve`] first. Once a node has used its daily budget
//! (UTC day), further logins are refused until midnight UTC, so a bug in any
//! caller cannot turn into a login storm against the router again (#933).
//!
//! With a store attached (production), logins of a mesh write (Fix,
//! reboot, restore: see [`with_write_login`]) are also held to a rolling
//! hourly cap; polling and reads keep the daily budget only.
//! The permit is a row in
//! `mesh_login_events` written **before** the POST, by one atomic
//! check-and-insert. A crash right after the POST therefore still counts, a
//! restart cannot reset the budget, and an unavailable store refuses the
//! login (fail closed). A pending row occupies its rolling-hour and daily
//! slots because the controller cannot know whether its POST reached the
//! router. It counts until it ages out even if no outcome was recorded. Without a store (unit tests) the count is in memory.
//!
//! A mesh Fix holds a **restore reservation** (`mesh_restore_reservations`,
//! keyed by its change): one login slot of the node, daily and hourly, that
//! ordinary logins cannot take. It is written in the same transaction as the
//! pending change. Only a login made inside [`with_restore_reservation`] for
//! that change uses it, consuming it in the same transaction that records
//! the login; resolving the change releases it.

use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Default number of login POSTs allowed per node per UTC day.
///
/// One long-lived client per node renews its token every 30 minutes, i.e. at
/// most 48 logins a day; the rest is headroom for retries and reboot checks.
pub const DEFAULT_DAILY_LOGIN_BUDGET: u32 = 60;
/// Maximum login POSTs per node in a rolling hour, including failed attempts.
const HOURLY_LOGIN_BUDGET: u32 = 2;

/// Setting that holds the daily limit; with a store attached it is read by
/// every reservation, so a cached copy can never override it.
pub const LIMIT_SETTING_KEY: &str = "xiaomi_mesh_login_budget_per_day";
tokio::task_local! {
    /// Change whose restore reservation logins in this task may use.
    static RESTORE_CHANGE: String;
}
tokio::task_local! {
    /// Logins in this task serve a mesh write (Fix, reboot, restore).
    static WRITE_LOGIN: ();
}

/// Run `fut` so that its logins count as write logins: they are also held
/// to the rolling hourly cap. Polling and reads stay on the daily budget only.
pub async fn with_write_login<F: std::future::Future>(fut: F) -> F::Output {
    WRITE_LOGIN.scope((), fut).await
}

fn write_login() -> bool {
    WRITE_LOGIN.try_with(|_| ()).is_ok() || !restore_change().is_empty()
}

/// Run `fut` so that a login it needs may use the restore reservation of
/// `change_id` (the automatic restore of that mesh Fix).
pub async fn with_restore_reservation<F: std::future::Future>(
    change_id: &str,
    fut: F,
) -> F::Output {
    RESTORE_CHANGE
        .scope(change_id.to_string(), WRITE_LOGIN.scope((), fut))
        .await
}

fn restore_change() -> String {
    RESTORE_CHANGE.try_with(Clone::clone).unwrap_or_default()
}

/// Restore reservations of the node (they occupy slots).
const HELD_SQL: &str = "(SELECT COUNT(*) FROM mesh_restore_reservations WHERE node_ip = ?)";

/// Bounds applied to the saved limit.
pub const MIN_DAILY_LOGIN_BUDGET: u32 = 10;
pub const MAX_DAILY_LOGIN_BUDGET: u32 = 500;

/// SQL expression for the effective limit: the saved setting, clamped, or
/// the default. Binds: none.
fn limit_sql() -> String {
    format!(
        "COALESCE((SELECT MAX({MIN_DAILY_LOGIN_BUDGET}, MIN({MAX_DAILY_LOGIN_BUDGET}, CAST(value AS INTEGER))) \
           FROM settings WHERE key = '{LIMIT_SETTING_KEY}' AND CAST(value AS INTEGER) > 0), \
         {DEFAULT_DAILY_LOGIN_BUDGET})"
    )
}

/// Why a login POST was not allowed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetExhausted {
    pub node: String,
    pub used: u32,
    pub limit: u32,
    /// The budget store could not be read or written (fail closed).
    pub store_unavailable: bool,
    pub hourly: bool,
}

impl std::fmt::Display for BudgetExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.store_unavailable {
            return write!(
                f,
                "MiWiFi login for {} refused: login budget store unavailable",
                self.node
            );
        }
        if self.hourly {
            return write!(f, "rolling hourly MiWiFi login budget exhausted for {} (maximum {HOURLY_LOGIN_BUDGET} per hour)", self.node);
        }
        write!(
            f,
            "daily MiWiFi login budget exhausted for {} ({}/{} today, resets 00:00 UTC)",
            self.node, self.used, self.limit
        )
    }
}

impl std::error::Error for BudgetExhausted {}

/// Today's usage for one node.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NodeUsage {
    /// Login POSTs reserved today (sent, in flight, or interrupted).
    pub attempts: u32,
    /// Logins refused today because the budget was used up.
    pub refused: u32,
}

/// A reserved login slot; hand it back with [`LoginLedger::complete`].
#[derive(Debug)]
pub struct LoginPermit {
    node: String,
    row_id: Option<i64>,
}

#[derive(Debug)]
struct Inner {
    day: NaiveDate,
    /// Mirror of today's usage (authoritative only without a store).
    usage: HashMap<String, NodeUsage>,
    /// Most recent successful login per node (time, duration).
    last_ok: HashMap<String, (DateTime<Utc>, Duration)>,
}

/// Shared per-node login counter with a hard daily limit.
#[derive(Debug)]
pub struct LoginLedger {
    limit: AtomicU32,
    store: OnceLock<SqlitePool>,
    inner: Mutex<Inner>,
}

impl Default for LoginLedger {
    fn default() -> Self {
        Self::new(DEFAULT_DAILY_LOGIN_BUDGET)
    }
}

fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn day_start(t: DateTime<Utc>) -> String {
    format!("{}T00:00:00Z", t.date_naive().format("%Y-%m-%d"))
}

impl LoginLedger {
    pub fn new(limit: u32) -> Self {
        Self {
            limit: AtomicU32::new(limit),
            store: OnceLock::new(),
            inner: Mutex::new(Inner {
                day: Utc::now().date_naive(),
                usage: HashMap::new(),
                last_ok: HashMap::new(),
            }),
        }
    }

    pub fn limit(&self) -> u32 {
        self.limit.load(Ordering::Relaxed)
    }

    pub fn set_limit(&self, limit: u32) {
        self.limit.store(limit, Ordering::Relaxed);
    }

    /// Make SQLite the authoritative budget store and load today's counts.
    /// Call once at startup, before any router client is used.
    pub async fn attach_store(&self, db: SqlitePool) {
        let _ = self.store.set(db);
        self.refresh_usage().await;
    }

    pub fn has_store(&self) -> bool {
        self.store.get().is_some()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn roll_day(inner: &mut Inner, now: DateTime<Utc>) {
        let today = now.date_naive();
        if inner.day != today {
            inner.day = today;
            inner.usage.clear();
        }
    }

    /// Reload today's usage mirror and the limit from the store.
    pub async fn refresh_usage(&self) {
        let Some(db) = self.store.get() else {
            return;
        };
        if let Ok(limit) = sqlx::query_scalar::<_, i64>(&format!("SELECT {}", limit_sql()))
            .fetch_one(db)
            .await
        {
            self.set_limit(limit.max(0) as u32);
        }
        let now = Utc::now();
        let rows: Result<Vec<(String, i64, i64)>, _> = sqlx::query_as(
            "SELECT node_ip, \
                    SUM(CASE WHEN outcome != 'refused' THEN 1 ELSE 0 END), \
                    SUM(CASE WHEN outcome = 'refused' THEN 1 ELSE 0 END) \
             FROM mesh_login_events WHERE at >= ? GROUP BY node_ip",
        )
        .bind(day_start(now))
        .fetch_all(db)
        .await;
        // Keep the last known numbers when the store cannot be read (display
        // only: reservations always count in SQLite).
        let Ok(rows) = rows else {
            return;
        };
        let mut inner = self.lock();
        Self::roll_day(&mut inner, now);
        inner.usage.clear();
        for (node, attempts, refused) in rows {
            inner.usage.insert(
                node,
                NodeUsage {
                    attempts: attempts.max(0) as u32,
                    refused: refused.max(0) as u32,
                },
            );
        }
    }

    /// Reserve one login POST for `node`, or refuse it.
    pub async fn reserve(&self, node: &str) -> Result<LoginPermit, BudgetExhausted> {
        let now = Utc::now();
        let limit = self.limit();
        match self.store.get() {
            Some(db) => self.reserve_durable(db, node, now).await,
            None => self.reserve_in_memory(node, now, limit),
        }
    }

    async fn reserve_durable(
        &self,
        db: &SqlitePool,
        node: &str,
        now: DateTime<Utc>,
    ) -> Result<LoginPermit, BudgetExhausted> {
        let since = day_start(now);
        let hour_start = ts(now - chrono::Duration::hours(1));
        // The saved setting is the limit (the cached copy is only for display).
        let limit = sqlx::query_scalar::<_, i64>(&format!("SELECT {}", limit_sql()))
            .fetch_one(db)
            .await
            .map(|l| l.max(0) as u32);
        let limit = match limit {
            Ok(l) => {
                self.set_limit(l);
                l
            }
            Err(e) => {
                tracing::error!(node, "login budget store unavailable: {e}; refusing login");
                return Err(BudgetExhausted {
                    node: node.to_string(),
                    used: 0,
                    limit: self.limit(),
                    store_unavailable: true,
                    hourly: false,
                });
            }
        };
        let refused = |used: u32, store_unavailable: bool, hourly: bool| BudgetExhausted {
            node: node.to_string(),
            used,
            limit,
            store_unavailable,
            hourly,
        };
        // One statement: count today's reservations and insert only below the
        // saved limit. SQLite serializes writers, so concurrent callers cannot
        // both take the last slot, and a limit lowered meanwhile applies. A
        // restore reservation of the node occupies one slot, except for the
        // restore itself.
        // The login and the use of a restore reservation are one transaction.
        let change = restore_change();
        let write = write_login();
        let own =
            "(SELECT COUNT(*) FROM mesh_restore_reservations WHERE change_id = ? AND node_ip = ?)";
        // The rolling hourly cap applies to write logins only; polling keeps
        // the daily budget alone.
        let hourly_clause = if write {
            format!(
                " AND (SELECT COUNT(*) FROM mesh_login_events \
                  WHERE node_ip = ? AND at >= ? AND outcome != 'refused') \
                   + {HELD_SQL} - {own} < {HOURLY_LOGIN_BUDGET}"
            )
        } else {
            String::new()
        };
        let attempt = async {
            let mut tx = db.begin().await?;
            let sql = format!(
                "INSERT INTO mesh_login_events (at, node_ip, outcome) \
                 SELECT ?, ?, 'pending' WHERE \
                   (SELECT COUNT(*) FROM mesh_login_events \
                    WHERE node_ip = ? AND at >= ? AND outcome != 'refused') \
                     + {HELD_SQL} - {own} < {}{hourly_clause}",
                limit_sql()
            );
            let mut q = sqlx::query(&sql)
                .bind(ts(now))
                .bind(node)
                .bind(node)
                .bind(&since)
                .bind(node)
                .bind(&change)
                .bind(node);
            if write {
                q = q
                    .bind(node)
                    .bind(&hour_start)
                    .bind(node)
                    .bind(&change)
                    .bind(node);
            }
            let res = q.execute(&mut *tx).await?;
            if res.rows_affected() == 1 && !change.is_empty() {
                // Consumed by this login: only the restore of `change` uses it.
                sqlx::query(
                    "DELETE FROM mesh_restore_reservations WHERE change_id = ? AND node_ip = ?",
                )
                .bind(&change)
                .bind(node)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            Ok::<_, sqlx::Error>(res)
        };
        let res = match attempt.await {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(node, "login budget store unavailable: {e}; refusing login");
                return Err(refused(0, true, false));
            }
        };
        let used: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM mesh_login_events \
             WHERE node_ip = ? AND at >= ? AND outcome != 'refused'",
        )
        .bind(node)
        .bind(&since)
        .fetch_one(db)
        .await
        .unwrap_or(i64::from(limit));
        let used = used.max(0) as u32;

        if res.rows_affected() == 1 {
            {
                let mut inner = self.lock();
                Self::roll_day(&mut inner, now);
                inner.usage.entry(node.to_string()).or_default().attempts = used;
            }
            return Ok(LoginPermit {
                node: node.to_string(),
                row_id: Some(res.last_insert_rowid()),
            });
        }

        // Over budget: record the refusal (best effort) and refuse.
        let _ = sqlx::query(
            "INSERT INTO mesh_login_events (at, node_ip, outcome) VALUES (?, ?, 'refused')",
        )
        .bind(ts(now))
        .bind(node)
        .execute(db)
        .await;
        {
            let mut inner = self.lock();
            Self::roll_day(&mut inner, now);
            let u = inner.usage.entry(node.to_string()).or_default();
            u.attempts = used;
            u.refused = u.refused.saturating_add(1);
        }
        let err = refused(used, false, write && used < limit);
        tracing::warn!(node, "{err}");
        Err(err)
    }

    fn reserve_in_memory(
        &self,
        node: &str,
        now: DateTime<Utc>,
        limit: u32,
    ) -> Result<LoginPermit, BudgetExhausted> {
        let mut inner = self.lock();
        Self::roll_day(&mut inner, now);
        let usage = inner.usage.entry(node.to_string()).or_default();
        if usage.attempts >= limit {
            usage.refused = usage.refused.saturating_add(1);
            return Err(BudgetExhausted {
                node: node.to_string(),
                used: usage.attempts,
                limit,
                store_unavailable: false,
                hourly: false,
            });
        }
        usage.attempts += 1;
        Ok(LoginPermit {
            node: node.to_string(),
            row_id: None,
        })
    }

    /// Whether a restore reservation for `node` plus `extra` further logins
    /// (the Fix's own, when its session expired) fit in the day and the
    /// rolling hour now. Read-only: used to refuse a Fix early.
    pub async fn restore_slot_free(&self, node: &str, extra: u32) -> Result<bool, sqlx::Error> {
        let db = self.store.get().ok_or(sqlx::Error::PoolClosed)?;
        let now = Utc::now();
        let need = i64::from(extra) + 1;
        sqlx::query_scalar::<_, i64>(&format!(
            "SELECT (SELECT COUNT(*) FROM mesh_login_events \
                     WHERE node_ip = ? AND at >= ? AND outcome != 'refused') + {HELD_SQL} + ? <= {} \
                AND (SELECT COUNT(*) FROM mesh_login_events \
                     WHERE node_ip = ? AND at >= ? AND outcome != 'refused') + {HELD_SQL} + ? <= {HOURLY_LOGIN_BUDGET}",
            limit_sql()
        ))
        .bind(node)
        .bind(day_start(now))
        .bind(node)
        .bind(need)
        .bind(node)
        .bind(ts(now - chrono::Duration::hours(1)))
        .bind(node)
        .bind(need)
        .fetch_one(db)
        .await
        .map(|ok| ok == 1)
    }

    /// Whether `node` holds a restore reservation (any change).
    pub async fn has_restore_slot(&self, node: &str) -> bool {
        let Some(db) = self.store.get() else {
            return false;
        };
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM mesh_restore_reservations WHERE node_ip = ?",
        )
        .bind(node)
        .fetch_one(db)
        .await
        .is_ok_and(|n| n > 0)
    }

    /// Persisted login method of `node`: `Some(true)` = plain password.
    pub async fn auth_mode_plain(&self, node: &str) -> Option<bool> {
        let db = self.store.get()?;
        sqlx::query_scalar::<_, String>("SELECT mode FROM mesh_node_auth WHERE node_ip = ?")
            .bind(node)
            .fetch_optional(db)
            .await
            .ok()
            .flatten()
            .map(|m| m == "plain")
    }

    /// Persist the login method of `node`.
    pub async fn set_auth_mode(&self, node: &str, plain: bool) {
        let Some(db) = self.store.get() else {
            return;
        };
        let res = sqlx::query(
            "INSERT INTO mesh_node_auth (node_ip, mode, updated_at) VALUES (?, ?, ?) \
             ON CONFLICT(node_ip) DO UPDATE SET mode = excluded.mode, updated_at = excluded.updated_at",
        )
        .bind(node)
        .bind(if plain { "plain" } else { "sha256" })
        .bind(ts(Utc::now()))
        .execute(db)
        .await;
        if let Err(e) = res {
            tracing::warn!(node, "login method not saved: {e}");
        }
    }

    /// Record the result of a reserved login POST.
    pub async fn complete(&self, permit: LoginPermit, ok: bool, duration: Duration) {
        let now = Utc::now();
        if ok {
            self.lock()
                .last_ok
                .insert(permit.node.clone(), (now, duration));
        }
        if let (Some(db), Some(id)) = (self.store.get(), permit.row_id) {
            let res = sqlx::query(
                "UPDATE mesh_login_events SET outcome = ?, duration_ms = ? WHERE id = ?",
            )
            .bind(if ok { "ok" } else { "failed" })
            .bind(duration.as_millis() as i64)
            .bind(id)
            .execute(db)
            .await;
            // The reservation already counts; only the latency sample is lost.
            if let Err(e) = res {
                tracing::warn!(node = %permit.node, "login result not saved: {e}");
            }
        }
    }

    /// Most recent successful login of `node` (when, how long it took).
    pub fn last_login(&self, node: &str) -> Option<(DateTime<Utc>, Duration)> {
        self.lock().last_ok.get(node).copied()
    }

    /// Today's usage of one node (mirror of the store).
    pub fn usage(&self, node: &str) -> NodeUsage {
        let mut inner = self.lock();
        Self::roll_day(&mut inner, Utc::now());
        inner.usage.get(node).copied().unwrap_or_default()
    }

    /// Logins left today for `node`.
    pub fn remaining(&self, node: &str) -> u32 {
        self.limit().saturating_sub(self.usage(node).attempts)
    }

    /// Login POSTs of `node` in the rolling hour and the hourly cap.
    pub async fn hourly_usage(&self, node: &str) -> Result<(u32, u32), sqlx::Error> {
        let db = self.store.get().ok_or(sqlx::Error::PoolClosed)?;
        let since = ts(Utc::now() - chrono::Duration::hours(1));
        let attempts: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM mesh_login_events \
             WHERE node_ip = ? AND at >= ? AND outcome != 'refused'",
        )
        .bind(node)
        .bind(since)
        .fetch_one(db)
        .await?;
        Ok((attempts.max(0) as u32, HOURLY_LOGIN_BUDGET))
    }

    /// Is there room to log in after a reboot? Actual POSTs still need reservations.
    pub async fn has_hourly_capacity(&self, node: &str) -> Result<bool, sqlx::Error> {
        let db = self.store.get().ok_or(sqlx::Error::PoolClosed)?;
        let since = ts(Utc::now() - chrono::Duration::hours(1));
        let attempts: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM mesh_login_events \
             WHERE node_ip = ? AND at >= ? AND outcome != 'refused'",
        )
        .bind(node)
        .bind(since)
        .fetch_one(db)
        .await?;
        Ok(attempts < i64::from(HOURLY_LOGIN_BUDGET))
    }

    /// Test helper: use up `n` slots of `node` in memory and in the store.
    #[cfg(test)]
    pub(crate) async fn consume_for_test(&self, node: &str, n: u32) {
        let now = ts(Utc::now());
        for _ in 0..n {
            let db = self.store.get().expect("store");
            sqlx::query("INSERT INTO mesh_login_events (at, node_ip, outcome) VALUES (?, ?, 'ok')")
                .bind(&now)
                .bind(node)
                .execute(db)
                .await
                .unwrap();
        }
        self.refresh_usage().await;
    }
}

/// Reserve one login slot of `node` for the restore of `change_id`, inside
/// the caller's transaction (the one that inserts the pending change).
/// The existing reservations are counted before inserting this new row;
/// `+ 1` accounts for the prospective slot exactly once. This check is
/// authoritative even if a login has used the slot since admission.
/// `Ok(false)`: no room in the day or the rolling hour.
pub async fn reserve_restore_slot(
    conn: &mut sqlx::SqliteConnection,
    node: &str,
    change_id: &str,
) -> Result<bool, sqlx::Error> {
    let now = Utc::now();
    let res = sqlx::query(&format!(
        "INSERT INTO mesh_restore_reservations (change_id, node_ip, created_at) \
         SELECT ?, ?, ? WHERE \
           (SELECT COUNT(*) FROM mesh_login_events \
            WHERE node_ip = ? AND at >= ? AND outcome != 'refused') + {HELD_SQL} + 1 <= {} AND \
           (SELECT COUNT(*) FROM mesh_login_events \
            WHERE node_ip = ? AND at >= ? AND outcome != 'refused') + {HELD_SQL} + 1 <= {HOURLY_LOGIN_BUDGET}",
        limit_sql()
    ))
    .bind(change_id)
    .bind(node)
    .bind(ts(now))
    .bind(node)
    .bind(day_start(now))
    .bind(node)
    .bind(node)
    .bind(ts(now - chrono::Duration::hours(1)))
    .bind(node)
    .execute(conn)
    .await?;
    Ok(res.rows_affected() == 1)
}

/// Drop reservations whose change is no longer pending (startup: a crash
/// between resolving a change and releasing its slot).
pub async fn drop_orphan_reservations(db: &SqlitePool) {
    let res = sqlx::query(
        "DELETE FROM mesh_restore_reservations WHERE change_id NOT IN \
           (SELECT id FROM changes WHERE status = 'pending')",
    )
    .execute(db)
    .await;
    match res {
        Ok(r) if r.rows_affected() > 0 => {
            tracing::info!(
                count = r.rows_affected(),
                "dropped orphan restore login reservations"
            )
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("orphan restore reservations not checked: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn store() -> (SqlitePool, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "panoptikon-ledger-test-{}.db",
            uuid::Uuid::new_v4()
        ));
        let db = crate::db::init(path.to_str().unwrap()).await.unwrap();
        (db, path)
    }

    fn cleanup(path: &std::path::Path) {
        for suffix in ["", "-wal", "-shm"] {
            let mut p = path.as_os_str().to_owned();
            p.push(suffix);
            let _ = std::fs::remove_file(p);
        }
    }

    async fn save_limit(db: &SqlitePool, limit: u32) {
        sqlx::query("INSERT INTO settings (key, value) VALUES (?, ?)")
            .bind(LIMIT_SETTING_KEY)
            .bind(limit.to_string())
            .execute(db)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn in_memory_refuses_after_limit_per_node() {
        let ledger = LoginLedger::new(3);
        for _ in 0..3 {
            ledger.reserve("node-a").await.expect("within budget");
        }
        let err = ledger.reserve("node-a").await.unwrap_err();
        assert_eq!((err.used, err.limit), (3, 3));
        assert_eq!(ledger.usage("node-a").refused, 1);
        ledger.reserve("node-b").await.expect("separate budget");
    }

    #[tokio::test]
    async fn reservation_is_durable_before_the_login_completes() {
        let (db, path) = store().await;
        save_limit(&db, 10).await;
        let ledger = LoginLedger::new(60);
        ledger.attach_store(db.clone()).await;
        // Ten POSTs reserved, the process dies before any completes.
        let mut permits = Vec::new();
        for _ in 0..10 {
            permits.push(ledger.reserve("n").await.unwrap());
        }
        drop(permits);
        drop(ledger);

        // "Restart": a fresh ledger on the same store refuses the next one.
        let restarted = LoginLedger::new(60);
        restarted.attach_store(db.clone()).await;
        let err = restarted.reserve("n").await.unwrap_err();
        assert!(!err.store_unavailable);
        assert!(!err.hourly);
        assert_eq!((err.used, err.limit), (10, 10));
        restarted.reserve("other").await.unwrap();
        cleanup(&path);
    }

    #[tokio::test]
    async fn pending_login_holds_one_hourly_slot_until_it_ages_out() {
        let (db, path) = store().await;
        let ledger = LoginLedger::new(60);
        let at = "2026-01-01T12:00:00Z".parse::<DateTime<Utc>>().unwrap();
        with_write_login(ledger.reserve_durable(&db, "n", at))
            .await
            .unwrap();
        with_write_login(ledger.reserve_durable(&db, "n", at + chrono::Duration::minutes(30)))
            .await
            .unwrap();
        let err =
            with_write_login(ledger.reserve_durable(&db, "n", at + chrono::Duration::minutes(59)))
                .await
                .unwrap_err();
        assert!(err.hourly);
        with_write_login(ledger.reserve_durable(&db, "n", at + chrono::Duration::minutes(61)))
            .await
            .unwrap();
        cleanup(&path);
    }

    /// Gate review #1: polling logins are held to the daily budget only, as
    /// on main; the rolling hourly cap is for write logins.
    #[tokio::test]
    async fn mesh_hourly_cap_applies_to_write_logins_only() {
        let (db, path) = store().await;
        let ledger = LoginLedger::new(60);
        let at = "2026-01-01T12:00:00Z".parse::<DateTime<Utc>>().unwrap();
        // Five poll logins inside one hour: all allowed.
        for m in 0..5 {
            ledger
                .reserve_durable(&db, "n", at + chrono::Duration::minutes(m))
                .await
                .expect("polling is not capped per hour");
        }
        // A write login in the same hour is refused by the hourly cap.
        let err =
            with_write_login(ledger.reserve_durable(&db, "n", at + chrono::Duration::minutes(10)))
                .await
                .unwrap_err();
        assert!(err.hourly);
        // Polling still goes on.
        ledger
            .reserve_durable(&db, "n", at + chrono::Duration::minutes(11))
            .await
            .expect("poll after a refused write login");
        // A restore login counts as a write login too.
        let err = with_restore_reservation(
            "c1",
            ledger.reserve_durable(&db, "n", at + chrono::Duration::minutes(12)),
        )
        .await
        .unwrap_err();
        assert!(err.hourly);
        cleanup(&path);
    }

    #[tokio::test]
    async fn mesh_hourly_budget_rolls_across_midnight() {
        let (db, path) = store().await;
        let ledger = LoginLedger::new(60);
        let before = "2026-01-01T23:50:00Z".parse::<DateTime<Utc>>().unwrap();
        for _ in 0..2 {
            with_write_login(ledger.reserve_durable(&db, "n", before))
                .await
                .unwrap();
        }
        let after = before + chrono::Duration::minutes(20);
        assert!(
            with_write_login(ledger.reserve_durable(&db, "n", after))
                .await
                .unwrap_err()
                .hourly
        );
        with_write_login(ledger.reserve_durable(&db, "n", before + chrono::Duration::minutes(61)))
            .await
            .unwrap();
        cleanup(&path);
    }

    /// r2 new #1: the saved setting is the limit, not a cached copy that a
    /// concurrent poll may have overwritten with an older value.
    #[tokio::test]
    async fn reservation_uses_the_saved_limit() {
        let (db, path) = store().await;
        save_limit(&db, 10).await;
        let ledger = LoginLedger::new(60);
        ledger.attach_store(db.clone()).await;
        ledger.set_limit(60); // stale copy
        let start = "2026-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        for hour in 0..10 {
            ledger
                .reserve_durable(&db, "n", start + chrono::Duration::hours(hour))
                .await
                .expect("within the saved limit");
        }
        let err = ledger
            .reserve_durable(&db, "n", start + chrono::Duration::hours(11))
            .await
            .expect_err("saved limit is 10");
        assert_eq!(err.limit, 10);
        assert!(!err.hourly);
        cleanup(&path);
    }

    #[tokio::test]
    async fn unavailable_store_fails_closed() {
        let (db, path) = store().await;
        let ledger = LoginLedger::new(60);
        ledger.attach_store(db.clone()).await;
        db.close().await;
        let err = ledger.reserve("n").await.unwrap_err();
        assert!(err.store_unavailable);
        cleanup(&path);
    }

    #[tokio::test]
    async fn completion_records_outcome_and_latency() {
        let (db, path) = store().await;
        let ledger = LoginLedger::new(10);
        ledger.attach_store(db.clone()).await;
        let p = ledger.reserve("n").await.unwrap();
        ledger.complete(p, true, Duration::from_millis(321)).await;
        let (outcome, ms): (String, Option<i64>) =
            sqlx::query_as("SELECT outcome, duration_ms FROM mesh_login_events")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(outcome, "ok");
        assert_eq!(ms, Some(321));
        assert!(ledger.last_login("n").is_some());
        cleanup(&path);
    }
}
