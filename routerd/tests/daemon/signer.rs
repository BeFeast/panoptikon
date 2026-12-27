//! `panoptikon-signer` as a program, and the way of an approval through Core to the daemon. The
//! test keys have no part in what is signed here.

use std::fs::{self, File, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use routerd_engine::canonical::digest;
use routerd_engine::PublicKey;
use routerd_protocol::common::{Actor, Challenge};
use routerd_protocol::frame::Response;
use routerd_protocol::handshake::CloseCode;
use routerd_protocol::transaction::{
    Approval, ApprovalStatement, ConfigApply, ConfigConfirm, ConfirmEvidence, ConfirmWindowSeconds,
    EvidenceType, PlanReport, TransactionState, TransactionStatus,
};
use routerd_protocol::ErrorCode;
use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};
use serde_json::{json, Value};
use tokio::time::sleep;

use crate::base::{approver, document, linux_json, uuid};
use crate::core::{confirm_statement, stage_params, RawCore};
use crate::daemon::{is_ordinary_user, refused, signer_binary, Place};
use crate::process::{code, end};
use crate::simulator::APPROVER;
use crate::site::Site;

/// The device ID of the tests.
const DEVICE: u64 = 0xd;

fn signer(place: &Place, arguments: &[&str]) -> Command {
    let mut command = Command::new(signer_binary());
    command
        .arg("--dir")
        .arg(place.path("signer"))
        .args(arguments)
        .stdin(Stdio::null());
    command
}

fn done(command: &mut Command) -> Output {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    output
}

/// The ID and the public key that a command prints.
fn key(command: &mut Command) -> (String, String) {
    let text = String::from_utf8(done(command).stdout).unwrap();
    let (id, key) = text.trim_end().split_once(' ').unwrap();
    (id.to_owned(), key.to_owned())
}

fn pin(place: &Place, id: u64, key: &str) -> Command {
    let id = uuid(id);
    signer(
        place,
        &[
            "device",
            "enroll",
            "--device-id",
            id.as_str(),
            "--public-key",
            key,
        ],
    )
}

/// What Core gives to the operator.
fn request(place: &Place, plan: &PlanReport, statement: &ApprovalStatement) -> PathBuf {
    let request = json!({
        "format": "panoptikon-signer/request/v1",
        "plan": plan,
        "statement": statement,
    });
    place.secret("request.json", &request.to_string())
}

