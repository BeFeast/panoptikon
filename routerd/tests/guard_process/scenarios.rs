//! Deadlines, a stuck routerd and a store that hangs, with the clock and the lock of the
//! kernel. Each window is the shortest that the device accepts.

use std::fs;
use std::thread::sleep;
use std::time::Duration;

use routerd::clock::boottime;
use routerd_engine::guard::{FENCE_GRACE, LOCK_PATIENCE, RESET_PATIENCE};

use serde_json::Value;

use crate::place::{is_alive, kill, wait, Place, Process, Routerd};
use crate::worker::{make_gate, CTL_GATE, ERRORS, SLOW};

/// Time that this machine may need on top of a limit of the design, also when it is busy.
const SLACK: Duration = Duration::from_millis(1500);

fn sleep_until(time: Duration) {
    sleep(time.saturating_sub(boottime()));
}

/// Whether something still holds shortly before `limit`. A machine that is so busy that the
/// look itself comes too late proves nothing here. The time of the restore, which each test
/// checks as well, then has to do.
fn holds_until(limit: Duration, holds: impl FnOnce() -> bool) -> bool {
    sleep_until(limit - Duration::from_millis(500));
    holds() || boottime() >= limit
}

fn decided(state: &str, reason: Option<&str>) -> (String, Option<String>) {
    (state.to_owned(), reason.map(str::to_owned))
}

fn assert_at_rest(routerd: &mut Routerd) {
    let status = routerd.status();
    assert_eq!(status["drift"]["state"], "none", "{status}");
    assert!(status["write_block"].is_null(), "{status}");
    assert!(status["open_transaction"].is_null(), "{status}");
}

#[test]
fn an_unconfirmed_change_goes_back_at_the_deadline() {
    let place = Place::new();
    let mut guard = place.guard();
    let mut routerd = place.routerd_with_lkg();
    assert_eq!(routerd.ask("change 2 10"), "pending");
    let deadline = place.deadline();
    assert!(place.runs(2));
    let ack = fs::read_to_string(place.path("run/guard.ack")).unwrap();
    assert!(ack.contains(&deadline.as_millis().to_string()));
    assert!(
        holds_until(deadline, || place.runs(2)),
        "not before the deadline"
    );

    let restored = place.wait_for(1);
    assert!(restored >= deadline);
    // The guard looks at the deadline, and once in a second before.
    assert!(restored < deadline + Duration::from_secs(1) + SLACK);
    place.wait_until_closed();
    let ended = decided("reverted", Some("deadline"));
    assert_eq!(place.decisions(), [decided("confirmed", None), ended]);
    assert_eq!(place.lkg(), 1);
    // routerd was not in the way, so nothing happened to it.
    assert_at_rest(&mut routerd);
    assert!(guard.is_running() && !place.is_tainted() && !place.is_locked());
    assert_eq!(routerd.ask("change 3 300"), "pending");
}

/// `SIGSTOP` in the middle of an apply. A child of it is in another process group.
#[test]
fn a_stopped_routerd_is_killed_with_its_children() {
    let place = Place::new();
    let _guard = place.guard();
    let mut routerd = place.routerd_with_lkg();
    let child = routerd.ask("child");
    routerd.ask("at K6 stop");
    routerd.send("change 2 10");
    let deadline = place.deadline();
    assert!(holds_until(deadline + LOCK_PATIENCE, || {
        routerd.process.is_running() && is_alive(&child) && place.is_locked()
    }));

    assert!(!routerd.process.wait().success());
    let killed = boottime();
    assert!(killed >= deadline + LOCK_PATIENCE);
    let restored = place.wait_for(1);
    assert!(restored < deadline + LOCK_PATIENCE + FENCE_GRACE + SLACK);
    wait("end of the child", || (!is_alive(&child)).then_some(()));
    place.wait_until_closed();
    let ended = decided("reverted", Some("deadline"));
    assert_eq!(place.decisions().last(), Some(&ended));
    assert!(!place.is_tainted());
    assert_at_rest(&mut place.routerd());
}

