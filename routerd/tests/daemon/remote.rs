//! The daemon dials Core over mutual TLS on the loopback interface.

use std::fs;
use std::process::Command;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use routerd_core_client::manager::Answer;
use routerd_protocol::capabilities::CapabilityReport;
use routerd_protocol::common::SpkiPin;
use routerd_protocol::transaction::TransactionState;
use routerd_transport::{Admission, CoreLink};
use serde_json::json;
use tokio::time::timeout;

use crate::base::{linux_json, uuid};
use crate::core::{Core, RawCore};
use crate::daemon::{refused, Place};
use crate::setup::{accepted, core_config, routerd_uri, Authority, Issued, Leaf, Remote};

const PATIENCE: Duration = Duration::from_secs(30);

fn pem(label: &str, der: &[u8]) -> String {
    let text = STANDARD.encode(der);
    format!("-----BEGIN {label}-----\n{text}\n-----END {label}-----\n")
}

/// The device gets no `--device-id`.
pub fn command(place: &Place, remote: &Remote, device: &Issued, pin: &SpkiPin) -> Command {
    let credentials = &device.credentials;
    let mut command = place.without_id();
    command
        .args(["--state-dir".as_ref(), place.path("state").as_os_str()])
        .args([
            "--mtls-connect",
            &remote.listener.local_addr().unwrap().to_string(),
        ])
        .arg("--mtls-cert")
        .arg(place.secret("cert.pem", &pem("CERTIFICATE", &credentials.chain[0])))
        .arg("--mtls-key")
        .arg(place.secret("key.pem", &pem("PRIVATE KEY", credentials.key.secret_der())))
        .arg("--mtls-ca")
        .arg(place.secret("ca.pem", &pem("CERTIFICATE", &credentials.ca[0])))
        .args(["--mtls-core-pin", pin.as_str()]);
    command
}

#[tokio::test]
async fn core_gets_a_session_and_the_daemon_comes_back() {
    let place = Place::new();
    let authority = Authority::new();
    let (core, device) = (
        authority.issue(Leaf::core()),
        authority.issue(Leaf::routerd()),
    );
    let remote = Remote::with(&core, &device).await;
    let daemon = place.start(&mut command(&place, &remote, &device, &core.pin));
    for _ in 0..2 {
        let peer = accepted(timeout(PATIENCE, remote.admit()).await.unwrap());
        let mut core = RawCore::on(peer.connection).await;
        let report: CapabilityReport = core
            .ask("capabilities.get", json!({}))
            .await
            .into_result()
            .unwrap();
        assert!(report.operations.iter().any(|op| op == "tx.apply"));
    }
    assert!(!daemon.log().contains("127.0.0.1"), "{}", daemon.log());
    daemon.stop();
}

#[tokio::test]
async fn a_core_with_another_key_gets_nothing() {
    let place = Place::new();
    let authority = Authority::new();
    let (core, device) = (
        authority.issue(Leaf::core()),
        authority.issue(Leaf::routerd()),
    );
    let remote = Remote::with(&core, &device).await;
    let other = authority.issue(Leaf::core()).pin;
    let daemon = place.start(&mut command(&place, &remote, &device, &other));
    let Admission::Accepted(peer) = timeout(PATIENCE, remote.admit()).await.unwrap() else {
        panic!("Core lets the device in");
    };
    let mut link = CoreLink::new(peer.connection, core_config()).unwrap();
    // It ends before `hello`.
    assert!(timeout(PATIENCE, link.next()).await.unwrap().is_err());
    drop(link);
    daemon.wait_for_log("wrong_pin");
    daemon.stop();
}

#[test]
fn a_key_that_others_can_read_is_refused() {
    use std::fs::{set_permissions, Permissions};
    use std::os::unix::fs::PermissionsExt;

    let place = Place::new();
    let key = place.secret("key.pem", "not a key");
    set_permissions(&key, Permissions::from_mode(0o644)).unwrap();
    let pin = format!("sha256/{}", STANDARD.encode([7; 32]));
    let mut command = place.command();
    command
        .args(["--mtls-connect", "127.0.0.1:1", "--mtls-core-pin", &pin])
        .args(["--mtls-cert", "/dev/null", "--mtls-ca", "/dev/null"])
        .arg("--mtls-key")
        .arg(&key);
    let text = refused(&mut command);
    assert!(text.contains("others have access"), "{text}");
    set_permissions(&key, Permissions::from_mode(0o600)).unwrap();
    let text = refused(&mut command);
    assert!(
        text.contains("not valid PEM") && !text.contains("not a key"),
        "{text}"
    );
}

