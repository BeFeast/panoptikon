//! Who a peer may be, and what it may do.
//!
//! [`authorize_peer`] is the one decision for every transport and both sides. routerd
//! asks it about Core, over the local socket with a [`LocalSocketPolicy`] and over TLS with
//! a [`RemoteCorePolicy`]. Both give the same [`AuthContext`]. Core asks it about a remote
//! device with a [`DevicePolicy`].
//!
//! The grants are in the policy on the device. Core can read its own grants in `ready` and
//! cannot change them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::str::FromStr;

use routerd_protocol::common::{SpkiPin, Uuid};
use routerd_protocol::handshake::{AuthContext, Grant, Principal, Transport};
use routerd_protocol::{ErrorCode, ProtocolError};
use serde::{Deserialize, Serialize};

/// A peer as the transport authenticated it. Nothing in here comes from a frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
#[non_exhaustive]
pub enum PeerIdentity {
    UnixSocket(UnixPeer),
    MutualTls(TlsPeer),
}

/// Credentials that the kernel recorded when the peer connected, or when it started to
/// listen. They are the ones seen from the user namespace of this process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct UnixPeer {
    pub uid: u32,
    pub gid: u32,
    /// For the audit record only. PIDs are reused, so no decision depends on it.
    pub pid: Option<i32>,
}

/// What a certificate says that was issued by the CA of the installation and whose key the
/// peer has. That alone allows nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TlsPeer {
    #[serde(flatten)]
    pub name: TlsName,
    pub pin: SpkiPin,
    pub serial: CertSerial,
    /// The last second at which the certificate is valid, since 1970. A session can outlive
    /// it, so a [renewal](crate::renew) looks at it again.
    #[serde(skip)]
    pub not_after: u64,
    /// The certificate of this device has expired. It proves who the device is, and is good
    /// for nothing but [renewal](crate::renew).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_expired: bool,
}

/// Role and ID from the URI name of a certificate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "role", content = "id", rename_all = "snake_case")]
pub enum TlsName {
    /// `urn:panoptikon:core:<core_id>`
    Core(Uuid),
    /// `urn:panoptikon:routerd:<device_id>`
    Routerd(Uuid),
}

/// Serial number of a certificate in lowercase hexadecimal, without leading zeros.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct CertSerial(String);

impl CertSerial {
    /// From the big-endian bytes in the certificate.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let mut text = String::new();
        for byte in bytes {
            let _ = write!(text, "{byte:02x}");
        }
        Self(text.trim_start_matches('0').to_owned())
    }
}

impl fmt::Display for CertSerial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a serial number has only hexadecimal digits, with or without colons")]
pub struct InvalidSerial;

/// Reads what `openssl x509 -serial` and `-text` print.
impl FromStr for CertSerial {
    type Err = InvalidSerial;

    fn from_str(text: &str) -> Result<Self, InvalidSerial> {
        let digits = text.replace(':', "").to_ascii_lowercase();
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(InvalidSerial);
        }
        Ok(Self(digits.trim_start_matches('0').to_owned()))
    }
}

impl TryFrom<String> for CertSerial {
    type Error = InvalidSerial;

    fn try_from(text: String) -> Result<Self, InvalidSerial> {
        text.parse()
    }
}

/// The one Core that may use the local control socket.
///
/// There is no switch to let UID 0 in, and a policy that names it accepts nobody. Root has
/// its own break-glass socket with an [`AdminSocketPolicy`]. Do not use the overflow UID (`nobody`, 65534) for Core: the
/// kernel reports every user it cannot map into this namespace as that one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSocketPolicy {
    pub core_id: Uuid,
    pub allowed_uid: u32,
    /// Primary group of the Core process. Being a member of the group that owns the socket
    /// is not enough.
    pub allowed_gid: u32,
    /// What Core may do. No grant implies another one.
    pub grants: BTreeSet<Grant>,
}

/// The break-glass socket: UID 0 and nobody else, as principal `local:admin`.
///
/// There is nothing to configure, so no command line and no file can let another user in. The
/// GID does not matter, because root can have any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdminSocketPolicy;

impl AdminSocketPolicy {
    /// What `ctl` needs to look and to decide. It cannot stage or apply over this socket yet,
    /// where an apply would need no approval.
    pub const GRANTS: [Grant; 2] = [Grant::Observe, Grant::Decide];
}