/// The slot is written and nobody could say so. The guard must follow the slot.
#[test]
fn a_routerd_killed_after_the_commit_point_leaves_the_change_confirmed() {
    let place = Place::new();
    let _guard = place.guard();
    let mut routerd = place.routerd_with_lkg();
    assert_eq!(routerd.ask("change 2 10"), "pending");
    let deadline = place.deadline();
    routerd.ask("at K8 kill");
    routerd.send("confirm");
    assert!(!routerd.process.wait().success());
    assert_eq!(place.lkg(), 2);
    assert!(place.is_open(), "the cleanup is missing");

    place.wait_until_closed();
    assert!(boottime() >= deadline);
    assert_eq!(place.decisions(), vec![decided("confirmed", None); 2]);
    // Long enough for a guard that would still go back.
    sleep(Duration::from_secs(3));
    assert!(place.runs(2) && !place.is_tainted());
    assert_at_rest(&mut place.routerd());
}

/// routerd has the lock, and neither it nor the lock goes away. The I/O thread of the guard
/// is blocked in the kernel too.
fn hang_in_confirm(at: Option<&str>) -> (Place, Process) {
    let place = Place::new();
    let guard = place.gated_guard();
    let mut routerd = place.routerd_with_lkg();
    assert_eq!(routerd.ask("change 2 10"), "pending");
    let deadline = place.deadline();
    // The guard has loaded the way back when it has acknowledged.
    sleep_until(deadline - Duration::from_secs(4));
    routerd.ask("keep-lock");
    match at {
        Some(at) => {
            routerd.ask(at);
        }
        None => make_gate(&place.path("gate")),
    }
    routerd.send("confirm");
    let limit = deadline + LOCK_PATIENCE + FENCE_GRACE;
    assert!(
        holds_until(limit, || place.runs(2)),
        "the guard waits for the lock"
    );
    assert!(place.path("gate").exists() && place.is_locked());

    let restored = place.wait_for(1);
    assert!(restored >= limit, "{restored:?} {limit:?}");
    assert!(restored < limit + SLACK, "{restored:?} {limit:?}");
    assert!(place.is_tainted());
    assert!(!routerd.process.wait().success(), "it was killed");
    // Nothing moves as long as the store hangs.
    sleep(Duration::from_secs(2));
    assert!(place.runs(1) && place.is_open() && place.is_locked());
    assert!(place.reset_request().is_none());
    (place, guard)
}

fn recover(place: &Place) -> fs::File {
    let gate = place.open_gate();
    kill(&fs::read_to_string(place.path("holder")).unwrap());
    place.wait_until_closed();
    gate
}

#[test]
fn a_hung_store_does_not_delay_the_live_restore() {
    // K8 is the first write of a confirm. It never happens.
    let (place, mut guard) = hang_in_confirm(None);
    let _gate = recover(&place);
    assert_eq!(place.lkg(), 1);
    let ended = decided("reverted", Some("deadline"));
    assert_eq!(place.decisions().last(), Some(&ended));
    wait("clean marker", || (!place.is_tainted()).then_some(()));
    assert!(guard.is_running() && place.runs(1));
    let mut routerd = place.routerd();
    assert_at_rest(&mut routerd);
    assert_eq!(routerd.ask("change 3 300"), "pending");
}

/// The same with the slot on the disk. The store says `confirmed`, the device runs the
/// configuration before, and only a person can tell what is right.
#[test]
fn a_confirm_that_landed_in_a_hung_store_is_drift_and_blocks_changes() {
    let (place, _guard) = hang_in_confirm(Some("at K8 hang"));
    let _gate = recover(&place);
    assert_eq!(place.lkg(), 2);
    assert_eq!(place.decisions(), vec![decided("confirmed", None); 2]);
    sleep(Duration::from_secs(2));
    assert!(place.runs(1), "nobody changes it unasked");
    assert!(place.is_tainted());
    let mut routerd = place.routerd();
    let status = routerd.status();
    assert_eq!(status["drift"]["state"], "detected", "{status}");
    assert_eq!(status["write_block"], "store_unavailable", "{status}");
    assert_eq!(status["revision"]["confirmed_generation"], 2, "{status}");
    assert_eq!(routerd.ask("change 3 300"), "refused store_unavailable");
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|error| panic!("{error}: {text}"))
}

