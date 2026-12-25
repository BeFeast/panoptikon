//! Deadlines, a stuck routerd and a store that hangs, with the clock and the lock of the
//! kernel. Each window is the shortest that the device accepts.

use std::fs;
use std::thread::sleep;
use std::time::Duration;

use routerd::clock::boottime;
use routerd_engine::guard::{FENCE_GRACE, LOCK_PATIENCE};

use crate::place::{is_alive, kill, wait, Place, Process, Routerd};
use crate::worker::make_gate;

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
    // The guard looks once in a second.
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
    // What a reboot does to tmpfs.
    for entry in fs::read_dir(place.path("run")).unwrap() {
        fs::remove_file(entry.unwrap().path()).unwrap();
    }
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
