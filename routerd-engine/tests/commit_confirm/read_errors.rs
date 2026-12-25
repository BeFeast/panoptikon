//! Reads that fail with an error and may work a moment later.

use std::time::Duration;

use routerd_engine::guard::{
    GuardState, FENCE_GRACE, LOCK_PATIENCE, MAX_BACKOFF, READ_ATTEMPTS, RESET_PATIENCE,
};
use routerd_engine::host::{CrashPoint, File, Slot, Target};
use routerd_engine::simulated_host::{Crash, DiskFault};
use routerd_protocol::common::ResourceKind;
use routerd_protocol::transaction::TransactionState;

use crate::support::*;

fn deadline(world: &World) -> Duration {
    ms(world.store().tx().unwrap().unwrap().deadline_ms)
}

/// Let the guard work as long as the change is open.
fn close(world: &mut World, what: &str, mut check: impl FnMut(&World)) {
    let begin = world.now();
    while world.host.peek(File::Tx).is_some() {
        assert!(world.now() < begin + secs(30), "{what}: still open");
        let report = world.poll_guard().unwrap();
        assert!(!report.reset, "{what}");
        check(world);
        world.host.advance(report.next.max(ms(1)));
    }
}

/// routerd has passed K8 and is gone. One error, and a few in a row, in every read that the
/// guard makes then. The change is confirmed, so the old configuration must not come back.
#[test]
fn a_few_read_errors_do_not_undo_a_confirmed_change() {
    for target in TARGETS {
        for restarted in [false, true] {
            for unreadable in [false, true] {
                for count in [1, 2, 3, 10] {
                    let mut reads = 0;
                    for number in 1.. {
                        let what = format!("{target:?} {restarted} {unreadable} {count} {number}");
                        let mut world = World::new(target);
                        let transaction = world.pending(100, &candidate(target, 1));
                        world.poll_guard();
                        let end = deadline(&world);
                        world.host.crash_at(CrashPoint::K8, Crash::Process);
                        assert!(world.confirm(&transaction).is_err());
                        if unreadable {
                            world.host.corrupt(File::Tx);
                        }
                        if restarted {
                            world.kill_guard();
                            world.start_guard();
                        }
                        world.host.advance(end - world.now());
                        world.host.fail_reads(number, count);
                        close(&mut world, &what, |world| {
                            assert!(world.runs(&candidate(target, 1)), "{what}");
                            assert_eq!(world.host.peek(File::Taint), None, "{what}");
                        });
                        if world.host.has_failing_reads() {
                            break;
                        }
                        reads = number;
                        assert_eq!(world.lkg(), 2, "{what}");
                        let outcome = world.outcome(100);
                        assert_eq!(outcome, Some(TransactionState::Confirmed), "{what}");
                    }
                    assert!(reads > 6, "{reads}");
                }
            }
        }
    }
}

/// The same without K8. The change goes back, and no marker is left.
#[test]
fn a_few_read_errors_do_not_stop_a_revert() {
    for target in TARGETS {
        for restarted in [false, true] {
            for count in [1, 2, 10] {
                for number in 1.. {
                    let what = format!("{target:?} {restarted} {count} {number}");
                    let mut world = World::new(target);
                    world.pending(100, &candidate(target, 1));
                    world.poll_guard();
                    if restarted {
                        world.kill_guard();
                        world.start_guard();
                    }
                    let end = deadline(&world);
                    world.host.advance(end - world.now());
                    world.host.fail_reads(number, count);
                    close(&mut world, &what, |_| {});
                    if world.host.has_failing_reads() {
                        break;
                    }
                    assert!(world.runs(&base_doc(target)), "{what}");
                    assert_eq!(world.host.peek(File::Taint), None, "{what}");
                    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
                }
            }
        }
    }
}