/// The state of `a_confirm_that_landed...`, seen and decided with `ctl`.
fn landed() -> (Place, Process, fs::File) {
    let (place, guard) = hang_in_confirm(Some("at K8 hang"));
    let before = place.files();
    // Something else has the engine lock.
    let (first, text) = place.gated_ctl("lkg");
    assert_eq!(first, "refused");
    assert!(text.contains("engine lock"), "{text}");
    // Then only the store is in the way.
    kill(&fs::read_to_string(place.path("holder")).unwrap());
    for side in ["lkg", "running"] {
        let (first, text) = place.gated_ctl(side);
        assert_eq!(first, "refused");
        assert!(text.contains("the store does not answer"), "{text}");
    }
    let (code, text) = place.gated_ctl("status");
    let status = json(&text);
    assert_eq!(code, "3", "{status}");
    assert!(status["taint"]["transaction_id"].is_string(), "{status}");
    assert_eq!(status["write_block"]["code"], "store_unavailable");
    let unknown = status["unknown"].as_array().unwrap();
    for what in ["lkg", "open_transaction", "outcomes", "running"] {
        let found = unknown.iter().any(|unknown| unknown["what"] == what);
        assert!(found, "{what} {status}");
    }
    assert!(place.path("gate").exists(), "it still hangs");
    assert_eq!(place.files(), before);
    assert!(place.runs(1) && place.is_open());

    let gate = place.open_gate();
    place.wait_until_closed();
    // The change is closed. The last file of that is the acknowledgement.
    wait("end of the cleanup", || {
        (!place.path("run/guard.ack").exists()).then_some(())
    });
    let before = place.files();
    let (code, text) = place.ctl(&["status", "--json"]);
    let status = json(&text);
    assert_eq!(code, 0, "{status}");
    assert_eq!(status["format"], 1);
    assert_eq!(status["lkg"]["generation"], 2, "{status}");
    assert_eq!(status["running"]["generation"], 1, "{status}");
    assert_eq!(status["running"]["is_lkg"], false);
    assert!(status["taint"]["transaction_id"].is_string(), "{status}");
    assert!(status["open_transaction"].is_null(), "{status}");
    assert_eq!(status["write_block"]["code"], "store_unavailable");
    assert_eq!(status["routerd_running"], false);
    let last = status["outcomes"].as_array().unwrap().last().unwrap();
    assert_eq!(last["event"]["state"], "confirmed", "{status}");
    let (code, text) = place.ctl(&["status"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("generation 1, which is NOT"), "{text}");
    assert!(text.contains("--keep running"), "{text}");

    // The boot selected another generation. A network step does not touch the device.
    assert!(!place.step("net").success());
    // Nobody can tell whether routerd runs.
    fs::write(place.path("run/routerd.pid"), "damaged").unwrap();
    let (code, text) = place.ctl(&["status", "--json"]);
    let status = json(&text);
    assert_eq!(code, 3, "{status}");
    assert!(status["routerd_running"].is_null(), "{status}");
    assert_eq!(status["unknown"][0]["what"], "routerd", "{status}");
    let (code, text) = place.ctl(&["resolve", "--keep", "running"]);
    assert_eq!(code, 1);
    assert!(text.contains("cannot tell whether routerd"), "{text}");

    // Its generations are in memory.
    let mut routerd = place.routerd();
    let (code, text) = place.ctl(&["resolve", "--keep", "running"]);
    assert_eq!(code, 1);
    assert!(text.contains("routerd is running"), "{text}");
    routerd.process.kill();
    assert_eq!(place.ctl(&["resolve"]).0, 2, "there is no default side");
    assert_eq!(place.files(), before);
    (place, guard, gate)
}

/// After a decision the guard leaves the device alone and changes work again.
fn assert_resolved(place: &Place, guard: &mut Process, runs: u64, generation: u64) {
    assert!(place.runs(runs) && !place.is_tainted());
    assert_eq!(place.lkg(), generation);
    // Long enough for a guard that would still do something.
    sleep(Duration::from_secs(3));
    assert!(place.runs(runs) && guard.is_running());
    assert!(place.step("net").success(), "it selects the LKG");
    assert!(place.runs(runs));
    let (code, text) = place.ctl(&["status", "--json"]);
    let status = json(&text);
    assert_eq!(code, 0, "{status}");
    assert_eq!(status["running"]["is_lkg"], true, "{status}");
    assert!(status["taint"].is_null() && status["write_block"].is_null());
    let (code, text) = place.ctl(&["resolve", "--keep", "lkg"]);
    assert_eq!(code, 1);
    assert!(text.contains("nothing to decide"), "{text}");

    let mut routerd = place.routerd();
    assert_at_rest(&mut routerd);
    assert_eq!(
        routerd.status()["revision"]["confirmed_generation"],
        generation
    );
    assert_eq!(routerd.ask("change 3 300"), "pending");
    let (_, text) = place.ctl(&["status", "--json"]);
    let status = json(&text);
    let open = &status["open_transaction"];
    assert_eq!(open["phase"], "applied", "{status}");
    assert!(open["remaining_ms"].as_u64().unwrap() > 0, "{status}");
    assert!(status["write_block"].is_null(), "{status}");
    assert_eq!(status["running"]["generation"], generation + 1, "{status}");
    assert_eq!(routerd.ask("confirm"), "confirmed");
    assert!(place.runs(3));
    assert_eq!(place.lkg(), generation + 1);
    assert_at_rest(&mut routerd);
}

#[test]
fn an_operator_can_load_the_configuration_of_the_store() {
    let (place, mut guard, _gate) = landed();
    let (code, text) = place.ctl(&["resolve", "--keep", "lkg"]);
    assert_eq!(code, 0, "{text}");
    assert_resolved(&place, &mut guard, 2, 2);
}

#[test]
fn an_operator_can_keep_the_configuration_that_runs() {
    let (place, mut guard, _gate) = landed();
    let (code, text) = place.ctl(&["resolve", "--keep", "running"]);
    assert_eq!(code, 0, "{text}");
    assert_resolved(&place, &mut guard, 1, 3);
}

/// A routerd with its guard inside does not know the engine lock. It would settle the store
/// and take the same generation number.
#[test]
fn no_routerd_starts_during_a_decision() {
    let (place, _guard, _gate) = landed();
    make_gate(&place.path(CTL_GATE));
    let ctl = place.start_gated_ctl("running-alone");
    // By then it has the engine lock and has opened the store.
    let reached = place.path(CTL_GATE).with_extension("reached");
    wait("first write of the decision", || {
        reached.exists().then_some(())
    });
    let before = place.files();
    let mut embedded = place.embedded("messages");
    assert!(!embedded.wait().success());
    let messages = fs::read_to_string(place.path("messages")).unwrap();
    assert!(messages.contains("another process uses"), "{messages}");
    assert_eq!(place.files(), before);

    let _open = place.open_gate_named(CTL_GATE);
    let (first, text) = place.answer_of(ctl);
    assert_eq!(first, "0", "{text}");
    assert!(place.runs(1) && !place.is_tainted() && place.lkg() == 3);
    assert_at_rest(&mut place.routerd());
}

/// The slot that the boot selected is damaged before the network step. The other one names an
/// older generation, which may open what was closed since.
#[test]
fn a_network_step_without_the_selected_slot_loads_the_recovery_profile() {
    let place = Place::new();
    let mut guard = place.guard();
    let mut routerd = place.routerd_with_lkg();
    routerd.process.kill();
    guard.kill();
    place.forget_runtime();
    assert!(place.step("settle").success());
    // The first confirm went to the second slot.
    fs::write(place.path("state/store/lkg.b"), "damaged").unwrap();
    assert_eq!(place.lkg_in("state/store/lkg.a"), 0);
    assert!(place.step("net").success());
    let live = fs::read_to_string(place.path("run/simulated-device")).unwrap();
    assert_eq!(json(&live)["recovery"], true, "{live}");
}

/// Whoever interrupts `ctl` also ends the process that does its work.
#[test]
fn a_worker_ends_with_the_process_that_waits_for_it() {
    let place = Place::new();
    let mut parent = place.parent();
    let follower = wait("follower", || {
        fs::read_to_string(place.path("follower")).ok()
    });
    assert!(is_alive(&follower));
    parent.kill();
    wait("end of the follower", || {
        (!is_alive(&follower)).then_some(())
    });
}

/// A confirm does not change what the boot selected.
#[test]
fn a_network_step_leaves_a_running_device_alone() {
    let place = Place::new();
    let _guard = place.guard();
    let mut routerd = place.routerd_with_lkg();
    assert!(!place.step("net").success());
    assert!(place.runs(1));
    assert_at_rest(&mut routerd);
}

#[test]
fn ctl_says_what_it_cannot_do() {
    let place = Place::new();
    let files = place.files();
    let (code, text) = place.ctl(&["resolve", "--keep", "lkg"]);
    assert_eq!(code, 1);
    assert!(text.contains("nothing to decide"), "{text}");
    assert_eq!(place.files(), files);
    fs::rename(place.path("state"), place.path("elsewhere")).unwrap();
    let (code, text) = place.ctl(&["status"]);
    assert_eq!(code, 3, "{text}");
    assert!(text.contains("cannot tell"), "{text}");
    assert!(text.contains("cannot open the store"), "{text}");
    assert!(!place.path("state").exists(), "nothing is created");
}

/// The second guard starts next to one that does not end, and takes its place later.
#[test]
fn a_guard_that_had_to_start_next_to_another_becomes_the_only_one() {
    let place = Place::new();
    let mut first = place.guard();
    first.stop();
    let mut second = place.guard();
    // Longer than it waits for the first one.
    sleep(Duration::from_secs(8));
    assert!(second.is_running() && place.has_guard());
    first.kill();
    wait("lock of the second guard", || {
        place.has_guard().then_some(())
    });
    assert!(!place.step("settle").success(), "a guard runs");
    second.kill();
    assert!(!place.has_guard());
}

/// The timer finds a change that no guard watches any more.
#[test]
fn a_check_reverts_when_no_guard_runs() {
    let place = Place::new();
    let mut guard = place.guard();
    assert!(place.step("check").success(), "it leaves it to the guard");
    assert!(!place.step("settle").success(), "this is not a boot");
    let mut routerd = place.routerd_with_lkg();
    assert_eq!(routerd.ask("change 2 10"), "pending");
    guard.kill();
    assert!(place.step("check").success());
    assert!(place.runs(2), "the window is open");
    let deadline = place.deadline();
    sleep_until(deadline + Duration::from_millis(50));
    assert!(place.runs(2), "nobody was there");
    assert!(place.step("check").success());
    assert!(place.runs(1) && !place.is_open());
    assert_at_rest(&mut routerd);

    // A check does not stay, so it does not promise a revert.
    routerd.send("change 3 10");
    wait("open change", || place.is_open().then_some(()));
    let check = std::thread::scope(|scope| {
        let checks = scope.spawn(|| {
            while place.is_open() {
                assert!(place.step("check").success());
                assert!(!place.path("run/guard.ack").exists());
                sleep(Duration::from_millis(200));
            }
        });
        checks.join()
    });
    assert!(check.is_ok());
    assert!(place.runs(1));
    assert_eq!(place.decisions().last().unwrap().0, "failed");
}

/// A boot in the middle of a change selects the LKG, and says nothing about the clock.
#[test]
fn a_boot_closes_an_open_change() {
    let place = Place::new();
    let mut guard = place.guard();
    let mut routerd = place.routerd_with_lkg();
    assert_eq!(routerd.ask("change 2 300"), "pending");
    routerd.process.kill();
    guard.kill();
    place.forget_runtime();
    assert!(place.step("settle").success());
    assert!(!place.is_open());
    assert_eq!(
        place.decisions().last(),
        Some(&decided("reverted", Some("reboot")))
    );
    assert!(place.step("net").success());
    assert!(place.runs(1));
    let _guard = place.guard();
    assert_at_rest(&mut place.routerd());
}

/// The way back is only in a store that hangs. The guard asks for a reset once. The test does
/// the reset, first with the store still hanging and then with one that works.
#[test]
fn a_revert_that_is_impossible_asks_for_one_reset_and_the_boot_ends_safely() {
    let place = Place::new();
    let mut guard = place.guard();
    let mut routerd = place.routerd_with_lkg();
    assert_eq!(routerd.ask("change 2 10"), "pending");
    let deadline = place.deadline();
    let id = place.record("state/store/tx.json").unwrap()["transaction_id"].clone();
    guard.kill();
    make_gate(&place.path("gate"));
    let mut blind = place.start_gated_guard();
    assert!(holds_until(deadline + RESET_PATIENCE, || {
        place.reset_request().is_none()
    }));
    let asked = wait("request for a reset", || place.reset_request());
    assert!(boottime() >= deadline + RESET_PATIENCE);
    assert_eq!(asked.1["transaction_id"], id);
    sleep(Duration::from_secs(5));
    assert_eq!(place.reset_request(), Some(asked), "it is written once");
    // It has changed nothing else and goes on.
    assert!(blind.is_running() && place.runs(2) && place.is_open());

    routerd.process.kill();
    blind.kill();
    place.forget_runtime();
    place.gated_boot();
    let live = || fs::read_to_string(place.path("run/simulated-device")).unwrap();
    assert_eq!(json(&live())["recovery"], true);
    let mut guard = place.start_gated_guard();
    wait("guard", || place.has_guard().then_some(()));
    sleep(Duration::from_secs(5));
    assert!(guard.is_running() && place.reset_request().is_none());
    assert_eq!(json(&live())["recovery"], true);
    assert!(place.path("gate").exists() && place.is_open());

    let _gate = place.open_gate();
    guard.kill();
    place.forget_runtime();
    assert!(place.step("settle").success());
    assert!(place.step("net").success());
    assert!(place.runs(1) && !place.is_open());
    let ended = decided("reverted", Some("reboot"));
    assert_eq!(place.decisions().last(), Some(&ended));
    let _guard = place.guard();
    assert_at_rest(&mut place.routerd());
    assert!(place.reset_request().is_none());
}

/// A guard without a copy in memory has to read everything from a slow store. It must not
/// take that for one that hangs.
#[test]
fn a_slow_store_is_enough_for_a_revert() {
    let place = Place::new();
    let mut guard = place.guard();
    let mut routerd = place.routerd_with_lkg();
    assert_eq!(routerd.ask("change 2 10"), "pending");
    let deadline = place.deadline();
    guard.kill();
    fs::write(place.path(SLOW), "").unwrap();
    let _slow = place.gated_guard();
    let restored = place.wait_for(1);
    assert!(restored >= deadline);
    place.wait_until_closed();
    assert!(place.reset_request().is_none());
    let ended = decided("reverted", Some("deadline"));
    assert_eq!(place.decisions().last(), Some(&ended));
}

/// Somebody runs the network step by hand in the window of a change. The device has booted
/// the last-known-good configuration, so that would be loaded over the candidate.
#[test]
fn a_network_step_leaves_an_open_change_alone() {
    let place = Place::new();
    let mut guard = place.guard();
    let mut routerd = place.routerd_with_lkg();
    routerd.process.kill();
    guard.kill();
    place.forget_runtime();
    assert!(place.step("settle").success());
    assert!(place.step("net").success());
    let mut guard = place.guard();
    let mut routerd = place.routerd();
    assert!(place.runs(1));

    assert_eq!(routerd.ask("change 2 300"), "pending");
    let files = place.files();
    let (code, text) = place.net();
    assert_eq!(code, 4, "{text}");
    assert!(text.contains("a change is open"), "{text}");
    assert_eq!(place.files(), files);
    assert!(place.runs(2));
    assert_eq!(routerd.ask("confirm"), "confirmed");
    assert!(place.runs(2) && place.lkg() == 2);
    let (code, text) = place.net();
    assert_eq!(code, 4, "{text}");
    assert!(text.contains("has changed since the boot"), "{text}");

    // Nobody can read which change it is. A guard would revert it, so there is none.
    assert_eq!(routerd.ask("change 3 300"), "pending");
    guard.kill();
    fs::write(place.path("state/store/tx.json"), "damaged").unwrap();
    for acknowledged in [true, false] {
        if !acknowledged {
            fs::remove_file(place.path("run/guard.ack")).unwrap();
        }
        let files = place.files();
        let (code, text) = place.net();
        assert_eq!(code, 4, "{text}");
        assert!(text.contains("a change is open"), "{text}");
        assert_eq!(place.files(), files);
        assert!(place.runs(3));
    }

    // At a boot the same file is no obstacle.
    routerd.process.kill();
    place.forget_runtime();
    assert!(place.step("settle").success());
    let (code, text) = place.net();
    assert_eq!(code, 0, "{text}");
    assert!(place.runs(2) && !place.is_open());
    let _guard = place.guard();
    assert_at_rest(&mut place.routerd());
}

/// The store of the guard returns errors for the slots. Two are too few to give up, and the
/// slot names the candidate. If they do not end, the limit is that of a store that hangs.
#[test]
fn a_read_error_is_repeated_and_a_broken_store_is_given_up_in_time() {
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let place = Place::new();
            let _guard = place.gated_guard();
            let mut routerd = place.routerd_with_lkg();
            assert_eq!(routerd.ask("change 2 10"), "pending");
            routerd.ask("at K8 kill");
            routerd.send("confirm");
            assert!(!routerd.process.wait().success());
            assert!(place.lkg() == 2 && place.is_open());
            // The guard has its copy and reads no slot before the deadline.
            fs::write(place.path(ERRORS), "2").unwrap();
            place.wait_until_closed();
            assert_eq!(fs::read_to_string(place.path(ERRORS)).unwrap(), "0");
            assert_eq!(place.decisions(), vec![decided("confirmed", None); 2]);
            sleep(Duration::from_secs(2));
            assert!(place.runs(2) && !place.is_tainted());
        });
        scope.spawn(|| {
            let place = Place::new();
            let _guard = place.gated_guard();
            let mut routerd = place.routerd_with_lkg();
            assert_eq!(routerd.ask("change 2 10"), "pending");
            let deadline = place.deadline();
            fs::write(place.path(ERRORS), "1000000").unwrap();
            let restored = place.wait_for(1);
            assert!(restored >= deadline);
            let limit = deadline + LOCK_PATIENCE + FENCE_GRACE + SLACK;
            assert!(restored < limit, "{restored:?} {limit:?}");
            assert!(place.is_tainted() && place.is_open());
            fs::remove_file(place.path(ERRORS)).unwrap();
            place.wait_until_closed();
            wait("clean marker", || (!place.is_tainted()).then_some(()));
            let ended = decided("reverted", Some("deadline"));
            assert_eq!(place.decisions().last(), Some(&ended));
        });
    });
}

