//! The daemon dials Core over mutual TLS on the loopback interface.

use std::process::Command;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use routerd_protocol::capabilities::CapabilityReport;
use routerd_protocol::common::SpkiPin;
use routerd_transport::{Admission, CoreLink};
use serde_json::json;
use tokio::time::timeout;

use crate::core::RawCore;
use crate::daemon::Place;
use crate::setup::{accepted, core_config, Authority, Issued, Leaf, Remote};

const PATIENCE: Duration = Duration::from_secs(30);

fn pem(label: &str, der: &[u8]) -> String {
    let text = STANDARD.encode(der);
    format!("-----BEGIN {label}-----\n{text}\n-----END {label}-----\n")
}

fn command(place: &Place, remote: &Remote, device: &Issued, pin: &SpkiPin) -> Command {
    let credentials = &device.credentials;
    let mut command = place.command();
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
    let text = crate::daemon::refused(&mut command);
    assert!(text.contains("others have access"), "{text}");
    set_permissions(&key, Permissions::from_mode(0o600)).unwrap();
    let text = crate::daemon::refused(&mut command);
    assert!(
        text.contains("not valid PEM") && !text.contains("not a key"),
        "{text}"
    );
}
