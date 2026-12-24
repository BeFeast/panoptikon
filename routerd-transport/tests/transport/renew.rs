//! Renewal and revocation over real TLS: two keys at a time, and certificates that have
//! expired.

use std::collections::BTreeSet;
use std::time::Duration;

use routerd_protocol::common::{RequestId, Text};
use routerd_protocol::frame::{RenewRequest, Response};
use routerd_protocol::handshake::{Close, CloseCode};
use routerd_protocol::session::CloseReason;
use routerd_protocol::{
    CoreFrame, ErrorCode, Operation, ProtocolError, RequestEnvelope, RouterdFrame,
};
use routerd_transport::mtls::HandshakeError;
use routerd_transport::policy::AuthError;
use routerd_transport::registry::Approval;
use routerd_transport::renew::{
    KeyInUseError, RenewOnlyPolicy, RenewOutcome, RenewRefusal, Renewed, RENEWAL_GRACE,
};
use routerd_transport::{
    authorize_peer, CoreLink, DeviceIdentity, DeviceKey, LinkEnd, PeerIdentity, RenewalLink,
    RouterdLink,
};
use rustls::pki_types::UnixTime;

use crate::setup::*;
use crate::site::*;
use crate::support::uuid;

fn renew_request(key: &DeviceKey) -> RenewRequest {
    key.renew_request(RequestId::MIN).unwrap()
}

fn outcome(renewed: &Renewed) -> RenewOutcome {
    renewed.audit.outcome.clone()
}

fn identity_from(frame: &CoreFrame, old: &DeviceIdentity, key: &DeviceKey) -> DeviceIdentity {
    match frame {
        CoreFrame::Response(response) => {
            assert_eq!(response.id, RequestId::MIN);
            old.renewed(response.result.as_ref().unwrap(), key).unwrap()
        }
        other => panic!("{other:?}"),
    }
}

/// Renew in a normal session. The new key is not in use yet.
async fn renew(site: &mut Site, device: &Device) -> Device {
    let (mut routerd, mut core) = site.session(device).await;
    let key = DeviceKey::generate().unwrap();
    routerd
        .send(&RouterdFrame::Request(renew_request(&key)))
        .unwrap();
    let serve = async {
        let request = match core.next().await {
            Ok(RouterdFrame::Request(request)) => request,
            other => panic!("{other:?}"),
        };
        let peer = core.connection().peer().clone();
        let renewed = site.registry.renew(&peer, &request, UnixTime::now());
        assert!(matches!(outcome(&renewed), RenewOutcome::Issued { .. }));
        core.send(&renewed.response(request.id)).unwrap();
        core.next().await
    };
    let answer = tokio::select! {
        end = serve => panic!("{end:?}"),
        answer = routerd.next() => answer.unwrap(),
    };
    Device {
        identity: identity_from(&answer, &device.identity, &key),
        key,
    }
}

/// Both ends of a session that can only renew, before the handshake.
async fn renewal(site: &Site, device: &Device) -> (RouterdLink, RenewalLink) {
    let (routerd, core) = site.dial(device).await;
    let admitted = accepted(core.admit_to_renew(site.registry.policy()).await);
    let link = RenewalLink::new(admitted, core_config()).unwrap();
    (routerd_link(routerd), link)
}

#[tokio::test]
async fn both_keys_work_until_the_new_one_is_used() {
    let mut site = Site::new().await;
    let old = site.enrolled(UnixTime::now()).await;
    let new = renew(&mut site, &old).await;
    assert_ne!(old.pin(), new.pin());

    // The device may crash before it has stored the new identity.
    site.restart();
    let (_routerd, old_core) = site.session(&old).await;
    let old_peer = old_core.connection().peer();
    assert!(site.registry.key_in_use(old_peer).unwrap().is_none());
    assert!(authorize_peer(old_peer, site.registry.policy()).is_ok());

    let (_routerd, core) = site.session(&new).await;
    let peer = core.connection().peer();
    // If that cannot be stored, both go on working.
    site.disk.set_full(true);
    assert!(site.registry.key_in_use(peer).is_err());
    assert!(authorize_peer(old_peer, site.registry.policy()).is_ok());
    site.disk.set_full(false);
    let retired = site.registry.key_in_use(peer).unwrap().unwrap();
    assert_eq!(retired.device_id, device_id());
    assert_eq!(retired.pins, BTreeSet::from([old.pin()]));
    assert!(site.registry.key_in_use(peer).unwrap().is_none());

    // The open session of the old key has to end, and there is no new one.
    let refused = authorize_peer(old_peer, site.registry.policy());
    assert_eq!(refused, Err(AuthError::WrongPin));
    let request = renew_request(&DeviceKey::generate().unwrap());
    let renewed = site.registry.renew(old_peer, &request, UnixTime::now());
    let reason = RenewRefusal::NotTrusted(AuthError::WrongPin);
    assert_eq!(outcome(&renewed), RenewOutcome::Refused { reason });
    site.assert_locked_out(&old, AuthError::WrongPin).await;
    site.restart();
    site.assert_locked_out(&old, AuthError::WrongPin).await;
    site.session(&new).await;
}