/// Both slots are damaged, and nothing else is wrong. The same store means the recovery profile
/// at a boot.
#[test]
fn a_network_step_leaves_a_running_device_alone_if_the_store_is_in_doubt() {
    let place = Place::new();
    let mut guard = place.guard();
    let mut routerd = place.routerd_with_lkg();
    routerd.process.kill();
    guard.kill();
    let slots = ["state/store/lkg.a", "state/store/lkg.b"].map(|name| {
        let path = place.path(name);
        (path.clone(), fs::read(path).unwrap())
    });
    let damage = || {
        for (path, _) in &slots {
            fs::write(path, "damaged").unwrap();
        }
    };
    place.forget_runtime();
    assert!(place.step("settle").success());
    assert!(place.step("net").success() && place.runs(1));
    damage();
    let files = place.files();
    let (code, text) = place.net();
    assert_eq!(code, 4, "{text}");
    assert!(text.contains("cannot be read"), "{text}");
    assert!(place.files() == files && place.runs(1));

    for (path, content) in &slots {
        fs::write(path, content).unwrap();
    }
    place.forget_runtime();
    assert!(place.step("settle").success());
    damage();
    let (code, text) = place.net();
    assert_eq!(code, 0, "{text}");
    let live = fs::read_to_string(place.path("run/simulated-device")).unwrap();
    assert_eq!(json(&live)["recovery"], true, "{live}");
}

