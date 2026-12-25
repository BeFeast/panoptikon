//! What Core keeps about a device in its database.

use routerd_protocol::common::{Generation, Sha256, Uuid};
use routerd_protocol::telemetry::Gap;
use routerd_protocol::Revision;
use serde::{Deserialize, Serialize};

/// A confirmed configuration of one device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnownConfig {
    pub store_epoch: Uuid,
    pub generation: Generation,
    /// `None` exactly for generation 0.
    pub digest: Option<Sha256>,
}

impl From<&Revision> for KnownConfig {
    fn from(revision: &Revision) -> Self {
        Self {
            store_epoch: revision.store_epoch.clone(),
            generation: revision.confirmed_generation,
            digest: revision.confirmed_digest.clone(),
        }
    }
}

/// A transaction of this Core whose outcome is not known yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unfinished {
    pub transaction_id: Uuid,
    /// The revision that `tx.stage` carries. If the device still has it and does not
    /// know the transaction, nothing happened.
    pub expected: Revision,
    /// The session that sent `tx.apply`. A confirm has to come from another one.
    pub apply_session: Option<Uuid>,
}

/// Events that Core will never get.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LostEvents {
    pub stream_id: Uuid,
    pub range: Gap,
}

/// How far Core has read the events of a device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventPosition {
    pub stream_id: Uuid,
    /// The last one that Core has or knows to be lost.
    pub last_seq: u64,
    /// Number of lost events, over all streams.
    pub lost: u64,
    pub last_gap: Option<LostEvents>,
    /// How often the device started a new stream. What it had not sent of the old one is
    /// lost too, and nobody knows how much that was.
    pub resets: u64,
}

/// Everything about a device that has to survive a restart of Core.
///
/// The default is a device that Core has never talked to. Save the record on
/// [`CoreEvent::RecordChanged`](crate::CoreEvent::RecordChanged).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceRecord {
    /// `None` until the first session, unless enrollment has set it.
    pub device_id: Option<Uuid>,
    /// The configuration both sides agreed on last.
    pub known: Option<KnownConfig>,
    /// The histories came apart and no operator has decided yet. Without this, a device
    /// that is changed again after a divergence would look like one that is only ahead.
    pub diverged: bool,
    pub unfinished: Vec<Unfinished>,
    /// `None` until the first event. It moves when
    /// [`poll_event`](crate::CoreSessionManager::poll_event) returns one, so the record
    /// has to be saved **together with** the events polled before.
    #[serde(default)]
    pub events: Option<EventPosition>,
}

impl DeviceRecord {
    pub fn unfinished(&self, transaction_id: &Uuid) -> Option<&Unfinished> {
        self.unfinished
            .iter()
            .find(|own| own.transaction_id == *transaction_id)
    }

    pub(crate) fn move_to(&mut self, stream_id: &Uuid, seq: u64) -> &mut EventPosition {
        let position = self.events.get_or_insert_with(|| EventPosition {
            stream_id: stream_id.clone(),
            last_seq: seq,
            lost: 0,
            last_gap: None,
            resets: 0,
        });
        if position.stream_id != *stream_id {
            position.stream_id = stream_id.clone();
            position.resets += 1;
        }
        position.last_seq = seq;
        position
    }
}
