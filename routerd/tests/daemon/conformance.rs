//! The confirm protocol over both transports: P-02, P-03, P-10 and P-13 of the test matrix in
//! `docs/ADR-gateway-commit-confirm.md`, on the simulated device with a guard of its own.
//!
//! Core is part of the test program. To kill it means that its connection ends without a word
//! and that its memory is gone. The next one has only the record that Core keeps in its
//! database. A channel that is cut is one that Core does not come back on: no packet filter
//! takes part. So this shows what the protocol does, and the lab still has to show it with
//! real packets.

use std::path::PathBuf;
use std::time::Duration;

use routerd_core_client::manager::Answer;
use routerd_engine::confirm::{signed_message, SocketTable};
use routerd_protocol::common::{Generation, Ip, Port};
use routerd_protocol::handshake::CloseCode;
use routerd_protocol::results::ObservedState;
use routerd_protocol::transaction::{
    Approval, EndReason, PathEvidence, TransactionState, TransactionStatus,
};
use routerd_protocol::ErrorCode;
use routerd_transport::CoreLink;
use serde_json::{json, Value};
use tokio::time::timeout;

use crate::authenticator::{Assertion, Authenticator, ORIGIN, RP_ID};
use crate::base::{approver, document, generation, linux_json, uuid, variant};
use crate::core::confirm_statement;
use crate::daemon::is_ordinary_user;
use crate::process::{code, end};
use crate::setup::{accepted, core_config, own};
use crate::simulator::{refusal, APPROVER};
use crate::site::Site;

/// The shortest window that a device accepts.
const SHORT: u32 = 10;
const LONG: u32 = 300;

/// What the device runs, over a session of its own.
async fn assert_runs(site: &Site, doc: Option<&Value>, confirmed: Generation) {
    let mut core = site.raw().await;
    let status = core.ask("status.get", json!({})).await.result.unwrap();
    assert_eq!(status["revision"]["confirmed_generation"], json!(confirmed));
    let state: ObservedState = core
        .ask("state.observe", json!({}))
        .await
        .into_result()
        .unwrap();
    let expected = doc.map(|doc| document(doc).resources).unwrap_or_default();
    assert_eq!(state.resources, expected);
}

/// What Core learns with `tx.get` is what the journal has.
fn assert_same(told: &TransactionStatus, decided: &Value) {
    assert_eq!(json!(told.state), decided["state"], "{decided}");
    assert_eq!(json!(told.reason), decided["reason"], "{decided}");
    assert_eq!(json!(told.generation), decided["generation"], "{decided}");
}

fn confirmed(answer: Answer) {
    match answer {
        Answer::Transaction(t) => assert_eq!(t.state, TransactionState::Confirmed),
        other => panic!("{other:?}"),
    }
}

/// P-02: Core is killed and does not come back in time.
async fn without_core_the_guard_reverts_at_the_deadline(site: Site, during_the_apply: bool) {
    let daemon = site.place.start(&mut site.command());
    let mut core = site.core();
    core.start(100, &linux_json(), SHORT).await;
    if !during_the_apply {
        core.wait_for_confirm().await;
    }
    let dead = core.kill();
    // The apply does not need Core.
    site.applied(100).await;
    assert_eq!(site.disk()["lkg"]["generation"], 0);
    let decided = site.decision(100).await;
    assert_eq!(decided["state"], "reverted");
    assert_eq!(decided["reason"], "deadline");
    assert_eq!(site.disk()["lkg"]["generation"], 0);

    let mut core = dead.restart();
    assert_same(&core.outcome(100).await, &decided);
    drop(core);
    assert_runs(&site, None, generation(0)).await;
    daemon.stop();
}

async fn core_dies_during_the_apply(site: Site) {
    without_core_the_guard_reverts_at_the_deadline(site, true).await;
}

async fn core_dies_after_the_apply(site: Site) {
    without_core_the_guard_reverts_at_the_deadline(site, false).await;
}