/// How many keys of one peer can be active: the one in use, and the next one while the key
/// changes. A policy or a stored record with more is broken, and lets none of them in.
pub const MAX_ACTIVE_PINS: usize = 2;

fn check_active_pins(pins: &BTreeSet<SpkiPin>, pin: &SpkiPin) -> Result<(), AuthError> {
    if pins.len() > MAX_ACTIVE_PINS {
        return Err(AuthError::TooManyPins);
    }
    if !pins.contains(pin) {
        return Err(AuthError::WrongPin);
    }
    Ok(())
}

/// The one Core that this device obeys over TLS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteCorePolicy {
    pub core_id: Uuid,
    /// Active pins of Core: one, or two while its key changes. With more than
    /// [`MAX_ACTIVE_PINS`] nobody is let in.
    pub pins: BTreeSet<SpkiPin>,
    /// What Core may do. No grant implies another one.
    pub grants: BTreeSet<Grant>,
}

/// The devices that Core knows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevicePolicy {
    pub devices: BTreeMap<Uuid, DeviceTrust>,
}

/// What Core trusts of one device. What is revoked wins over what is active.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceTrust {
    /// Active pins: one, two while the key changes, or none if the device is revoked. With
    /// more than [`MAX_ACTIVE_PINS`] the device is not let in.
    pub pins: BTreeSet<SpkiPin>,
    pub revoked_pins: BTreeSet<SpkiPin>,
    /// Single certificates of a key that is still good.
    pub revoked_serials: BTreeSet<CertSerial>,
}

/// A device that Core lets in. Its `hello` has to name the same ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedDevice {
    pub device_id: Uuid,
}

/// Why a peer is refused. The peer itself only learns `peer_not_authorized`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum AuthError {
    #[error("UID 0 has no access to the Core socket")]
    RootRefused,
    #[error("only UID 0 has access to the admin socket")]
    NotRoot,
    #[error("the UID of the peer is not the one of Core")]
    WrongUid,
    #[error("the GID of the peer is not the one of Core")]
    WrongGid,
    #[error("the policy is for another transport")]
    WrongTransport,
    #[error("the certificate is of another Core, or of a peer with another role")]
    WrongName,
    #[error("the key of the peer is not pinned")]
    WrongPin,
    #[error("the policy has more active keys for the peer than a change of keys needs")]
    TooManyPins,
    #[error("Core has no record of the device")]
    UnknownDevice,
    #[error("the key of the device is revoked")]
    RevokedPin,
    #[error("the certificate of the device is revoked")]
    RevokedSerial,
    #[error("the certificate of the device has expired, so it can only be renewed")]
    ExpiredCertificate,
    #[error("the certificate of the device expired too long ago to be renewed")]
    RenewalTooLate,
}

impl From<AuthError> for ProtocolError {
    fn from(_: AuthError) -> Self {
        Self::new(ErrorCode::PeerNotAuthorized, "the peer is not authorized")
    }
}

/// What a peer has to be. Use it through [`authorize_peer`].
pub trait PeerPolicy {
    /// What a peer gets that is let in.
    type Granted: Granted;

    fn decide(&self, peer: &PeerIdentity) -> Result<Self::Granted, AuthError>;
}

/// The part of a decision that belongs in the audit record.
pub trait Granted {
    fn principal(&self) -> String;
    fn grants(&self) -> BTreeSet<Grant>;
}

impl Granted for AuthContext {
    fn principal(&self) -> String {
        self.principal.to_string()
    }

    fn grants(&self) -> BTreeSet<Grant> {
        self.grants.clone()
    }
}

/// A device has no grants at Core. It only answers.
impl Granted for AuthorizedDevice {
    fn principal(&self) -> String {
        format!("routerd:{}", self.device_id)
    }

    fn grants(&self) -> BTreeSet<Grant> {
        BTreeSet::new()
    }
}

/// Decide about a peer. Call it before reading from the peer, and again for a live
/// connection when the policy has changed.
pub fn authorize_peer<P: PeerPolicy>(
    peer: &PeerIdentity,
    policy: &P,
) -> Result<P::Granted, AuthError> {
    policy.decide(peer)
}

