//! Who may use the control socket of routerd, and for what.
//!
//! The policy is on the device. Core can read its own grants in `ready` and cannot change
//! them.

use std::collections::BTreeSet;

use routerd_protocol::common::Uuid;
use routerd_protocol::handshake::{AuthContext, Grant, Principal, Transport};
use routerd_protocol::{ErrorCode, ProtocolError};
use serde::Serialize;

/// A peer as the transport authenticated it. Nothing in here comes from a frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
#[non_exhaustive]
pub enum PeerIdentity {
    UnixSocket(UnixPeer),
    /// Placeholder for the remote transport. No policy accepts it yet.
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

/// The Core that a verified certificate and its pin belong to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TlsPeer {
    pub core_id: Uuid,
}

/// The one Core that may use the local control socket.
///
/// There is no switch to let UID 0 in, and a policy that names it accepts nobody. Root has
/// its own break-glass socket. Do not use the overflow UID (`nobody`, 65534) for Core: the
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

/// Why a peer is refused. The peer itself only learns `peer_not_authorized`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum AuthError {
    #[error("UID 0 has no access to the Core socket")]
    RootRefused,
    #[error("the UID of the peer is not the one of Core")]
    WrongUid,
    #[error("the GID of the peer is not the one of Core")]
    WrongGid,
    #[error("the policy is for another transport")]
    WrongTransport,
}

impl From<AuthError> for ProtocolError {
    fn from(_: AuthError) -> Self {
        Self::new(ErrorCode::PeerNotAuthorized, "the peer is not authorized")
    }
}

/// Decide about a peer. Call it before reading from the peer.
pub fn authorize_peer(
    peer: &PeerIdentity,
    policy: &LocalSocketPolicy,
) -> Result<AuthContext, AuthError> {
    let PeerIdentity::UnixSocket(peer) = peer else {
        return Err(AuthError::WrongTransport);
    };
    // First, so that no policy can let root in.
    if peer.uid == 0 {
        return Err(AuthError::RootRefused);
    }
    if peer.uid != policy.allowed_uid {
        return Err(AuthError::WrongUid);
    }
    if peer.gid != policy.allowed_gid {
        return Err(AuthError::WrongGid);
    }
    Ok(AuthContext {
        principal: Principal::Core(policy.core_id.clone()),
        grants: policy.grants.clone(),
        transport: Transport::UnixSocket,
    })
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
    pub fn new(peer: PeerIdentity, result: &Result<AuthContext, AuthError>) -> Self {
        let decision = match result {
            Ok(auth) => Decision::Accepted {
                principal: auth.principal.to_string(),
                grants: auth.grants.clone(),
            },
            Err(reason) => Decision::Refused { reason: *reason },
        };
        Self { peer, decision }
    }
}