/// P-02: Core is back in time, twice. The window goes on, and nothing confirms by itself.
async fn a_core_that_comes_back_waits_for_the_operator(site: Site) {
    let daemon = site.place.start(&mut site.command());
    let mut core = site.core();
    core.start(100, &linux_json(), LONG).await;
    let mut core = core.kill().restart();
    let first = core.wait_for_confirm().await;
    core.run_for(Duration::from_secs(2)).await;

    let mut core = core.kill().restart();
    let second = core.wait_for_confirm().await;
    assert_ne!(second.session_id, first.session_id);
    let [first, second] = [first, second].map(|seen| seen.pending.unwrap().transaction);
    assert_eq!(second.state, TransactionState::AppliedPending);
    // It is the same window and the same question.
    let left = [&first, &second].map(|seen| seen.remaining_ms.unwrap());
    assert!(left[1] + 1900 <= left[0], "{left:?}");
    assert_eq!(second.confirm_challenge, first.confirm_challenge);
    core.run_for(Duration::from_secs(2)).await;
    let disk = site.disk();
    assert_eq!(disk["lkg"]["generation"], 0);
    assert_eq!(disk["open_transaction"]["phase"], "applied");

    let pending = core.wait_for_confirm().await;
    confirmed(core.confirm(&pending, APPROVER).await);
    drop(core);
    assert_eq!(site.decision(100).await["state"], "confirmed");
    assert_runs(&site, Some(&linux_json()), generation(1)).await;
    daemon.stop();
}

/// When Core dies after it has sent the confirm.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Death {
    /// After the device has decided, and before the answer was read.
    AfterTheDecision,
    /// At once. The connection can lose the confirm, so there are two right outcomes.
    AtOnce,
    /// At once, and the confirm is worth nothing.
    WithoutApproval,
}

/// P-03: nobody gets the answer. `tx.get` has the outcome that is on disk.
async fn the_outcome_is_the_one_on_disk(site: Site, death: Death) {
    let daemon = site.place.start(&mut site.command());
    let mut core = site.core();
    let pending = core.change(100, &linux_json(), SHORT).await;
    let name = match death {
        Death::WithoutApproval => "somebody else",
        _ => APPROVER,
    };
    let statement = confirm_statement(&pending);
    let approval = approver(name).approve(&statement).unwrap();
    core.send_confirm(&pending, approval).await;
    if death == Death::AfterTheDecision {
        site.decision(100).await;
    }
    let dead = core.kill();

    let decided = site.decision(100).await;
    let is_confirmed = decided["state"] == "confirmed";
    match death {
        Death::AfterTheDecision => assert!(is_confirmed, "{decided}"),
        Death::AtOnce => {}
        Death::WithoutApproval => assert!(!is_confirmed, "{decided}"),
    }
    if !is_confirmed {
        assert_eq!(
            (&decided["state"], &decided["reason"]),
            (&json!("reverted"), &json!("deadline"))
        );
    }
    let lkg = generation(is_confirmed.into());
    assert_eq!(site.disk()["lkg"]["generation"], json!(lkg));

    let mut told = site.raw().await;
    assert_same(&told.transaction(uuid(100)).await, &decided);
    drop(told);
    let mut core = dead.restart();
    assert_same(&core.outcome(100).await, &decided);
    drop(core);
    assert_runs(&site, is_confirmed.then(linux_json).as_ref(), lkg).await;
    daemon.stop();
}

async fn core_dies_after_the_decision(site: Site) {
    the_outcome_is_the_one_on_disk(site, Death::AfterTheDecision).await;
}

async fn core_dies_with_the_confirm(site: Site) {
    the_outcome_is_the_one_on_disk(site, Death::AtOnce).await;
}

async fn core_dies_with_a_worthless_confirm(site: Site) {
    the_outcome_is_the_one_on_disk(site, Death::WithoutApproval).await;
}

