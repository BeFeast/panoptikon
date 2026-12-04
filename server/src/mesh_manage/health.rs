//! Node health classes. Pure functions only, unit-tested without a router.

use serde::{Deserialize, Serialize};

/// Login slower than this marks a node as `slow`.
pub const SLOW_LOGIN_S: f64 = 6.0;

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
