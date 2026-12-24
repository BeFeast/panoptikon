//! What Core keeps about a device in its database.

use routerd_protocol::common::{Generation, Sha256, Uuid};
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
}

impl DeviceRecord {
    pub fn unfinished(&self, transaction_id: &Uuid) -> Option<&Unfinished> {
        self.unfinished
            .iter()
            .find(|own| own.transaction_id == *transaction_id)
    }
}
