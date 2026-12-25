//! When the guard asks for a reset of the machine, and above all when it does not.

use std::time::Duration;

use routerd_engine::guard::{GuardState, Report, FENCE_GRACE, RESET_ATTEMPTS, RESET_PATIENCE};
use routerd_engine::host::{File, Target};
use routerd_engine::settle::{RecoveryReason, SafeState};
use routerd_engine::simulated_host::DiskFault;
use routerd_engine::Host;
use routerd_protocol::common::ResourceKind;
use routerd_protocol::transaction::TransactionState;

use crate::storage::hang_in_confirm;
use crate::support::*;

/// Much longer than the guard waits before it asks.
const LONG: Duration = Duration::from_secs(900);

/// Let the guard work for some time, and look at every report.
fn guard_for(world: &mut World, time: Duration, mut check: impl FnMut(&World, &Report)) {
    let end = world.now() + time;
    while world.now() < end {
        let report = world.poll_guard().unwrap();
        check(world, &report);
        world
            .host
            .advance(report.next.max(ms(1)).min(end - world.now()));
    }
}

fn never_asks(world: &mut World, time: Duration, what: &str) {
    guard_for(world, time, |world, report| {
        assert!(!report.reset, "{what}");
        assert_eq!(world.host.peek(File::ResetRequest), None, "{what}");
    });
}

/// A change is open, the guard has just been restarted, and the store has a fault. Nothing
/// has the lock.
fn blind(target: Target, fault: DiskFault) -> World {
    let mut world = World::new(target);
    world.pending(100, &candidate(target, 1));
    world.kill_guard();
    world.host.set_fault(Some(fault));
    world.start_guard();
    world
}

fn until_deadline(world: &World) -> Duration {
    let ack = world.host.peek(File::GuardAck).unwrap();
    let sealed: serde_json::Value = serde_json::from_str(&ack).unwrap();
    ms(sealed["record"]["deadline_ms"].as_u64().unwrap()) - world.now()
}

/// The time until the guard asks.
fn time_until_asked(world: &mut World) -> Duration {
    let begin = world.now();
    loop {
        let report = world.poll_guard().unwrap();
        assert_eq!(report.reset, world.host.peek(File::ResetRequest).is_some());
        if report.reset {
            return world.now() - begin;
        }
        assert!(world.now() - begin < LONG, "the guard does not ask");
        world.host.advance(report.next.max(ms(1)));
    }
}

/// The store does not answer or answers with errors only, and there is no copy in memory.
#[test]
fn an_impossible_revert_asks_once() {
    for target in TARGETS {
        for fault in [DiskFault::Hung, DiskFault::Unreadable] {
            let what = format!("{target:?} {fault:?}");
            let mut world = blind(target, fault);
            let window = until_deadline(&world);
            never_asks(&mut world, window, &what);
            let time = time_until_asked(&mut world);
            assert!(time >= RESET_PATIENCE, "{what}: {time:?}");
            assert!(time < RESET_PATIENCE + secs(2), "{what}: {time:?}");
            let request = world.host.peek(File::ResetRequest);
            assert!(request.as_ref().unwrap().contains(uuid(100).as_str()));
            guard_for(&mut world, LONG, |world, report| {
                assert!(report.reset && report.state == GuardState::Restoring);
                assert_eq!(world.host.peek(File::ResetRequest), request, "{what}");
            });
            assert!(world.runs(&candidate(target, 1)), "nothing else is done");
        }
    }
}

/// A guard that ends right before the request is written, or right after it.
#[test]
fn a_guard_that_ends_around_the_request_leaves_exactly_one() {
    let target = Target::Linux;
    let mut world = blind(target, DiskFault::Hung);
    let window = until_deadline(&world);
    never_asks(&mut world, window + RESET_PATIENCE - ms(1), "early");
    world.kill_guard();
    world.start_guard();
    // The next one cannot know since when the store hangs, so it begins again.
    let time = time_until_asked(&mut world);
    assert!(time >= RESET_PATIENCE && time < RESET_PATIENCE + secs(2));

    let request = world.host.peek(File::ResetRequest);
    world.kill_guard();
    world.start_guard();
    guard_for(&mut world, LONG, |world, _| {
        assert_eq!(world.host.peek(File::ResetRequest), request);
    });
    assert!(world.poll_guard().unwrap().reset);
}

/// The disk comes back shortly before the guard would ask.
#[test]
fn a_stall_that_ends_does_not_ask() {
    for target in TARGETS {
        let mut world = blind(target, DiskFault::Hung);
        let window = until_deadline(&world);
        never_asks(&mut world, window + RESET_PATIENCE - secs(1), "stall");
        world.host.recover(false);
        never_asks(&mut world, LONG, "after the stall");
        assert!(world.runs(&base_doc(target)));
        assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    }
}

