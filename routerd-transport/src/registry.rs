//! What Core knows about its devices, and the only way to change it.
//!
//! Every change goes through [`RegistryStore::save`] before anybody learns of it. So a
//! certificate that a device has received is always on record, and a crash or a lost answer
//! leaves a state from which the same request gives the same certificate.
//!
//! # After a change
//!
//! [`DeviceRegistry::policy`] is what [`AuthenticatedDevice::admit`] needs for the next
//! connection. Connections that are open do not notice a change. After
//! [`revoke_pin`](DeviceRegistry::revoke_pin), [`revoke_device`](DeviceRegistry::revoke_device),
//! [`enroll`](DeviceRegistry::enroll), [`renew`](DeviceRegistry::renew) and
//! [`key_in_use`](DeviceRegistry::key_in_use) the daemon calls
//! [`authorize_peer`](crate::authorize_peer) for each of them again, with the policy or with
//! a [`RenewOnlyPolicy`](crate::renew::RenewOnlyPolicy), and closes those that are refused.
//! That includes connections that were admitted and are not ready yet.
//!
//! A session that becomes ready is active only after `key_in_use` has returned `Ok`. With
//! [`KeyInUseError::NotTrusted`](crate::renew::KeyInUseError::NotTrusted) its key was
//! removed in the meantime, and the daemon closes it. A renewal checks its peer again in
//! any case.
//!
//! [`AuthenticatedDevice::admit`]: crate::mtls::AuthenticatedDevice::admit

use std::collections::{BTreeMap, BTreeSet};
use std::io;

use routerd_protocol::common::{Sha256, SpkiPin, Uuid};
use rustls::pki_types::UnixTime;
use serde::{Deserialize, Serialize};

use crate::enroll::{DeviceFacts, EnrollmentToken, TOKEN_LIFETIME};
use crate::identity::{DeviceCa, IdentityError};
use crate::policy::{CertSerial, DevicePolicy};

/// Everything that has to survive a restart of Core. No secret is in it: of a token there
/// is only the hash.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryState {
    pub policy: DevicePolicy,
    /// The last token of each device.
    pub enrollments: BTreeMap<Uuid, Enrollment>,
    /// New keys that no session has used yet.
    pub renewals: BTreeMap<Uuid, Renewal>,
}

/// A token and what became of it. Times are in seconds since 1970.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Enrollment {
    pub token_hash: Sha256,
    pub expires_at: u64,
    pub approval: Approval,
    /// The first key that came with the token. No other one can use it any more.
    pub claim: Option<Claim>,
}

/// Who says that the key belongs to the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Approval {
    /// An operator compares the fingerprint, then calls [`DeviceRegistry::approve`].
    Operator,
    /// The operator trusts whoever has the token.
    InAdvance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Claim {
    /// The fingerprint to compare with the one that the device shows.
    pub pin: SpkiPin,
    /// What the device says about itself. Nobody has checked it.
    pub facts: DeviceFacts,
    pub is_approved: bool,
    pub issued: Option<Issued>,
}

/// A certificate, kept for a device that did not get the answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Issued {
    pub serial: CertSerial,
    pub not_after: u64,
    pub certificate_chain_pem: String,
}

/// Both keys work until the new one was used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Renewal {
    pub old_pin: SpkiPin,
    pub new_pin: SpkiPin,
    pub issued: Issued,
}

/// Where Core keeps the [`RegistryState`].
pub trait RegistryStore: Send {
    /// Replace the stored state atomically. When it returns `Ok`, the new state survives a
    /// crash. After an error the change does not take place, and its caller may repeat it.
    fn save(&mut self, state: &RegistryState) -> io::Result<()>;
}

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("Core has no record of the device")]
    UnknownDevice,
    /// Also if another key came first. Look at the fingerprint again.
    #[error("no key with this fingerprint waits for approval")]
    NothingToApprove,
    #[error("the token has expired")]
    ExpiredToken,
    #[error(transparent)]
    Identity(#[from] IdentityError),
    #[error("the change was not stored: {0}")]
    Store(#[from] io::Error),
}

/// Keys that are of no use any more. For the audit journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemovedKeys {
    pub device_id: Uuid,
    pub pins: BTreeSet<SpkiPin>,
}

/// See the [module documentation](self). [`mod@crate::enroll`] and [`crate::renew`] have the
/// methods that answer devices.
pub struct DeviceRegistry {
    pub(crate) ca: DeviceCa,
    pub(crate) state: RegistryState,
    store: Box<dyn RegistryStore>,
}

/// Why Core issues no certificate for a key.
pub(crate) enum KeyConflict {
    Revoked,
    InUse,
}

impl DeviceRegistry {
    /// `state` is the one that was saved last.
    pub fn new(ca: DeviceCa, state: RegistryState, store: Box<dyn RegistryStore>) -> Self {
        Self { ca, state, store }
    }

