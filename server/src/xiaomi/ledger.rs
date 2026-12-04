//! Per-node daily login budget for Xiaomi MiWiFi routers.
//!
//! Every login flow against a router goes through [`LoginLedger::try_acquire`]
//! first. Once a node has used its daily budget (UTC day), further logins are
//! refused until midnight UTC, so a bug in any caller cannot turn into a login
//! storm against the router again (#933).
//!
//! The ledger is in memory; the mesh manager persists its events to SQLite and
//! seeds the counters back on startup, so a restart does not reset the budget.

use chrono::{DateTime, NaiveDate, Utc};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// Default number of login flows allowed per node per UTC day.
///
/// One long-lived client per node renews its token every 30 minutes, i.e. at
/// most 48 logins a day; the rest is headroom for retries and reboot checks.
pub const DEFAULT_DAILY_LOGIN_BUDGET: u32 = 60;

/// Upper bound on events kept in memory between two flushes.
const MAX_PENDING_EVENTS: usize = 10_000;

/// Outcome of one login attempt as recorded in the ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginOutcome {
    Ok,
    Failed,
    /// Not attempted: the daily budget was used up.
    Refused,
}

impl LoginOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Refused => "refused",
        }
    }
}

/// One login attempt (or refusal) for a node.
#[derive(Debug, Clone)]
pub struct LoginEvent {
    pub at: DateTime<Utc>,
    pub node: String,
    pub outcome: LoginOutcome,
    pub duration: Option<Duration>,
}

/// Error returned when a node has no login left today.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetExhausted {
    pub node: String,
    pub used: u32,
    pub limit: u32,
}

impl std::fmt::Display for BudgetExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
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
    /// Login flows started today (successful or not).
    pub attempts: u32,
    /// Logins refused today because the budget was used up.
    pub refused: u32,
}

#[derive(Debug)]
struct Inner {
    day: NaiveDate,
    usage: HashMap<String, NodeUsage>,
    /// Most recent successful login per node (time, duration).
    last_ok: HashMap<String, (DateTime<Utc>, Duration)>,
    pending: Vec<LoginEvent>,
}

/// Shared per-node login counter with a hard daily limit.
#[derive(Debug)]
pub struct LoginLedger {
    limit: AtomicU32,
    inner: Mutex<Inner>,
}

impl Default for LoginLedger {
    fn default() -> Self {
        Self::new(DEFAULT_DAILY_LOGIN_BUDGET)
    }
}

impl LoginLedger {
    pub fn new(limit: u32) -> Self {
        Self {
            limit: AtomicU32::new(limit),
            inner: Mutex::new(Inner {
                day: Utc::now().date_naive(),
                usage: HashMap::new(),
                last_ok: HashMap::new(),
                pending: Vec::new(),
            }),
        }
    }

    pub fn limit(&self) -> u32 {
        self.limit.load(Ordering::Relaxed)
    }