/// Sign the request in the place, as a script does.
fn sign(place: &Place) -> Approval {
    let mut command = signer(place, &["sign", "--yes", "--request"]);
    let output = done(command.arg(place.path("request.json")));
    let shown = String::from_utf8(output.stderr).unwrap();
    assert!(shown.contains("Plan with a valid signature"), "{shown}");
    assert!(shown.contains("Signed without a question"), "{shown}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn actor() -> Actor {
    Actor::new("operator@example.test").unwrap()
}

fn apply(staged: &TransactionStatus, approval: Option<Approval>) -> Value {
    let params = ConfigApply {
        transaction_id: staged.transaction_id.clone(),
        generation: staged.generation,
        plan_digest: staged.plan_digest.clone().unwrap(),
        confirm_window_seconds: ConfirmWindowSeconds::new(300).unwrap(),
        actor: actor(),
        approval,
    };
    serde_json::to_value(params).unwrap()
}

fn confirm(statement: &ApprovalStatement, approval: Approval) -> Value {
    let params = ConfigConfirm {
        transaction_id: statement.transaction_id.clone(),
        generation: statement.generation,
        confirm_challenge: statement.challenge.clone(),
        evidence: vec![ConfirmEvidence {
            kind: EvidenceType::OperatorSigned,
            policy_id: None,
            approval: Some(approval),
            path: None,
        }],
        actor: actor(),
    };
    serde_json::to_value(params).unwrap()
}

async fn write_block(core: &mut RawCore) -> Value {
    let status = core.ask("status.get", json!({})).await.result.unwrap();
    status["write_block"].clone()
}

/// Make the keys of a signer and of a device known to each other. The device has no other
/// approver then.
fn introduce(place: &Place) {
    let made = key(&mut signer(place, &["init"]));
    assert_eq!(key(&mut signer(place, &["public-key"])), made);
    let (operator_id, operator) = made;
    let known = approver(APPROVER).public().key_id().clone();
    done(&mut place.ctl(&["approver", "remove", "--key-id", known.as_str()]));
    let enrolled = done(&mut place.ctl(&["approver", "enroll", "--public-key", &operator]));
    let text = String::from_utf8(enrolled.stdout).unwrap();
    assert!(text.contains(&operator_id), "{text}");
}

/// Pin the key of a device that was started before.
fn pin_device(place: &Place) {
    let shown = String::from_utf8(done(&mut place.ctl(&["device-key"])).stdout).unwrap();
    // With nothing from anywhere else.
    let [device_id, key_id, key] = shown.trim_end().split(' ').collect::<Vec<_>>()[..] else {
        panic!("{shown}");
    };
    let enroll = [
        "device",
        "enroll",
        "--device-id",
        device_id,
        "--public-key",
        key,
    ];
    let pinned = done(&mut signer(place, &enroll));
    let text = String::from_utf8(pinned.stdout).unwrap();
    assert!(text.contains(key_id), "{text}");
    let list = done(&mut signer(place, &["device", "list"]));
    assert_eq!(String::from_utf8(list.stdout).unwrap(), shown);
}

async fn a_device_accepts_what_the_signer_has_signed(site: Site) {
    let place = &site.place;
    introduce(place);
    let daemon = place.start(&mut site.command());
    pin_device(place);

    // Changes that nobody approves use up what Core may do alone.
    let mut core = site.core();
    for id in [100, 101, 102] {
        core.change(id, &linux_json(), 300).await;
        core.revert(id);
        assert_eq!(core.outcome(id).await.state, TransactionState::Reverted);
    }
    drop(core);

    let mut core = site.raw().await;
    assert_eq!(write_block(&mut core).await, "unconfirmed_budget");
    let plan = core.plan().await;
    core.stage(uuid(103)).await;
    let staged = core.transaction(uuid(103)).await;
    let error = core.ask("tx.apply", apply(&staged, None)).await.error;
    assert_eq!(error.unwrap().code, ErrorCode::UnconfirmedBudget);

    let statement = core.statement(&staged).await;
    request(place, &plan, &statement);
    let approval = sign(place);
    // Another challenge is a statement that only the device can tell from the right one.
    let mut stale = statement.clone();
    stale.challenge = Challenge::new("0".repeat(32)).unwrap();
    request(place, &plan, &stale);
    let answer = core
        .ask("tx.apply", apply(&staged, Some(sign(place))))
        .await;
    assert_eq!(answer.error.unwrap().code, ErrorCode::ApprovalInvalid);
    let answer = core
        .ask("tx.apply", apply(&staged, Some(approval.clone())))
        .await;
    assert!(answer.error.is_none(), "{:?}", answer.error);
    // The device closes every session that is open when the apply is done.
    assert_eq!(code(end(core.link).await), CloseCode::PostApply);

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
    let statement = core.statement(&applied).await;
    // The approval of the apply is no confirm.
    let answer = core.ask("tx.confirm", confirm(&statement, approval)).await;
    assert_eq!(answer.error.unwrap().code, ErrorCode::ApprovalInvalid);
    // It is still the plan from before the stage.
    request(place, &plan, &statement);
    let answer = core
        .ask("tx.confirm", confirm(&statement, sign(place)))
        .await;
    assert!(answer.error.is_none(), "{:?}", answer.error);
    let confirmed = core.transaction(uuid(103)).await;
    assert_eq!(confirmed.state, TransactionState::Confirmed);
    assert!(write_block(&mut core).await.is_null());
    drop(core);
    daemon.stop();
}

#[tokio::test]
async fn a_device_accepts_what_the_signer_has_signed_over_the_socket() {
    if is_ordinary_user("signer::a_device_accepts_what_the_signer_has_signed_over_the_socket") {
        a_device_accepts_what_the_signer_has_signed(Site::local()).await;
    }
}

#[tokio::test]
async fn a_device_accepts_what_the_signer_has_signed_over_tls() {
    a_device_accepts_what_the_signer_has_signed(Site::remote().await).await;
}

/// Ask for the plan of a document as Core does.
async fn plan(core: &mut RawCore, doc: &Value) -> Response {
    let status = core.ask("status.get", json!({})).await.result.unwrap();
    let state = document(doc);
    let desired = json!({"state": state, "digest": digest(&state).unwrap()});
    let params = json!({"expected": status["revision"], "desired": desired});
    core.ask("config.plan", params).await
}

/// Core applies the harmful part of a document without an approval, asks for a plan of all of it,
/// and takes the harmful part back. That plan would show the harmless rest only.
async fn core_cannot_hide_a_part_of_a_change(site: Site) {
    let place = &site.place;
    done(&mut signer(place, &["init"]));
    let daemon = place.start(&mut site.command());
    pin_device(place);
    let mut core = site.core();
    let base = core.change(100, &linux_json(), 300).await;
    core.confirm(&base, APPROVER).await;
    assert_eq!(core.outcome(100).await.state, TransactionState::Confirmed);

    let mut hidden = linux_json();
    hidden["resources"]["firewall.filter"]["rules"][1]["description"] = json!("hidden");
    let mut all = hidden.clone();
    let hosts = &mut all["resources"]["dns.resolver"]["host_overrides"];
    let host = json!({"name": "printer.example.test", "addresses": ["192.0.2.30"]});
    hosts.as_array_mut().unwrap().push(host);

    core.change(101, &hidden, 300).await;
    drop(core);
    let mut core = site.raw().await;
    let error = plan(&mut core, &all).await.error.unwrap();
    assert_eq!(error.code, ErrorCode::TransactionOpen);
    let open = core.transaction(uuid(101)).await;
    let revert = json!({"transaction_id": open.transaction_id, "generation": open.generation,
        "actor": actor()});
    let reverting = core.ask("tx.revert", revert).await;
    assert!(reverting.error.is_none(), "{:?}", reverting.error);
    let start = Instant::now();
    while core.transaction(uuid(101)).await.state != TransactionState::Reverted {
        assert!(start.elapsed() < Duration::from_secs(30));
        sleep(Duration::from_millis(5)).await;
    }
    let report: PlanReport = plan(&mut core, &all).await.into_result().unwrap();
    drop(core);
    let mut core = site.core();
    let pending = core.change(102, &all, 300).await;
    let file = request(place, &report, &confirm_statement(&pending));
    let output = done(signer(place, &["inspect", "--request"]).arg(&file));
    let shown = String::from_utf8(output.stdout).unwrap();
    for part in ["firewall.filter", "dns.resolver", "HIGH"] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
    drop(core);
    daemon.stop();
}

#[tokio::test]
async fn core_cannot_hide_a_part_of_a_change_over_the_socket() {
    if is_ordinary_user("signer::core_cannot_hide_a_part_of_a_change_over_the_socket") {
        core_cannot_hide_a_part_of_a_change(Site::local()).await;
    }
}

#[tokio::test]
async fn core_cannot_hide_a_part_of_a_change_over_tls() {
    core_cannot_hide_a_part_of_a_change(Site::remote().await).await;
}

/// The summary with its broken lines in one piece.
fn inspect(place: &Place, request: &PathBuf) -> String {
    let output = done(signer(place, &["inspect", "--request"]).arg(request));
    let shown = String::from_utf8(output.stdout).unwrap();
    let is_plain = |c: char| c == '\n' || (' '..='~').contains(&c);
    assert!(shown.chars().all(is_plain), "{shown:?}");
    shown.replace("\n  : ", "")
}

/// The operator wants other values in two fields, and Core puts its own ones there. Resources,
/// fields, risk and effects are the same.
async fn core_cannot_hide_a_value(site: Site) {
    const LABEL: &str = "x\u{9b}2J\u{202e}\" -> \"y\\";
    const SECRET: &str = "sentinel-that-must-not-leave";
    let place = &site.place;
    let secrets = place.path("state/secrets");
    fs::DirBuilder::new().mode(0o700).create(secrets).unwrap();
    for slot in ["pppoe-user", "pppoe-password"] {
        place.secret(&format!("state/secrets/{slot}"), SECRET);
    }
    done(&mut signer(place, &["init"]));
    let daemon = place.start(&mut site.command());
    pin_device(place);

    // Every value of a first configuration, and of a secret only the name of its slot.
    let mut core = site.raw().await;
    let first = core.plan().await;
    assert!(!json!(first).to_string().contains(SECRET));
    let first = first.state_diff.unwrap();
    for line in [
        "+ wan.pppoe.password: <secret in slot pppoe-password>",
        "+ wan.pppoe.username: <secret in slot pppoe-user>",
        "+ firewall.nat.port_forwards[8d6a3f0c-1c1d-4c55-8a5b-7e0f1a2b3c4d].target: \"192.0.2.20\"",
    ] {
        assert!(first.as_str().lines().any(|shown| shown == line), "{line}");
    }
    drop(core);
    let mut core = site.core();
    let base = core.change(100, &linux_json(), 300).await;
    core.confirm(&base, APPROVER).await;
    assert_eq!(core.outcome(100).await.state, TransactionState::Confirmed);
    drop(core);

    let with = |action: &str, address: &str| {
        let mut doc = linux_json();
        let resources = &mut doc["resources"];
        resources["firewall.filter"]["rules"][1]["action"] = json!(action);
        resources["firewall.filter"]["rules"][1]["description"] = json!(LABEL);
        resources["dns.resolver"]["host_overrides"][0]["addresses"] = json!([address]);
        doc
    };
    let (wanted, harmful) = (with("reject", "192.0.2.30"), with("drop", "192.0.2.66"));
    let mut core = site.raw().await;
    let same: PlanReport = plan(&mut core, &linux_json()).await.into_result().unwrap();
    assert!(same.no_change);
    assert_eq!(same.state_diff.unwrap().as_str(), "");
    let harmless: PlanReport = plan(&mut core, &wanted).await.into_result().unwrap();
    let real: PlanReport = plan(&mut core, &harmful).await.into_result().unwrap();
    assert!(harmless.valid && real.valid, "{:?}", real.diagnostics);
    assert_ne!(harmless.plan_digest, real.plan_digest);
    assert_ne!(harmless.state_diff, real.state_diff);
    // Without the values nobody could tell them apart.
    let rest = |plan: &PlanReport| {
        let mut rest = json!(plan);
        for field in ["state_diff", "plan_digest", "device_signature"] {
            rest.as_object_mut().unwrap().remove(field).unwrap();
        }
        rest
    };
    assert_eq!(rest(&harmless), rest(&real));
    drop(core);

    let mut core = site.core();
    let pending = core.change(101, &harmful, 300).await;
    let statement = confirm_statement(&pending);
    let refuse = |plan: &PlanReport, reason: &str| {
        let file = request(place, plan, &statement);
        let mut inspect = signer(place, &["inspect", "--request"]);
        let mut sign = signer(place, &["sign", "--yes", "--request"]);
        for command in [&mut inspect, &mut sign] {
            let text = refused(command.arg(&file));
            assert!(text.contains(reason), "{reason}: {text}");
            assert!(!text.contains("192.0.2."), "{text}");
        }
    };
    refuse(&harmless, "plan_digest does not fit");
    let mut pretended = real.clone();
    pretended.state_diff = harmless.state_diff.clone();
    refuse(&pretended, "has not signed this plan");
    pretended.state_diff = None;
    refuse(&pretended, "has not signed this plan");

    let shown = inspect(place, &request(place, &real, &statement));
    let rule = "firewall.filter.rules[00000000-0000-4000-8000-000000000002]";
    let label = "x\\u{9b}2J\\u{202e}\\\\\" -> \\\\\"y\\\\\\\\";
    for line in [
        format!("{rule}.action: \"accept\" -> \"drop\""),
        format!("{rule}.description: \"Guest DNS and DHCP\" -> \"{label}\""),
        "dns.resolver.host_overrides[web.home.example.test].addresses: \
         [\"192.0.2.20\"] -> [\"192.0.2.66\"]"
            .to_owned(),
    ] {
        assert!(
            shown.contains(&format!("  | ~ {line}\n")),
            "{line}: {shown}"
        );
    }
    assert!(
        !shown.contains("192.0.2.30") && !shown.contains("WARNING"),
        "{shown}"
    );
    drop(core);
    daemon.stop();
}

#[tokio::test]
async fn core_cannot_hide_a_value_over_the_socket() {
    if is_ordinary_user("signer::core_cannot_hide_a_value_over_the_socket") {
        core_cannot_hide_a_value(Site::local()).await;
    }
}

#[tokio::test]
async fn core_cannot_hide_a_value_over_tls() {
    core_cannot_hide_a_value(Site::remote().await).await;
}

/// Core makes the document so long that the device does not describe the values.
async fn core_cannot_get_a_signature_for_values_that_nobody_sees(site: Site) {
    let place = &site.place;
    introduce(place);
    let daemon = place.start(&mut site.command());
    pin_device(place);

    let mut long = linux_json();
    let hosts = (0..3000).map(|n| {
        json!({"name": format!("host-{n}.example.test"),
        "addresses": ["192.0.2.30"]})
    });
    long["resources"]["dns.resolver"]["host_overrides"] = hosts.collect();
    let mut core = site.raw().await;
    let report: PlanReport = plan(&mut core, &long).await.into_result().unwrap();
    assert!(report.valid && report.state_diff.is_none());
    let status = core.ask("status.get", json!({})).await.result.unwrap();
    let mut params = stage_params(uuid(100), &status["revision"]);
    let state = document(&long);
    params["desired"] = json!({"state": state, "digest": digest(&state).unwrap()});
    let answer = core.ask("tx.stage", params).await;
    assert!(answer.error.is_none(), "{:?}", answer.error);
    let staged = core.transaction(uuid(100)).await;
    let statement = core.statement(&staged).await;
    drop(core);

    let file = request(place, &report, &statement);
    let shown = inspect(place, &file);
    let (_, end) = shown.split_once("Document digest:").unwrap();
    assert!(
        end.contains("WARNING") && end.contains("NOT shown"),
        "{shown}"
    );
    let approval = place.path("approval.json");
    let sign = |more: &[&str]| {
        let mut command = signer(place, &["sign", "--request"]);
        command.arg(&file).args(more);
        command
    };
    let with = |digest: &str| ["--yes", "--expected-document-digest", digest].map(str::to_owned);
    // The document that the operator has.
    let exact = digest(&state).unwrap();
    let wrong = digest(&document(&linux_json())).unwrap();
    let place_of = approval.to_str().unwrap();
    for (arguments, reason) in [
        (&[][..], "nobody can see the new values"),
        (&["--yes"], "nobody can see the new values"),
        (
            &["--yes", "--output", place_of],
            "nobody can see the new values",
        ),
        (
            &["--expected-document-digest", exact.as_str()],
            "there is no terminal",
        ),
        (
            &["--yes", "--expected-document-digest", "x"],
            "64 lowercase hexadecimal",
        ),
    ] {
        let output = sign(arguments).output().unwrap();
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{output:?}"
        );
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(text.contains(reason), "{reason}: {text}");
        assert!(!text.contains("Affected resources"), "{text}");
    }
    let wrong = with(wrong.as_str());
    let wrong = wrong.each_ref().map(String::as_str);
    assert!(refused(&mut sign(&wrong)).contains("about another document"));
    assert!(!approval.exists());
    let exact = with(exact.as_str());
    let exact = exact.each_ref().map(String::as_str);
    let approval: Approval = serde_json::from_slice(&done(&mut sign(&exact)).stdout).unwrap();
    // The device takes it.
    let mut core = site.raw().await;
    let answer = core.ask("tx.apply", apply(&staged, Some(approval))).await;
    assert!(answer.error.is_none(), "{:?}", answer.error);
    drop(core);
    daemon.stop();
}

