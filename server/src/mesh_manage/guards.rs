//! Node health classes and the guards in front of write actions.
//!
//! Pure functions only, so every rule is unit-tested without a router.

use chrono::{DateTime, Duration, NaiveTime, Timelike, Utc};
use serde::{Deserialize, Serialize};

/// Login slower than this marks a node as `slow`.
pub const SLOW_LOGIN_S: f64 = 6.0;
/// A reboot counts as healthy again only below this login time.
pub const VERIFY_LOGIN_S: f64 = 3.0;
/// No reboot of a node that booted less than this long ago.
pub const MIN_UPTIME_S: f64 = 30.0 * 60.0;
/// Minimum time between two reboots of the same node.
pub const REBOOT_COOLDOWN: Duration = Duration::hours(12);
/// Time between accepted Fix requests for one node.
pub const FIX_COOLDOWN: Duration = Duration::minutes(5);
/// Logins a reboot (pre-check and verification) may need.
pub const REBOOT_LOGIN_RESERVE: u32 = 6;
/// Logins a fix of one node may need.
pub const FIX_LOGIN_RESERVE: u32 = 2;
/// A reboot needs an observation of the whole mesh no older than one poll
/// interval plus this many minutes.
pub const OBSERVATION_GRACE_MIN: i64 = 5;

/// Health class of a node in one observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeClass {
    /// API answers, login fast.
    Ok,
    /// API answers, last login slower than [`SLOW_LOGIN_S`].
    Slow,
    /// API does not answer, but TCP/80 does.
    Alive,
    /// Neither API nor TCP/80.
    Dead,
    /// Not polled (e.g. daily login budget used up).
    Unknown,
}

impl NodeClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Slow => "slow",
            Self::Alive => "alive",
            Self::Dead => "dead",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "ok" => Self::Ok,
            "slow" => Self::Slow,
            "alive" => Self::Alive,
            "dead" => Self::Dead,
            _ => Self::Unknown,
        }
    }

    pub fn is_degraded(self) -> bool {
        matches!(self, Self::Slow | Self::Alive | Self::Dead)
    }
}

/// Classify one observation.
pub fn classify(api_ok: bool, last_login_s: Option<f64>, tcp80: Option<bool>) -> NodeClass {
    if api_ok {
        if last_login_s.is_some_and(|s| s > SLOW_LOGIN_S) {
            NodeClass::Slow
        } else {
            NodeClass::Ok
        }
    } else if tcp80 == Some(true) {
        NodeClass::Alive
    } else {
        NodeClass::Dead
    }
}

/// Degraded in this and the previous observation ("two in a row").
///
/// `dead -> alive` is a node booting after a power cycle, not a hung one,
/// so it does not count.
pub fn degraded_twice(current: NodeClass, previous: Option<NodeClass>) -> bool {
    let Some(prev) = previous else {
        return false;
    };
    if prev == NodeClass::Dead && current == NodeClass::Alive {
        return false;
    }
    current.is_degraded() && prev.is_degraded()
}

/// Daily UTC window in which no write action runs (the satellites' own
/// scheduled reboot happens there).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuietWindow {
    start: NaiveTime,
    end: NaiveTime,
}

impl Default for QuietWindow {
    fn default() -> Self {
        Self::parse(DEFAULT_QUIET_WINDOW).expect("valid default window")
    }
}

pub const DEFAULT_QUIET_WINDOW: &str = "01:55-02:15";

impl QuietWindow {
    /// Parse `HH:MM-HH:MM` (UTC, both ends inclusive, may wrap midnight).
    pub fn parse(s: &str) -> Result<Self, String> {
        let (a, b) = s
            .trim()
            .split_once('-')
            .ok_or_else(|| format!("quiet window '{s}' must look like HH:MM-HH:MM"))?;
        let p = |t: &str| {
            NaiveTime::parse_from_str(t.trim(), "%H:%M")
                .map_err(|_| format!("quiet window '{s}': '{t}' is not HH:MM"))
        };
        Ok(Self {
            start: p(a)?,
            end: p(b)?,
        })
    }