impl PeerPolicy for LocalSocketPolicy {
    type Granted = AuthContext;

    fn decide(&self, peer: &PeerIdentity) -> Result<AuthContext, AuthError> {
        let PeerIdentity::UnixSocket(peer) = peer else {
            return Err(AuthError::WrongTransport);
        };
        // First, so that no policy can let root in.
        if peer.uid == 0 {
            return Err(AuthError::RootRefused);
        }
        if peer.uid != self.allowed_uid {
            return Err(AuthError::WrongUid);
        }
        if peer.gid != self.allowed_gid {
            return Err(AuthError::WrongGid);
        }
        Ok(AuthContext {
            principal: Principal::Core(self.core_id.clone()),
            grants: self.grants.clone(),
            transport: Transport::UnixSocket,
        })
    }
}

impl PeerPolicy for AdminSocketPolicy {
    type Granted = AuthContext;

    fn decide(&self, peer: &PeerIdentity) -> Result<AuthContext, AuthError> {
        let PeerIdentity::UnixSocket(peer) = peer else {
            return Err(AuthError::WrongTransport);
        };
        if peer.uid != 0 {
            return Err(AuthError::NotRoot);
        }
        Ok(AuthContext {
            principal: Principal::LocalAdmin,
            grants: BTreeSet::from(Self::GRANTS),
            transport: Transport::UnixSocket,
        })
    }
}

impl PeerPolicy for RemoteCorePolicy {
    type Granted = AuthContext;

    fn decide(&self, peer: &PeerIdentity) -> Result<AuthContext, AuthError> {
        let PeerIdentity::MutualTls(peer) = peer else {
            return Err(AuthError::WrongTransport);
        };
        if peer.name != TlsName::Core(self.core_id.clone()) {
            return Err(AuthError::WrongName);
        }
        check_active_pins(&self.pins, &peer.pin)?;
        Ok(AuthContext {
            principal: Principal::Core(self.core_id.clone()),
            grants: self.grants.clone(),
            transport: Transport::MutualTls,
        })
    }
}

impl DevicePolicy {
    /// The device that the certificate names, if its key and the certificate are trusted.
    /// Whether the certificate has expired is up to the caller.
    pub(crate) fn trusted<'a>(
        &self,
        peer: &'a PeerIdentity,
    ) -> Result<(&'a Uuid, &'a TlsPeer), AuthError> {
        let PeerIdentity::MutualTls(peer) = peer else {
            return Err(AuthError::WrongTransport);
        };
        let TlsName::Routerd(device_id) = &peer.name else {
            return Err(AuthError::WrongName);
        };
        let trust = self
            .devices
            .get(device_id)
            .ok_or(AuthError::UnknownDevice)?;
        if trust.revoked_pins.contains(&peer.pin) {
            return Err(AuthError::RevokedPin);
        }
        if trust.revoked_serials.contains(&peer.serial) {
            return Err(AuthError::RevokedSerial);
        }
        check_active_pins(&trust.pins, &peer.pin)?;
        Ok((device_id, peer))
    }
}

/// For everything that a device does except [renewal](crate::renew).
impl PeerPolicy for DevicePolicy {
    type Granted = AuthorizedDevice;

    fn decide(&self, peer: &PeerIdentity) -> Result<AuthorizedDevice, AuthError> {
        let (device_id, peer) = self.trusted(peer)?;
        if peer.is_expired {
            return Err(AuthError::ExpiredCertificate);
        }
        Ok(AuthorizedDevice {
            device_id: device_id.clone(),
        })
    }
}

/// Audit record about one connection. The caller adds the time and writes the journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PeerAudit {
    pub peer: PeerIdentity,
    #[serde(flatten)]
    pub decision: Decision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    Accepted {
        principal: String,
        grants: BTreeSet<Grant>,
    },
    Refused {
        reason: AuthError,
    },
}

impl PeerAudit {
    pub fn new<G: Granted>(peer: PeerIdentity, result: &Result<G, AuthError>) -> Self {
        let decision = match result {
            Ok(granted) => Decision::Accepted {
                principal: granted.principal(),
                grants: granted.grants(),
            },
            Err(reason) => Decision::Refused { reason: *reason },
        };
        Self { peer, decision }
    }
}
