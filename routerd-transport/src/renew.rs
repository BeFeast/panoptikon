//! Renewal: how a device replaces its certificate, also after it has expired.
//!
//! 1. At [`DeviceIdentity::renew_at`](crate::DeviceIdentity::renew_at) the device makes and
//!    stores a new key, and sends [`DeviceKey::renew_request`](crate::DeviceKey::renew_request)
//!    in its session.
//! 2. Core answers with [`DeviceRegistry::renew`]. From now on both keys work. The same
//!    request gives the same certificate, so a lost answer costs nothing.
//! 3. The device stores its new identity and connects with it. When that session is ready,
//!    Core calls [`DeviceRegistry::key_in_use`], and the old key is gone.
//!
//! # A certificate that has expired
//!
//! For [`RENEWAL_GRACE`] Core lets such a device in, if its key is still trusted, but only
//! through [`AuthenticatedDevice::admit_to_renew`]. The [`RenewalLink`] that follows carries
//! `identity.renew` and nothing else: Core can send no request, and a device that sends
//! anything else is closed. [`authorize_peer`](crate::authorize_peer) with the
//! [`DevicePolicy`] and [`CoreLink::new`](crate::CoreLink) both refuse the device. After
//! that time it has to enroll again.
//!
//! What is revoked wins over all this. A revoked key gets neither kind of session.
//!
//! [`AuthenticatedDevice::admit_to_renew`]: crate::mtls::AuthenticatedDevice::admit_to_renew

use std::collections::BTreeSet;
use std::io;
use std::time::Duration;

use routerd_protocol::common::{RequestId, SpkiPin, Text, Uuid};
use routerd_protocol::frame::{RenewRequest, RenewResponse, RenewResult};
use routerd_protocol::handshake::{Close, CloseCode, Grant};
use routerd_protocol::session::{CoreConfig, Phase};
use routerd_protocol::{CoreFrame, ErrorCode, ProtocolError, RouterdFrame};
use rustls::pki_types::UnixTime;
use serde::Serialize;

use crate::admission::Accepted;
use crate::identity::DeviceCsr;
use crate::link::{CoreLink, LinkEnd};
use crate::policy::{AuthError, CertSerial, DevicePolicy, Granted, PeerIdentity, PeerPolicy};
use crate::registry::{DeviceRegistry, Issued, KeyConflict, RemovedKeys, Renewal};

/// How long after its end a certificate is still good for a renewal.
pub const RENEWAL_GRACE: Duration = Duration::from_secs(180 * 24 * 60 * 60);

/// The devices that may renew: those of the [`DevicePolicy`], also with a certificate that
/// has expired.
#[derive(Debug, Clone, Copy)]
pub struct RenewOnlyPolicy<'a>(pub &'a DevicePolicy);

/// A device that Core lets in to renew its certificate, and for nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenewingDevice {
    pub device_id: Uuid,
}

impl Granted for RenewingDevice {
    fn principal(&self) -> String {
        format!("routerd:{}:renew-only", self.device_id)
    }

    fn grants(&self) -> BTreeSet<Grant> {
        BTreeSet::new()
    }
}

impl PeerPolicy for RenewOnlyPolicy<'_> {
    type Granted = RenewingDevice;

    fn decide(&self, peer: &PeerIdentity) -> Result<RenewingDevice, AuthError> {
        let (device_id, _) = self.0.trusted(peer)?;
        Ok(RenewingDevice {
            device_id: device_id.clone(),
        })
    }
}

/// Core's end of a session that can only renew.
pub struct RenewalLink {
    link: CoreLink,
}

impl RenewalLink {
    pub fn new(
        accepted: Accepted<RenewingDevice>,
        config: CoreConfig,
    ) -> Result<Self, ProtocolError> {
        let link = CoreLink::with_any_certificate(accepted.connection, config)?;
        Ok(Self { link })
    }

    /// For [`DeviceRegistry::renew`].
    pub fn peer(&self) -> &PeerIdentity {
        self.link.connection().peer()
    }

    pub fn phase(&self) -> &Phase {
        self.link.session().phase()
    }

