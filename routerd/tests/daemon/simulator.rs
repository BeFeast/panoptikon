//! Whole changes on the simulated device, and what is left of them after a restart.

use routerd_core_client::manager::Answer;
use routerd_core_client::CoreEvent;
use routerd_protocol::common::Generation;
use routerd_protocol::results::ObservedState;
use routerd_protocol::transaction::{EndReason, TransactionState};
use routerd_protocol::ErrorCode;
use serde_json::{json, Value};

use crate::base::{document, generation, linux_json, variant};
use crate::core::{Core, RawCore};
use crate::daemon::{is_ordinary_user, Place};

const APPROVER: &str = "secret of the approver";

fn with_approver(place: &Place) -> std::process::Command {
    let mut command = place.simulator();
    command
        .arg("--simulator-approver-file")
        .arg(place.secret("approver", APPROVER));
    command
}

/// What the device runs, over a session of its own.
async fn assert_runs(place: &Place, doc: Option<&Value>, confirmed: Generation) {
    let mut core = RawCore::connect(&place.socket()).await;
    let revision = core.ask("status.get", json!({})).await.result.unwrap()["revision"].clone();
    assert_eq!(revision["confirmed_generation"], json!(confirmed));
    let state: ObservedState = core
        .ask("state.observe", json!({}))
        .await
        .into_result()
        .unwrap();
    let expected = doc.map(|doc| document(doc).resources).unwrap_or_default();
    assert_eq!(state.resources, expected);
}

#[tokio::test]
async fn a_confirmed_change_survives_a_restart() {
    if !is_ordinary_user("simulator::a_confirmed_change_survives_a_restart") {
        return;
    }
    let place = Place::new();
    let daemon = place.start(&mut with_approver(&place));
    let doc = linux_json();
    let mut core = Core::new(place.socket());
    let pending = core.change(100, &doc, 300).await;
    assert_eq!(
        pending.device.as_ref().unwrap().confirmed_generation,
        generation(0)
    );
    assert_eq!(pending.active_generation, Some(generation(1)));

    // A signature with another key is worth nothing.
    match core.confirm(&pending, "another secret").await {
        Answer::Refused(error) => assert_eq!(error.code, ErrorCode::ApprovalInvalid),
        other => panic!("{other:?}"),
    }
    match core.confirm(&pending, APPROVER).await {
        Answer::Transaction(t) => assert_eq!(t.state, TransactionState::Confirmed),
        other => panic!("{other:?}"),
    }
    assert_eq!(core.outcome(100).await.state, TransactionState::Confirmed);
    core.wait("event about the confirm", |core| {
        core.events.iter().find_map(|event| match event {
            CoreEvent::DeviceEvent(event) => {
                (event.kind == "tx.state" && event.data["state"] == "confirmed").then_some(())
            }
            _ => None,
        })
    })
    .await;
    drop(core);
    assert_runs(&place, Some(&doc), generation(1)).await;
    assert!(!daemon.log().contains(APPROVER));
    daemon.stop();

    let daemon = place.start(&mut with_approver(&place));
    assert_runs(&place, Some(&doc), generation(1)).await;
    // The next change starts from there and goes back to it.
    let mut core = Core::new(place.socket());
    core.change(101, &variant(1), 300).await;
    core.revert(101);
    assert_eq!(core.outcome(101).await.state, TransactionState::Reverted);
    drop(core);
    assert_runs(&place, Some(&doc), generation(1)).await;
    daemon.stop();
}

#[tokio::test]
async fn a_requested_rollback_restores_the_device() {
    if !is_ordinary_user("simulator::a_requested_rollback_restores_the_device") {
        return;
    }
    let place = Place::new();
    let daemon = place.start(&mut with_approver(&place));
    let mut core = Core::new(place.socket());
    core.change(100, &linux_json(), 300).await;
    core.revert(100);
    let ended = core.outcome(100).await;
    assert_eq!(ended.state, TransactionState::Reverted);
    assert_eq!(ended.reason, Some(EndReason::Requested));
    core.writable().await;
    drop(core);
    assert_runs(&place, None, generation(0)).await;
    daemon.stop();
}

#[tokio::test]
async fn an_unconfirmed_change_goes_back_at_the_deadline() {
    if !is_ordinary_user("simulator::an_unconfirmed_change_goes_back_at_the_deadline") {
        return;
    }
    let place = Place::new();
    // Without an approver there is nobody who could confirm.
    let daemon = place.start(&mut place.simulator());
    let mut core = Core::new(place.socket());
    // The shortest window that the device accepts.
    core.change(100, &linux_json(), 10).await;
    let ended = core.outcome(100).await;
    assert_eq!(ended.state, TransactionState::Reverted);
    assert_eq!(ended.reason, Some(EndReason::Deadline));
    drop(core);
    assert_runs(&place, None, generation(0)).await;
    daemon.stop();
}

#[tokio::test]
async fn a_crash_during_the_window_goes_back() {
    if !is_ordinary_user("simulator::a_crash_during_the_window_goes_back") {
        return;
    }
    let place = Place::new();
    let mut daemon = place.start(&mut with_approver(&place));
    let mut core = Core::new(place.socket());
    core.change(100, &linux_json(), 300).await;
    daemon.signal("KILL");
    assert!(!daemon.wait().success());
    assert!(place.socket().exists(), "nobody was there to remove it");

    let daemon = place.start(&mut with_approver(&place));
    let ended = core.outcome(100).await;
    assert_eq!(ended.state, TransactionState::Reverted);
    assert_eq!(ended.reason, Some(EndReason::Reboot));
    drop(core);
    assert_runs(&place, None, generation(0)).await;
    daemon.stop();
}
