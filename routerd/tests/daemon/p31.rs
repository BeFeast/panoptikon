//! P-31 against the daemon: a Core that asks for everything and can prove nothing. The same
//! assertions run over the Unix socket and over mutual TLS.
//!
//! Core and the daemon are processes of one user here. So this shows what the protocol gives
//! away, and not that the operating system keeps Core away from the state directory. That
//! needs an account for each of them.

use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use routerd_core_client::manager::Answer;
use routerd_engine::engine::signed_text;
use routerd_engine::keys::plan_message;
use routerd_engine::PublicKey;
use routerd_protocol::common::{Actor, Challenge, SpkiPin, Text};
use routerd_protocol::handshake::CloseCode;
use routerd_protocol::transaction::{
    ApprovalPurpose, ApprovalScheme, ApprovalStatement, ConfigApply, ConfigConfirm,
    ConfirmEvidence, ConfirmWindowSeconds, EvidenceType, TransactionState,
};
use routerd_protocol::ErrorCode;
use serde_json::json;
use tokio::time::{sleep, timeout};

use crate::base::{approver, linux_json, uuid};
use crate::core::{confirm_statement, Core, RawCore};
use crate::daemon::{is_ordinary_user, Place};
use crate::process::{code, end};
use crate::remote;
use crate::setup::{accepted, Authority, Issued, Leaf, Remote};
use crate::simulator::{refusal, APPROVER};

const PATIENCE: Duration = Duration::from_secs(30);

struct Tls {
    remote: Arc<Remote>,
    device: Issued,
    pin: SpkiPin,
}

/// A simulated device with an approver, and the way between it and Core.
struct Site {
    place: Place,
    /// `None` is the Unix socket.
    tls: Option<Tls>,
}

impl Site {
    fn local() -> Self {
        let place = Place::new();
        place.enroll(APPROVER);
        Self { place, tls: None }
    }

    async fn remote() -> Self {
        let authority = Authority::new();
        let (core, device) = (
            authority.issue(Leaf::core()),
            authority.issue(Leaf::routerd()),
        );
        let remote = Arc::new(Remote::with(&core, &device).await);
        let pin = core.pin;
        Self {
            tls: Some(Tls {
                remote,
                device,
                pin,
            }),
            ..Self::local()
        }
    }

    fn command(&self) -> Command {
        let Some(tls) = &self.tls else {
            return self.place.simulator();
        };
        let mut command = remote::command(&self.place, &tls.remote, &tls.device, &tls.pin);
        command.args(["--grants", "observe,plan,change,decide,action,identity"]);
        command
    }

    fn core(&self) -> Core {
        match &self.tls {
            None => Core::new(self.place.socket()),
            Some(tls) => Core::remote(Arc::clone(&tls.remote)),
        }
    }

    /// A new session. The one before it has to be gone, because a device dials once.
    async fn raw(&self) -> RawCore {
        let Some(tls) = &self.tls else {
            return RawCore::connect(&self.place.socket()).await;
        };
        let admission = timeout(PATIENCE, tls.remote.admit()).await;
        RawCore::on(accepted(admission.expect("the device does not dial")).connection).await
    }
}

async fn only_the_enrolled_key_over_this_very_change_confirms_it(site: Site) {
    let place = &site.place;
    let approvers = || std::fs::read(place.path("state/approvers.json")).unwrap();
    let before = approvers();
    let daemon = place.start(&mut site.command());

    let mut core = site.raw().await;
    // A signer keeps this key and checks every plan with it.
    let shown = place.ctl(&["device-key"]).output().unwrap().stdout;
    let shown = String::from_utf8(shown).unwrap();
    let (id, key) = shown.trim().split_once(' ').unwrap();
    let key = PublicKey::try_from(key.to_owned()).unwrap();
    let plan = core.plan().await;
    let signed = &plan.device_signature;
    assert_eq!(signed.key_id.as_str(), id);
    let message = plan_message(&signed_text(&plan).unwrap());
    key.verify(&message, &signed.signature).unwrap();
    // There is no request for a key.
    let other = approver("somebody else").public().to_string();
    for op in ["approver.enroll", "approver.remove", "new-device-key"] {
        let answer = core.ask(op, json!({"public_key": other})).await;
        assert!(answer.error.is_some(), "{op}");
    }
    drop(core);

    let mut core = site.core();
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
    assert_eq!(core.outcome(100).await.state, TransactionState::Confirmed);
    drop(core);
    daemon.stop();
    assert_eq!(approvers(), before);
}

/// The daemon with its guard inside boots the device with every start.
async fn a_restart_keeps_the_count_of_unconfirmed_changes(site: Site) {
    let place = &site.place;
    let mut daemon = place.start(&mut site.command());
    let mut core = site.core();
    for id in [100, 101] {
        core.change(id, &linux_json(), 300).await;
        core.revert(id);
        assert_eq!(core.outcome(id).await.state, TransactionState::Reverted);
    }
    core.change(102, &linux_json(), 300).await;
    daemon.signal("KILL");
    assert!(!daemon.wait().success());
    drop(core);

    let daemon = place.start(&mut site.command());
    let mut core = site.raw().await;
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
        let mut core = site.raw().await;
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
async fn only_the_enrolled_key_confirms_over_the_socket() {
    if is_ordinary_user("p31::only_the_enrolled_key_confirms_over_the_socket") {
        only_the_enrolled_key_over_this_very_change_confirms_it(Site::local()).await;
    }
}

#[tokio::test]
async fn only_the_enrolled_key_confirms_over_tls() {
    only_the_enrolled_key_over_this_very_change_confirms_it(Site::remote().await).await;
}

#[tokio::test]
async fn a_restart_keeps_the_count_over_the_socket() {
    if is_ordinary_user("p31::a_restart_keeps_the_count_over_the_socket") {
        a_restart_keeps_the_count_of_unconfirmed_changes(Site::local()).await;
    }
}

#[tokio::test]
async fn a_restart_keeps_the_count_over_tls() {
    a_restart_keeps_the_count_of_unconfirmed_changes(Site::remote().await).await;
}