/// After a pause of the whole machine the disk may need a moment, and much time has passed.
#[test]
fn a_pause_of_the_machine_is_no_reason() {
    let mut world = blind(Target::Linux, DiskFault::Hung);
    let window = until_deadline(&world);
    world.host.advance(window);
    for _ in 1..RESET_ATTEMPTS {
        assert!(!world.poll_guard().unwrap().reset);
        world.host.advance(LONG);
    }
    assert!(world.poll_guard().unwrap().reset);

    // Without a clock nobody knows how long it lasts.
    let mut world = blind(Target::Linux, DiskFault::Hung);
    world.host.set_clock_readable(false);
    for _ in 0..1000 {
        assert!(!world.poll_guard().unwrap().reset);
    }
    assert_eq!(world.host.peek(File::ResetRequest), None);
}

/// The live state is the LKG, whatever the store does. That needs no reset, also if another
/// guard has restored it.
#[test]
fn a_live_state_that_was_restored_from_memory_does_not_ask() {
    for target in TARGETS {
        let mut world = hang_in_confirm(target);
        never_asks(&mut world, LONG, "the same guard");
        world.kill_guard();
        world.start_guard();
        never_asks(&mut world, LONG, "the next guard");
        assert_eq!(
            world.poll_guard().unwrap().state,
            GuardState::RestoredLive,
            "{target:?}"
        );
        assert!(world.runs(&base_doc(target)));
        // The write of the confirm lands. An operator decides about that, and no reset does.
        world.host.recover(true);
        world.engine = None;
        world.converge();
        assert_eq!(world.lkg(), 2);
        assert!(world.host.peek(File::Taint).is_some());
        never_asks(&mut world, LONG, "tainted");
        assert!(world.runs(&base_doc(target)));
    }
}

/// The marker is written before the restore. It does not say that the restore has worked.
#[test]
fn a_marker_of_a_restore_that_failed_does_not_stop_the_request() {
    let target = Target::Linux;
    let mut world = World::new(target);
    world.pending(100, &candidate(target, 1));
    world.poll_guard();
    let window = until_deadline(&world);
    world.host.set_fault(Some(DiskFault::Hung));
    world.live.lock().faults_mut().ignore = Some(ResourceKind::FirewallNat);
    world.host.advance(window + FENCE_GRACE);
    assert_eq!(world.poll_guard().unwrap().state, GuardState::Restoring);
    assert!(world.host.peek(File::Taint).is_some());
    world.kill_guard();
    world.start_guard();
    assert!(time_until_asked(&mut world) >= RESET_PATIENCE);
}

/// The device refuses a restore while the store works. The guard goes on, and the reboot that
/// local policy may allow for this is another decision. A store that answers now and then
/// also starts the time again.
#[test]
fn a_device_that_refuses_the_restore_does_not_ask_while_the_store_answers() {
    let target = Target::Linux;
    let mut world = World::new(target);
    world.pending(100, &candidate(target, 1));
    world.poll_guard();
    world.live.lock().faults_mut().ignore = Some(ResourceKind::FirewallNat);
    let window = until_deadline(&world);
    world.host.advance(window);
    never_asks(&mut world, LONG, "the store works");
    assert_eq!(world.outcome(100), Some(TransactionState::Failed));
    for _ in 0..10 {
        world.host.set_fault(Some(DiskFault::Hung));
        never_asks(&mut world, secs(50), "it hangs");
        world.host.recover(false);
        // The longest time between two attempts.
        never_asks(&mut world, secs(61), "it answers");
    }
}

/// No change is open, or its window is.
#[test]
fn a_hung_store_alone_is_no_reason() {
    for target in TARGETS {
        let mut world = World::new(target);
        world.host.set_fault(Some(DiskFault::Hung));
        never_asks(&mut world, LONG, "at rest");
        world.kill_guard();
        world.start_guard();
        never_asks(&mut world, LONG, "at rest, restarted");

        // Right after a boot, before the guard has compared anything.
        let mut world = World::new(target);
        world.boot();
        world.host.set_fault(Some(DiskFault::Hung));
        never_asks(&mut world, LONG, "after a boot");

        let mut world = blind(target, DiskFault::Hung);
        let window = until_deadline(&world);
        guard_for(&mut world, window, |world, report| {
            assert_eq!(report.state, GuardState::Unready);
            assert!(!report.reset && world.runs(&candidate(target, 1)));
        });
    }
}