/// P-10: before `tx.apply` arrives. Nothing has happened then. That such a candidate ends
/// after 300 s has a test with a clock that can be moved, in `device.rs`.
async fn a_channel_cut_before_the_apply_changes_nothing(site: Site) {
    let daemon = site.place.start(&mut site.command());
    let mut core = site.core();
    core.stage(100, &linux_json()).await;
    core.cut();
    core.run_for(Duration::from_secs(1)).await;
    let disk = site.disk();
    assert_eq!(disk["open_transaction"]["state"], "validated");
    assert_eq!(disk["running"]["generation"], 0);
    core.mend();
    core.wait_for_own().await;
    core.revert(100);
    assert_eq!(core.outcome(100).await.state, TransactionState::Reverted);
    drop(core);
    assert_runs(&site, None, generation(0)).await;
    daemon.stop();
}

/// P-10: the change lets no new connection through.
async fn a_channel_cut_by_the_change_brings_the_old_one_back(site: Site) {
    let daemon = site.place.start(&mut site.command());
    let mut core = site.core();
    core.start(100, &linux_json(), SHORT).await;
    core.cut();
    site.applied(100).await;
    let decided = site.decision(100).await;
    assert_eq!(
        (&decided["state"], &decided["reason"]),
        (&json!("reverted"), &json!("deadline"))
    );
    assert!(!core.can_confirm(), "nobody has shown it the challenge");
    core.mend();
    let told = core.outcome(100).await;
    assert_eq!(told.reason, Some(EndReason::Deadline));
    assert_same(&told, &decided);
    drop(core);
    assert_runs(&site, None, generation(0)).await;
    daemon.stop();
}

/// P-10: something else cuts it, and it is back in time.
async fn a_channel_cut_for_a_while_does_not_move_the_deadline(site: Site) {
    let daemon = site.place.start(&mut site.command());
    let mut core = site.core();
    let before = core.change(100, &linux_json(), LONG).await;
    core.cut();
    core.run_for(Duration::from_secs(2)).await;
    core.mend();
    let after = core.wait_for_confirm().await;
    assert_ne!(after.session_id, before.session_id);
    let [old, new] = [&before, &after].map(|seen| &seen.pending.as_ref().unwrap().transaction);
    assert_eq!(new.confirm_challenge, old.confirm_challenge);
    let left = [old, new].map(|seen| seen.remaining_ms.unwrap());
    assert!(
        left[1] + 1900 <= left[0],
        "the deadline has moved: {left:?}"
    );
    confirmed(core.confirm(&after, APPROVER).await);
    drop(core);
    assert_runs(&site, Some(&linux_json()), generation(1)).await;
    daemon.stop();
}

/// A connection that is accepted now, on the clock that the daemon has too.
fn connection(peer: &str, local: &str, port: u16) -> PathEvidence {
    let now = routerd::clock::boottime().as_millis();
    PathEvidence {
        local_address: Ip::new(local).unwrap(),
        local_port: Port::new(port).unwrap(),
        peer_address: Ip::new(peer).unwrap(),
        accepted_boot_ms: u64::try_from(now).unwrap(),
    }
}

/// The operator on the LAN, which is the one declared path.
fn operator() -> PathEvidence {
    connection("192.0.2.50", "192.0.2.1", 443)
}

/// The file with the one declared path, which is the LAN.
fn lan_policy(site: &Site) -> PathBuf {
    let policy = json!({"management": [{"interface": "eth1", "hardware": "02:00:00:00:00:02",
        "address": "192.0.2.1/24", "ports": [443], "peers": ["192.0.2.0/24"]}]});
    site.place.secret("policy", &policy.to_string())
}