    /// Wait for the next request to renew. Capabilities and status of the device are
    /// dropped. If it sends anything else, the session ends. Cancel safe.
    pub async fn next(&mut self) -> Result<RenewRequest, LinkEnd> {
        loop {
            match self.link.next().await? {
                RouterdFrame::Request(request) => return Ok(request),
                RouterdFrame::Response(_) | RouterdFrame::Event(_) | RouterdFrame::Samples(_) => {
                    self.close(Close {
                        code: CloseCode::PeerNotAuthorized,
                        message: Text::new("this session can only renew the certificate").ok(),
                        protocols: Vec::new(),
                    })
                    .map_err(LinkEnd::Failed)?;
                }
                // The session has handled the rest.
                RouterdFrame::Hello(_)
                | RouterdFrame::Ready(_)
                | RouterdFrame::Ping(_)
                | RouterdFrame::Pong(_)
                | RouterdFrame::Close(_) => {}
            }
        }
    }

    /// Queue an answer. [`next`](Self::next) writes it. Every other frame gives
    /// `grant_missing` and is not sent.
    pub fn send(&mut self, frame: &CoreFrame) -> Result<(), ProtocolError> {
        if !matches!(frame, CoreFrame::Response(_)) {
            return Err(ProtocolError::new(
                ErrorCode::GrantMissing,
                "this session can only renew the certificate",
            ));
        }
        self.link.send(frame)
    }

    /// End the session. Call [`next`](Self::next) until it fails.
    pub fn close(&mut self, close: Close) -> Result<(), ProtocolError> {
        self.link.close(close)
    }
}

/// Why a renewal is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum RenewRefusal {
    /// Its key may have been revoked since it connected. Close the session.
    #[error("the device is not trusted: {0}")]
    NotTrusted(AuthError),
    #[error("the signing request cannot be used")]
    BadCsr,
    #[error("the request is for the key that the device already uses")]
    SameKey,
    #[error("the key is revoked")]
    RevokedKey,
    #[error("the key is in use")]
    KeyInUse,
    #[error("the certificate could not be made")]
    NotIssued,
    /// The device may ask again.
    #[error("the certificate was not stored, so the device did not get it")]
    NotStored,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RenewOutcome {
    Issued {
        new_pin: SpkiPin,
        serial: CertSerial,
    },
    /// The certificate from before, once more.
    Repeated {
        new_pin: SpkiPin,
        serial: CertSerial,
    },
    Refused {
        reason: RenewRefusal,
    },
}

/// Audit record about one request. The caller adds the time and writes the journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RenewAudit {
    pub peer: PeerIdentity,
    #[serde(flatten)]
    pub outcome: RenewOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "the device waits for the answer, and the decision belongs in the audit journal"]
pub struct Renewed {
    pub answer: Result<RenewResult, ProtocolError>,
    pub audit: RenewAudit,
}

impl Renewed {
    /// The frame for the request with this ID.
    pub fn response(&self, id: RequestId) -> CoreFrame {
        CoreFrame::Response(RenewResponse {
            id,
            result: self.answer.clone().ok(),
            error: self.answer.clone().err(),
        })
    }
}

fn error_for(reason: RenewRefusal) -> ProtocolError {
    let invalid = |message| ProtocolError::at(ErrorCode::SchemaInvalid, "/params/csr_pem", message);
    match reason {
        RenewRefusal::NotTrusted(reason) => reason.into(),
        RenewRefusal::BadCsr => invalid("the signing request cannot be used"),
        RenewRefusal::SameKey | RenewRefusal::RevokedKey | RenewRefusal::KeyInUse => {
            invalid("a renewal needs a new key")
        }
        RenewRefusal::NotIssued => {
            ProtocolError::new(ErrorCode::Internal, "Core cannot issue the certificate")
        }
        RenewRefusal::NotStored => {
            let mut error =
                ProtocolError::new(ErrorCode::StoreUnavailable, "Core cannot store it now");
            error.retryable = true;
            error
        }
    }
}

impl DeviceRegistry {
    /// Decide about a request that came from `peer`, which is
    /// [`Connection::peer`](crate::Connection::peer) of the session, of either kind. Only
    /// the device of its certificate can be renewed. When this returns, the decision is
    /// stored.
    ///
    /// If the device asks for yet another key, the one that was never used is forgotten.
    pub fn renew(&mut self, peer: &PeerIdentity, request: &RenewRequest, now: UnixTime) -> Renewed {
        let result = self.try_renew(peer, request.params.csr_pem.as_str(), now);
        let (answer, outcome) = match result {
            Ok((answer, outcome)) => (Ok(answer), outcome),
            Err(reason) => (Err(error_for(reason)), RenewOutcome::Refused { reason }),
        };
        Renewed {
            answer,
            audit: RenewAudit {
                peer: peer.clone(),
                outcome,
            },
        }
    }