    pub fn contains(&self, now: DateTime<Utc>) -> bool {
        let t = NaiveTime::from_hms_opt(now.hour(), now.minute(), 0).unwrap_or_default();
        if self.start <= self.end {
            t >= self.start && t <= self.end
        } else {
            t >= self.start || t <= self.end
        }
    }
}

impl std::fmt::Display for QuietWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}-{}",
            self.start.format("%H:%M"),
            self.end.format("%H:%M")
        )
    }
}

/// Why a write action is not allowed right now.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum Refusal {
    /// AP writes (Fix, Reboot) are compiled out of this build's behaviour:
    /// `PANOPTIKON_MESH_WRITES_EXPERIMENTAL` is not set.
    WritesDisabled,
    ManagementDisabled,
    ActionInProgress,
    QuietWindow {
        window: String,
    },
    Cooldown {
        until: DateTime<Utc>,
    },
    FixCooldown {
        until: DateTime<Utc>,
    },
    MultiDegraded {
        nodes: Vec<String>,
    },
    OtherNodeDegraded {
        nodes: Vec<String>,
    },
    NodeBooting,
    RecentlyBooted {
        uptime_s: f64,
    },
    NodeUnreachable,
    NotObserved,
    StaleObservation {
        age_min: i64,
    },
    PeerHealthUnknown {
        nodes: Vec<String>,
    },
    PeersMissing {
        details: Vec<String>,
    },
    UnknownNode,
    UptimeUnknown,
    StateUnavailable,
    TargetChanged,
    RebootLoginCapacity,
    LoginBudgetLow {
        remaining: u32,
        needed: u32,
    },
    /// A change (any module) waits for Confirm; its automatic restore may
    /// still write to a node.
    ChangePending {
        title: String,
    },
    /// The desired radio settings changed after the operator opened the
    /// Fix dialog: what would be written is not what was shown.
    DesiredChanged,
    /// The rolling hourly login budget has no room for the automatic restore
    /// of a Fix (and the Fix's own login, when it needs one).
    RestoreLoginCapacity,
    /// The node the dialog was opened for (its MAC) is not the node in the
    /// current observation.
    NodeChanged,
}