#[tokio::test]
async fn core_cannot_get_a_signature_for_values_that_nobody_sees_over_the_socket() {
    if is_ordinary_user(
        "signer::core_cannot_get_a_signature_for_values_that_nobody_sees_over_the_socket",
    ) {
        core_cannot_get_a_signature_for_values_that_nobody_sees(Site::local()).await;
    }
}

#[tokio::test]
async fn core_cannot_get_a_signature_for_values_that_nobody_sees_over_tls() {
    core_cannot_get_a_signature_for_values_that_nobody_sees(Site::remote().await).await;
}

/// A device with a staged change, its plan, and the statement that applies it.
async fn staged(place: &Place) -> (PlanReport, ApprovalStatement) {
    introduce(place);
    let daemon = place.start(&mut place.simulator());
    let mut core = RawCore::connect(&place.socket()).await;
    let plan = core.plan().await;
    core.stage(uuid(100)).await;
    let staged = core.transaction(uuid(100)).await;
    let statement = core.statement(&staged).await;
    drop(core);
    daemon.stop();
    (plan, statement)
}

fn enrolled_place() -> Place {
    let place = Place::new();
    place.enroll(APPROVER);
    place
}

#[tokio::test]
async fn nothing_is_signed_that_the_pinned_device_has_not_signed() {
    if !is_ordinary_user("signer::nothing_is_signed_that_the_pinned_device_has_not_signed") {
        return;
    }
    let place = enrolled_place();
    let (plan, statement) = staged(&place).await;
    let approval = place.path("approval.json");
    let refuse = |plan: &Value, statement: &Value, reason: &str| {
        let text = json!({"format": "panoptikon-signer/request/v1", "plan": plan,
            "statement": statement});
        let file = place.secret("request.json", &text.to_string());
        let sign = |more: &[&str]| {
            let mut command = signer(&place, &["sign", "--yes", "--request"]);
            command.arg(&file).args(more);
            command
        };
        for command in [
            &mut sign(&[]),
            sign(&["--output"]).arg(&approval),
            signer(&place, &["inspect", "--request"]).arg(&file),
        ] {
            let output = command.output().unwrap();
            assert!(!output.status.success(), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
            let text = String::from_utf8(output.stderr).unwrap();
            assert!(text.contains(reason), "{reason}: {text}");
            // Nobody sees a plan that is not from the device.
            assert!(!text.contains("Affected resources"), "{text}");
        }
        assert!(!approval.exists());
    };
    let (plan, statement) = (json!(plan), json!(statement));
    refuse(&plan, &statement, "no key is pinned");
    // The device that Core names is known, but this is not its key.
    let wrong = approver("another device").public().to_string();
    done(&mut pin(&place, DEVICE, &wrong));
    refuse(&plan, &statement, "signed with another key");
    let id = uuid(DEVICE);
    done(&mut signer(
        &place,
        &["device", "remove", "--device-id", id.as_str()],
    ));
    pin_device(&place);

    let with = |value: &Value, field: &str, new: Value| {
        let mut other = value.clone();
        assert_ne!(other[field], new, "{field}");
        other[field] = new;
        other
    };
    for (field, new) in [
        ("risk", json!("low")),
        ("affected", json!([])),
        ("management_touched", json!(false)),
        ("external_effects", json!([])),
        ("plan_digest", json!("2".repeat(64))),
    ] {
        refuse(
            &with(&plan, field, new),
            &statement,
            "has not signed this plan",
        );
    }
    let mut unsigned = plan.clone();
    unsigned.as_object_mut().unwrap().remove("device_signature");
    refuse(&unsigned, &statement, "not a signing request");
    for (field, new) in [
        ("document_digest", json!("2".repeat(64))),
        ("plan_digest", json!("2".repeat(64))),
        ("base_generation", json!(7)),
        ("generation", json!(7)),
        ("store_epoch", json!(uuid(0xee))),
    ] {
        refuse(
            &plan,
            &with(&statement, field, new),
            &format!("{field} does not fit"),
        );
    }
    refuse(
        &plan,
        &with(&statement, "device_id", json!(uuid(0xdd))),
        "no key is pinned",
    );
    let fields = statement.as_object().unwrap().values().cloned();
    refuse(&plan, &fields.collect(), "not a signing request");
    refuse(&json!([]), &statement, "not a signing request");

    // The same request without a change is fine.
    let request = json!({"format": "panoptikon-signer/request/v1", "plan": plan,
        "statement": statement});
    let file = place.secret("request.json", &request.to_string());
    let output = done(signer(&place, &["inspect", "--request"]).arg(&file));
    let shown = String::from_utf8(output.stdout).unwrap();
    assert!(
        shown.contains("APPLY") && shown.contains("0 -> 1"),
        "{shown}"
    );
    assert!(shown.contains("firewall.filter"), "{shown}");
    let sign = |output: &PathBuf| {
        let mut command = signer(&place, &["sign", "--yes", "--request"]);
        command.arg(&file).arg("--output").arg(output);
        command
    };
    assert!(done(&mut sign(&approval)).stdout.is_empty());
    let mode = fs::metadata(&approval).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let kept = fs::read(&approval).unwrap();
    serde_json::from_slice::<Approval>(&kept).unwrap();
    assert!(refused(&mut sign(&approval)).contains("left as it is"));
    assert_eq!(fs::read(&approval).unwrap(), kept);
    // In the signer directory a name would mean something.
    let inside = place.path("signer/approval.json");
    assert!(refused(&mut sign(&inside)).contains("use another directory"));
    assert!(!inside.exists());

    // Nobody waits for a pipe that has no writer, and nobody reads without an end.
    let pipe = place.path("pipe");
    assert!(Command::new("mkfifo")
        .arg(&pipe)
        .status()
        .unwrap()
        .success());
    for (file, reason) in [
        (pipe, "not a file"),
        (PathBuf::from("/dev/zero"), "not a file"),
        (place.path("missing"), "cannot open the request"),
    ] {
        let text = refused(signer(&place, &["sign", "--yes", "--request"]).arg(file));
        assert!(text.contains(reason), "{text}");
    }
    let long = File::create(place.path("long")).unwrap();
    // Sparse, so it needs no space.
    long.set_len(1 << 30).unwrap();
    let text = refused(signer(&place, &["inspect", "--request"]).arg(place.path("long")));
    assert!(text.contains("too long"), "{text}");

    // A key that others can read may be theirs too.
    let secret = place.path("signer/operator-key");
    for mode in [0o640, 0o604] {
        fs::set_permissions(&secret, Permissions::from_mode(mode)).unwrap();
        let text = refused(signer(&place, &["sign", "--yes", "--request"]).arg(&file));
        assert!(text.contains("closed for others"), "{text}");
        assert!(refused(&mut signer(&place, &["public-key"])).contains("closed for others"));
    }
}

/// Answer a question at a terminal, when these words are on the screen. Returns the result and what
/// was on the screen.
pub fn answer(command: &mut Command, question: &str, typed: &str) -> (Output, String) {
    let main = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    grantpt(&main).unwrap();
    unlockpt(&main).unwrap();
    let name = ptsname(&main, Vec::new()).unwrap();
    let mut main = File::from(main);
    let terminal = File::options()
        .read(true)
        .write(true)
        .open(name.to_str().unwrap())
        .unwrap();
    let child = command
        .stdin(terminal.try_clone().unwrap())
        .stderr(terminal)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // The command has copies of the terminal. Without them its end is an error for the reader.
    command.stdin(Stdio::null()).stderr(Stdio::null());
    let mut screen = Vec::new();
    let mut read = |until: &str, main: &mut File| loop {
        let mut some = [0; 4096];
        match main.read(&mut some) {
            Ok(count) if count > 0 => screen.extend_from_slice(&some[..count]),
            _ => return String::from_utf8_lossy(&screen).into_owned(),
        }
        let text = String::from_utf8_lossy(&screen);
        if !until.is_empty() && text.contains(until) {
            return text.into_owned();
        }
    };
    read(question, &mut main);
    main.write_all(typed.as_bytes()).unwrap();
    let screen = read("", &mut main);
    (child.wait_with_output().unwrap(), screen)
}

#[tokio::test]
async fn an_operator_has_to_agree_at_a_terminal() {
    if !is_ordinary_user("signer::an_operator_has_to_agree_at_a_terminal") {
        return;
    }
    let place = enrolled_place();
    let (plan, statement) = staged(&place).await;
    pin_device(&place);
    let file = request(&place, &plan, &statement);
    let sign = || {
        let mut command = signer(&place, &["sign", "--request"]);
        command.arg(&file);
        command
    };
    let question = "anything else to refuse: ";
    for typed in ["yes\n", "\n", "confirm\n", "\u{4}"] {
        let (output, screen) = answer(&mut sign(), question, typed);
        assert!(screen.contains("Affected resources"), "{screen}");
        assert!(!output.status.success() && output.stdout.is_empty());
        assert!(screen.contains("not signed"), "{screen}");
    }
    let (output, screen) = answer(&mut sign(), question, "apply\n");
    assert!(output.status.success(), "{screen}");
    serde_json::from_slice::<Approval>(&output.stdout).unwrap();

    // With the values too, a digest has to be the one of this document.
    let wrong = "2".repeat(64);
    let text = refused(sign().args(["--yes", "--expected-document-digest", &wrong]));
    assert!(text.contains("about another document"), "{text}");
    let exact = statement.document_digest.as_str();
    done(sign().args(["--yes", "--expected-document-digest", exact]));

    // The operator gets the same one from a copy of the document, without a signer directory.
    let digest = |file: &PathBuf| {
        let mut command = Command::new(signer_binary());
        command.args(["digest", "--document"]).arg(file);
        command
    };
    let copy = place.secret(
        "document",
        &format!("{:#}\n", json!(document(&linux_json()))),
    );
    let printed = String::from_utf8(done(&mut digest(&copy)).stdout).unwrap();
    assert_eq!(printed, format!("{exact}\n"));
    let pipe = place.path("pipe");
    assert!(Command::new("mkfifo")
        .arg(&pipe)
        .status()
        .unwrap()
        .success());
    let long = place.path("long");
    File::create(&long).unwrap().set_len(1 << 30).unwrap();
    let broken = place.secret("broken", "{\"schema\": \"panoptikon.routerd/v1\"}");
    for (file, reason) in [
        (pipe, "not a file"),
        (long, "too long"),
        (broken, "not a desired state document"),
        (place.path("missing"), "cannot open the document"),
    ] {
        let text = refused(&mut digest(&file));
        assert!(text.contains(reason), "{text}");
    }

    // A script cannot agree by accident.
    let mut child = sign()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    // It may have ended already.
    let _ = input.write_all(b"apply\n");
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success() && output.stdout.is_empty());
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains("there is no terminal"), "{text}");
    assert!(!text.contains("Affected resources"), "{text}");
}

