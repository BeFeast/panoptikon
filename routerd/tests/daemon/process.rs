//! The process: its command line, its socket, its signals and its log.

use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixListener;

use routerd_engine::telemetry::SavedEvents;
use routerd_protocol::common::Text;
use routerd_protocol::handshake::{Close, CloseCode};
use routerd_protocol::session::CloseReason;
use routerd_transport::{connect, CoreLink, LinkEnd};
use serde_json::json;

use crate::base::uuid;
use crate::core::{connect_when_accepted, RawCore};
use crate::daemon::{is_ordinary_user, refused, Place};
use crate::setup::{assert_refusal, core_config, own};

pub async fn end(mut link: CoreLink) -> CloseReason {
    loop {
        match link.next().await {
            Ok(_) => {}
            Err(LinkEnd::Closed(reason)) => return reason,
            Err(other) => panic!("{other}"),
        }
    }
}

pub fn code(reason: CloseReason) -> CloseCode {
    match reason {
        CloseReason::Peer(close) => close.code,
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_version_is_the_one_of_the_workspace() {
    let output = Place::new().command().arg("--version").output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        text.trim(),
        concat!("panoptikon-routerd ", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn root_is_refused_before_anything_is_opened() {
    let place = Place::new();
    let text = refused(
        place
            .command()
            .arg("--unix-socket")
            .arg(place.socket())
            .args(["--allowed-peer-uid", "0", "--state-dir"])
            .arg(place.path("state")),
    );
    assert!(text.contains("UID 0"), "{text}");
    assert_eq!(fs::read_dir(place.directory.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn another_user_is_refused() {
    if !is_ordinary_user("process::another_user_is_refused") {
        return;
    }
    let place = Place::new();
    let daemon = place.start(
        place
            .command()
            .arg("--unix-socket")
            .arg(place.socket())
            .args(["--allowed-peer-uid", &(own().uid + 1).to_string()])
            .arg("--state-dir")
            .arg(place.path("state")),
    );
    let connection = connect(&place.socket(), own().uid).await.unwrap();
    match end(CoreLink::new(connection, core_config()).unwrap()).await {
        CloseReason::Peer(close) => assert_refusal(&close),
        other => panic!("{other:?}"),
    }
    daemon.wait_for_log("wrong_uid");
    daemon.stop();
}

#[tokio::test]
async fn without_the_grant_nothing_can_be_staged() {
    if !is_ordinary_user("process::without_the_grant_nothing_can_be_staged") {
        return;
    }
    let place = Place::new();
    let daemon = place.start(
        place
            .command()
            .arg("--unix-socket")
            .arg(place.socket())
            .args(["--allowed-peer-uid", &own().uid.to_string()])
            .args(["--allowed-peer-gid", &own().gid.to_string()])
            .arg("--state-dir")
            .arg(place.path("state")),
    );
    let mut core = RawCore::connect(&place.socket()).await;
    let params = json!({"transaction_id": uuid(1), "generation": 1, "actor": "x"});
    let error = core.ask("tx.revert", params).await.error.unwrap();
    assert_eq!(error.code, routerd_protocol::ErrorCode::GrantMissing);
    drop(core);
    daemon.stop();
}

#[tokio::test]
async fn a_new_session_replaces_the_old_one_and_a_signal_ends_it() {
    if !is_ordinary_user("process::a_new_session_replaces_the_old_one_and_a_signal_ends_it") {
        return;
    }
    for signal in ["TERM", "INT"] {
        let place = Place::new();
        let mut daemon = place.start(&mut place.simulator());
        let first = RawCore::connect(&place.socket()).await;
        let second = RawCore::connect(&place.socket()).await;
        assert_eq!(code(end(first.link).await), CloseCode::Superseded);
        daemon.signal(signal);
        assert_eq!(code(end(second.link).await), CloseCode::Shutdown);
        assert!(daemon.wait().success(), "{}", daemon.log());
        assert!(!place.socket().exists());
        assert!(place.path("state/events.json").exists());
    }
}

#[tokio::test]
async fn only_the_own_socket_is_removed() {
    if !is_ordinary_user("process::only_the_own_socket_is_removed") {
        return;
    }
    let place = Place::new();
    let daemon = place.start(&mut place.simulator());
    fs::remove_file(place.socket()).unwrap();
    let _other = UnixListener::bind(place.socket()).unwrap();
    daemon.stop();
    assert!(place.socket().exists());

    // Somebody listens there, and a file that is no socket is left alone too.
    let text = refused(&mut place.simulator());
    assert!(text.contains("another process listens"), "{text}");
    fs::remove_file(place.socket()).unwrap();
    fs::write(place.socket(), "precious").unwrap();
    let text = refused(&mut place.simulator());
    assert!(text.contains("not a socket"), "{text}");
    assert_eq!(fs::read_to_string(place.socket()).unwrap(), "precious");
}

#[tokio::test]
async fn a_state_directory_has_one_daemon_and_a_damaged_store_is_kept() {
    if !is_ordinary_user("process::a_state_directory_has_one_daemon_and_a_damaged_store_is_kept") {
        return;
    }
    let place = Place::new();
    let daemon = place.start(&mut place.simulator());
    let text = refused(&mut place.simulator());
    assert!(text.contains("another process uses"), "{text}");
    daemon.stop();

    for slot in ["lkg.a", "lkg.b"] {
        fs::write(place.path("state/store").join(slot), "damaged").unwrap();
    }
    let text = refused(&mut place.simulator());
    assert!(text.contains("no usable configuration"), "{text}");
    let kept = fs::read_to_string(place.path("state/store/lkg.a")).unwrap();
    assert_eq!(kept, "damaged");
}

#[tokio::test]
async fn the_log_says_what_it_can_do_and_not_where_it_runs() {
    if !is_ordinary_user("process::the_log_says_what_it_can_do_and_not_where_it_runs") {
        return;
    }
    let place = Place::new();
    for (mode, read_only) in [("simulator", "false"), ("linux-readonly", "true")] {
        let mut command = place.local();
        command.args(["--mode", mode, "--state-dir"]);
        let daemon = place.start(command.arg(place.path("state")));
        let log = daemon.log();
        assert!(log.contains(&format!("mode=\"{mode}\"")), "{log}");
        assert!(log.contains(&format!("read_only={read_only}")), "{log}");
        assert!(log.contains("changes_host=false"), "{log}");
        assert_eq!(log.contains("tx.apply"), mode == "simulator", "{log}");
        let host = fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
        assert!(!log.contains(host.trim()), "{log}");
        assert!(!log.contains(place.directory.path().to_str().unwrap()));
        daemon.stop();
    }
}

#[tokio::test]
async fn what_core_says_at_the_end_is_not_in_the_log() {
    if !is_ordinary_user("process::what_core_says_at_the_end_is_not_in_the_log") {
        return;
    }
    const SENTINEL: &str = "text-that-only-the-peer-knows";
    let place = Place::new();
    let daemon = place.start(&mut place.simulator());
    let mut core = RawCore::connect(&place.socket()).await;
    let reason = Close {
        code: CloseCode::Shutdown,
        message: Some(Text::new(SENTINEL).unwrap()),
        protocols: Vec::new(),
    };
    core.link.close(reason).unwrap();
    end(core.link).await;
    daemon.wait_for_log("the session has ended by=\"core\" code=Shutdown");
    assert!(!daemon.log().contains(SENTINEL), "{}", daemon.log());
    daemon.stop();
}

#[tokio::test]
async fn a_start_that_fails_keeps_the_stored_events() {
    if !is_ordinary_user("process::a_start_that_fails_keeps_the_stored_events") {
        return;
    }
    let place = Place::new();
    let events = place.path("state/events.json");
    let saved =
        || -> SavedEvents { serde_json::from_str(&fs::read_to_string(&events).unwrap()).unwrap() };
    let daemon = place.start(&mut place.simulator());
    let mut core = RawCore::connect(&place.socket()).await;
    core.stage(uuid(100)).await;
    // It never says that it has the event about this.
    drop(core);
    daemon.stop();
    let before = saved();
    assert!(!before.events.is_empty());
    let kept = fs::read(&events).unwrap();

    fs::write(place.socket(), "not a socket").unwrap();
    for _ in 0..2 {
        let text = refused(&mut place.simulator());
        assert!(text.contains("cannot listen"), "{text}");
        assert_eq!(fs::read(&events).unwrap(), kept);
    }

    fs::remove_file(place.socket()).unwrap();
    let daemon = place.start(&mut place.simulator());
    assert!(!events.exists(), "the numbers would be used twice");
    daemon.stop();
    let after = saved();
    assert_eq!(after.stream_id, before.stream_id);
    assert!(after.events.starts_with(&before.events));
    assert!(after.last_seq >= before.last_seq);
}

#[tokio::test]
async fn a_file_that_only_has_the_name_of_the_stored_events_is_kept() {
    if !is_ordinary_user("process::a_file_that_only_has_the_name_of_the_stored_events_is_kept") {
        return;
    }
    let place = Place::new();
    let state = place.path("state");
    DirBuilder::new().mode(0o700).create(&state).unwrap();
    let events = state.join("events.json");
    // The last one has the right fields, and an acknowledged event that never was.
    let unfounded = json!({"stream_id": uuid(1), "acked": 1, "last_seq": 0, "events": []});
    for content in ["", "[]", "precious", "{\"a\": 1}", &unfounded.to_string()] {
        fs::write(&events, content).unwrap();
        for _ in 0..2 {
            let text = refused(&mut place.simulator());
            assert!(
                text.contains("events.json in the state directory"),
                "{text}"
            );
            assert!(!text.contains("precious"), "{text}");
            assert_eq!(fs::read_to_string(&events).unwrap(), content);
        }
    }
    // The refusal comes before anything else is made there.
    let mut names: Vec<_> = fs::read_dir(&state)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, ["events.json", "lock"]);

    fs::remove_file(&events).unwrap();
    place.start(&mut place.simulator()).stop();
    assert!(events.exists());
}

#[tokio::test]
async fn sessions_that_replace_each_other_do_not_pile_up() {
    if !is_ordinary_user("process::sessions_that_replace_each_other_do_not_pile_up") {
        return;
    }
    let place = Place::new();
    let daemon = place.start(&mut place.simulator());
    let before = daemon.open_files();
    // Nobody reads on these, and they stay open on this side.
    let mut connections = Vec::new();
    for _ in 0..200 {
        connections.push(connect_when_accepted(&place.socket()).await);
    }
    let mut core = RawCore::connect(&place.socket()).await;
    core.ask("status.get", json!({}))
        .await
        .into_result::<routerd_protocol::telemetry::Status>()
        .unwrap();
    // One session, and those that may be closing at the same time.
    let open = daemon.open_files();
    assert!(open <= before + 1 + 8, "{before} files, and then {open}");
    drop(connections);
    drop(core);
    daemon.stop();
}