/// `running` cannot be written. The device gets its configuration all the same, and the log
/// says it. A check of a timer does not write the file either.
#[test]
fn a_running_file_that_cannot_be_written_is_reported() {
    let place = Place::new();
    let running = place.path("run/running");
    fs::remove_file(&running).unwrap();
    assert!(place.step("check").success());
    assert!(
        !running.exists(),
        "a check does not say that the device runs"
    );

    fs::create_dir(&running).unwrap();
    let (code, text) = place.net();
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("cannot record that the device runs"),
        "{text}"
    );
    fs::remove_dir(&running).unwrap();
    let _guard = place.guard();
    wait("running file", || running.exists().then_some(()));
}

/// The guard runs and has the way back in memory. After a reset it must not use it.
#[test]
fn a_factory_reset_ends_an_open_change_and_nothing_restores_it() {
    let place = Place::new();
    let _guard = place.guard();
    let mut routerd = place.routerd_with_lkg();
    assert_eq!(routerd.ask("change 2 300"), "pending");
    routerd.process.kill();
    let backup = place.path("backup");
    let backup = backup.to_str().unwrap();
    let (code, text) = place.ctl(&["backup", "--output", backup]);
    assert_eq!(code, 0, "{text}");
    let (code, text) = place.ctl(&["import", "--input", backup, "--unsigned"]);
    assert!(code == 1 && text.contains("a change is open"), "{text}");
    assert!(place.is_open() && place.runs(2));

    let (code, text) = place.ctl(&["factory-reset", "--yes"]);
    assert_eq!(code, 0, "{text}");
    assert!(!place.is_open());
    // The guard looks every second.
    sleep(Duration::from_secs(2));
    let live = fs::read_to_string(place.path("run/simulated-device")).unwrap();
    let live: Value = serde_json::from_str(&live).unwrap();
    assert_eq!(live["recovery"], true);
    assert!(!place.runs(1) && !place.runs(2));
    assert_eq!(place.lkg(), 0);
}