/// P-13: Core is on the device, so its own session shows nothing. The operator has only a
/// connection from before the apply, or one over a path that nobody declared.
async fn a_confirm_needs_a_new_connection_over_a_declared_path(site: Site) {
    // The first configuration touches every path, and only a console could confirm it here.
    let daemon = site.place.start(&mut site.command());
    let mut core = site.core();
    let pending = core.change(100, &linux_json(), LONG).await;
    confirmed(core.confirm(&pending, APPROVER).await);
    let record = core.kill();
    daemon.stop();

    let policy = lan_policy(&site);
    let old = operator();
    site.connections(std::slice::from_ref(&old));
    let mut command = site.command();
    command.arg("--co-located-policy").arg(policy);
    let list = site.place.path("connections");
    command.arg("--simulated-connections").arg(list);
    let daemon = site.place.start(&mut command);

    let mut core = record.restart();
    let pending = core.change(101, &variant(1), 20).await;
    let sign = |seen: &_| {
        let statement = confirm_statement(seen);
        approver(APPROVER).approve(&statement).unwrap()
    };
    let mut later = operator();
    later.accepted_boot_ms += 3_600_000;
    let listed = [
        old.clone(),
        later,
        // The guests can reach the device, and nobody declared that.
        connection("198.51.100.50", "198.51.100.1", 443),
        connection("192.0.2.50", "192.0.2.1", 8080),
        // A reverse proxy on the device.
        connection("127.0.0.1", "127.0.0.1", 443),
        connection("::1", "::1", 443),
        connection("192.0.2.1", "192.0.2.1", 443),
    ];
    site.connections(&listed);
    let unknown = connection("192.0.2.51", "192.0.2.1", 443);
    let evidence = listed.into_iter().chain([unknown]).map(Some);
    for path in evidence.chain([None]) {
        let answer = core
            .confirm_over(&pending, sign(&pending), path.clone())
            .await;
        assert_eq!(
            refusal(answer),
            ErrorCode::PathEvidenceInsufficient,
            "{path:?}"
        );
    }
    assert_eq!(site.disk()["lkg"]["generation"], 1);
    let decided = site.decision(101).await;
    assert_eq!(
        (&decided["state"], &decided["reason"]),
        (&json!("reverted"), &json!("deadline"))
    );
    assert_same(&core.outcome(101).await, &decided);

    // The operator connects again. That is enough for this change, and not for one that
    // touches the path itself.
    let mut touching = variant(1);
    touching["resources"]["interfaces"]["items"][1]["mtu"] = json!(1400);
    for (id, doc, is_enough) in [(102, variant(1), true), (103, touching, false)] {
        let pending = core.change(id, &doc, LONG).await;
        let new = operator();
        site.connections(&[old.clone(), new.clone()]);
        let answer = core.confirm_over(&pending, sign(&pending), Some(new)).await;
        if is_enough {
            confirmed(answer);
        } else {
            assert_eq!(refusal(answer), ErrorCode::PathEvidenceInsufficient);
            core.revert(id);
        }
        core.outcome(id).await;
    }
    drop(core);
    assert_runs(&site, Some(&variant(1)), site_lkg(&site)).await;
    daemon.stop();
}

fn site_lkg(site: &Site) -> Generation {
    generation(site.disk()["lkg"]["generation"].as_u64().unwrap())
}

/// A key in a browser is worth as much as a standalone signer, on the enrolled page.
async fn a_passkey_confirms_on_its_page_only(site: Site) {
    let key = Authenticator::first();
    let enroll = |origin: &str| {
        let arguments = [
            "approver",
            "enroll",
            "--passkey",
            &key.public_key(),
            "--rp-id",
            RP_ID,
            "--origin",
            origin,
        ];
        site.place.ctl(&arguments).output().unwrap()
    };
    assert!(enroll(ORIGIN).status.success());
    let approvers = || std::fs::read(site.place.path("state/approvers.json")).unwrap();
    let before = approvers();
    let daemon = site.place.start(&mut site.command());
    let mut core = site.core();
    let pending = core.change(100, &linux_json(), LONG).await;
    let message = signed_message(&confirm_statement(&pending)).unwrap();
    let edited = |edit: fn(&mut Assertion)| -> Approval {
        let mut assertion = Assertion::new(&message);
        edit(&mut assertion);
        key.sign(&assertion)
    };
    let mut stranger = Authenticator::second().approve(&message);
    let unknown = stranger.clone();
    stranger.key_id = key.key_id();
    for bad in [
        edited(|a| a.client["origin"] = json!("https://192.0.2.1")),
        edited(|a| a.client["origin"] = json!("https://evil.test")),
        edited(|a| a.client["type"] = json!("webauthn.create")),
        edited(|a| a.set_rp_id("evil.test")),
        edited(|a| a.set_flags(0x01)),
        edited(|a| a.set_flags(0x04)),
        key.approve(b"another statement"),
        stranger,
        unknown,
    ] {
        let answer = core.confirm_with(&pending, bad.clone()).await;
        assert_eq!(refusal(answer), ErrorCode::ApprovalInvalid, "{bad:?}");
    }
    confirmed(core.confirm_with(&pending, key.approve(&message)).await);
    drop(core);
    daemon.stop();
    assert_eq!(approvers(), before);
}

