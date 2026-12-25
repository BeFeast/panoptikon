//! The daemon with `panoptikon-guard` as another process.

use std::fs::DirBuilder;
use std::os::unix::fs::DirBuilderExt;
use std::process::Child;
use std::time::{Duration, Instant};

use routerd_core_client::manager::Answer;
use routerd_protocol::transaction::{EndReason, TransactionState};
use serde_json::json;
use tokio::time::sleep;

use crate::base::{document, linux_json, variant};
use crate::core::{Core, RawCore};
use crate::daemon::{is_ordinary_user, refused, Place};

const APPROVER: &str = "secret of the approver";

struct Guard(Child);

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn a_separate_guard_reverts_and_a_restart_is_no_reboot() {
    if !is_ordinary_user("guarded::a_separate_guard_reverts_and_a_restart_is_no_reboot") {
        return;
    }
    let place = Place::new();
    DirBuilder::new()
        .mode(0o700)
        .create(place.path("runtime"))
        .unwrap();
    let command = || {
        let mut command = place.guarded();
        command
            .arg("--simulator-approver-file")
            .arg(place.secret("approver", APPROVER));
        command
    };
    assert!(refused(&mut command()).contains("panoptikon-guard settle"));
    for step in ["settle", "net"] {
        assert!(place.guard(step).status().unwrap().success(), "{step}");
    }
    let _guard = Guard(place.guard("run").spawn().unwrap());
    // Changes are blocked until the guard has seen the LKG running. Core reads the status of
    // an idle device only now and then, so a session from before that would stay blocked.
    let start = Instant::now();
    while !std::fs::read_to_string(place.path("runtime").join("boot-ok"))
        .is_ok_and(|boot| boot.contains("\"verify\":false"))
    {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "no verified boot"
        );
        sleep(Duration::from_millis(5)).await;
    }
    let mut daemon = place.start(&mut command());
    let mut core = Core::new(place.socket());

    // Nobody confirms.
    core.change(100, &linux_json(), 10).await;
    let ended = core.outcome(100).await;
    assert_eq!(ended.state, TransactionState::Reverted);
    assert_eq!(ended.reason, Some(EndReason::Deadline));

    // The window goes on without the daemon, and the next one can confirm.
    let before = core.change(101, &variant(1), 300).await;
    daemon.signal("KILL");
    assert!(!daemon.wait().success());
    let daemon = place.start(&mut command());
    let pending = loop {
        let pending = core.wait_for_confirm().await;
        // Core may not have noticed yet that the first daemon is gone.
        if pending.session_id != before.session_id {
            break pending;
        }
    };
    match core.confirm(&pending, APPROVER).await {
        Answer::Transaction(t) => assert_eq!(t.state, TransactionState::Confirmed),
        other => panic!("{other:?}"),
    }
    drop(core);
    let mut core = RawCore::connect(&place.socket()).await;
    let state = core.ask("state.observe", json!({})).await.result.unwrap();
    let expected = serde_json::to_value(document(&variant(1)).resources).unwrap();
    assert_eq!(state["resources"], expected);
    daemon.stop();
}
