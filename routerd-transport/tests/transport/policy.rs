//! The decision about a peer, without a socket.

use std::collections::BTreeSet;

use routerd_protocol::common::SpkiPin;
use routerd_protocol::handshake::{Grant, Principal, Transport};
use routerd_protocol::{ErrorCode, ProtocolError};
use routerd_transport::policy::{
    AuthorizedDevice, CertSerial, DeviceTrust, InvalidSerial, TlsName, TlsPeer, UnixPeer,
};
use routerd_transport::renew::RenewOnlyPolicy;
use routerd_transport::{
    authorize_peer, AdminSocketPolicy, AuthError, DevicePolicy, LocalSocketPolicy, PeerAudit,
    PeerIdentity, RemoteCorePolicy,
};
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

/// A pin, by a letter that does not matter.
fn pin(letter: char) -> SpkiPin {
    SpkiPin::new(format!("sha256/{}A=", letter.to_string().repeat(42))).unwrap()
}

fn remote(name: TlsName, letter: char) -> PeerIdentity {
    PeerIdentity::MutualTls(TlsPeer {
        name,
        pin: pin(letter),
        serial: CertSerial::from_bytes(&[0, 0x0a, 0xff]),
        not_after: u64::MAX,
        is_expired: false,
    })
}

fn remote_policy() -> RemoteCorePolicy {
    RemoteCorePolicy {
        core_id: uuid(1),
        pins: BTreeSet::from([pin('a'), pin('b')]),
        grants: BTreeSet::from([Grant::Observe, Grant::Plan]),
    }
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
fn the_admin_socket_lets_in_root_and_nobody_else() {
    for gid in [0, GID, u32::MAX] {
        let auth = authorize_peer(&peer(0, gid), &AdminSocketPolicy).unwrap();
        assert_eq!(auth.principal, Principal::LocalAdmin);
        assert_eq!(auth.transport, Transport::UnixSocket);
        // Over this socket nobody applies anything yet, which would need no approval.
        assert_eq!(auth.grants, BTreeSet::from([Grant::Observe, Grant::Decide]));
        for uid in [1, UID, 1000, 65_534, u32::MAX] {
            let result = authorize_peer(&peer(uid, gid), &AdminSocketPolicy);
            assert_eq!(result, Err(AuthError::NotRoot), "{uid}:{gid}");
        }
    }
    let core = remote(TlsName::Core(uuid(1)), 'a');
    let result = authorize_peer(&core, &AdminSocketPolicy);
    assert_eq!(result, Err(AuthError::WrongTransport));
    let error = ProtocolError::from(AuthError::NotRoot);
    assert_eq!(error.code, ErrorCode::PeerNotAuthorized);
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
        let local = LocalSocketPolicy {
            grants: grants.clone(),
            ..policy()
        };
        let pinned = RemoteCorePolicy {
            grants: grants.clone(),
            ..remote_policy()
        };
        let core = remote(TlsName::Core(uuid(1)), 'a');
        for (auth, transport) in [
            (
                authorize_peer(&peer(UID, GID), &local),
                Transport::UnixSocket,
            ),
            (authorize_peer(&core, &pinned), Transport::MutualTls),
        ] {
            let auth = auth.unwrap();
            assert_eq!(auth.principal, Principal::Core(uuid(1)));
            assert_eq!(auth.transport, transport);
            for grant in ALL_GRANTS {
                assert_eq!(auth.authorize(grant).is_ok(), grants.contains(&grant));
            }
        }
    }
}

#[test]
fn an_identity_of_another_transport_is_refused() {
    let core = remote(TlsName::Core(uuid(1)), 'a');
    let wrong = Some(AuthError::WrongTransport);
    assert_eq!(authorize_peer(&core, &policy()).err(), wrong);
    let local = peer(UID, GID);
    assert_eq!(authorize_peer(&local, &remote_policy()).err(), wrong);
    assert_eq!(
        authorize_peer(&local, &DevicePolicy::default()).err(),
        wrong
    );
}

#[test]
fn name_and_pin_of_core_both_have_to_match() {
    for (name, letter, expected) in [
        (TlsName::Core(uuid(1)), 'a', None),
        (TlsName::Core(uuid(1)), 'b', None),
        (TlsName::Core(uuid(1)), 'c', Some(AuthError::WrongPin)),
        (TlsName::Core(uuid(2)), 'a', Some(AuthError::WrongName)),
        // A device with the same ID.
        (TlsName::Routerd(uuid(1)), 'a', Some(AuthError::WrongName)),
    ] {
        let result = authorize_peer(&remote(name.clone(), letter), &remote_policy());
        assert_eq!(result.err(), expected, "{name:?} {letter}");
    }
    let unpinned = RemoteCorePolicy {
        pins: BTreeSet::new(),
        ..remote_policy()
    };
    let result = authorize_peer(&remote(TlsName::Core(uuid(1)), 'a'), &unpinned);
    assert_eq!(result, Err(AuthError::WrongPin));
}