impl Refusal {
    pub fn code(&self) -> &'static str {
        match self {
            Self::WritesDisabled => "mesh_writes_disabled",
            Self::ManagementDisabled => "management_disabled",
            Self::ActionInProgress => "action_in_progress",
            Self::QuietWindow { .. } => "quiet_window",
            Self::Cooldown { .. } => "cooldown",
            Self::FixCooldown { .. } => "fix_cooldown",
            Self::MultiDegraded { .. } => "multi_degraded",
            Self::OtherNodeDegraded { .. } => "other_node_degraded",
            Self::NodeBooting => "node_booting",
            Self::RecentlyBooted { .. } => "recently_booted",
            Self::NodeUnreachable => "node_unreachable",
            Self::NotObserved => "not_observed",
            Self::StaleObservation { .. } => "stale_observation",
            Self::PeerHealthUnknown { .. } => "peer_health_unknown",
            Self::PeersMissing { .. } => "peers_missing",
            Self::UnknownNode => "unknown_node",
            Self::UptimeUnknown => "uptime_unknown",
            Self::StateUnavailable => "state_unavailable",
            Self::TargetChanged => "target_changed",
            Self::RebootLoginCapacity => "reboot_login_capacity",
            Self::LoginBudgetLow { .. } => "login_budget_low",
            Self::ChangePending { .. } => "change_pending",
            Self::DesiredChanged => "desired_changed",
            Self::RestoreLoginCapacity => "restore_login_capacity",
            Self::NodeChanged => "node_changed",
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WritesDisabled => write!(f, "AP writes are disabled in this build."),
            Self::ManagementDisabled => write!(
                f,
                "Mesh management is disabled (setting xiaomi_mesh_manage_enabled=0)."
            ),
            Self::ActionInProgress => write!(f, "Another mesh action is still running."),
            Self::QuietWindow { window } => write!(
                f,
                "Inside the quiet window {window} UTC (scheduled satellite reboots)."
            ),
            Self::Cooldown { until } => write!(
                f,
                "Node was rebooted less than 12 h ago; next reboot allowed after {} UTC.",
                until.format("%Y-%m-%d %H:%M")
            ),
            Self::FixCooldown { until } => write!(
                f,
                "Fix was already requested for this node. Try again after {} UTC.",
                until.format("%Y-%m-%d %H:%M")
            ),
            Self::MultiDegraded { nodes } => write!(
                f,
                "{} nodes are degraded at once ({}); likely a shared cause, not rebooting.",
                nodes.len(),
                nodes.join(", ")
            ),
            Self::OtherNodeDegraded { nodes } => write!(
                f,
                "Other node(s) degraded ({}); one problem at a time.",
                nodes.join(", ")
            ),
            Self::NodeBooting => write!(f, "Node is coming back from a power cycle (dead -> alive)."),
            Self::RecentlyBooted { uptime_s } => write!(
                f,
                "Node booted {} min ago (minimum 30 min).",
                (uptime_s / 60.0).floor()
            ),
            Self::NodeUnreachable => write!(
                f,
                "Node does not answer at all; an API reboot cannot reach it. Power-cycle it by hand."
            ),
            Self::NotObserved => write!(f, "No recent observation of this node yet."),
            Self::StaleObservation { age_min } => write!(
                f,
                "Last observation of the mesh is {age_min} min old; wait for a fresh poll."
            ),
            Self::PeerHealthUnknown { nodes } => write!(
                f,
                "Health of other node(s) unknown ({}); no reboot without evidence the rest of the mesh is fine.",
                nodes.join(", ")
            ),
            Self::PeersMissing { details } => write!(
                f,
                "The mesh is not complete ({}); no reboot without every expected node verified.",
                details.join(", ")
            ),
            Self::UnknownNode => write!(f, "Not a verified node of this mesh."),
            Self::UptimeUnknown => write!(
                f,
                "Node did not report its uptime; cannot rule out that it just booted."
            ),
            Self::StateUnavailable => write!(
                f,
                "The controller could not verify the saved state."
            ),
            Self::TargetChanged => write!(f, "Mesh settings or node identity changed. Refresh the mesh health page and try again."),
            Self::RebootLoginCapacity => write!(f, "The rolling hourly budget has no room for a login after the reboot."),
            Self::LoginBudgetLow { remaining, needed } => write!(
                f,
                "Only {remaining} login(s) left in today's budget for this node; the action needs {needed}."
            ),
            Self::ChangePending { title } => write!(
                f,
                "A change is waiting for Confirm ({title}). Confirm it or roll it back first."
            ),
            Self::DesiredChanged => write!(
                f,
                "The desired radio settings changed since this dialog was opened. Reopen it to see what would be written."
            ),
            Self::NodeChanged => write!(
                f,
                "The node changed since this dialog was opened (another device on its address). Reopen it and confirm again."
            ),
            Self::RestoreLoginCapacity => write!(
                f,
                "The rolling hourly login budget has no room for the automatic restore of this Fix; try again later."
            ),
        }
    }
}

/// Everything the reboot guard looks at.
#[derive(Debug, Clone)]
pub struct RebootContext {
    pub now: DateTime<Utc>,
    pub management_enabled: bool,
    pub action_running: bool,
    pub quiet: QuietWindow,
    /// Last time a reboot request was actually sent to this node.
    pub last_reboot_at: Option<DateTime<Utc>>,
    /// Age of the latest mesh observation (`None`: never observed).
    pub observation_age: Option<Duration>,
    pub max_observation_age: Duration,
    /// `None` when the node was never observed.
    pub target_class: Option<NodeClass>,
    pub target_prev_class: Option<NodeClass>,
    pub target_uptime_s: Option<f64>,
    /// Other nodes degraded in the latest observation.
    pub others_degraded: Vec<String>,
    /// Other nodes whose health is unknown (not polled).
    pub others_unknown: Vec<String>,
    /// Expected peers that are missing or unverified (with a reason each).
    pub missing_peers: Vec<String>,
    pub login_budget_remaining: u32,
}