#[tokio::test]
async fn a_lost_renewal_answer_is_repeated() {
    let mut site = Site::new().await;
    let now = UnixTime::now();
    let device = site.enrolled(now).await;
    let (_routerd, core) = site.session(&device).await;
    let peer = core.connection().peer();
    let (first, second) = (
        DeviceKey::generate().unwrap(),
        DeviceKey::generate().unwrap(),
    );
    let lost = site.registry.renew(peer, &renew_request(&first), now);
    let RenewOutcome::Issued { serial, new_pin } = outcome(&lost) else {
        panic!("{lost:?}");
    };
    site.restart();
    let again = site.registry.renew(peer, &renew_request(&first), now);
    assert_eq!(again.answer, lost.answer);
    assert_eq!(outcome(&again), RenewOutcome::Repeated { new_pin, serial });

    // A device that has lost the new key asks for another one. There are never three.
    let other = site.registry.renew(peer, &renew_request(&second), now);
    assert!(matches!(outcome(&other), RenewOutcome::Issued { .. }));
    let pins = &site.registry.policy().devices[&device_id()].pins;
    assert_eq!(*pins, BTreeSet::from([device.pin(), second.pin().clone()]));
    assert_eq!(again.removed, None);
    let removed = other.removed.as_ref().unwrap();
    assert_eq!(removed.device_id, device_id());
    assert_eq!(removed.pins, BTreeSet::from([first.pin().clone()]));

    // An answer that has expired itself is of no use, so there is a new one.
    let much_later = later(now, Duration::from_secs(100 * DAY));
    let fresh = site
        .registry
        .renew(peer, &renew_request(&second), much_later);
    assert!(matches!(outcome(&fresh), RenewOutcome::Issued { .. }));
    assert_ne!(fresh.answer, other.answer);
    assert_eq!(fresh.removed, None);
}

#[tokio::test]
async fn a_replaced_pending_key_cannot_go_on_with_its_session() {
    let mut site = Site::new().await;
    let old = site.enrolled(UnixTime::now()).await;
    let (_old_routerd, old_core) = site.session(&old).await;
    let pending = renew(&mut site, &old).await;

    // Admitted, but not ready.
    let (routerd, core) = site.dial(&pending).await;
    let admitted = accepted(core.admit(site.registry.policy()).await);
    let mut core = CoreLink::new(admitted.connection, core_config()).unwrap();
    let mut routerd = routerd_link(routerd);

    let next = DeviceKey::generate().unwrap();
    let old_peer = old_core.connection().peer();
    let renewed = site
        .registry
        .renew(old_peer, &renew_request(&next), UnixTime::now());
    assert!(matches!(outcome(&renewed), RenewOutcome::Issued { .. }));
    let removed = renewed.removed.unwrap();
    assert_eq!(removed.device_id, device_id());
    assert_eq!(removed.pins, BTreeSet::from([pending.pin()]));

    // Checking the open connections again finds it.
    let peer = core.connection().peer().clone();
    let refused = authorize_peer(&peer, site.registry.policy());
    assert_eq!(refused, Err(AuthError::WrongPin));
    assert!(authorize_peer(old_peer, site.registry.policy()).is_ok());

    // If it becomes ready all the same, that is not taken for a key that has not changed.
    let wait = async {
        assert!(matches!(core.next().await, Ok(RouterdFrame::Hello(_))));
        assert!(matches!(core.next().await, Ok(RouterdFrame::Ready(_))));
    };
    tokio::select! {
        end = answer_welcome(&mut routerd) => panic!("{end:?}"),
        () = wait => {}
    }
    let before = site.registry.state().clone();
    let error = site.registry.key_in_use(&peer).unwrap_err();
    assert!(
        matches!(error, KeyInUseError::NotTrusted(AuthError::WrongPin)),
        "{error:?}"
    );
    assert_eq!(*site.registry.state(), before);
    let pins = &before.policy.devices[&device_id()].pins;
    assert_eq!(*pins, BTreeSet::from([old.pin(), next.pin().clone()]));

    core.close(Close {
        code: CloseCode::PeerNotAuthorized,
        message: Text::new("the peer is not authorized").ok(),
        protocols: Vec::new(),
    })
    .unwrap();
    let (end, _) = tokio::join!(routerd.next(), core.next());
    match end {
        Err(LinkEnd::Closed(CloseReason::Peer(close))) => assert_refusal(&close),
        other => panic!("{other:?}"),
    }
    site.assert_locked_out(&pending, AuthError::WrongPin).await;
}

