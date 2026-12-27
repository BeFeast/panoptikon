//! `admin.sock` and `ctl --admin-socket`: the console of a device with a running routerd.
//!
//! Only UID 0 gets in, and there is no option to change that, not even for these tests. So most
//! of them need to be root, as in CI, and do nothing otherwise. Core then comes over mutual TLS,
//! because its own socket never lets root in.

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

use routerd_protocol::common::Generation;
use routerd_protocol::telemetry::Status;
use routerd_protocol::transaction::{
    ConfigApply, ConfirmWindowSeconds, EndReason, Phase, TransactionState,
};
use routerd_protocol::ErrorCode;
use routerd_transport::{connect, CoreLink};
use serde_json::json;

use crate::base::{generation, linux_json, uuid, variant};
use crate::core::RawCore;
use crate::daemon::{binary, is_ordinary_user, refused, Daemon, Place, USER};
use crate::process::end;
use crate::setup::{assert_refusal, core_config, own};
use crate::signer::answer;
use crate::site::Site;

const QUESTION: &str = "anything else to leave it as it is: ";

fn is_root() -> bool {
    own().uid == 0
}

/// What a command of the console prints. It has to work.
fn told(place: &Place, arguments: &[&str]) -> String {
    let output = place.console(arguments).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn status(place: &Place) -> Status {
    serde_json::from_str(&told(place, &["status", "--json"])).unwrap()
}

fn start(site: &Site, command: &mut Command) -> Daemon {
    let command = command.arg("--admin-socket").arg(site.place.admin_socket());
    site.place.start(command)
}

/// A device with a Core of its own on it, whose first configuration touches every management
/// path, and with no approver. There is no evidence that Core could bring.
#[tokio::test]
async fn root_confirms_what_nobody_else_could() {
    if !is_root() {
        return;
    }
    let site = Site::remote().await.without_approver().guarded().await;
    let place = &site.place;
    let paths = json!({"management": [{"interface": "eth1", "hardware": "02:00:00:00:00:02",
        "address": "192.0.2.1/24", "ports": [443], "peers": ["192.0.2.0/24"]}]});
    let policy = place.secret("policy", &paths.to_string());
    let mut command = site.command();
    let daemon = start(&site, command.arg("--co-located-policy").arg(policy));
    assert!(daemon.log().contains("only `ctl` can confirm a change"));
    assert!(refused(&mut place.console(&["confirm", "--yes"])).contains("no change is open"));

    let mut core = site.core();
    let pending = core.change(100, &linux_json(), 300).await;
    let shown = &pending.pending.as_ref().unwrap().transaction;
    assert!(shown.management_touched);

    // It is the change that Core sees, with the challenge for this session.
    let open = status(place).open_transaction.unwrap();
    assert_eq!(open.transaction_id, uuid(100));
    assert_eq!(open.confirm_challenge, shown.confirm_challenge);
    let text = told(place, &["status"]);
    for part in ["TOUCHED", "Risk:             high", uuid(100).as_str()] {
        assert!(text.contains(part), "no {part}: {text}");
    }

    // A script cannot agree by accident, and a person can say no.
    let script = refused(&mut place.console(&["confirm"]));
    assert!(script.contains("no terminal"), "{script}");
    for typed in ["yes\n", "\n", "\u{4}"] {
        let (output, screen) = answer(&mut place.console(&["confirm"]), QUESTION, typed);
        assert!(!output.status.success() && output.stdout.is_empty());
        assert!(screen.contains("not confirmed"), "{screen}");
    }
    assert_eq!(status(place).revision.confirmed_generation, generation(0));

    let (output, screen) = answer(&mut place.console(&["confirm"]), QUESTION, "confirm\n");
    assert!(output.status.success(), "{screen}");
    let challenge = shown.confirm_challenge.as_ref().unwrap();
    for part in ["TOUCHED", uuid(100).as_str(), challenge.as_str()] {
        assert!(screen.contains(part), "no {part}: {screen}");
    }
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Generation 1 is confirmed"), "{text}");
    assert!(refused(&mut place.console(&["confirm", "--yes"])).contains("no change is open"));

    // Core has the same session as before all of this, and hears of it there.
    assert_eq!(core.outcome(100).await.state, TransactionState::Confirmed);
    assert_eq!(core.snapshot().session_id, pending.session_id);
    drop(core);
    let disk = site.disk();
    assert_eq!(
        disk["lkg"],
        json!({"generation": 1, "confirmed_by": "local",
        "other_record_damaged": false})
    );
    daemon.stop();
    assert!(!place.admin_socket().exists());
}

async fn apply(core: &mut RawCore, id: u64) -> Option<ErrorCode> {
    let staged = core.transaction(uuid(id)).await;
    let params = ConfigApply {
        transaction_id: staged.transaction_id,
        generation: staged.generation,
        plan_digest: staged.plan_digest.unwrap(),
        confirm_window_seconds: ConfirmWindowSeconds::new(300).unwrap(),
        actor: staged.actor,
        approval: None,
    };
    let params = serde_json::to_value(params).unwrap();
    let answer = core.ask("tx.apply", params).await;
    answer.error.map(|error| error.code)
}

#[tokio::test]
async fn root_reverts_and_gives_core_its_budget_back() {
    if !is_root() {
        return;
    }
    let site = Site::remote().await.without_approver().guarded().await;
    let place = &site.place;
    let daemon = start(&site, &mut site.command());
    assert!(refused(&mut place.console(&["revert"])).contains("no change is open"));

    let mut core = site.core();
    for id in [100, 101, 102] {
        let pending = core.change(id, &variant(id), 300).await;
        let reset = refused(&mut place.console(&["reset-exposure"]));
        assert!(reset.contains("transaction_open"), "{reset}");
        let text = told(place, &["revert"]);
        assert!(text.contains("is reverted"), "{text}");
        // It waited for the guard.
        assert!(status(place).open_transaction.is_none());
        let ended = core.outcome(id).await;
        assert_eq!(ended.state, TransactionState::Reverted);
        assert_eq!(ended.reason, Some(EndReason::Requested));
        assert_eq!(core.snapshot().session_id, pending.session_id);
    }
    drop(core);

    let mut core = site.raw().await;
    core.stage(uuid(103)).await;
    assert_eq!(
        apply(&mut core, 103).await,
        Some(ErrorCode::UnconfirmedBudget)
    );
    assert!(told(place, &["status"]).contains("unconfirmed_budget"));
    // Core has every grant, and this is not one of them.
    let answer = core.ask("exposure.reset", json!({})).await;
    assert_eq!(answer.error.unwrap().code, ErrorCode::GrantMissing);
    assert_eq!(
        apply(&mut core, 103).await,
        Some(ErrorCode::UnconfirmedBudget)
    );

    let text = told(place, &["reset-exposure"]);
    assert!(text.contains("counts from zero"), "{text}");
    let disk = site.disk();
    let outcomes = disk["outcomes"].as_array().unwrap();
    let last = outcomes.last().unwrap();
    assert_eq!(last["event"], json!({"type": "exposure_reset"}), "{disk}");
    // In the session from before, and without an approval.
    assert_eq!(apply(&mut core, 103).await, None);
    drop(core);
    site.applied(103).await;
    let output = place.console(&["confirm", "--yes"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let shown = String::from_utf8(output.stderr).unwrap();
    assert!(shown.contains("Confirming without a question"), "{shown}");
    let confirmed = status(place).revision.confirmed_generation;
    assert_eq!(confirmed, generation(4));
    daemon.stop();
}

/// There is one session on this socket, so that a `ctl` that hangs keeps nobody out. One that
/// watches the guard comes back.
#[tokio::test]
async fn a_revert_survives_a_look_at_the_status() {
    if !is_root() {
        return;
    }
    let site = Site::remote().await.guarded().await;
    let place = &site.place;
    let daemon = start(&site, &mut site.command());
    let mut core = site.core();
    core.change(100, &linux_json(), 300).await;
    drop(core);

    site.guard().signal("STOP");
    let mut revert = place.console(&["revert"]);
    let revert = revert.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut revert = revert.spawn().unwrap();
    site.wait_on_disk("request for the guard", |disk| {
        let phase = &disk["open_transaction"]["phase"];
        (phase == "reverting").then_some(())
    })
    .await;
    for _ in 0..3 {
        let open = status(place).open_transaction.unwrap();
        assert_eq!(open.phase, Some(Phase::Reverting));
        assert!(revert.try_wait().unwrap().is_none(), "it has given up");
    }
    site.guard().signal("CONT");
    let output = revert.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Generation 1 is reverted"), "{text}");
    daemon.stop();
}

/// One daemon with both sockets. Each lets in who the other one refuses.
#[tokio::test]
async fn each_socket_has_its_own_user() {
    if !is_root() {
        return;
    }
    let site = Site::remote().await;
    let place = &site.place;
    let user = USER.to_string();
    let mut command = site.command();
    command
        .arg("--unix-socket")
        .arg(place.socket())
        .args(["--allowed-peer-uid", &user]);
    let daemon = start(&site, &mut command);
    let mode = |path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(place.admin_socket()), 0o600);
    assert_eq!(mode(place.socket()), 0o660);

    let connection = connect(&place.socket(), 0).await.unwrap();
    match end(CoreLink::new(connection, core_config()).unwrap()).await {
        routerd_protocol::session::CloseReason::Peer(close) => assert_refusal(&close),
        other => panic!("{other:?}"),
    }
    daemon.wait_for_log("root_refused");
    told(place, &["status"]);

    // Core, if somebody opens the files for it.
    // Not in the place, because a container does not run programs from shared memory.
    let programs = tempfile::tempdir().unwrap();
    let program = programs.path().join("ctl");
    let copied = Command::new("cp").arg(binary()).arg(&program).status();
    assert!(copied.unwrap().success());
    let open = |path, mode| fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    open(place.directory.path().to_owned(), 0o755);
    open(programs.path().to_owned(), 0o755);
    open(program.clone(), 0o755);
    let as_core = |action: &str| {
        let mut command = Command::new(&program);
        command.args(["ctl", "--admin-socket"]);
        command.arg(place.admin_socket()).arg(action);
        refused(command.uid(USER).gid(USER))
    };
    assert!(as_core("status").contains("only root can use it"));
    open(place.path("run"), 0o755);
    open(place.admin_socket(), 0o666);
    for action in ["status", "revert", "reset-exposure"] {
        let text = as_core(action);
        assert!(text.contains("peer_not_authorized"), "{action}: {text}");
    }
    daemon.wait_for_log("not_root");
    told(place, &["status"]);
    daemon.stop();
}

#[tokio::test]
async fn root_can_look_at_a_read_only_host() {
    if !is_root() {
        return;
    }
    let place = Place::new();
    let mut command = place.command();
    command.args(["--mode", "linux-readonly", "--unix-socket"]);
    command.arg(place.socket());
    command.args(["--allowed-peer-uid", &USER.to_string()]);
    let daemon = place.start(command.arg("--admin-socket").arg(place.admin_socket()));
    assert_eq!(status(&place).open_transaction, None);
    let text = told(&place, &["status"]);
    assert!(text.contains("Open change:      none"), "{text}");
    for action in [&["confirm", "--yes"][..], &["revert"]] {
        assert!(refused(&mut place.console(action)).contains("no change is open"));
    }
    let text = refused(&mut place.console(&["reset-exposure"]));
    assert!(text.contains("operation_unsupported"), "{text}");
    daemon.stop();
}

/// The user of routerd owns the socket and can open it. That is not enough, and Core does not
/// notice.
#[tokio::test]
async fn nobody_but_root_gets_in() {
    if !is_ordinary_user("admin::nobody_but_root_gets_in") {
        return;
    }
    let place = Place::new();
    let mut command = place.simulator();
    let daemon = place.start(command.arg("--admin-socket").arg(place.admin_socket()));
    let mut core = RawCore::connect(&place.socket()).await;
    core.stage(uuid(100)).await;
    for action in [
        &["status"][..],
        &["status", "--json"],
        &["confirm", "--yes"],
        &["revert"],
        &["reset-exposure"],
    ] {
        let text = refused(&mut place.console(action));
        assert!(text.contains("peer_not_authorized"), "{action:?}: {text}");
    }
    daemon.wait_for_log("not_root");
    let answer = core.ask("status.get", json!({})).await.result.unwrap();
    assert_eq!(
        answer["open_transaction"]["transaction_id"],
        json!(uuid(100))
    );
    assert_eq!(
        answer["revision"]["head_generation"],
        json!(Generation::new(1).unwrap())
    );
    drop(core);
    daemon.stop();
    assert!(!place.admin_socket().exists());

    let text = refused(&mut place.console(&["status"]));
    assert!(text.contains("routerd is not running"), "{text}");
}