/// Decide whether a reboot of the target node may start.
pub fn check_reboot(ctx: &RebootContext) -> Result<(), Refusal> {
    if !ctx.management_enabled {
        return Err(Refusal::ManagementDisabled);
    }
    if ctx.action_running {
        return Err(Refusal::ActionInProgress);
    }
    if ctx.quiet.contains(ctx.now) {
        return Err(Refusal::QuietWindow {
            window: ctx.quiet.to_string(),
        });
    }
    if let Some(last) = ctx.last_reboot_at {
        let until = last + REBOOT_COOLDOWN;
        if ctx.now < until {
            return Err(Refusal::Cooldown { until });
        }
    }
    let Some(class) = ctx.target_class else {
        return Err(Refusal::NotObserved);
    };
    if class == NodeClass::Unknown {
        return Err(Refusal::NotObserved);
    }
    match ctx.observation_age {
        None => return Err(Refusal::NotObserved),
        Some(age) if age > ctx.max_observation_age => {
            return Err(Refusal::StaleObservation {
                age_min: age.num_minutes(),
            })
        }
        Some(_) => {}
    }
    if !ctx.others_degraded.is_empty() {
        if class.is_degraded() {
            let mut nodes = ctx.others_degraded.clone();
            nodes.push("target".to_string());
            return Err(Refusal::MultiDegraded { nodes });
        }
        if ctx.others_degraded.len() >= 2 {
            return Err(Refusal::MultiDegraded {
                nodes: ctx.others_degraded.clone(),
            });
        }
        return Err(Refusal::OtherNodeDegraded {
            nodes: ctx.others_degraded.clone(),
        });
    }
    if !ctx.missing_peers.is_empty() {
        return Err(Refusal::PeersMissing {
            details: ctx.missing_peers.clone(),
        });
    }
    if !ctx.others_unknown.is_empty() {
        return Err(Refusal::PeerHealthUnknown {
            nodes: ctx.others_unknown.clone(),
        });
    }
    if ctx.target_prev_class == Some(NodeClass::Dead) && class == NodeClass::Alive {
        return Err(Refusal::NodeBooting);
    }
    if class == NodeClass::Dead {
        return Err(Refusal::NodeUnreachable);
    }
    match ctx.target_uptime_s {
        None => return Err(Refusal::UptimeUnknown),
        Some(up) if !up.is_finite() => return Err(Refusal::UptimeUnknown),
        Some(up) if up < MIN_UPTIME_S => return Err(Refusal::RecentlyBooted { uptime_s: up }),
        Some(_) => {}
    }
    if ctx.login_budget_remaining < REBOOT_LOGIN_RESERVE {
        return Err(Refusal::LoginBudgetLow {
            remaining: ctx.login_budget_remaining,
            needed: REBOOT_LOGIN_RESERVE,
        });
    }
    Ok(())
}

/// Guard for "Fix" (re-apply radio settings).
pub fn check_fix(
    now: DateTime<Utc>,
    management_enabled: bool,
    action_running: bool,
    quiet: QuietWindow,
) -> Result<(), Refusal> {
    if !management_enabled {
        return Err(Refusal::ManagementDisabled);
    }
    if action_running {
        return Err(Refusal::ActionInProgress);
    }
    if quiet.contains(now) {
        return Err(Refusal::QuietWindow {
            window: quiet.to_string(),
        });
    }
    Ok(())
}