async fn local(test: &str, body: impl AsyncFnOnce(Site)) {
    if is_ordinary_user(&format!("conformance::{test}")) {
        body(Site::local().guarded().await).await;
    }
}

async fn remote(body: impl AsyncFnOnce(Site)) {
    body(Site::remote().await.guarded().await).await;
}

macro_rules! over_both {
    ($($body:ident => $socket:ident, $tls:ident;)*) => {$(
        #[tokio::test]
        async fn $socket() {
            local(stringify!($socket), $body).await;
        }

        #[tokio::test]
        async fn $tls() {
            remote($body).await;
        }
    )*};
}

over_both! {
    core_dies_during_the_apply =>
        p02_killed_during_the_apply_over_the_socket, p02_killed_during_the_apply_over_tls;
    core_dies_after_the_apply =>
        p02_killed_after_the_apply_over_the_socket, p02_killed_after_the_apply_over_tls;
    a_core_that_comes_back_waits_for_the_operator =>
        p02_back_in_time_over_the_socket, p02_back_in_time_over_tls;
    core_dies_after_the_decision =>
        p03_answer_not_read_over_the_socket, p03_answer_not_read_over_tls;
    core_dies_with_the_confirm =>
        p03_killed_at_once_over_the_socket, p03_killed_at_once_over_tls;
    core_dies_with_a_worthless_confirm =>
        p03_no_approval_over_the_socket, p03_no_approval_over_tls;
    a_channel_cut_before_the_apply_changes_nothing =>
        p10_before_the_apply_over_the_socket, p10_before_the_apply_over_tls;
    a_channel_cut_by_the_change_brings_the_old_one_back =>
        p10_by_the_change_over_the_socket, p10_by_the_change_over_tls;
    a_channel_cut_for_a_while_does_not_move_the_deadline =>
        p10_for_a_while_over_the_socket, p10_for_a_while_over_tls;
    a_confirm_needs_a_new_connection_over_a_declared_path =>
        p13_path_evidence_over_the_socket, p13_path_evidence_over_tls;
    a_passkey_confirms_on_its_page_only =>
        a_passkey_confirms_over_the_socket, a_passkey_confirms_over_tls;
}

/// A connection that began under the old rules can go on under the new ones, also if those
/// let no other begin. So a session on it does not get to the challenge, however late its
/// handshake is over.
#[tokio::test]
async fn a_connection_from_before_the_end_of_the_apply_shows_no_challenge() {
    let site = Site::remote().await.guarded().await;
    let daemon = site.place.start(&mut site.command());
    let mut core = site.core();
    core.stage(100, &linux_json()).await;
    // Without an acknowledgement of the guard the apply does not begin.
    site.guard().signal("STOP");
    core.apply(100, LONG).await;
    let dead = core.kill();
    let accept = site.listener().listener.accept();
    let early = timeout(Duration::from_secs(30), accept).await;
    let early = early.expect("the device does not dial").unwrap();
    site.guard().signal("CONT");
    site.applied(100).await;

    let early = early.handshake().await.unwrap();
    let early = accepted(early.admit(&site.listener().devices).await).connection;
    let link = CoreLink::new(early, core_config()).unwrap();
    let ended = timeout(Duration::from_secs(20), end(link)).await;
    let ended = ended.expect("the session of an old connection goes on");
    assert_eq!(code(ended), CloseCode::PostApply);

    let mut core = dead.restart();
    let pending = core.wait_for_confirm().await;
    confirmed(core.confirm(&pending, APPROVER).await);
    drop(core);
    daemon.stop();
}

