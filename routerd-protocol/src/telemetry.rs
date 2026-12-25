//! Device status, events, samples and flow control.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

use crate::common::{
    CapabilityId, ErrorCode, Generation, NonEmpty, ProtocolError, Revision, Sha256, Uuid,
    MAX_SAFE_INTEGER,
};
use crate::decode::{nullable, present, Wire};
use crate::transaction::TransactionStatus;

/// Largest event or sample frame, so that telemetry delays a control frame by at
/// most one of these.
pub const MAX_TELEMETRY_FRAME_BYTES: usize = 64 * 1024;

/// Why the device refuses every write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteBlock {
    NotAdopted,
    RestoreFailed,
    LkgSchemaUnsupported,
    CoreInstanceConflict,
    StoreUnavailable,
    UnconfirmedBudget,
    RecoveryProfile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriftState {
    None,
    Detected,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriftItem {
    pub resource: CapabilityId,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drift {
    pub state: DriftState,
    #[serde(deserialize_with = "nullable")]
    pub digest: Option<Sha256>,
    pub items: Vec<DriftItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub revision: Revision,
    /// Differs from the confirmed generation only while a transaction is pending.
    pub applied_generation: Generation,
    #[serde(deserialize_with = "nullable")]
    pub open_transaction: Option<TransactionStatus>,
    #[serde(deserialize_with = "nullable")]
    pub write_block: Option<WriteBlock>,
    pub drift: Drift,
    pub boot_id: Uuid,
    pub uptime_ms: u64,
}

impl Wire for Status {
    fn validate(&self) -> Result<(), ProtocolError> {
        self.revision
            .validate()
            .map_err(|e| e.within("/revision"))?;
        let Some(transaction) = &self.open_transaction else {
            return Ok(());
        };
        transaction
            .validate()
            .map_err(|e| e.within("/open_transaction"))?;
        if transaction.state.is_decided() {
            return Err(ProtocolError::at(
                ErrorCode::SchemaInvalid,
                "/open_transaction/state",
                "a decided transaction is not open",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    Events,
    InterfaceCounters,
    ConntrackSummary,
    WanQuality,
    Neighbours,
    DhcpLeases,
    ServiceState,
    SystemLoad,
}

impl Topic {
    /// The name in [`Samples::topic`].
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Events => "events",
            Self::InterfaceCounters => "interface_counters",
            Self::ConntrackSummary => "conntrack_summary",
            Self::WanQuality => "wan_quality",
            Self::Neighbours => "neighbours",
            Self::DhcpLeases => "dhcp_leases",
            Self::ServiceState => "service_state",
            Self::SystemLoad => "system_load",
        }
    }
}

bounded_int!(
    /// Shortest time between two samples of one topic.
    IntervalMs, u64, 1000, MAX_SAFE_INTEGER
);
bounded_int!(
    /// Position in a stream.
    Sequence, u64, 1, MAX_SAFE_INTEGER
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TopicSubscription {
    pub topic: Topic,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub min_interval_ms: Option<IntervalMs>,
}

/// Continue a stream after the last event Core stored. 0 means from the start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resume {
    pub stream_id: Uuid,
    pub after_seq: u64,
}

/// Parameters of `telemetry.subscribe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubscribeParams {
    pub topics: NonEmpty<TopicSubscription>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub resume: Option<Resume>,
}

impl Wire for SubscribeParams {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timestamp {
    pub boot_id: Uuid,
    pub boot_ms: u64,
    /// Present only when the clock is synchronized.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub unix_ms: Option<u64>,
}

/// `event`: ordered, buffered and acknowledged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    /// New whenever the buffer is lost, so that a gap differs from a reset.
    pub stream_id: Uuid,
    pub seq: Sequence,
    /// Open: Core ignores and counts types it does not know.
    #[serde(rename = "type")]
    pub kind: String,
    pub at: Timestamp,
    pub data: Map<String, Value>,
}

/// Data of a `gap` event: a range of events the device had to drop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    pub first_seq: Sequence,
    pub last_seq: Sequence,
    pub dropped: u64,
}

impl Wire for Gap {
    fn validate(&self) -> Result<(), ProtocolError> {
        let range = self.last_seq.get().checked_sub(self.first_seq.get());
        if range.map(|r| r + 1) != Some(self.dropped) {
            return Err(ProtocolError::at(
                ErrorCode::SchemaInvalid,
                "/dropped",
                "must be the length of the range from first_seq to last_seq",
            ));
        }
        Ok(())
    }
}

impl Event {
    pub const GAP: &'static str = "gap";

    /// The dropped range if this is a `gap` event.
    pub fn gap(&self) -> Result<Option<Gap>, ProtocolError> {
        if self.kind != Self::GAP {
            return Ok(None);
        }
        Gap::from_value(Value::Object(self.data.clone())).map(Some)
    }
}

impl Wire for Event {
    fn validate(&self) -> Result<(), ProtocolError> {
        self.gap().map(drop).map_err(|e| e.within("/data"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sample {
    pub at: Timestamp,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    pub values: BTreeMap<String, Number>,
}

/// `samples`: best effort, never acknowledged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Samples {
    pub stream_id: Uuid,
    pub seq: Sequence,
    pub topic: String,
    /// Samples of this topic lost since the previous frame.
    pub dropped: u64,
    pub items: Vec<Sample>,
}

impl Wire for Samples {}

/// `ack`: every event up to and including `seq` is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ack {
    pub stream_id: Uuid,
    pub seq: Sequence,
}

impl Wire for Ack {}

bounded_int!(
    /// Bytes added by one `credit` frame.
    CreditBytes, u32, 1, 16 * 1024 * 1024
);

/// `credit`: added to the remaining credit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credit {
    pub bytes: CreditBytes,
}

impl Wire for Credit {}

/// Remaining credit of one session. A new session starts at zero.
///
/// A frame costs the length of its JSON, without the length prefix.
///
/// Only events and samples use credit. Responses, pings and transaction frames are
/// sent without it, so telemetry can never hold up a decision.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreditBalance(u64);

impl CreditBalance {
    pub fn add(&mut self, credit: &Credit) {
        self.0 = self.0.saturating_add(credit.bytes.get().into());
    }

    /// Take the cost of one encoded frame, or leave the balance as it is.
    #[must_use = "a frame without credit must not be sent"]
    pub fn try_spend(&mut self, frame_bytes: usize) -> bool {
        let rest = u64::try_from(frame_bytes)
            .ok()
            .and_then(|cost| self.0.checked_sub(cost));
        if let Some(rest) = rest {
            self.0 = rest;
        }
        rest.is_some()
    }

    pub fn remaining(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telemetry_stops_without_credit() {
        let mut balance = CreditBalance::default();
        assert!(!balance.try_spend(1));
        balance.add(&Credit {
            bytes: CreditBytes::new(100).unwrap(),
        });
        assert!(balance.try_spend(60));
        assert!(!balance.try_spend(41));
        assert_eq!(balance.remaining(), 40);
        assert!(balance.try_spend(40));
        assert_eq!(balance.remaining(), 0);
    }

    #[test]
    fn topics_have_one_name() {
        for topic in [
            Topic::Events,
            Topic::InterfaceCounters,
            Topic::ConntrackSummary,
            Topic::WanQuality,
            Topic::Neighbours,
            Topic::DhcpLeases,
            Topic::ServiceState,
            Topic::SystemLoad,
        ] {
            assert_eq!(serde_json::to_value(topic).unwrap(), topic.as_str());
        }
    }

    #[test]
    fn a_gap_covers_its_whole_range() {
        let gap = |first, last, dropped| {
            Gap {
                first_seq: Sequence::new(first).unwrap(),
                last_seq: Sequence::new(last).unwrap(),
                dropped,
            }
            .validate()
        };
        assert!(gap(1200, 8044, 6845).is_ok());
        assert!(gap(5, 5, 1).is_ok());
        assert!(gap(5, 5, 0).is_err());
        assert!(gap(6, 5, 0).is_err());
        assert!(gap(1, 3, 2).is_err());
    }
}