#[tokio::test]
async fn the_device_has_the_id_of_its_certificate_and_keeps_it() {
    for mode in ["simulator", "linux-readonly"] {
        let place = Place::new();
        let authority = Authority::new();
        let core = authority.issue(Leaf::core());
        let device = authority.issue(Leaf::routerd());
        let remote = Remote::with(&core, &device).await;
        let stored = || -> serde_json::Value {
            let record = fs::read_to_string(place.path("state/identity.json")).unwrap();
            serde_json::from_str(&record).unwrap()
        };
        let start = |device: &Issued| {
            let mut command = command(&place, &remote, device, &core.pin);
            command.args(["--mode", mode]);
            command
        };

        // Fresh, and again with what the first start has stored.
        for _ in 0..2 {
            let daemon = place.start(&mut start(&device));
            let peer = accepted(timeout(PATIENCE, remote.admit()).await.unwrap());
            let core = RawCore::on(peer.connection).await;
            let session = core.link.negotiated().unwrap();
            assert_eq!(session.agreement.device_id, uuid(0xd), "{mode}");
            assert_eq!(stored()["device_id"], uuid(0xd).as_str());
            daemon.stop();
        }

        // Nobody can connect to a device that says two different things.
        let id = uuid(0xe);
        let text = refused(start(&device).args(["--device-id", id.as_str()]));
        assert!(
            text.contains("not the ID in the device certificate"),
            "{text}"
        );
        let other = authority.issue(Leaf {
            uris: vec![routerd_uri(0xe)],
            ..Leaf::routerd()
        });
        let text = refused(&mut start(&other));
        assert!(text.contains("belongs to another device ID"), "{text}");
        let text = refused(&mut start(&authority.issue(Leaf::core())));
        assert!(text.contains("does not name one routerd"), "{text}");
        assert!(!text.contains("ready for Core"), "{text}");
        assert_eq!(stored()["device_id"], uuid(0xd).as_str());
    }
}

#[tokio::test]
async fn tls_that_cannot_work_leaves_the_state_as_it_is() {
    let place = Place::new();
    let authority = Authority::new();
    let core = authority.issue(Leaf::core());
    let mut device = authority.issue(Leaf::routerd());
    let remote = Remote::with(&core, &device).await;
    let daemon = place.start(&mut command(&place, &remote, &device, &core.pin));
    daemon.stop();
    let events = fs::read(place.path("state/events.json")).unwrap();

    // The key of another certificate.
    device.credentials.key = authority.issue(Leaf::routerd()).credentials.key;
    let text = refused(&mut command(&place, &remote, &device, &core.pin));
    assert!(text.contains("cannot be used"), "{text}");
    let kept = fs::read(place.path("state/events.json")).unwrap();
    assert_eq!(kept, events);

    // A first start that fails gives the device no ID and no key.
    let fresh = Place::new();
    refused(&mut command(&fresh, &remote, &device, &core.pin));
    for name in ["identity.json", "device-key"] {
        assert!(!fresh.path("state").join(name).exists(), "{name}");
    }
}

#[tokio::test]
async fn a_change_is_confirmed_after_the_daemon_has_dialled_again() {
    const APPROVER: &str = "operator";
    let place = Place::new();
    let authority = Authority::new();
    let (core, device) = (
        authority.issue(Leaf::core()),
        authority.issue(Leaf::routerd()),
    );
    let remote = Remote::with(&core, &device).await;
    place.enroll(APPROVER);
    let daemon = place.start(
        command(&place, &remote, &device, &core.pin)
            .args(["--grants", "observe,plan,change,decide"]),
    );
    let mut core = Core::remote(remote);
    // This returns when a second session shows the change.
    let pending = core.change(100, &linux_json(), 300).await;
    assert_eq!(pending.device_id, Some(uuid(0xd)));
    match core.confirm(&pending, APPROVER).await {
        Answer::Transaction(t) => assert_eq!(t.state, TransactionState::Confirmed),
        other => panic!("{other:?}"),
    }
    assert_eq!(core.outcome(100).await.state, TransactionState::Confirmed);
    drop(core);
    daemon.stop();
}
