//! Whole changes on the simulated device, and what is left of them after a restart.

use std::time::{Duration, Instant};

use routerd_core_client::manager::Answer;
use routerd_core_client::CoreEvent;
use routerd_engine::engine::signed_text;
use routerd_engine::keys::plan_message;
use routerd_engine::PublicKey;
use routerd_protocol::common::{Actor, Challenge, Generation, Text};
use routerd_protocol::handshake::CloseCode;
use routerd_protocol::results::ObservedState;
use routerd_protocol::transaction::{
    ApprovalPurpose, ApprovalScheme, ApprovalStatement, ConfigApply, ConfigConfirm,
    ConfirmEvidence, ConfirmWindowSeconds, EndReason, EvidenceType, TransactionState,
};
use routerd_protocol::ErrorCode;
use serde_json::{json, Value};
use tokio::time::sleep;

use crate::base::{approver, document, generation, linux_json, uuid, variant};
use crate::core::{confirm_statement, Core, RawCore};
use crate::daemon::{is_ordinary_user, refused, Place};
use crate::process::{code, end};

const APPROVER: &str = "operator";

/// The simulated device with an approver.
fn place() -> Place {
    let place = Place::new();
    place.enroll(APPROVER);
    place
}

fn refusal(answer: Answer) -> ErrorCode {
    match answer {
        Answer::Refused(error) => error.code,
        other => panic!("{other:?}"),
    }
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
    let place = place();
    let daemon = place.start(&mut place.simulator());
    let doc = linux_json();
    let mut core = Core::new(place.socket());
    let pending = core.change(100, &doc, 300).await;
    assert_eq!(
        pending.device.as_ref().unwrap().confirmed_generation,
        generation(0)
    );
    assert_eq!(pending.active_generation, Some(generation(1)));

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
    let secret = std::fs::read_to_string(place.path("state/device-key")).unwrap();
    assert!(!daemon.log().contains(secret.trim()));
    daemon.stop();

    let daemon = place.start(&mut place.simulator());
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

/// P-31. Core has every byte that the device sends, and any key but the enrolled one.
#[tokio::test]
async fn only_the_enrolled_key_over_this_very_change_confirms_it() {
    if !is_ordinary_user("simulator::only_the_enrolled_key_over_this_very_change_confirms_it") {
        return;
    }
    let place = place();
    let approvers = || std::fs::read(place.path("state/approvers.json")).unwrap();
    let before = approvers();
    let daemon = place.start(&mut place.simulator());
    let mut core = Core::new(place.socket());
    let pending = core.change(100, &linux_json(), 300).await;

    let good = confirm_statement(&pending);
    type Edit = fn(&mut ApprovalStatement);
    let edits: [Edit; 8] = [
        |s| s.purpose = ApprovalPurpose::Apply,
        |s| s.device_id = uuid(0xdd),
        |s| s.boot_id = uuid(0xbb),
        |s| s.store_epoch = uuid(0xee),
        |s| s.transaction_id = uuid(101),
        |s| s.document_digest = s.plan_digest.clone(),
        |s| s.plan_digest = s.document_digest.clone(),
        |s| s.challenge = Challenge::new("0".repeat(32)).unwrap(),
    ];
    let mut forged: Vec<_> = edits
        .into_iter()
        .map(|edit| {
            let mut other = good.clone();
            edit(&mut other);
            approver(APPROVER).approve(&other).unwrap()
        })
        .collect();
    let mut stranger = approver("somebody else").approve(&good).unwrap();
    forged.push(stranger.clone());
    stranger.key_id = approver(APPROVER).public().key_id().clone();
    forged.push(stranger);
    let mut passkey = approver(APPROVER).approve(&good).unwrap();
    passkey.scheme = ApprovalScheme::Webauthn;
    passkey.authenticator_data = Some(Text::new("x").unwrap());
    passkey.client_data = Some(Text::new("x").unwrap());
    forged.push(passkey);
    for approval in forged {
        let answer = core.confirm_with(&pending, approval.clone()).await;
        assert_eq!(refusal(answer), ErrorCode::ApprovalInvalid, "{approval:?}");
    }

    match core.confirm(&pending, APPROVER).await {
        Answer::Transaction(t) => assert_eq!(t.state, TransactionState::Confirmed),
        other => panic!("{other:?}"),
    }
    drop(core);
    let mut core = RawCore::connect(&place.socket()).await;
    let key = approver("somebody else").public().to_string();
    let enroll = core.ask("approver.enroll", json!({"public_key": key}));
    assert!(enroll.await.error.is_some());
    drop(core);
    daemon.stop();
    assert_eq!(approvers(), before);
}

#[tokio::test]
async fn the_keys_of_a_device_change_only_on_the_device() {
    if !is_ordinary_user("simulator::the_keys_of_a_device_change_only_on_the_device") {
        return;
    }
    let place = place();
    let printed = |arguments: &[&str]| {
        let output = place.ctl(arguments).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    assert!(refused(&mut place.ctl(&["device-key"])).contains("first start"));
    let daemon = place.start(&mut place.simulator());

    // A signer keeps this key and checks every plan with it.
    let shown = printed(&["device-key"]);
    let (id, key) = shown.trim().split_once(' ').unwrap();
    let key = PublicKey::try_from(key.to_owned()).unwrap();
    assert_eq!(key.key_id().as_str(), id);
    let plan = RawCore::connect(&place.socket()).await.plan().await;
    assert_eq!(plan.device_signature.key_id.as_str(), id);
    let message = plan_message(&signed_text(&plan).unwrap());
    key.verify(&message, &plan.device_signature.signature)
        .unwrap();

    // A running daemon has the list in memory.
    let own = approver(APPROVER).public().clone();
    let other = approver("somebody else").public().to_string();
    let enroll = ["approver", "enroll", "--public-key", &other];
    let remove = ["approver", "remove", "--key-id", own.key_id().as_str()];
    for change in [&enroll, &remove] {
        assert!(refused(&mut place.ctl(change)).contains("another process uses"));
    }
    let line = format!("{} {own}\n", own.key_id());
    assert_eq!(printed(&["approver", "list"]), line);
    daemon.stop();

    assert!(printed(&remove).contains("No approver key is enrolled"));
    assert!(refused(&mut place.ctl(&remove)).contains("no approver has the key"));
    assert!(printed(&["approver", "list"]).contains("No approver key is enrolled"));
    let daemon = place.start(&mut place.simulator());
    assert_eq!(printed(&["device-key"]), shown);
    let mut core = Core::new(place.socket());
    let pending = core.change(100, &linux_json(), 300).await;
    let answer = core.confirm(&pending, APPROVER).await;
    assert_eq!(refusal(answer), ErrorCode::ApprovalInvalid);
    drop(core);
    daemon.stop();

    std::fs::remove_dir_all(place.path("state")).unwrap();
    assert!(refused(&mut place.ctl(&enroll)).contains("cannot use the state directory"));
    assert!(!place.path("state").exists());
}

/// P-31. The daemon with its guard inside boots the device with every start.
#[tokio::test]
async fn a_restart_keeps_the_count_of_unconfirmed_changes() {
    if !is_ordinary_user("simulator::a_restart_keeps_the_count_of_unconfirmed_changes") {
        return;
    }
    let place = place();
    let mut daemon = place.start(&mut place.simulator());
    let mut core = Core::new(place.socket());
    for id in [100, 101] {
        core.change(id, &linux_json(), 300).await;
        core.revert(id);
        assert_eq!(core.outcome(id).await.state, TransactionState::Reverted);
    }
    core.change(102, &linux_json(), 300).await;
    daemon.signal("KILL");
    assert!(!daemon.wait().success());
    drop(core);

    let daemon = place.start(&mut place.simulator());
    let mut core = RawCore::connect(&place.socket()).await;
    let status = core.ask("status.get", json!({})).await.result.unwrap();
    assert_eq!(status["write_block"], "unconfirmed_budget", "{status:?}");
    core.stage(uuid(103)).await;
    let staged = core.transaction(uuid(103)).await;
    let statement = core.statement(&staged).await;
    let mut confirm = statement.clone();
    confirm.purpose = ApprovalPurpose::Confirm;
    let apply = |approval| {
        let params = ConfigApply {
            transaction_id: staged.transaction_id.clone(),
            generation: staged.generation,
            plan_digest: staged.plan_digest.clone().unwrap(),
            confirm_window_seconds: ConfirmWindowSeconds::new(300).unwrap(),
            actor: Actor::new("operator@example.test").unwrap(),
            approval,
        };
        serde_json::to_value(params).unwrap()
    };
    let owner = approver(APPROVER);
    for (approval, code) in [
        (None, ErrorCode::UnconfirmedBudget),
        (
            Some(approver("somebody else").approve(&statement).unwrap()),
            ErrorCode::ApprovalInvalid,
        ),
        (
            Some(owner.approve(&confirm).unwrap()),
            ErrorCode::ApprovalInvalid,
        ),
    ] {
        let error = core.ask("tx.apply", apply(approval)).await.error.unwrap();
        assert_eq!(error.code, code);
    }
    let signed = apply(Some(owner.approve(&statement).unwrap()));
    let applied = core.ask("tx.apply", signed).await;
    assert!(applied.error.is_none(), "{:?}", applied.error);
    // The device closes every session that is open when the apply is done.
    assert_eq!(code(end(core.link).await), CloseCode::PostApply);

    // The approval of the apply was no confirm.
    // Only a session that is opened after the apply sees the challenge.
    let start = Instant::now();
    let (mut core, applied) = loop {
        let mut core = RawCore::connect(&place.socket()).await;
        let applied = core.transaction(uuid(103)).await;
        if applied.confirm_challenge.is_some() {
            break (core, applied);
        }
        assert!(start.elapsed() < Duration::from_secs(30), "{applied:?}");
        sleep(Duration::from_millis(5)).await;
    };
    let status = core.ask("status.get", json!({})).await.result.unwrap();
    assert_eq!(status["write_block"], "unconfirmed_budget", "{status:?}");
    let statement = core.statement(&applied).await;
    let confirm = ConfigConfirm {
        transaction_id: applied.transaction_id,
        generation: applied.generation,
        confirm_challenge: statement.challenge.clone(),
        evidence: vec![ConfirmEvidence {
            kind: EvidenceType::OperatorSigned,
            policy_id: None,
            approval: Some(owner.approve(&statement).unwrap()),
            path: None,
        }],
        actor: applied.actor,
    };
    let confirm = serde_json::to_value(confirm).unwrap();
    let confirmed = core.ask("tx.confirm", confirm).await;
    assert!(confirmed.error.is_none(), "{:?}", confirmed.error);
    let status = core.ask("status.get", json!({})).await.result.unwrap();
    assert!(status["write_block"].is_null(), "{status:?}");
    drop(core);
    daemon.stop();
}

#[tokio::test]
async fn a_requested_rollback_restores_the_device() {
    if !is_ordinary_user("simulator::a_requested_rollback_restores_the_device") {
        return;
    }
    let place = place();
    let daemon = place.start(&mut place.simulator());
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
    // Without an approver there is nobody who could confirm.
    let place = Place::new();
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
    let place = place();
    let mut daemon = place.start(&mut place.simulator());
    let mut core = Core::new(place.socket());
    core.change(100, &linux_json(), 300).await;
    daemon.signal("KILL");
    assert!(!daemon.wait().success());
    assert!(place.socket().exists(), "nobody was there to remove it");

    let daemon = place.start(&mut place.simulator());
    let ended = core.outcome(100).await;
    assert_eq!(ended.state, TransactionState::Reverted);
    assert_eq!(ended.reason, Some(EndReason::Reboot));
    drop(core);
    assert_runs(&place, None, generation(0)).await;
    daemon.stop();
}
