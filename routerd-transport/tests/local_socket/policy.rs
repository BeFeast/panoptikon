//! The decision about a peer, without a socket.

use std::collections::BTreeSet;

use routerd_protocol::handshake::{Grant, Principal, Transport};
use routerd_protocol::{ErrorCode, ProtocolError};
use routerd_transport::policy::{TlsPeer, UnixPeer};
use routerd_transport::{authorize_peer, AuthError, LocalSocketPolicy, PeerAudit, PeerIdentity};
use serde_json::json;

use crate::setup::ALL_GRANTS;
use crate::support::uuid;

const UID: u32 = 990;
const GID: u32 = 991;

fn policy() -> LocalSocketPolicy {
    LocalSocketPolicy {
        core_id: uuid(1),
        allowed_uid: UID,
        allowed_gid: GID,
        grants: BTreeSet::from([Grant::Observe, Grant::Plan]),
    }
}

fn peer(uid: u32, gid: u32) -> PeerIdentity {
    PeerIdentity::UnixSocket(UnixPeer {
        uid,
        gid,
        pid: Some(4711),
    })
}

#[test]
fn uid_and_gid_both_have_to_match() {
    for (uid, gid, expected) in [
        (UID, GID, None),
        (UID + 1, GID, Some(AuthError::WrongUid)),
        (UID - 1, GID, Some(AuthError::WrongUid)),
        (u32::MAX, GID, Some(AuthError::WrongUid)),
        (UID, GID + 1, Some(AuthError::WrongGid)),
        (UID, 0, Some(AuthError::WrongGid)),
        (UID, u32::MAX, Some(AuthError::WrongGid)),
        (UID + 1, GID + 1, Some(AuthError::WrongUid)),
        // Swapped.
        (GID, UID, Some(AuthError::WrongUid)),
    ] {
        let result = authorize_peer(&peer(uid, gid), &policy());
        assert_eq!(result.err(), expected, "{uid}:{gid}");
    }
}

#[test]
fn root_is_refused_whatever_the_policy_says() {
    for (allowed_uid, allowed_gid) in [(UID, GID), (0, GID), (0, 0), (UID, 0)] {
        let policy = LocalSocketPolicy {
            allowed_uid,
            allowed_gid,
            grants: BTreeSet::from(ALL_GRANTS),
            ..policy()
        };
        for gid in [0, GID, allowed_gid] {
            assert_eq!(
                authorize_peer(&peer(0, gid), &policy),
                Err(AuthError::RootRefused),
                "{allowed_uid}:{allowed_gid}"
            );
        }
    }
}

#[test]
fn core_gets_exactly_the_grants_of_the_policy() {
    for bits in 0..1_u32 << ALL_GRANTS.len() {
        let grants: BTreeSet<Grant> = ALL_GRANTS
            .into_iter()
            .enumerate()
            .filter(|(i, _)| bits & (1 << i) != 0)
            .map(|(_, grant)| grant)
            .collect();
        let policy = LocalSocketPolicy {
            grants: grants.clone(),
            ..policy()
        };
        let auth = authorize_peer(&peer(UID, GID), &policy).unwrap();
        assert_eq!(auth.principal, Principal::Core(uuid(1)));
        assert_eq!(auth.transport, Transport::UnixSocket);
        for grant in ALL_GRANTS {
            assert_eq!(auth.authorize(grant).is_ok(), grants.contains(&grant));
        }
    }
}

#[test]
fn an_identity_of_another_transport_is_refused() {
    let remote = PeerIdentity::MutualTls(TlsPeer { core_id: uuid(1) });
    let result = authorize_peer(&remote, &policy());
    assert_eq!(result, Err(AuthError::WrongTransport));
}

#[test]
fn the_audit_record_has_the_reason_and_the_peer_does_not_get_it() {
    for (uid, gid, reason) in [
        (0, GID, "root_refused"),
        (UID + 1, GID, "wrong_uid"),
        (UID, GID + 1, "wrong_gid"),
    ] {
        let result = authorize_peer(&peer(uid, gid), &policy());
        let audit = PeerAudit::new(peer(uid, gid), &result);
        assert_eq!(
            serde_json::to_value(audit).unwrap(),
            json!({
                "peer": {"transport": "unix_socket", "uid": uid, "gid": gid, "pid": 4711},
                "decision": "refused",
                "reason": reason,
            })
        );
        let error = ProtocolError::from(result.unwrap_err());
        assert_eq!(error.code, ErrorCode::PeerNotAuthorized);
        assert_eq!(error.message, "the peer is not authorized");
    }
    let result = authorize_peer(&peer(UID, GID), &policy());
    let audit = serde_json::to_value(PeerAudit::new(peer(UID, GID), &result)).unwrap();
    assert_eq!(audit["decision"], "accepted");
    assert_eq!(audit["principal"], format!("core:{}", uuid(1)));
    assert_eq!(audit["grants"], json!(["observe", "plan"]));
}