#[test]
fn a_device_needs_a_record_and_an_active_pin_that_is_not_revoked() {
    let first = DeviceTrust {
        pins: BTreeSet::from([pin('a'), pin('r')]),
        revoked_pins: BTreeSet::from([pin('r'), pin('s')]),
        revoked_serials: BTreeSet::new(),
    };
    let second = DeviceTrust {
        pins: BTreeSet::from([pin('c')]),
        revoked_serials: BTreeSet::from(["0A:FF".parse().unwrap()]),
        ..DeviceTrust::default()
    };
    let policy = DevicePolicy {
        devices: [(uuid(1), first), (uuid(2), second)].into(),
    };
    for (name, letter, expected) in [
        (TlsName::Routerd(uuid(1)), 'a', Ok(uuid(1))),
        // The key of another device.
        (TlsName::Routerd(uuid(1)), 'c', Err(AuthError::WrongPin)),
        // Revoked, whether it is still listed as active or not.
        (TlsName::Routerd(uuid(1)), 'r', Err(AuthError::RevokedPin)),
        (TlsName::Routerd(uuid(1)), 's', Err(AuthError::RevokedPin)),
        (
            TlsName::Routerd(uuid(2)),
            'c',
            Err(AuthError::RevokedSerial),
        ),
        (
            TlsName::Routerd(uuid(3)),
            'a',
            Err(AuthError::UnknownDevice),
        ),
        (TlsName::Core(uuid(1)), 'a', Err(AuthError::WrongName)),
    ] {
        let result = authorize_peer(&remote(name.clone(), letter), &policy);
        let expected = expected.map(|device_id| AuthorizedDevice { device_id });
        assert_eq!(result, expected, "{name:?} {letter}");
    }
}

/// Two pins are a change of keys. A third one is a mistake, and then none of them counts.
#[test]
fn more_than_two_active_pins_let_nobody_in() {
    for (letters, expected) in [("ab", None), ("abc", Some(AuthError::TooManyPins))] {
        let pins: BTreeSet<SpkiPin> = letters.chars().map(pin).collect();
        let core_policy = RemoteCorePolicy {
            pins: pins.clone(),
            ..remote_policy()
        };
        let trust = DeviceTrust {
            pins,
            ..DeviceTrust::default()
        };
        let devices = DevicePolicy {
            devices: [(uuid(2), trust)].into(),
        };
        // The record as Core reads it back after a restart.
        let text = serde_json::to_string(&devices).unwrap();
        let restored: DevicePolicy = serde_json::from_str(&text).unwrap();
        for letter in letters.chars() {
            let core = remote(TlsName::Core(uuid(1)), letter);
            assert_eq!(authorize_peer(&core, &core_policy).err(), expected);
            let device = remote(TlsName::Routerd(uuid(2)), letter);
            for policy in [&devices, &restored] {
                assert_eq!(authorize_peer(&device, policy).err(), expected);
                let renewing = authorize_peer(&device, &RenewOnlyPolicy(policy));
                assert_eq!(renewing.err(), expected);
            }
        }
    }
}

#[test]
fn a_serial_number_has_one_form() {
    let serial = CertSerial::from_bytes(&[0, 0x0a, 0xff]);
    assert_eq!(serial.to_string(), "aff");
    for text in ["0A:FF", "0aff", "AFF", "00:0a:ff"] {
        assert_eq!(text.parse(), Ok(serial.clone()), "{text}");
    }
    for text in ["", ":", "0x0aff", "a ff"] {
        assert_eq!(text.parse::<CertSerial>(), Err(InvalidSerial), "{text}");
    }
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

#[test]
fn the_audit_record_of_a_remote_peer_names_its_key() {
    let core = remote(TlsName::Core(uuid(1)), 'c');
    let result = authorize_peer(&core, &remote_policy());
    assert_eq!(
        serde_json::to_value(PeerAudit::new(core, &result)).unwrap(),
        json!({
            "peer": {
                "transport": "mutual_tls",
                "role": "core",
                "id": uuid(1),
                "pin": pin('c'),
                "serial": "aff",
            },
            "decision": "refused",
            "reason": "wrong_pin",
        })
    );
    let device = remote(TlsName::Routerd(uuid(2)), 'c');
    let auth = Ok(AuthorizedDevice { device_id: uuid(2) });
    let audit = serde_json::to_value(PeerAudit::new(device, &auth)).unwrap();
    assert_eq!(audit["principal"], format!("routerd:{}", uuid(2)));
    assert_eq!(audit["grants"], json!([]));
}
