//! The host that runs the tests, which is only read.

use routerd_core_client::snapshot::{BlockReason, Connection, WriteAccess};
use routerd_engine::canonical::digest;
use routerd_protocol::capabilities::{Access, BackendKind, CapabilityReport};
use routerd_protocol::results::ObservedState;
use routerd_protocol::ErrorCode;
use serde_json::json;

use crate::base::{document, linux_json, uuid};
use crate::core::{Core, RawCore};
use crate::daemon::{is_ordinary_user, Daemon, Place};

fn start(place: &Place, grants: &[&str]) -> Daemon {
    place.start(
        place
            .local()
            .args(["--mode", "linux-readonly"])
            .args(grants),
    )
}

#[tokio::test]
async fn the_host_is_read_and_every_change_is_unsupported() {
    if !is_ordinary_user("linux::the_host_is_read_and_every_change_is_unsupported") {
        return;
    }
    let place = Place::new();
    let daemon = start(&place, &[]);
    let mut core = RawCore::connect(&place.socket()).await;
    let session = core.link.negotiated().unwrap();
    assert_eq!(session.agreement.device_id, uuid(0xd));

    let report: CapabilityReport = core
        .ask("capabilities.get", json!({}))
        .await
        .into_result()
        .unwrap();
    assert_eq!(report.backend.family, BackendKind::NativeLinux);
    assert!(report.resources.iter().all(|r| r.access != Access::Write));
    assert!(report.recovery.revert_survives.is_empty());
    assert!(!report.operations.iter().any(|op| op.starts_with("tx.")));
    core.ask("state.observe", json!({}))
        .await
        .into_result::<ObservedState>()
        .unwrap();

    let before = core.ask("status.get", json!({})).await.result.unwrap();
    let state = document(&linux_json());
    let decide = json!({"transaction_id": uuid(100), "generation": 1, "actor": "operator"});
    let mut apply = decide.clone();
    apply["plan_digest"] = json!("3".repeat(64));
    apply["confirm_window_seconds"] = json!(300);
    let mut confirm = decide.clone();
    confirm["confirm_challenge"] = json!("4".repeat(32));
    confirm["evidence"] = json!([{"type": "local"}]);
    let stage = json!({
        "transaction_id": uuid(100),
        "expected": before["revision"],
        "desired": {"state": state, "digest": digest(&state).unwrap()},
        "actor": "operator",
    });
    for (op, params) in [
        ("tx.stage", stage),
        ("tx.apply", apply),
        ("tx.confirm", confirm),
        ("tx.revert", decide),
    ] {
        let error = core.ask(op, params).await.error.unwrap();
        assert_eq!(error.code, ErrorCode::OperationUnsupported, "{op}");
        assert!(error.message.contains("read-only"), "{op}: {error}");
    }
    // The session goes on, and nothing was allocated.
    let after = core.ask("status.get", json!({})).await.result.unwrap();
    assert_eq!(after["revision"], before["revision"]);
    assert_eq!(
        after.get("open_transaction"),
        before.get("open_transaction")
    );
    drop(core);
    daemon.stop();
}

#[tokio::test]
async fn core_shows_the_host_as_online_and_read_only() {
    if !is_ordinary_user("linux::core_shows_the_host_as_online_and_read_only") {
        return;
    }
    let place = Place::new();
    let daemon = start(&place, &[]);
    let mut core = Core::new(place.socket());
    let shown = core
        .wait("session", |core| {
            Some(core.snapshot()).filter(|s| s.connection == Connection::Online)
        })
        .await;
    assert_eq!(shown.writes, WriteAccess::Blocked(BlockReason::ReadOnly));
    drop(core);
    daemon.stop();
}