#[tokio::test]
async fn a_renewal_needs_a_new_key_of_its_own() {
    let mut site = Site::new().await;
    let now = UnixTime::now();
    let device = site.enrolled(now).await;
    let (_routerd, core) = site.session(&device).await;
    let peer = core.connection().peer();
    let revoked = DeviceKey::generate().unwrap();
    site.registry
        .revoke_pin(&device_id(), revoked.pin())
        .unwrap();
    let before = site.registry.state().clone();
    for (key, reason) in [
        (&device.key, RenewRefusal::SameKey),
        (&revoked, RenewRefusal::RevokedKey),
    ] {
        let renewed = site.registry.renew(peer, &renew_request(key), now);
        assert_eq!(outcome(&renewed), RenewOutcome::Refused { reason });
        assert_eq!(renewed.answer.unwrap_err().code, ErrorCode::SchemaInvalid);
    }
    let core_peer = authorize_peer(
        site.dial(&device).await.0.connection.peer(),
        site.registry.policy(),
    );
    assert_eq!(core_peer, Err(AuthError::WrongName));

    site.disk.set_full(true);
    let key = DeviceKey::generate().unwrap();
    let renewed = site.registry.renew(peer, &renew_request(&key), now);
    let reason = RenewRefusal::NotStored;
    assert_eq!(outcome(&renewed), RenewOutcome::Refused { reason });
    assert!(renewed.answer.unwrap_err().may_retry());
    assert_eq!(*site.registry.state(), before);
}

#[tokio::test]
async fn a_device_does_not_accept_a_certificate_for_another_key() {
    let mut site = Site::new().await;
    let device = site.enrolled(UnixTime::now()).await;
    let (_routerd, core) = site.session(&device).await;
    let key = DeviceKey::generate().unwrap();
    let request = renew_request(&key);
    let peer = core.connection().peer();
    let renewed = site.registry.renew(peer, &request, UnixTime::now());
    let result = renewed.answer.unwrap();
    assert!(device.identity.renewed(&result, &key).is_ok());
    let other = DeviceKey::generate().unwrap();
    assert!(device.identity.renewed(&result, &other).is_err());
    // From another CA.
    let mut stranger = Site::new().await;
    let elsewhere = stranger.enrolled(UnixTime::now()).await;
    assert!(elsewhere.identity.renewed(&result, &key).is_err());
}

/// 90 days of life, so it ended 10 days ago.
const EXPIRED: u64 = 100;

#[tokio::test]
async fn an_expired_certificate_gives_no_normal_session() {
    let mut site = Site::new().await;
    let device = site.enrolled(days_ago(EXPIRED)).await;
    site.assert_refused(&device, AuthError::ExpiredCertificate)
        .await;

    // A daemon that mixes the two up does not get far.
    let (_routerd, core) = site.dial(&device).await;
    assert!(core.is_expired());
    let policy = site.registry.policy();
    let refused = authorize_peer(core.peer(), policy);
    assert_eq!(refused, Err(AuthError::ExpiredCertificate));
    let admitted = accepted(core.admit_to_renew(policy).await);
    assert!(authorize_peer(admitted.connection.peer(), &RenewOnlyPolicy(policy)).is_ok());
    let audit = serde_json::to_value(&admitted.audit).unwrap();
    assert_eq!(audit["peer"]["is_expired"], true);
    assert_eq!(
        audit["principal"],
        format!("routerd:{}:renew-only", device_id())
    );
    let error = CoreLink::new(admitted.connection, core_config())
        .err()
        .unwrap();
    assert_eq!(error.code, ErrorCode::PeerNotAuthorized);
}