/// The disk is still bad after the reset. The device stays in the recovery profile, and when
/// the disk is replaced or works again, the next boot has the LKG.
#[test]
fn a_reset_with_a_bad_disk_ends_in_the_recovery_profile() {
    for target in TARGETS {
        for fault in [DiskFault::Hung, DiskFault::Unreadable] {
            let mut world = blind(target, fault);
            let window = until_deadline(&world);
            world.host.advance(window);
            time_until_asked(&mut world);
            for _ in 0..2 {
                let settled = world.boot();
                assert!(
                    matches!(
                        settled.state,
                        SafeState::Recovery(RecoveryReason::Store(_) | RecoveryReason::NoLkg)
                    ),
                    "{settled:?}"
                );
                guard_for(&mut world, LONG, |world, report| {
                    assert_eq!(report.state, GuardState::Recovery);
                    assert!(!report.reset && world.live.lock().in_recovery());
                });
                assert_eq!(world.host.peek(File::ResetRequest), None);
            }
            world.host.set_fault(None);
            world.boot();
            world.converge();
            world.assert_at_rest();
            assert_eq!(world.lkg(), 1);
            assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
        }
    }
}

/// The disk is good enough for the boot and fails right after it. `tx.json` can even be left,
/// because the settle step could not remove it. The LKG runs, and a reset would change
/// nothing, so there is none until somebody applies another change.
#[test]
fn a_disk_that_fails_after_every_boot_does_not_cause_a_loop() {
    for target in TARGETS {
        for writable in [true, false] {
            if target == Target::OpenWrt && !writable {
                continue; // The recovery profile, as above.
            }
            let mut world = blind(target, DiskFault::Hung);
            let window = until_deadline(&world);
            world.host.advance(window);
            time_until_asked(&mut world);
            for _ in 0..3 {
                let fault = (!writable).then_some(DiskFault::ReadOnly);
                world.host.set_fault(fault);
                let settled = world.boot();
                assert!(matches!(settled.state, SafeState::Lkg(_)), "{settled:?}");
                assert_eq!(world.host.peek(File::Tx).is_some(), !writable);
                world.host.set_fault(Some(DiskFault::Hung));
                never_asks(&mut world, LONG, "after the boot");
                assert!(world.runs(&base_doc(target)));
            }
        }
    }
}

/// The settle step could not remove `tx.json`. The disk still gives that file and then hangs,
/// so the guard tries to revert a change of an earlier boot, again and again. A reset would
/// lead to the same place.
#[test]
fn a_change_of_an_earlier_boot_does_not_ask() {
    let target = Target::Linux;
    let mut world = World::new(target);
    world.pending(100, &candidate(target, 1));
    world.host.set_fault(Some(DiskFault::ReadOnly));
    let settled = world.boot();
    assert!(matches!(settled.state, SafeState::Lkg(_)), "{settled:?}");
    assert!(world.host.peek(File::Tx).is_some());
    world.host.set_fault(None);
    for _ in 0..LONG.as_secs() {
        // Twice `tx.json`, and then the first record of the way back.
        world.host.hang_at_read(3);
        let report = world.poll_guard().unwrap();
        assert_eq!(report.state, GuardState::Restoring);
        assert!(!report.reset);
        assert_eq!(world.host.peek(File::ResetRequest), None);
        world.host.recover(false);
        world.host.advance(secs(1));
    }
    assert!(world.runs(&base_doc(target)));
    world.converge();
    // Then it compares the device with the LKG, as after every boot.
    world.poll_guard();
    world.assert_at_rest();
}

/// A restart of user space keeps tmpfs. The request belongs to what was before.
#[test]
fn a_settle_step_removes_the_request() {
    let target = Target::Linux;
    let mut world = blind(target, DiskFault::Hung);
    let window = until_deadline(&world);
    world.host.advance(window);
    time_until_asked(&mut world);
    world.host.set_fault(None);
    world.host.soft_reboot();
    world.engine = None;
    world.guard = None;
    world.finish_boot();
    assert_eq!(world.host.peek(File::ResetRequest), None);
    world.converge();
    world.assert_at_rest();
}

/// The store answers with errors only. That must not be worse than one that hangs.
#[test]
fn a_store_that_cannot_be_read_does_not_stop_the_restore_from_memory() {
    for target in TARGETS {
        let mut world = World::new(target);
        world.pending(100, &candidate(target, 1));
        world.poll_guard();
        let window = until_deadline(&world);
        world.host.set_fault(Some(DiskFault::Unreadable));
        world.host.advance(window);
        // An error is tried again first. The limit is in the tests of `read_errors`.
        never_asks(&mut world, FENCE_GRACE, "trying");
        let report = world.poll_guard().unwrap();
        assert_eq!(report.state, GuardState::RestoredLive, "{target:?}");
        assert!(world.runs(&base_doc(target)));
        never_asks(&mut world, LONG, "restored");
        world.host.set_fault(None);
        world.converge();
        world.assert_at_rest();
        assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    }
}

/// A process that a person starts can take away the acknowledgement. Without it nothing says
/// that the change is one of this boot.
#[test]
fn without_an_acknowledgement_nothing_asks() {
    let mut world = blind(Target::Linux, DiskFault::Hung);
    world.host.start_process().remove(File::GuardAck).unwrap();
    never_asks(&mut world, LONG, "no acknowledgement");
}