    pub fn set_limit(&self, limit: u32) {
        self.limit.store(limit, Ordering::Relaxed);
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

    fn push(inner: &mut Inner, event: LoginEvent) {
        if inner.pending.len() < MAX_PENDING_EVENTS {
            inner.pending.push(event);
        }
    }

    /// Reserve one login for `node`, or refuse it when the budget is used up.
    pub fn try_acquire(&self, node: &str) -> Result<(), BudgetExhausted> {
        self.try_acquire_at(node, Utc::now())
    }

    pub(crate) fn try_acquire_at(
        &self,
        node: &str,
        now: DateTime<Utc>,
    ) -> Result<(), BudgetExhausted> {
        let limit = self.limit();
        let mut inner = self.lock();
        Self::roll_day(&mut inner, now);
        let usage = inner.usage.entry(node.to_string()).or_default();
        if usage.attempts >= limit {
            usage.refused = usage.refused.saturating_add(1);
            let used = usage.attempts;
            Self::push(
                &mut inner,
                LoginEvent {
                    at: now,
                    node: node.to_string(),
                    outcome: LoginOutcome::Refused,
                    duration: None,
                },
            );
            return Err(BudgetExhausted {
                node: node.to_string(),
                used,
                limit,
            });
        }
        usage.attempts += 1;
        Ok(())
    }

    /// Record the result of a login that [`Self::try_acquire`] allowed.
    pub fn record(&self, node: &str, ok: bool, duration: Duration) {
        let now = Utc::now();
        let mut inner = self.lock();
        if ok {
            inner.last_ok.insert(node.to_string(), (now, duration));
        }
        Self::push(
            &mut inner,
            LoginEvent {
                at: now,
                node: node.to_string(),
                outcome: if ok {
                    LoginOutcome::Ok
                } else {
                    LoginOutcome::Failed
                },
                duration: Some(duration),
            },
        );
    }

    /// Restore today's counters after a restart (from persisted events).
    ///
    /// Keeps the larger value, so seeding never lowers a live counter.
    pub fn seed(&self, node: &str, day: NaiveDate, usage: NodeUsage) {
        let mut inner = self.lock();
        Self::roll_day(&mut inner, Utc::now());
        if inner.day != day {
            return;
        }
        let entry = inner.usage.entry(node.to_string()).or_default();
        entry.attempts = entry.attempts.max(usage.attempts);
        entry.refused = entry.refused.max(usage.refused);
    }

    /// Most recent successful login of `node` (when, how long it took).
    pub fn last_login(&self, node: &str) -> Option<(DateTime<Utc>, Duration)> {
        self.lock().last_ok.get(node).copied()
    }

    /// Today's usage of one node.
    pub fn usage(&self, node: &str) -> NodeUsage {
        let mut inner = self.lock();
        Self::roll_day(&mut inner, Utc::now());
        inner.usage.get(node).copied().unwrap_or_default()
    }

    /// Logins left today for `node`.
    pub fn remaining(&self, node: &str) -> u32 {
        self.limit().saturating_sub(self.usage(node).attempts)
    }

    /// Take the events recorded since the last call (for persistence).
    pub fn drain_events(&self) -> Vec<LoginEvent> {
        std::mem::take(&mut self.lock().pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn refuses_after_limit_and_counts_refusals() {
        let ledger = LoginLedger::new(3);
        let now = Utc.with_ymd_and_hms(2026, 1, 10, 12, 0, 0).unwrap();
        for _ in 0..3 {
            ledger.try_acquire_at("node-a", now).expect("within budget");
        }
        let err = ledger.try_acquire_at("node-a", now).unwrap_err();
        assert_eq!(err.used, 3);
        assert_eq!(err.limit, 3);
        // Other nodes have their own budget.
        ledger
            .try_acquire_at("node-b", now)
            .expect("separate budget");

        let events = ledger.drain_events();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.outcome == LoginOutcome::Refused)
                .count(),
            1
        );
    }

    #[test]
    fn budget_resets_on_new_utc_day() {
        let ledger = LoginLedger::new(1);
        let day1 = Utc.with_ymd_and_hms(2026, 1, 10, 23, 59, 0).unwrap();
        let day2 = Utc.with_ymd_and_hms(2026, 1, 11, 0, 0, 1).unwrap();
        ledger.try_acquire_at("n", day1).unwrap();
        assert!(ledger.try_acquire_at("n", day1).is_err());
        ledger
            .try_acquire_at("n", day2)
            .expect("new day, new budget");
    }

    #[test]
    fn seed_never_lowers_live_counter() {
        let ledger = LoginLedger::new(10);
        let today = Utc::now().date_naive();
        ledger.try_acquire("n").unwrap();
        ledger.try_acquire("n").unwrap();
        ledger.seed(
            "n",
            today,
            NodeUsage {
                attempts: 1,
                refused: 0,
            },
        );
        assert_eq!(ledger.usage("n").attempts, 2);
        ledger.seed(
            "n",
            today,
            NodeUsage {
                attempts: 7,
                refused: 1,
            },
        );
        assert_eq!(ledger.usage("n").attempts, 7);
        assert_eq!(ledger.remaining("n"), 3);
    }
}