#[tokio::test]
async fn an_expired_certificate_can_only_be_renewed() {
    let mut site = Site::new().await;
    let device = site.enrolled(days_ago(EXPIRED)).await;
    let (mut routerd, mut core) = renewal(&site, &device).await;
    let key = DeviceKey::generate().unwrap();

    let routerd_side = async {
        // Nothing arrives between `ready` and the answer, so ask first.
        let hello = routerd.next().await.unwrap();
        assert!(matches!(hello, CoreFrame::HelloAck(_)));
        send_ready(&mut routerd);
        routerd
            .send(&RouterdFrame::Request(renew_request(&key)))
            .unwrap();
        routerd.next().await.unwrap()
    };
    let core_side = async {
        let request = core.next().await.unwrap();
        // The session is ready, and Core can still ask for nothing.
        for op in Operation::NAMES {
            let frame = CoreFrame::Request(RequestEnvelope {
                id: RequestId::MIN,
                op: (*op).to_owned(),
                params: serde_json::Map::new(),
            });
            let error = core.send(&frame).unwrap_err();
            assert_eq!(error.code, ErrorCode::GrantMissing, "{op}");
        }
        let renewed = site.registry.renew(core.peer(), &request, UnixTime::now());
        core.send(&renewed.response(request.id)).unwrap();
        core.next().await
    };
    // The first frame that the device gets after `welcome` is the answer.
    let answer = tokio::select! {
        end = core_side => panic!("{end:?}"),
        answer = routerd_side => answer,
    };
    let renewed = Device {
        identity: identity_from(&answer, &device.identity, &key),
        key,
    };

    let (_routerd, core) = site.session(&renewed).await;
    let retired = site.registry.key_in_use(core.connection().peer());
    assert_eq!(
        retired.unwrap().unwrap().pins,
        BTreeSet::from([device.pin()])
    );
    site.assert_locked_out(&device, AuthError::WrongPin).await;
}