    fn try_renew(
        &mut self,
        peer: &PeerIdentity,
        csr_pem: &str,
        now: UnixTime,
    ) -> Result<(RenewResult, RenewOutcome), RenewRefusal> {
        // Again, because the policy may have changed since the peer connected.
        let (device_id, tls) = self
            .policy()
            .trusted(peer)
            .map_err(RenewRefusal::NotTrusted)?;
        let csr = DeviceCsr::from_pem(csr_pem).map_err(|_| RenewRefusal::BadCsr)?;
        if csr.pin == tls.pin {
            return Err(RenewRefusal::SameKey);
        }
        let result = |pem: &str| {
            Text::new(pem)
                .map(|certificate_chain_pem| RenewResult {
                    certificate_chain_pem,
                })
                .map_err(|_| RenewRefusal::NotIssued)
        };

        // The device repeats the request that the last answer was for.
        let pending = self
            .state
            .renewals
            .get(device_id)
            .filter(|renewal| renewal.old_pin == tls.pin && renewal.new_pin == csr.pin);
        if let Some(Renewal { issued, .. }) = pending {
            let revoked = &self.policy().devices[device_id].revoked_serials;
            if now.as_secs() <= issued.not_after && !revoked.contains(&issued.serial) {
                let outcome = RenewOutcome::Repeated {
                    new_pin: csr.pin,
                    serial: issued.serial.clone(),
                };
                return Ok((result(&issued.certificate_chain_pem)?, outcome));
            }
        }

        self.check_key(device_id, &csr.pin, pending.is_some())
            .map_err(|conflict| match conflict {
                KeyConflict::Revoked => RenewRefusal::RevokedKey,
                KeyConflict::InUse => RenewRefusal::KeyInUse,
            })?;
        let certificate = self
            .ca
            .issue(device_id, &csr, now)
            .map_err(|_| RenewRefusal::NotIssued)?;
        let answer = result(&certificate.chain_pem)?;
        let outcome = RenewOutcome::Issued {
            new_pin: csr.pin.clone(),
            serial: certificate.serial.clone(),
        };
        let mut state = self.state.clone();
        let trust = state.policy.devices.entry(device_id.clone()).or_default();
        trust.pins = [tls.pin.clone(), csr.pin.clone()].into();
        state.renewals.insert(
            device_id.clone(),
            Renewal {
                old_pin: tls.pin.clone(),
                new_pin: csr.pin,
                issued: Issued {
                    serial: certificate.serial,
                    not_after: certificate.not_after,
                    certificate_chain_pem: certificate.chain_pem,
                },
            },
        );
        self.commit(state).map_err(|_| RenewRefusal::NotStored)?;
        Ok((answer, outcome))
    }

    /// Call this for each control session that has become ready. If it is the first one with
    /// a new key, the old key is retired: it is not trusted any more, but it is not on the
    /// list of revoked keys either. Returns the old key, whose sessions have to be closed.
    ///
    /// After an error both keys still work, and the next session tries again.
    pub fn key_in_use(&mut self, peer: &PeerIdentity) -> io::Result<Option<RemovedKeys>> {
        let Ok((device_id, tls)) = self.policy().trusted(peer) else {
            return Ok(None);
        };
        let is_new = |renewal: &Renewal| renewal.new_pin == tls.pin;
        if !self.state.renewals.get(device_id).is_some_and(is_new) {
            return Ok(None);
        }
        let mut state = self.state.clone();
        state.renewals.remove(device_id);
        let trust = state.policy.devices.entry(device_id.clone()).or_default();
        let mut retired = std::mem::replace(&mut trust.pins, [tls.pin.clone()].into());
        retired.remove(&tls.pin);
        self.commit(state)?;
        Ok(Some(RemovedKeys {
            device_id: device_id.clone(),
            pins: retired,
        }))
    }
}