/// Guard of an automatic restore write. Only the management switch applies:
/// a restore undoes an unconfirmed Fix, so the quiet window must not keep the
/// node on settings nobody confirmed.
pub fn check_restore(management_enabled: bool) -> Result<(), Refusal> {
    if !management_enabled {
        return Err(Refusal::ManagementDisabled);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(h: u32, m: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 3, 1, h, m, 0).unwrap()
    }

    fn ctx() -> RebootContext {
        RebootContext {
            now: at(12, 0),
            management_enabled: true,
            action_running: false,
            quiet: QuietWindow::default(),
            last_reboot_at: None,
            observation_age: Some(Duration::minutes(3)),
            max_observation_age: Duration::minutes(20),
            target_class: Some(NodeClass::Slow),
            target_prev_class: Some(NodeClass::Slow),
            target_uptime_s: Some(3.0 * 86_400.0),
            others_degraded: vec![],
            others_unknown: vec![],
            missing_peers: vec![],
            login_budget_remaining: 40,
        }
    }

    #[test]
    fn classify_covers_all_classes() {
        assert_eq!(classify(true, Some(0.3), None), NodeClass::Ok);
        assert_eq!(classify(true, None, None), NodeClass::Ok);
        assert_eq!(classify(true, Some(7.5), None), NodeClass::Slow);
        assert_eq!(classify(false, None, Some(true)), NodeClass::Alive);
        assert_eq!(classify(false, None, Some(false)), NodeClass::Dead);
        assert_eq!(classify(false, None, None), NodeClass::Dead);
    }

    #[test]
    fn dead_to_alive_is_booting_not_degraded_twice() {
        assert!(!degraded_twice(NodeClass::Alive, Some(NodeClass::Dead)));
        assert!(degraded_twice(NodeClass::Alive, Some(NodeClass::Slow)));
        assert!(degraded_twice(NodeClass::Dead, Some(NodeClass::Dead)));
        assert!(!degraded_twice(NodeClass::Slow, Some(NodeClass::Ok)));
        assert!(!degraded_twice(NodeClass::Slow, None));
    }

    #[test]
    fn reboot_allowed_in_the_normal_case() {
        assert_eq!(check_reboot(&ctx()), Ok(()));
        // A healthy node may be rebooted by hand too.
        let c = RebootContext {
            target_class: Some(NodeClass::Ok),
            ..ctx()
        };
        assert_eq!(check_reboot(&c), Ok(()));
    }

    #[test]
    fn reboot_refused_when_management_disabled() {
        let c = RebootContext {
            management_enabled: false,
            ..ctx()
        };
        assert_eq!(check_reboot(&c), Err(Refusal::ManagementDisabled));
    }

    #[test]
    fn reboot_refused_during_cooldown() {
        let c = RebootContext {
            last_reboot_at: Some(at(1, 0)),
            ..ctx()
        };
        match check_reboot(&c) {
            Err(Refusal::Cooldown { until }) => assert_eq!(until, at(13, 0)),
            other => panic!("expected cooldown, got {other:?}"),
        }
        // Exactly 12 h later the cooldown is over.
        let c = RebootContext {
            now: at(13, 0),
            last_reboot_at: Some(at(1, 0)),
            ..ctx()
        };
        assert_eq!(check_reboot(&c), Ok(()));
    }

    #[test]
    fn quiet_window_inclusive_and_wrapping() {
        let w = QuietWindow::default();
        assert!(!w.contains(at(1, 54)));
        assert!(w.contains(at(1, 55)));
        assert!(w.contains(at(2, 15)));
        assert!(!w.contains(at(2, 16)));

        let wrap = QuietWindow::parse("23:50-00:10").unwrap();
        assert!(wrap.contains(at(23, 55)));
        assert!(wrap.contains(at(0, 5)));
        assert!(!wrap.contains(at(12, 0)));

        assert!(QuietWindow::parse("2am").is_err());
        assert_eq!(QuietWindow::default().to_string(), "01:55-02:15");

        let c = RebootContext {
            now: at(2, 0),
            ..ctx()
        };
        assert!(matches!(check_reboot(&c), Err(Refusal::QuietWindow { .. })));
        assert!(matches!(
            check_fix(at(2, 0), true, false, QuietWindow::default()),
            Err(Refusal::QuietWindow { .. })
        ));
    }

    #[test]
    fn reboot_refused_when_two_nodes_degraded() {
        let c = RebootContext {
            others_degraded: vec!["192.0.2.2".into()],
            ..ctx()
        };
        assert!(matches!(
            check_reboot(&c),
            Err(Refusal::MultiDegraded { .. })
        ));
        // Healthy target, but two other nodes degraded.
        let c = RebootContext {
            target_class: Some(NodeClass::Ok),
            others_degraded: vec!["192.0.2.2".into(), "192.0.2.3".into()],
            ..ctx()
        };
        assert!(matches!(
            check_reboot(&c),
            Err(Refusal::MultiDegraded { .. })
        ));
        // Healthy target, one other node degraded.
        let c = RebootContext {
            target_class: Some(NodeClass::Ok),
            others_degraded: vec!["192.0.2.2".into()],
            ..ctx()
        };
        assert!(matches!(
            check_reboot(&c),
            Err(Refusal::OtherNodeDegraded { .. })
        ));
    }

    #[test]
    fn reboot_refused_for_booting_dead_or_fresh_node() {
        let c = RebootContext {
            target_class: Some(NodeClass::Alive),
            target_prev_class: Some(NodeClass::Dead),
            ..ctx()
        };
        assert_eq!(check_reboot(&c), Err(Refusal::NodeBooting));

        let c = RebootContext {
            target_class: Some(NodeClass::Dead),
            ..ctx()
        };
        assert_eq!(check_reboot(&c), Err(Refusal::NodeUnreachable));

        let c = RebootContext {
            target_uptime_s: Some(29.0 * 60.0),
            ..ctx()
        };
        assert!(matches!(
            check_reboot(&c),
            Err(Refusal::RecentlyBooted { .. })
        ));
    }

    #[test]
    fn reboot_refused_when_busy_unobserved_or_out_of_budget() {
        let c = RebootContext {
            action_running: true,
            ..ctx()
        };
        assert_eq!(check_reboot(&c), Err(Refusal::ActionInProgress));

        let c = RebootContext {
            target_class: None,
            ..ctx()
        };
        assert_eq!(check_reboot(&c), Err(Refusal::NotObserved));

        let c = RebootContext {
            login_budget_remaining: 2,
            ..ctx()
        };
        assert!(matches!(
            check_reboot(&c),
            Err(Refusal::LoginBudgetLow { .. })
        ));
    }

    #[test]
    fn reboot_refused_without_fresh_evidence() {
        let c = RebootContext {
            observation_age: Some(Duration::minutes(45)),
            ..ctx()
        };
        assert_eq!(
            check_reboot(&c),
            Err(Refusal::StaleObservation { age_min: 45 })
        );
        let c = RebootContext {
            observation_age: None,
            ..ctx()
        };
        assert_eq!(check_reboot(&c), Err(Refusal::NotObserved));
        // A peer that was not polled is not evidence of health.
        let c = RebootContext {
            target_class: Some(NodeClass::Ok),
            others_unknown: vec!["192.0.2.4".into()],
            ..ctx()
        };
        assert!(matches!(
            check_reboot(&c),
            Err(Refusal::PeerHealthUnknown { .. })
        ));
    }

    #[test]
    fn reboot_refused_when_uptime_unknown() {
        let c = RebootContext {
            target_uptime_s: None,
            ..ctx()
        };
        assert_eq!(check_reboot(&c), Err(Refusal::UptimeUnknown));
        let c = RebootContext {
            target_uptime_s: Some(f64::NAN),
            ..ctx()
        };
        assert_eq!(check_reboot(&c), Err(Refusal::UptimeUnknown));
    }

    #[test]
    fn refusal_messages_are_readable() {
        let r = Refusal::Cooldown { until: at(13, 0) };
        assert_eq!(r.code(), "cooldown");
        assert!(r.to_string().contains("2026-03-01 13:00"));
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["code"], "cooldown");
    }
}