    pub fn state(&self) -> &RegistryState {
        &self.state
    }

    pub fn policy(&self) -> &DevicePolicy {
        &self.state.policy
    }

    pub(crate) fn commit(&mut self, state: RegistryState) -> io::Result<()> {
        self.store.save(&state)?;
        self.state = state;
        Ok(())
    }

    /// Create a device or let a known one enroll again. Show the token to the operator
    /// once. It replaces an earlier one of this device. Keys that work now go on working
    /// until a new one is enrolled.
    pub fn issue_token(
        &mut self,
        device_id: &Uuid,
        approval: Approval,
        now: UnixTime,
    ) -> Result<EnrollmentToken, RegistryError> {
        let token = EnrollmentToken::generate()?;
        let mut state = self.state.clone();
        state.policy.devices.entry(device_id.clone()).or_default();
        state.enrollments.insert(
            device_id.clone(),
            Enrollment {
                token_hash: token.hash(),
                expires_at: now.as_secs().saturating_add(TOKEN_LIFETIME.as_secs()),
                approval,
                claim: None,
            },
        );
        self.commit(state)?;
        Ok(token)
    }

    /// The operator has compared `pin` with the fingerprint on the device. The device gets
    /// its certificate when it asks again.
    pub fn approve(
        &mut self,
        device_id: &Uuid,
        pin: &SpkiPin,
        now: UnixTime,
    ) -> Result<(), RegistryError> {
        let mut state = self.state.clone();
        let enrollment = state
            .enrollments
            .get_mut(device_id)
            .ok_or(RegistryError::NothingToApprove)?;
        if now.as_secs() >= enrollment.expires_at {
            return Err(RegistryError::ExpiredToken);
        }
        match &mut enrollment.claim {
            Some(claim) if claim.pin == *pin => claim.is_approved = true,
            _ => return Err(RegistryError::NothingToApprove),
        }
        Ok(self.commit(state)?)
    }

    /// Never trust this key again, for no device. If it asked for another key that was not
    /// used yet, that one is revoked too, because a thief may have asked.
    pub fn revoke_pin(
        &mut self,
        device_id: &Uuid,
        pin: &SpkiPin,
    ) -> Result<RemovedKeys, RegistryError> {
        self.revoke(self.state.clone(), device_id, BTreeSet::from([pin.clone()]))
    }

    /// Never trust any key of this device again, and take back its token. The record
    /// stays, so that the keys stay revoked. A new token can bring the device back with a
    /// new key.
    pub fn revoke_device(&mut self, device_id: &Uuid) -> Result<RemovedKeys, RegistryError> {
        let mut state = self.state.clone();
        let trust = state
            .policy
            .devices
            .get(device_id)
            .ok_or(RegistryError::UnknownDevice)?;
        let mut pins = trust.pins.clone();
        if let Some(enrollment) = state.enrollments.remove(device_id) {
            pins.extend(enrollment.claim.map(|claim| claim.pin));
        }
        self.revoke(state, device_id, pins)
    }

    fn revoke(
        &mut self,
        mut state: RegistryState,
        device_id: &Uuid,
        mut pins: BTreeSet<SpkiPin>,
    ) -> Result<RemovedKeys, RegistryError> {
        let trust = state
            .policy
            .devices
            .get_mut(device_id)
            .ok_or(RegistryError::UnknownDevice)?;
        if let Some(renewal) = state.renewals.get(device_id) {
            let is_old = pins.contains(&renewal.old_pin);
            if is_old {
                pins.insert(renewal.new_pin.clone());
            }
            if is_old || pins.contains(&renewal.new_pin) {
                state.renewals.remove(device_id);
            }
        }
        trust.pins.retain(|pin| !pins.contains(pin));
        trust.revoked_pins.extend(pins.iter().cloned());
        let claims_revoked = |enrollment: &Enrollment| matches!(&enrollment.claim, Some(claim) if pins.contains(&claim.pin));
        if state.enrollments.get(device_id).is_some_and(claims_revoked) {
            state.enrollments.remove(device_id);
        }
        self.commit(state)?;
        Ok(RemovedKeys {
            device_id: device_id.clone(),
            pins,
        })
    }

    /// Whether Core may issue a certificate for this key. `is_own` tells if the device
    /// itself may have it already.
    pub(crate) fn check_key(
        &self,
        device_id: &Uuid,
        pin: &SpkiPin,
        is_own: bool,
    ) -> Result<(), KeyConflict> {
        let devices = &self.state.policy.devices;
        if devices.values().any(|t| t.revoked_pins.contains(pin)) {
            return Err(KeyConflict::Revoked);
        }
        let is_used = devices
            .iter()
            .any(|(id, t)| t.pins.contains(pin) && !(is_own && id == device_id));
        if is_used {
            return Err(KeyConflict::InUse);
        }
        Ok(())
    }
}