#[tokio::test]
async fn a_device_that_does_more_than_renew_is_closed() {
    let mut site = Site::new().await;
    let device = site.enrolled(days_ago(EXPIRED)).await;
    let (mut routerd, mut core) = renewal(&site, &device).await;
    let device_side = async {
        assert!(matches!(routerd.next().await, Ok(CoreFrame::HelloAck(_))));
        send_ready(&mut routerd);
        let error = ProtocolError::new(ErrorCode::Busy, "nobody asked");
        let response = Response::failed(RequestId::MIN, error);
        routerd.send(&RouterdFrame::Response(response)).unwrap();
        routerd.next().await
    };
    let (end, core_end) = tokio::join!(device_side, core.next());
    for end in [end.map(|_| ()), core_end.map(|_| ())] {
        match end {
            Err(LinkEnd::Closed(CloseReason::Peer(close) | CloseReason::Local(close))) => {
                assert_eq!(close.code, CloseCode::PeerNotAuthorized);
            }
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn after_the_grace_only_a_new_token_helps() {
    let mut site = Site::new().await;
    let grace = RENEWAL_GRACE.as_secs() / DAY;
    let edge = site.enrolled(days_ago(90 + grace - 1)).await;
    renewal(&site, &edge).await;

    let device = site.enrolled(days_ago(90 + grace + 1)).await;
    let address = site.control.local_addr().unwrap();
    let name = rustls::pki_types::ServerName::from(address.ip());
    let credentials = device.identity.credentials(&device.key);
    let dialer = routerd_transport::RouterdDialer::new(address, name, &credentials).unwrap();
    let policy = routerd_transport::RemoteCorePolicy {
        core_id: uuid(1),
        pins: BTreeSet::from([site.core.pin.clone()]),
        grants: BTreeSet::new(),
    };
    let accept = async {
        let incoming = site.control.accept().await.unwrap();
        incoming.handshake().await.map(|_| ())
    };
    let dial = dialer.dial(routerd_protocol::handshake::ClockState::Synced, &policy);
    let (handshake, _) = tokio::join!(accept, dial);
    assert!(
        matches!(
            handshake,
            Err(HandshakeError::Tls(rustls::Error::InvalidCertificate(_)))
        ),
        "{handshake:?}"
    );

    // Even with the same key.
    let now = UnixTime::now();
    let token = site.token(Approval::InAdvance, now);
    let identity = issued(site.enroll(&token, &device.key, now).await.0);
    let key = device.key;
    site.session(&Device { identity, key }).await;
}

#[tokio::test]
async fn an_open_session_cannot_renew_after_the_grace() {
    let mut site = Site::new().await;
    let grace = RENEWAL_GRACE.as_secs() / DAY;
    let device = site.enrolled(days_ago(90 + grace - 1)).await;
    let (_routerd, core) = renewal(&site, &device).await;
    let PeerIdentity::MutualTls(tls) = core.peer() else {
        panic!("{:?}", core.peer());
    };
    let end = UnixTime::since_unix_epoch(Duration::from_secs(tls.not_after));
    let cutoff = later(end, RENEWAL_GRACE);
    let too_late = later(cutoff, Duration::from_secs(1));

    let (pending, other) = (
        DeviceKey::generate().unwrap(),
        DeviceKey::generate().unwrap(),
    );
    let untouched = site.registry.state().clone();
    let refused = RenewOutcome::Refused {
        reason: RenewRefusal::NotTrusted(AuthError::RenewalTooLate),
    };
    let renewed = site
        .registry
        .renew(core.peer(), &renew_request(&pending), too_late);
    assert_eq!(outcome(&renewed), refused);
    assert_eq!(*site.registry.state(), untouched);

    // The last second still counts.
    let renewed = site
        .registry
        .renew(core.peer(), &renew_request(&pending), cutoff);
    assert!(matches!(outcome(&renewed), RenewOutcome::Issued { .. }));

    // After it there is neither the same certificate again nor another one.
    let before = site.registry.state().clone();
    for key in [&pending, &other] {
        let renewed = site
            .registry
            .renew(core.peer(), &renew_request(key), too_late);
        assert_eq!(outcome(&renewed), refused);
        assert_eq!(
            renewed.answer.unwrap_err().code,
            ErrorCode::PeerNotAuthorized
        );
        assert_eq!(renewed.removed, None);
        assert_eq!(*site.registry.state(), before);
    }
}

#[tokio::test]
async fn a_revoked_key_gets_neither_kind_of_session() {
    // The certificate is good, or it has expired.
    for age in [0, EXPIRED] {
        let mut site = Site::new().await;
        let device = site.enrolled(days_ago(age)).await;
        let (_routerd, core) = site.dial(&device).await;
        let live = core.peer().clone();
        let removed = site
            .registry
            .revoke_pin(&device_id(), device.key.pin())
            .unwrap();
        assert_eq!(removed.pins, BTreeSet::from([device.pin()]));

        // Who is connected already loses the session, and cannot renew in it.
        let policy = site.registry.policy();
        let reason = AuthError::RevokedPin;
        assert_eq!(authorize_peer(&live, policy), Err(reason));
        assert_eq!(authorize_peer(&live, &RenewOnlyPolicy(policy)), Err(reason));
        let key = DeviceKey::generate().unwrap();
        let request = renew_request(&key);
        let renewed = site.registry.renew(&live, &request, UnixTime::now());
        let refused = RenewRefusal::NotTrusted(reason);
        assert_eq!(outcome(&renewed), RenewOutcome::Refused { reason: refused });
        assert_eq!(
            renewed.answer.unwrap_err().code,
            ErrorCode::PeerNotAuthorized
        );

        site.assert_locked_out(&device, reason).await;
        site.restart();
        site.assert_locked_out(&device, reason).await;
    }
}

#[tokio::test]
async fn revoking_a_key_also_stops_the_one_that_it_asked_for() {
    let mut site = Site::new().await;
    let old = site.enrolled(UnixTime::now()).await;
    let new = renew(&mut site, &old).await;
    let removed = site.registry.revoke_pin(&device_id(), old.key.pin());
    assert_eq!(
        removed.unwrap().pins,
        BTreeSet::from([old.pin(), new.pin()])
    );
    for device in [&old, &new] {
        site.assert_locked_out(device, AuthError::RevokedPin).await;
    }

    // The other way round the old key stays, because it is the one in use.
    let mut site = Site::new().await;
    let old = site.enrolled(UnixTime::now()).await;
    let new = renew(&mut site, &old).await;
    site.registry
        .revoke_pin(&device_id(), new.key.pin())
        .unwrap();
    site.assert_locked_out(&new, AuthError::RevokedPin).await;
    site.session(&old).await;

    let new = renew(&mut site, &old).await;
    site.registry.revoke_device(&device_id()).unwrap();
    for device in [&old, &new] {
        site.assert_locked_out(device, AuthError::RevokedPin).await;
    }
    assert!(site.registry.revoke_device(&uuid(9)).is_err());
}
