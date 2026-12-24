//! Enrollment over real TLS: the first certificate, tokens and lost answers.

use std::collections::BTreeSet;
use std::time::Duration;

use rcgen::{CertificateParams, KeyPair};
use routerd_protocol::common::Text;
use routerd_protocol::ErrorCode;
use routerd_transport::enroll::{
    enroll, EnrollAnswer, EnrollError, EnrollOutcome, EnrollRefusal, EnrollRequest, EnrollStatus,
    EnrollmentTarget, TOKEN_LIFETIME,
};
use routerd_transport::mtls::HandshakeError;
use routerd_transport::registry::{Approval, RegistryError};
use routerd_transport::{AuthError, CoreListener, DeviceCa, DeviceKey, EnrollmentToken};
use rustls::pki_types::UnixTime;

use crate::setup::*;
use crate::site::*;
use crate::support::uuid;

fn assert_refused(
    result: (
        Result<EnrollStatus, EnrollError>,
        routerd_transport::enroll::EnrollAudit,
    ),
    reason: EnrollRefusal,
) {
    let (status, audit) = result;
    assert_eq!(audit.outcome, EnrollOutcome::Refused { reason });
    match status {
        // The device does not learn which reason it was.
        Err(EnrollError::Refused(error)) => {
            assert_eq!(error.code, ErrorCode::PeerNotAuthorized);
            assert_eq!(error.message, "the enrollment is refused");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn an_enrolled_device_gets_a_normal_session() {
    let mut site = Site::new().await;
    let now = UnixTime::now();
    let token = site.token(Approval::InAdvance, now);
    let key = DeviceKey::generate().unwrap();
    let (status, audit) = site.enroll(&token, &key, now).await;
    let identity = issued(status);

    assert_eq!(identity.device_id, device_id());
    assert_eq!(audit.device_id, Some(device_id()));
    assert_eq!(audit.pin.as_ref(), Some(key.pin()));
    assert!(matches!(
        audit.outcome,
        EnrollOutcome::Issued {
            approval: Approval::InAdvance,
            ..
        }
    ));
    let renew_at = identity.renew_at().unwrap().as_secs();
    assert_eq!(renew_at, now.as_secs() + 60 * DAY);

    let device = Device { identity, key };
    let (routerd, core) = site.session(&device).await;
    assert!(routerd.negotiated().is_some());
    assert_eq!(routerd.negotiated(), core.negotiated());
    assert_eq!(pin_of(core.connection().peer()), device.pin());

    // Neither the token nor a key is stored or shown.
    assert!(!site.disk.text().contains(token.reveal()));
    assert!(!site.disk.text().contains("PRIVATE"));
    assert!(!format!("{token:?}").contains(token.reveal()));
}

#[tokio::test]
async fn an_operator_approves_the_key_that_the_device_shows() {
    let mut site = Site::new().await;
    let now = UnixTime::now();
    let token = site.token(Approval::Operator, now);
    let key = DeviceKey::generate().unwrap();
    for _ in 0..2 {
        let (status, audit) = site.enroll(&token, &key, now).await;
        assert_eq!(status.unwrap(), EnrollStatus::AwaitingApproval);
        assert_eq!(audit.outcome, EnrollOutcome::AwaitingApproval);
    }
    assert!(site.registry.policy().devices[&device_id()].pins.is_empty());
    let claim = site.registry.state().enrollments[&device_id()]
        .claim
        .clone();
    assert_eq!(&claim.unwrap().pin, key.pin());

    // Another key does not get in between, neither here nor there.
    let other = DeviceKey::generate().unwrap();
    assert_refused(
        site.enroll(&token, &other, now).await,
        EnrollRefusal::ReusedToken,
    );
    let error = site.registry.approve(&device_id(), other.pin(), now);
    assert!(matches!(error, Err(RegistryError::NothingToApprove)));
    let too_late = later(now, TOKEN_LIFETIME);
    let error = site.registry.approve(&device_id(), key.pin(), too_late);
    assert!(matches!(error, Err(RegistryError::ExpiredToken)));

    site.registry.approve(&device_id(), key.pin(), now).unwrap();
    let (status, _) = site.enroll(&token, &key, now).await;
    let identity = issued(status);
    site.session(&Device { identity, key }).await;
}

#[tokio::test]
async fn a_reused_token_is_refused() {
    let mut site = Site::new().await;
    let now = UnixTime::now();
    let token = site.token(Approval::InAdvance, now);
    let key = DeviceKey::generate().unwrap();
    let identity = issued(site.enroll(&token, &key, now).await.0);
    let before = site.registry.state().clone();

    // With another key, which the audit record names.
    let thief = DeviceKey::generate().unwrap();
    let result = site.enroll(&token, &thief, now).await;
    assert_eq!(result.1.device_id, Some(device_id()));
    assert_eq!(result.1.pin.as_ref(), Some(thief.pin()));
    assert_refused(result, EnrollRefusal::ReusedToken);

    // After its time, with any key.
    let last = later(now, TOKEN_LIFETIME - Duration::from_secs(1));
    assert!(site.enroll(&token, &key, last).await.0.is_ok());
    let end = later(now, TOKEN_LIFETIME);
    for key in [&key, &thief] {
        assert_refused(
            site.enroll(&token, key, end).await,
            EnrollRefusal::ExpiredToken,
        );
    }

    // A restart does not make it new.
    site.restart();
    assert_refused(
        site.enroll(&token, &thief, now).await,
        EnrollRefusal::ReusedToken,
    );
    assert_eq!(*site.registry.state(), before);
    site.session(&Device { identity, key }).await;
}

#[tokio::test]
async fn unknown_and_replaced_tokens_are_refused() {
    let mut site = Site::new().await;
    let now = UnixTime::now();
    let old = site.token(Approval::InAdvance, now);
    let new = site.token(Approval::InAdvance, now);
    let made_up = EnrollmentToken::new(&"0".repeat(64)).unwrap();
    let key = DeviceKey::generate().unwrap();
    for token in [&old, &made_up] {
        assert_refused(
            site.enroll(token, &key, now).await,
            EnrollRefusal::UnknownToken,
        );
    }
    // Typed by hand.
    let typed = format!(" {}\n", new.reveal().to_ascii_uppercase());
    let typed = EnrollmentToken::new(&typed).unwrap();
    issued(site.enroll(&typed, &key, now).await.0);
    assert!(EnrollmentToken::new("1234").is_err());
}

#[tokio::test]
async fn a_lost_answer_is_repeated_for_the_same_key_only() {
    let mut site = Site::new().await;
    let now = UnixTime::now();
    let token = site.token(Approval::InAdvance, now);
    let key = DeviceKey::generate().unwrap();

    // Core issues the certificate and stores that, and then the connection breaks.
    let target = site.target();
    let core = async {
        let incoming = site.enrollment.accept().await.unwrap();
        let (request, device) = incoming.receive().await.unwrap();
        let enrolled = site.registry.enroll(&request, now);
        drop(device);
        enrolled
    };
    let (status, lost) = tokio::join!(enroll(&target, &token, &key, facts()), core);
    assert!(
        matches!(status, Err(EnrollError::Disconnected)),
        "{status:?}"
    );
    let EnrollOutcome::Issued { serial, .. } = lost.audit.outcome else {
        panic!("{:?}", lost.audit);
    };
    let before = site.registry.state().clone();

    // Core may crash too. Somebody else with the token gets nothing.
    site.restart();
    let thief = DeviceKey::generate().unwrap();
    assert_refused(
        site.enroll(&token, &thief, now).await,
        EnrollRefusal::ReusedToken,
    );

    // The device, which has stored its key, gets the certificate from before.
    let key = DeviceKey::from_pkcs8(&key.to_pkcs8()).unwrap();
    let (status, audit) = site.enroll(&token, &key, now).await;
    assert_eq!(audit.outcome, EnrollOutcome::Repeated { serial });
    let identity = issued(status);
    let EnrollAnswer::Issued {
        certificate_chain_pem,
        ..
    } = lost.answer
    else {
        panic!("{:?}", lost.answer);
    };
    let state = site.registry.state();
    let claim = state.enrollments[&device_id()].claim.as_ref().unwrap();
    let stored = &claim.issued.as_ref().unwrap().certificate_chain_pem;
    assert_eq!(certificate_chain_pem.as_str(), stored);
    assert_eq!(*state, before);
    site.session(&Device { identity, key }).await;
}

#[tokio::test]
async fn a_device_that_lost_its_key_too_needs_a_new_token() {
    let mut site = Site::new().await;
    let now = UnixTime::now();
    let lost = site.enrolled(now).await;
    let (_routerd, core) = site.session(&lost).await;

    // Until the new key is there, the old one works.
    let token = site.token(Approval::InAdvance, now);
    site.session(&lost).await;
    let key = DeviceKey::generate().unwrap();
    let identity = issued(site.enroll(&token, &key, now).await.0);
    let device = Device { identity, key };
    site.session(&device).await;
    let policy = site.registry.policy();
    assert_eq!(
        policy.devices[&device_id()].pins,
        BTreeSet::from([device.pin()])
    );
    let peer = core.connection().peer();
    let result = routerd_transport::authorize_peer(peer, policy);
    assert_eq!(result, Err(AuthError::WrongPin));
    site.assert_locked_out(&lost, AuthError::WrongPin).await;
}

#[tokio::test]
async fn a_repeated_request_does_not_undo_a_revocation() {
    let mut site = Site::new().await;
    let now = UnixTime::now();
    let token = site.token(Approval::InAdvance, now);
    let key = DeviceKey::generate().unwrap();
    issued(site.enroll(&token, &key, now).await.0);
    site.registry.revoke_device(&device_id()).unwrap();
    assert_refused(
        site.enroll(&token, &key, now).await,
        EnrollRefusal::UnknownToken,
    );

    // Not with a new token either, and not as another device.
    let token = site.token(Approval::InAdvance, now);
    assert_refused(
        site.enroll(&token, &key, now).await,
        EnrollRefusal::RevokedKey,
    );
    let other = site
        .registry
        .issue_token(&uuid(0xe), Approval::InAdvance, now)
        .unwrap();
    assert_refused(
        site.enroll(&other, &key, now).await,
        EnrollRefusal::RevokedKey,
    );

    // A new key brings it back. It belongs to one device only.
    let key = DeviceKey::generate().unwrap();
    let identity = issued(site.enroll(&token, &key, now).await.0);
    assert_refused(
        site.enroll(&other, &key, now).await,
        EnrollRefusal::KeyInUse,
    );
    site.session(&Device { identity, key }).await;
}

#[tokio::test]
async fn nothing_is_issued_that_is_not_stored() {
    let mut site = Site::new().await;
    let now = UnixTime::now();
    let token = site.token(Approval::InAdvance, now);
    let key = DeviceKey::generate().unwrap();
    let before = site.registry.state().clone();
    site.disk.set_full(true);
    let (status, audit) = site.enroll(&token, &key, now).await;
    let reason = EnrollRefusal::NotStored;
    assert_eq!(audit.outcome, EnrollOutcome::Refused { reason });
    match status {
        Err(EnrollError::Refused(error)) => assert!(error.may_retry(), "{error:?}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(*site.registry.state(), before);
    assert!(site.registry.revoke_device(&device_id()).is_err());
    assert_eq!(*site.registry.state(), before);

    site.disk.set_full(false);
    issued(site.enroll(&token, &key, now).await.0);
}

/// The token is worth a lot, so it goes to nobody but Core.
#[tokio::test]
async fn a_core_without_the_pinned_key_gets_no_token() {
    let mut site = Site::new().await;
    let token = site.token(Approval::InAdvance, UnixTime::now());
    let key = DeviceKey::generate().unwrap();
    let wrong_key = EnrollmentTarget {
        core_pin: site.authority.issue(Leaf::core()).pin,
        ..site.target()
    };
    let wrong_core = EnrollmentTarget {
        core_id: uuid(2),
        ..site.target()
    };
    for target in [wrong_key, wrong_core] {
        let core = async {
            let incoming = site.enrollment.accept().await.unwrap();
            incoming.receive().await.map(|(request, _)| request)
        };
        let (status, received) = tokio::join!(enroll(&target, &token, &key, facts()), core);
        assert!(
            matches!(status, Err(EnrollError::Handshake(HandshakeError::Tls(_)))),
            "{status:?}"
        );
        assert!(
            matches!(received, Err(EnrollError::Handshake(_))),
            "{received:?}"
        );
    }

    // The control listener has the right key and is still not the place to enroll.
    let target = EnrollmentTarget {
        address: site.control.local_addr().unwrap(),
        ..site.target()
    };
    let core = async {
        let incoming = CoreListener::accept(&site.control).await.unwrap();
        incoming.handshake().await.map(|_| ())
    };
    let (status, handshake) = tokio::join!(enroll(&target, &token, &key, facts()), core);
    assert!(
        matches!(status, Err(EnrollError::Handshake(_))),
        "{status:?}"
    );
    assert!(handshake.is_err());
}

#[tokio::test]
async fn a_signing_request_decides_nothing_but_the_key() {
    let mut site = Site::new().await;
    let now = UnixTime::now();
    let token = site.token(Approval::InAdvance, now);
    let key = KeyPair::generate().unwrap();
    // It asks to be another device.
    let params = CertificateParams::new(vec!["core.example.test".to_owned()]).unwrap();
    let der = params.serialize_request(&key).unwrap().der().to_vec();
    let pem = |der: &[u8]| {
        use base64::Engine as _;
        let text = base64::engine::general_purpose::STANDARD.encode(der);
        format!("-----BEGIN CERTIFICATE REQUEST-----\n{text}\n-----END CERTIFICATE REQUEST-----\n")
    };
    let request = |csr: String| EnrollRequest {
        token: token.clone(),
        csr_pem: Text::new(csr).unwrap(),
        facts: facts(),
    };
    let mut forged = der.clone();
    *forged.last_mut().unwrap() ^= 1;
    for csr in [String::new(), "x".to_owned(), pem(b"x"), pem(&forged)] {
        let enrolled = site.registry.enroll(&request(csr), now);
        let reason = EnrollRefusal::BadCsr;
        assert_eq!(enrolled.audit.outcome, EnrollOutcome::Refused { reason });
    }

    let enrolled = site.registry.enroll(&request(pem(&der)), now);
    assert!(matches!(enrolled.answer, EnrollAnswer::Issued { .. }));
    // Its only name is the one of the record.
    let key = DeviceKey::from_pkcs8(&key.serialize_der().into()).unwrap();
    let identity = issued(site.enroll(&token, &key, now).await.0);
    let leaf = identity.chain[0].to_vec();
    let contains = |text: &str| leaf.windows(text.len()).any(|w| w == text.as_bytes());
    assert!(contains(&routerd_uri(0xd)));
    assert!(!contains("example.test"));
    site.session(&Device { identity, key }).await;
}

#[test]
fn a_ca_needs_its_own_key() {
    let (certificate, key) = Authority::new().issuer();
    let (_, other_key) = Authority::new().issuer();
    assert!(DeviceCa::new(certificate.clone(), &key).is_ok());
    assert!(DeviceCa::new(certificate, &other_key).is_err());
    // A certificate that is not of a CA.
    let leaf = Authority::new().issue(Leaf::routerd()).credentials;
    let rustls::pki_types::PrivateKeyDer::Pkcs8(key) = &leaf.key else {
        unreachable!()
    };
    assert!(DeviceCa::new(leaf.chain[0].clone(), key).is_err());
}