#[test]
fn a_signer_keeps_its_keys() {
    let place = Place::new();
    for command in [&["public-key"][..], &["device", "list"]] {
        let text = refused(&mut signer(&place, command));
        assert!(text.contains("signer directory"), "{text}");
    }
    let made = key(&mut signer(&place, &["init"]));
    let secret = place.path("signer/operator-key");
    let kept = fs::read_to_string(&secret).unwrap();
    assert!(refused(&mut signer(&place, &["init"])).contains("already"));
    assert_eq!(fs::read_to_string(&secret).unwrap(), kept);
    assert_eq!(key(&mut signer(&place, &["public-key"])), made);

    let printed = |command: &mut Command| String::from_utf8(done(command).stdout).unwrap();
    let list = || printed(&mut signer(&place, &["device", "list"]));
    assert!(list().contains("No device is pinned"));
    let [first, second] = ["first", "second"].map(|name| approver(name).public().clone());
    done(&mut pin(&place, 2, &second.to_string()));
    done(&mut pin(&place, 1, &first.to_string()));
    let line = |id, key: &PublicKey| format!("{} {} {key}\n", uuid(id), key.key_id());
    let both = line(1, &first) + &line(2, &second);
    assert_eq!(list(), both);
    assert!(printed(&mut pin(&place, 1, &first.to_string())).contains("already"));
    let other = approver("other").public().to_string();
    assert!(refused(&mut pin(&place, 1, &other)).contains("remove the old one first"));
    assert!(refused(&mut pin(&place, 3, &first.to_string())).contains("remove the old one first"));
    refused(&mut pin(&place, 3, "AAAA"));
    assert_eq!(list(), both);
    let id = uuid(1);
    done(&mut signer(
        &place,
        &["device", "remove", "--device-id", id.as_str()],
    ));
    assert_eq!(list(), line(2, &second));

    let help = printed(&mut signer(&place, &["--version"]));
    assert!(help.starts_with("panoptikon-signer "), "{help}");
}