/// The errors do not end. The live state goes back from memory in the time that a store which
/// hangs has, with a free lock and with one that a stopped routerd has.
#[test]
fn a_store_that_keeps_failing_does_not_delay_the_live_restore() {
    let files = [
        None,
        Some(File::Tx),
        Some(File::Lkg(Slot::A)),
        Some(File::Lkg(Slot::B)),
    ];
    for target in TARGETS {
        for file in files {
            for locked in [false, true] {
                // Before the deadline, right at it, and while routerd is being fenced.
                for early in [secs(5), ms(0)] {
                    let what = format!("{target:?} {file:?} {locked} {early:?}");
                    let mut world = World::new(target);
                    let transaction = world.stage(100, &candidate(target, 1));
                    if locked {
                        let params = world.apply_request(&transaction);
                        world.try_apply(&core(1), &params).unwrap();
                        for _ in 0..3 {
                            world.tick(ms(50));
                        }
                        assert!(world.host.is_locked());
                    } else {
                        world.start_apply(&transaction);
                    }
                    let _stopped = world.engine.take();
                    world.poll_guard();
                    let end = deadline(&world);
                    world.host.advance(end - early - world.now());
                    match file {
                        None => world.host.set_fault(Some(DiskFault::Unreadable)),
                        file => world.host.break_file(file),
                    }
                    let limit = end + LOCK_PATIENCE + FENCE_GRACE;
                    let mut looks = 0;
                    loop {
                        let report = world.poll_guard().unwrap();
                        looks += u32::from(world.now() >= end);
                        if report.state == GuardState::RestoredLive {
                            break;
                        }
                        assert!(world.now() < limit, "{what}: too late");
                        world.host.advance(report.next.max(ms(1)));
                    }
                    assert!(world.now() >= end && world.now() <= limit, "{what}");
                    assert!(world.runs(&base_doc(target)), "{what}");
                    assert!(world.host.peek(File::Taint).is_some());
                    if early.is_zero() {
                        assert!(looks >= READ_ATTEMPTS, "{what}: {looks}");
                    }

                    world.host.set_fault(None);
                    world.host.break_file(None);
                    world.converge();
                    world.assert_at_rest();
                    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
                }
            }
        }
    }
}

/// The guard looks once in a second, and at the deadline too. That is a second more for the
/// reads that fail.
#[test]
fn the_guard_looks_at_the_deadline() {
    for target in TARGETS {
        for fault in [None, Some(DiskFault::Hung), Some(DiskFault::Unreadable)] {
            let mut world = World::new(target);
            world.pending(100, &candidate(target, 1));
            world.poll_guard();
            let end = deadline(&world);
            world.host.set_fault(fault);
            for left in [1000, 300, 1] {
                world.host.advance(end - ms(left) - world.now());
                let report = world.poll_guard().unwrap();
                assert_eq!(report.state, GuardState::Armed);
                assert_eq!(report.next, ms(left), "{target:?} {fault:?}");
            }
        }
    }
}

/// Without a clock the number of looks is the limit.
#[test]
fn a_store_that_keeps_failing_without_a_clock_is_given_up() {
    let target = Target::Linux;
    let mut world = World::new(target);
    world.pending(100, &candidate(target, 1));
    world.poll_guard();
    world.host.set_clock_readable(false);
    world.host.set_fault(Some(DiskFault::Unreadable));
    assert_eq!(world.poll_guard().unwrap().state, GuardState::Restoring);
    let restored = (0..100).any(|_| world.poll_guard().unwrap().state == GuardState::RestoredLive);
    assert!(restored && world.runs(&base_doc(target)));
}

/// The device refuses the restore for so long that the guard tries once in a minute. Then the
/// store fails too. The request comes in the documented time and not after five minutes.
#[test]
fn a_long_wait_between_attempts_does_not_delay_the_request() {
    let target = Target::Linux;
    let files = [None, Some(DiskFault::Unreadable), Some(DiskFault::Hung)];
    for fault in files {
        let mut world = World::new(target);
        world.pending(100, &candidate(target, 1));
        world.poll_guard();
        world.live.lock().faults_mut().ignore = Some(ResourceKind::FirewallNat);
        let end = deadline(&world);
        world.host.advance(end - world.now());
        let mut next = ms(0);
        while next < MAX_BACKOFF {
            world.host.advance(next);
            next = world.poll_guard().unwrap().next;
        }
        // The store fails right after an attempt, so the next one is a minute away.
        let begin = world.now();
        // Only a part of the disk fails: the guard notices it at the next attempt.
        let mut limit = RESET_PATIENCE + secs(5);
        match fault {
            None => {
                world.host.break_file(Some(File::Lkg(Slot::A)));
                limit += MAX_BACKOFF;
            }
            fault => world.host.set_fault(fault),
        }
        let mut attempts = 0;
        loop {
            let report = world.poll_guard().unwrap();
            attempts += 1;
            if report.reset {
                break;
            }
            assert!(world.now() - begin < limit, "{fault:?}");
            world.host.advance(report.next.max(ms(1)));
        }
        assert!(world.now() - begin >= RESET_PATIENCE, "{fault:?}");
        assert!(attempts < 40, "{fault:?}: {attempts}");
    }
}
