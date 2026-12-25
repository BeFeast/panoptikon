//! What only the remote transport has: certificates, pins of devices and the TLS handshake.

use std::collections::BTreeSet;
use std::net::Ipv4Addr;
use std::sync::Arc;

use rcgen::ExtendedKeyUsagePurpose;
use routerd_protocol::handshake::ClockState;
use routerd_protocol::session::{CloseReason, CoreConfig};
use routerd_protocol::ErrorCode;
use routerd_transport::mtls::{HandshakeError, ALPN, HANDSHAKE_TIMEOUT};
use routerd_transport::policy::Decision;
use routerd_transport::{authorize_peer, Admission, AuthError, CoreLink, LinkEnd};
use rustls::pki_types::ServerName;
use rustls::{CertificateError, ClientConfig, HandshakeKind, RootCertStore};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::time::{pause, Instant};
use tokio_rustls::TlsConnector;

use crate::setup::*;
use crate::support::uuid;

/// Dial, and expect that no session comes out of it because Core gave up during TLS. The
/// device may get to know that only when it reads.
async fn assert_no_session(remote: &Remote) {
    let dialled = remote
        .dialer
        .dial(ClockState::Synced, &remote.core_policy)
        .await;
    if let Ok(admission) = dialled {
        let end = routerd_link(accepted(admission)).next().await;
        assert!(
            matches!(
                end,
                Err(LinkEnd::Io(_) | LinkEnd::Closed(CloseReason::Disconnected))
            ),
            "{end:?}"
        );
    }
}

async fn failed_accept(remote: &Remote) -> HandshakeError {
    let incoming = remote.listener.accept().await.unwrap();
    incoming.handshake().await.unwrap_err()
}