/// The same with another session, which is from after the apply and on the other transport. The
/// old connection ends, and that session stays.
#[tokio::test]
async fn a_connection_from_before_the_apply_does_not_end_a_session_from_after_it() {
    let test =
        "conformance::a_connection_from_before_the_apply_does_not_end_a_session_from_after_it";
    if !is_ordinary_user(test) {
        return;
    }
    let site = Site::remote().await.guarded().await;
    let mut command = site.command();
    command
        .arg("--unix-socket")
        .arg(site.place.socket())
        .args(["--allowed-peer-uid", &own().uid.to_string()])
        .args(["--allowed-peer-gid", &own().gid.to_string()]);
    let daemon = site.place.start(&mut command);
    let mut core = site.core();
    core.stage(100, &linux_json()).await;
    // Without an acknowledgement of the guard the apply does not begin.
    site.guard().signal("STOP");
    core.apply(100, LONG).await;
    let dead = core.kill();
    let accept = site.listener().listener.accept();
    let early = timeout(Duration::from_secs(30), accept).await;
    let early = early.expect("the device does not dial").unwrap();
    site.guard().signal("CONT");
    site.applied(100).await;

    let mut core = dead.restart_on(site.place.socket());
    let pending = core.wait_for_confirm().await;

    let early = early.handshake().await.unwrap();
    let early = accepted(early.admit(&site.listener().devices).await).connection;
    let link = CoreLink::new(early, core_config()).unwrap();
    let ended = timeout(Duration::from_secs(20), end(link)).await;
    let ended = ended.expect("the session of an old connection goes on");
    assert_eq!(code(ended), CloseCode::PostApply);

    // Long enough to hear of an end. Nobody lets the device in when it dials again.
    core.run_for(Duration::from_millis(500)).await;
    assert_eq!(core.snapshot().session_id, pending.session_id);
    confirmed(core.confirm(&pending, APPROVER).await);
    drop(core);
    daemon.stop();
}

/// The table of the kernel in place of a list. Nobody has these addresses here, so there is no
/// such connection, and those that a test can make are from the device itself.
#[tokio::test]
async fn the_connections_are_those_of_the_kernel() {
    let test = "conformance::the_connections_are_those_of_the_kernel";
    if !is_ordinary_user(test) {
        return;
    }
    let site = Site::local().guarded().await;
    let policy = lan_policy(&site);
    let daemon = site
        .place
        .start(site.command().arg("--co-located-policy").arg(policy));
    let mut core = site.core();
    let pending = core.change(100, &linux_json(), LONG).await;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let _client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    // The addresses of this host are in no document of the simulated device.
    let own = routerd_linux::HostSockets.own_addresses().unwrap();
    let hosts = own
        .iter()
        .filter_map(|own| own.as_str().strip_suffix("/32"));
    let own = hosts.filter(|ip| !ip.starts_with("127."));
    let proxies = own.map(|ip| (connection(ip, "192.0.2.1", 443), "this device"));
    let cases = [
        (operator(), "no such connection"),
        (connection("127.0.0.1", "127.0.0.1", port), "this device"),
    ];
    for (path, reason) in cases.into_iter().chain(proxies) {
        let approval = approver(APPROVER)
            .approve(&confirm_statement(&pending))
            .unwrap();
        match core.confirm_over(&pending, approval, Some(path)).await {
            Answer::Refused(error) => {
                assert_eq!(error.code, ErrorCode::PathEvidenceInsufficient);
                assert!(error.message.contains(reason), "{error}");
            }
            other => panic!("{other:?}"),
        }
    }
    drop(core);
    daemon.stop();
}
