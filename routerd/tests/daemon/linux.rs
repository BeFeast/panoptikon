//! The host that runs the tests, which is only read.

use routerd_core_client::snapshot::{BlockReason, Connection, WriteAccess};
use routerd_engine::engine::signed_text;
use routerd_engine::keys::plan_message;
use routerd_engine::PublicKey;
use routerd_protocol::capabilities::{Access, BackendKind, CapabilityReport};
use routerd_protocol::results::ObservedState;
use routerd_protocol::ErrorCode;
use serde_json::json;

use crate::base::uuid;
use crate::core::{stage_params, Core, RawCore};
use crate::daemon::{is_ordinary_user, Daemon, Place};

fn start(place: &Place, arguments: &[&str]) -> Daemon {
    place.start(
        place
            .local()
            .args(["--mode", "linux-readonly"])
            .args(arguments),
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
    let decide = json!({"transaction_id": uuid(100), "generation": 1, "actor": "operator"});
    let mut apply = decide.clone();
    apply["plan_digest"] = json!("3".repeat(64));
    apply["confirm_window_seconds"] = json!(300);
    let mut confirm = decide.clone();
    confirm["confirm_challenge"] = json!("4".repeat(32));
    confirm["evidence"] = json!([{"type": "local"}]);
    let stage = stage_params(uuid(100), &before["revision"]);
    let action = json!({
        "action_id": uuid(0x40),
        "actor": "operator",
        "action": {"type": "service_restart", "service": "dns"},
    });
    let pin = json!({"next_pin": format!("sha256/{}=", "A".repeat(43))});
    for (op, params) in [
        ("tx.stage", stage),
        ("tx.apply", apply),
        ("tx.confirm", confirm),
        ("tx.revert", decide),
        ("action.run", action),
        ("identity.core_pin", pin),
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
async fn a_plan_has_the_signature_of_the_device() {
    if !is_ordinary_user("linux::a_plan_has_the_signature_of_the_device") {
        return;
    }
    let place = Place::new();
    let state = place.path("state");
    let daemon = start(&place, &["--state-dir", state.to_str().unwrap()]);
    let plan = RawCore::connect(&place.socket()).await.plan().await;
    let shown = place.ctl(&["device-key"]).output().unwrap().stdout;
    let shown = String::from_utf8(shown).unwrap();
    let (_, key) = shown.trim().rsplit_once(' ').unwrap();
    let key = PublicKey::try_from(key.to_owned()).unwrap();
    let message = plan_message(&signed_text(&plan).unwrap());
    key.verify(&message, &plan.device_signature.signature)
        .unwrap();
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