fn certificate_error(error: &HandshakeError) -> &CertificateError {
    match error {
        HandshakeError::Tls(rustls::Error::InvalidCertificate(error)) => error,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_device_with_a_bad_certificate_fails_in_tls() {
    let ours = Authority::new();
    let core = ours.issue(Leaf::core());
    let expired = Leaf {
        valid: (2000, 2001),
        ..Leaf::routerd()
    };
    let early = Leaf {
        valid: (3000, 3001),
        ..Leaf::routerd()
    };
    let wrong_usage = Leaf {
        usage: ExtendedKeyUsagePurpose::ServerAuth,
        ..Leaf::routerd()
    };
    let mut stranger = Authority::new().issue(Leaf::routerd());
    // It knows the CA, which is no secret.
    stranger.credentials.ca = core.credentials.ca.clone();
    for (what, device, is_expected) in [
        (
            "another CA",
            stranger,
            (|e| {
                matches!(
                    e,
                    CertificateError::UnknownIssuer | CertificateError::BadSignature
                )
            }) as fn(&CertificateError) -> bool,
        ),
        ("expired", ours.issue(expired), |e| {
            matches!(
                e,
                CertificateError::Expired | CertificateError::ExpiredContext { .. }
            )
        }),
        ("not valid yet", ours.issue(early), |e| {
            matches!(
                e,
                CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. }
            )
        }),
        ("for a server", ours.issue(wrong_usage), |e| {
            matches!(
                e,
                CertificateError::InvalidPurpose | CertificateError::InvalidPurposeContext { .. }
            )
        }),
    ] {
        // The pin is right, which does not help.
        let remote = Remote::with(&core, &device).await;
        let (error, ()) = tokio::join!(failed_accept(&remote), assert_no_session(&remote));
        assert!(is_expected(certificate_error(&error)), "{what}: {error:?}");
    }
}

#[tokio::test]
async fn a_core_with_a_bad_certificate_fails_in_tls() {
    let ours = Authority::new();
    let device = ours.issue(Leaf::routerd());
    let mut stranger = Authority::new().issue(Leaf::core());
    stranger.credentials.ca = device.credentials.ca.clone();
    let expired = Leaf {
        valid: (2000, 2001),
        ..Leaf::core()
    };
    let elsewhere = Leaf {
        address: Ipv4Addr::new(192, 0, 2, 1),
        ..Leaf::core()
    };
    let both = [ClockState::Synced, ClockState::Unsynced];
    // Without a clock only the time does not matter.
    for (what, core, refused_with) in [
        ("another CA", stranger, &both[..]),
        ("another address", ours.issue(elsewhere), &both[..]),
        ("expired", ours.issue(expired), &both[..1]),
    ] {
        let remote = Remote::with(&core, &device).await;
        for clock in both {
            let accept = async {
                let incoming = remote.listener.accept().await.unwrap();
                incoming.handshake().await
            };
            let (dialled, accepted_tls) =
                tokio::join!(remote.dialer.dial(clock, &remote.core_policy), accept);
            if refused_with.contains(&clock) {
                certificate_error(&dialled.unwrap_err());
                assert!(accepted_tls.is_err(), "{what}: Core got the device");
            } else {
                assert!(matches!(dialled, Ok(Admission::Accepted(_))), "{what}");
                assert!(accepted_tls.is_ok());
            }
        }
    }
}

#[tokio::test]
async fn an_unsynced_clock_does_not_replace_the_pin() {
    let mut remote = Remote::new().await;
    remote.core_policy.pins = BTreeSet::from([Authority::new().issue(Leaf::core()).pin]);
    let core = async {
        let connection = accepted(remote.admit().await).connection;
        CoreLink::new(connection, core_config())
            .unwrap()
            .next()
            .await
    };
    let dial = remote
        .dialer
        .dial(ClockState::Unsynced, &remote.core_policy);
    let (admission, end) = tokio::join!(dial, core);
    let decision = &admission.unwrap().audit().decision.clone();
    let reason = AuthError::WrongPin;
    assert_eq!(*decision, Decision::Refused { reason });
    match end {
        Err(LinkEnd::Closed(CloseReason::Peer(close))) => assert_refusal(&close),
        other => panic!("{other:?}"),
    }
}

/// The certificate is good in each case.
#[tokio::test]
async fn an_unauthorized_device_is_refused_before_its_hello_is_read() {
    let authority = Authority::new();
    let core = authority.issue(Leaf::core());
    let other_pin = authority.issue(Leaf::routerd()).pin;
    for reason in [
        AuthError::WrongPin,
        AuthError::RevokedPin,
        AuthError::RevokedSerial,
        AuthError::UnknownDevice,
        AuthError::WrongName,
    ] {
        let mut leaf = Leaf::routerd();
        if reason == AuthError::WrongName {
            // A Core that dials another one.
            leaf.uris = vec![core_uri(0xd)];
        }
        let device = authority.issue(leaf);
        let mut remote = Remote::with(&core, &device).await;
        let trust = remote.devices.devices.get_mut(&uuid(0xd)).unwrap();
        match reason {
            AuthError::WrongPin => trust.pins = BTreeSet::from([other_pin.clone()]),
            // It wins over the active pin.
            AuthError::RevokedPin => trust.revoked_pins = BTreeSet::from([device.pin.clone()]),
            AuthError::RevokedSerial => {
                trust.revoked_serials = BTreeSet::from([device.serial.clone()]);
            }
            AuthError::UnknownDevice => remote.devices.devices.clear(),
            _ => {}
        }
        let routerd = async {
            let mut link = {
                let dial = remote.dialer.dial(ClockState::Synced, &remote.core_policy);
                routerd_link(accepted(dial.await.unwrap()))
            };
            link.next().await
        };
        let (admission, end) = tokio::join!(remote.admit(), routerd);
        let Admission::Refused(audit) = admission else {
            panic!("{reason:?}: {admission:?}");
        };
        assert_eq!(audit.decision, Decision::Refused { reason });
        match end {
            Err(LinkEnd::Closed(CloseReason::Peer(close))) => assert_refusal(&close),
            other => panic!("{reason:?}: {other:?}"),
        }
    }
}

#[tokio::test]
async fn both_pins_work_while_a_key_changes_and_a_removed_one_ends_the_session() {
    let authority = Authority::new();
    let core = authority.issue(Leaf::core());
    let old = authority.issue(Leaf::routerd());
    let new = authority.issue(Leaf::routerd());
    let pins = BTreeSet::from([old.pin.clone(), new.pin.clone()]);
    for (device, survives) in [(&old, false), (&new, true)] {
        let mut remote = Remote::with(&core, device).await;
        let trust = remote.devices.devices.get_mut(&uuid(0xd)).unwrap();
        trust.pins = pins.clone();
        let (_routerd, connection) = Wire::Remote(Box::new(remote)).connect().await;
        // The daemon asks again when its policy has changed.
        let mut devices = Remote::with(&core, &new).await.devices;
        let trust = devices.devices.get_mut(&uuid(0xd)).unwrap();
        trust.revoked_pins.insert(old.pin.clone());
        let result = authorize_peer(connection.peer(), &devices);
        assert_eq!(result.is_ok(), survives, "{result:?}");
    }
}

#[tokio::test]
async fn a_certificate_has_to_name_exactly_one_peer() {
    let authority = Authority::new();
    let core = authority.issue(Leaf::core());
    let id = uuid(0xd);
    for uris in [
        vec![],
        vec![routerd_uri(0xd), routerd_uri(0xe)],
        vec![routerd_uri(0xd), core_uri(1)],
        vec!["https://example.test/".to_owned()],
        vec![format!("urn:panoptikon:admin:{id}")],
        vec![format!("urn:panoptikon:routerd:{id}:x")],
        vec!["urn:panoptikon:routerd:*".to_owned()],
    ] {
        let what = format!("{uris:?}");
        let device = authority.issue(Leaf {
            uris,
            ..Leaf::routerd()
        });
        let remote = Remote::with(&core, &device).await;
        let (error, ()) = tokio::join!(failed_accept(&remote), assert_no_session(&remote));
        assert!(matches!(error, HandshakeError::NoName), "{what}: {error:?}");
    }
}

#[tokio::test]
async fn hello_has_to_name_the_device_of_the_certificate() {
    let wire = Kind::Remote.wire().await;
    let (_routerd, connection) = wire.connect().await;
    let other = CoreConfig {
        expected_device: Some(uuid(0xe)),
        ..core_config()
    };
    let error = CoreLink::new(connection, other).err().unwrap();
    assert_eq!(error.code, ErrorCode::IdentityMismatch);

    // A Core that expects nobody in particular still gets the right one.
    let authority = Authority::new();
    let device = authority.issue(Leaf {
        uris: vec![routerd_uri(0xe)],
        ..Leaf::routerd()
    });
    let mut remote = Remote::with(&authority.issue(Leaf::core()), &device).await;
    let trust = remote.devices.devices.remove(&uuid(0xd)).unwrap();
    remote.devices.devices.insert(uuid(0xe), trust);
    let (routerd, connection) = Wire::Remote(Box::new(remote)).connect().await;
    let anybody = CoreConfig {
        expected_device: None,
        ..core_config()
    };
    let mut core = CoreLink::new(connection, anybody).unwrap();
    // It says `hello` as 0xd.
    let mut link = routerd_link(routerd);
    let device = async move { link.next().await };
    let (end, _) = tokio::join!(core.next(), device);
    match end {
        Err(LinkEnd::Failed(error)) => assert_eq!(error.code, ErrorCode::IdentityMismatch),
        other => panic!("{other:?}"),
    }
}

/// Clients that are not a routerd of this crate.
#[tokio::test]
async fn a_foreign_client_gets_nowhere() {
    let authority = Authority::new();
    let device = authority.issue(Leaf::routerd());
    let remote = Remote::with(&authority.issue(Leaf::core()), &device).await;
    let address = remote.listener.local_addr().unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(device.credentials.ca[0].clone()).unwrap();
    let builder = || {
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(roots.clone())
    };
    let own = &device.credentials;
    let mut config = builder()
        .with_client_auth_cert(own.chain.clone(), own.key.clone_key())
        .unwrap();
    let connect = |config: &ClientConfig| {
        let connector = TlsConnector::from(Arc::new(config.clone()));
        async move {
            let tcp = TcpStream::connect(address).await.unwrap();
            connector.connect(ServerName::from(address.ip()), tcp).await
        }
    };

    // No protocol, and another one.
    let (error, _client) = tokio::join!(failed_accept(&remote), connect(&config));
    assert!(matches!(error, HandshakeError::WrongProtocol), "{error:?}");
    config.alpn_protocols = vec![b"h2".to_vec()];
    let (error, _client) = tokio::join!(failed_accept(&remote), connect(&config));
    let expected = rustls::Error::NoApplicationProtocol;
    assert!(
        matches!(&error, HandshakeError::Tls(found) if *found == expected),
        "{error:?}"
    );

    // No certificate.
    let mut anonymous = builder().with_no_client_auth();
    anonymous.alpn_protocols = vec![ALPN.to_vec()];
    let (error, _client) = tokio::join!(failed_accept(&remote), connect(&anonymous));
    let expected = rustls::Error::NoCertificatesPresented;
    assert!(
        matches!(&error, HandshakeError::Tls(found) if *found == expected),
        "{error:?}"
    );

    // No TLS.
    let plain = async {
        let mut tcp = TcpStream::connect(address).await.unwrap();
        tcp.write_all(b"\0\0\0\x02{}").await.unwrap();
        tcp
    };
    let (error, _client) = tokio::join!(failed_accept(&remote), plain);
    assert!(matches!(error, HandshakeError::Tls(_)), "{error:?}");

    // A client that would like to resume its session has to prove itself again.
    config.alpn_protocols = vec![ALPN.to_vec()];
    for _ in 0..2 {
        let (admission, client) = tokio::join!(remote.admit(), connect(&config));
        let mut core = accepted(admission).connection;
        let mut client = client.unwrap();
        // Tickets would arrive before this.
        core.start_frame(b"x".to_vec());
        core.exchange(false, None).await.unwrap();
        let mut byte = [0];
        tokio::io::AsyncReadExt::read_exact(&mut client, &mut byte)
            .await
            .unwrap();
        assert_eq!(
            client.get_ref().1.handshake_kind(),
            Some(HandshakeKind::Full)
        );
    }
}

#[tokio::test]
async fn a_silent_client_blocks_nobody_and_is_dropped() {
    let wire = Kind::Remote.wire().await;
    let Wire::Remote(remote) = &wire else {
        unreachable!()
    };
    let address = remote.listener.local_addr().unwrap();
    let _silent = TcpStream::connect(address).await.unwrap();
    let incoming = remote.listener.accept().await.unwrap();
    assert!(incoming.address().ip().is_loopback());
    let first = tokio::spawn(incoming.handshake());
    wire.connect().await;

    pause();
    let start = Instant::now();
    let error = first.await.unwrap().unwrap_err();
    assert!(matches!(error, HandshakeError::Timeout), "{error:?}");
    assert!(start.elapsed() <= HANDSHAKE_TIMEOUT);
}
