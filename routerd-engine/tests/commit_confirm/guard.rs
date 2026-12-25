//! Deadlines, clocks, races and fencing.

use std::time::Duration;

use routerd_engine::engine::commit::Progress;
use routerd_engine::guard::GuardState;
use routerd_engine::host::{CrashPoint, File, Slot, Target};
use routerd_engine::settle::{selected, settle, RecoveryReason, SafeState};
use routerd_engine::simulated_host::{Crash, DiskFault};
use routerd_engine::Host;
use routerd_protocol::transaction::{EndReason, TransactionState};
use routerd_protocol::ErrorCode;

use crate::support::*;

const TEN_YEARS_MS: i64 = 10 * 365 * 24 * 3600 * 1000;

/// The wall clock jumps while a change is pending and across a reboot.
#[test]
fn the_wall_clock_changes_neither_the_time_nor_the_outcome() {
    for target in TARGETS {
        for jump in [0, TEN_YEARS_MS, -TEN_YEARS_MS] {
            let mut world = World::new(target);
            world.host.step_wall_clock(jump);
            let transaction = world.stage(100, &candidate(target, 1));
            let armed = world.now();
            world.start_apply(&transaction);
            world.host.step_wall_clock(-2 * jump);
            world.tick(armed + secs(WINDOW.into()) - ms(1) - world.now());
            assert!(world.runs(&candidate(target, 1)), "{jump}");
            world.host.step_wall_clock(2 * jump);
            world.tick(ms(1));
            assert!(world.runs(&base_doc(target)), "{jump}");
            assert_eq!(world.look(100).reason, Some(EndReason::Deadline));

            let transaction = world.pending(101, &candidate(target, 2));
            world.host.step_wall_clock(jump);
            world.confirm(&transaction).unwrap();
            assert_eq!(world.lkg(), 3);

            world.pending(102, &candidate(target, 3));
            world.host.cut_power();
            world.host.step_wall_clock(-jump);
            let decided = world.boot().decided.unwrap();
            assert_eq!(decided.reason, Some(EndReason::Reboot));
            world.converge();
            world.assert_at_rest();
            // The journal shows it to people.
            assert!(world
                .journal()
                .entries
                .iter()
                .all(|e| e.wall_unix_ms.is_some()));
        }
    }
}

/// Around the deadline, in both orders. The lock lets exactly one of them win.
#[test]
fn a_confirm_and_the_deadline_never_both_win() {
    let target = Target::Linux;
    let mut confirmed = 0;
    let mut reverted = 0;
    for before in 0..=6u64 {
        for guard_first in [false, true] {
            let mut world = World::new(target);
            let transaction = world.stage(100, &candidate(target, 1));
            let deadline = world.now() + secs(WINDOW.into());
            world.start_apply(&transaction);
            // 3 ms before the deadline to 3 ms after it.
            let at = deadline + ms(3) - ms(before);
            world.host.advance(at - ms(1) - world.now());
            let evidence = world.signed();
            let params = world.confirm_request(&transaction, evidence);
            world.host.advance(ms(1));
            if guard_first {
                world.poll_guard();
            }
            let answer = world.send_confirm(&core(1), &params);
            world.poll_guard();
            let in_time = world.now() < deadline;
            assert_eq!(answer.is_ok(), in_time, "{before} {guard_first}");
            world.converge();
            world.assert_at_rest();
            let outcome = world.outcome(100).unwrap();
            if in_time {
                assert_eq!(outcome, TransactionState::Confirmed);
                assert_eq!(world.lkg(), 2);
                confirmed += 1;
            } else {
                assert_eq!(outcome, TransactionState::Reverted);
                assert_eq!(world.lkg(), 1);
                reverted += 1;
            }
            let decisions = world.journal().entries.len();
            world.tick(secs(1000));
            assert_eq!(world.journal().entries.len(), decisions, "decided once");
        }
    }
    assert!(confirmed > 0 && reverted > 0);
}

/// The window ends while routerd checks the evidence or reads the live state. The guard
/// cannot get the lock then, so routerd itself has to notice before K8.
#[test]
fn a_confirm_that_outlasts_the_window_in_its_checks_is_refused_before_k8() {
    for target in TARGETS {
        for in_approval in [true, false] {
            for unreadable in [false, true] {
                let mut world = World::new(target);
                let transaction = world.stage(100, &candidate(target, 1));
                let deadline = world.now() + secs(WINDOW.into());
                world.start_apply(&transaction);
                world.host.advance(deadline - ms(5) - world.now());
                let evidence = world.signed();
                let params = world.confirm_request(&transaction, evidence);
                // Less than the patience of the guard after the deadline.
                let delay = if in_approval {
                    world.slow_approval.clone()
                } else {
                    world.slow_observation.clone()
                };
                delay.set(ms(500));
                let slots = [Slot::A, Slot::B].map(|slot| world.host.peek(File::Lkg(slot)));
                let what = format!("{target:?} {in_approval} {unreadable}");
                if unreadable {
                    delay.stop_clock();
                }

                assert!(world.now() < deadline);
                let e = world.send_confirm(&core(1), &params).unwrap_err();
                assert!(delay.is_over(), "{what}: the call was made");
                assert_eq!(e.code, ErrorCode::TransactionExpired, "{what}");
                assert!(!world.host.reached().contains(&CrashPoint::K8), "{what}");
                let after = [Slot::A, Slot::B].map(|slot| world.host.peek(File::Lkg(slot)));
                assert_eq!(after, slots, "{what}");
                assert!(!world.host.is_locked());

                world.poll_guard();
                assert!(world.runs(&base_doc(target)), "{what}");
                assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
                world.host.set_clock_readable(true);
                world.converge();
                world.assert_at_rest();
                assert_eq!(world.lkg(), 1);
            }
        }
    }
}

/// The same delay inside the window changes nothing.
#[test]
fn a_slow_confirm_inside_the_window_is_accepted() {
    let target = Target::Linux;
    let mut world = World::new(target);
    let transaction = world.pending(100, &candidate(target, 1));
    world.slow_approval.set(secs(5));
    world.slow_observation.set(secs(5));
    world.confirm(&transaction).unwrap();
    assert!(world.slow_approval.is_over() && world.slow_observation.is_over());
    assert_eq!(world.lkg(), 2);
}

/// The guard has the way back of A in memory, and never saw that A was confirmed. The
/// next transaction must not go back to where A started.
#[test]
fn a_snapshot_of_an_earlier_transaction_never_undoes_a_confirmed_change() {
    for target in TARGETS {
        for unreadable in [false, true] {
            let mut world = World::new(target);
            let first = world.pending(100, &candidate(target, 1));
            assert_eq!(world.poll_guard().unwrap().state, GuardState::Armed);
            world.confirm(&first).unwrap();
            assert!(world.host.reached().contains(&CrashPoint::K9));
            assert_eq!(world.lkg(), 2);

            // No poll of the guard between K9 of A and K4 of B.
            let second = world.stage(101, &candidate(target, 2));
            world.host.crash_at(CrashPoint::K4, Crash::Process);
            let params = world.apply_request(&second);
            assert!(world.try_apply(&core(1), &params).is_err());
            assert!(!world.routerd.is_running() && !world.host.is_locked());
            world.engine = None;
            if unreadable {
                world.host.corrupt(File::Tx);
            }

            let what = format!("{target:?} {unreadable}");
            let report = world.poll_guard().unwrap();
            assert_eq!(report.state, GuardState::Idle, "{what}");
            assert!(world.runs(&candidate(target, 1)), "{what}");
            assert_eq!(world.lkg(), 2);
            assert_eq!(world.outcome(100), Some(TransactionState::Confirmed));
            assert_eq!(world.outcome(101), Some(TransactionState::Reverted));
            assert_eq!(world.host.peek(File::Taint), None);
            world.converge();
            world.assert_at_rest();
        }
    }
}

/// The same with a disk that hangs right after K4. B has no acknowledgement, so nothing
/// was changed, and the old deadline of A means nothing any more.
#[test]
fn a_snapshot_of_an_earlier_transaction_is_not_used_when_the_store_hangs() {
    for target in TARGETS {
        let mut world = World::new(target);
        let first = world.pending(100, &candidate(target, 1));
        world.poll_guard();
        world.confirm(&first).unwrap();
        let second = world.stage(101, &candidate(target, 2));
        world.host.crash_at(CrashPoint::K4, Crash::Process);
        let params = world.apply_request(&second);
        assert!(world.try_apply(&core(1), &params).is_err());
        world.engine = None;
        world.host.set_fault(Some(DiskFault::Hung));
        world.host.advance(secs(WINDOW.into()) + secs(10));
        for _ in 0..200 {
            world.poll_guard();
            world.host.advance(ms(50));
            assert!(world.runs(&candidate(target, 1)), "{target:?}");
        }
        world.host.recover(false);
        world.converge();
        world.assert_at_rest();
        assert_eq!(world.lkg(), 2);
    }
}

/// routerd passed K8 and died with the lock. The guard at the deadline follows the slot.
#[test]
fn the_guard_reads_the_slot_again_before_it_reverts() {
    for target in TARGETS {
        let mut world = World::new(target);
        let transaction = world.pending(100, &candidate(target, 1));
        world.host.crash_at(CrashPoint::K8, Crash::Process);
        assert!(world.confirm(&transaction).is_err());
        assert!(world.engine.is_none());
        world.tick(secs(WINDOW.into()));
        assert_eq!(world.outcome(100), Some(TransactionState::Confirmed));
        assert!(world.runs(&candidate(target, 1)));
        world.converge();
        world.assert_at_rest();
    }
}

/// `SIGSTOP` in the middle of an apply: the process keeps the lock and does nothing.
#[test]
fn a_stopped_routerd_is_killed_after_the_deadline() {
    for target in TARGETS {
        let mut world = World::new(target);
        let transaction = world.stage(100, &candidate(target, 1));
        let deadline = world.now() + secs(WINDOW.into());
        let params = world.apply_request(&transaction);
        world.try_apply(&core(1), &params).unwrap();
        for _ in 0..3 {
            world.tick(ms(50));
        }
        let mut stopped = world.engine.take().unwrap();
        world.host.advance(deadline - world.now());
        let mut killed_at = None;
        for _ in 0..100 {
            let report = world.poll_guard().unwrap();
            if !world.routerd.is_running() && killed_at.is_none() {
                killed_at = Some(world.now());
            }
            if report.state == GuardState::Idle {
                break;
            }
            world.host.advance(report.next);
        }
        assert_eq!(killed_at, Some(deadline + secs(2)));
        assert!(world.runs(&base_doc(target)));
        assert_eq!(world.outcome(100), Some(TransactionState::Reverted));

        // Whatever is left of the old process writes nothing.
        let now = world.now();
        assert_eq!(stopped.poll(now), Progress::Halted);
        assert!(world.runs(&base_doc(target)));
        world.converge();
        world.assert_at_rest();
    }
}

/// No fallback to another clock: nothing starts, and what is pending goes back.
#[test]
fn an_unreadable_boot_clock_means_no_change() {
    for target in TARGETS {
        let mut world = World::new(target);
        let transaction = world.stage(100, &candidate(target, 1));
        world.host.set_clock_readable(false);
        let params = world.apply_request(&transaction);
        let ended = world.try_apply(&core(1), &params).unwrap();
        assert_eq!(ended.state, TransactionState::Failed);
        assert_eq!(ended.reason, Some(EndReason::ArmFailed));
        assert_eq!(world.host.peek(File::Tx), None);
        assert!(world.runs(&base_doc(target)));

        world.host.set_clock_readable(true);
        world.pending(101, &candidate(target, 1));
        world.host.set_clock_readable(false);
        world.poll_guard();
        assert!(world.runs(&base_doc(target)));
        assert_eq!(world.outcome(101), Some(TransactionState::Reverted));

        // The same while routerd has the lock. Nobody can measure how long.
        world.host.set_clock_readable(true);
        world.converge();
        let transaction = world.stage(102, &candidate(target, 2));
        let params = world.apply_request(&transaction);
        world.try_apply(&core(1), &params).unwrap();
        world.tick(ms(50));
        world.tick(ms(50));
        world.host.set_clock_readable(false);
        for _ in 0..3 {
            world.poll_guard();
        }
        assert!(!world.routerd.is_running());
        assert!(world.runs(&base_doc(target)));
        assert_eq!(world.outcome(102), Some(TransactionState::Reverted));
    }
}

#[test]
fn a_restarted_guard_takes_over() {
    for target in TARGETS {
        let mut world = World::new(target);
        let transaction = world.pending(100, &candidate(target, 1));
        world.kill_guard();
        world.host.advance(secs(20));
        world.start_guard();
        assert_eq!(world.poll_guard().unwrap().state, GuardState::Armed);
        world.confirm(&transaction).unwrap();

        // Down over the deadline. The next one reverts at once.
        world.pending(101, &candidate(target, 2));
        world.kill_guard();
        world.kill_routerd();
        world.host.advance(secs(WINDOW.into()) + secs(30));
        assert!(world.runs(&candidate(target, 2)));
        world.start_guard();
        world.poll_guard();
        assert!(world.runs(&candidate(target, 1)));
        assert_eq!(world.outcome(101), Some(TransactionState::Reverted));
    }
}

/// `systemctl soft-reboot`: same kernel, same boot ID, same uptime, same tmpfs.
#[test]
fn a_user_space_restart_ends_the_window() {
    for target in TARGETS {
        let mut world = World::new(target);
        world.pending(100, &candidate(target, 1));
        let boot = world.host.boot_id();
        world.host.soft_reboot();
        world.engine = None;
        world.guard = None;
        assert_eq!(world.host.boot_id(), boot);
        let decided = world.finish_boot().decided.unwrap();
        assert_eq!(decided.state, TransactionState::Reverted);
        world.converge();
        world.assert_at_rest();
        assert!(world.runs(&base_doc(target)));
    }
}

/// The network step did not work. Writes wait until the guard has seen the LKG run.
#[test]
fn the_guard_repairs_the_live_state_after_a_boot() {
    let mut world = World::new(Target::Linux);
    world.boot();
    world.live.lock().running_mut().dns_resolver = None;
    world.start_routerd().unwrap();
    let e = world
        .try_stage(100, &candidate(Target::Linux, 1))
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::WriteBlocked);
    world.poll_guard();
    world.assert_at_rest();
    world.stage(101, &candidate(Target::Linux, 1));
}

/// The network step is another process than the settle step. It loads the same image, also
/// with the sections that the platform gets back, and nothing before a settle step has run.
#[test]
fn the_network_step_loads_what_the_settle_step_selected() {
    for target in TARGETS {
        let mut world = World::new(target);
        let network_step = |world: &World| selected(Box::new(world.host.start_process()));
        let SafeState::Lkg(image) = network_step(&world) else {
            panic!("the device has booted");
        };
        assert_eq!(image.differences(world.live.lock().running()).unwrap(), []);

        world.pending(100, &candidate(target, 1));
        world.host.cut_power();
        world.host.power_on();
        let nothing = SafeState::Recovery(RecoveryReason::NotSettled);
        assert_eq!(network_step(&world), nothing);
        let settled = settle(Box::new(world.host.start_process()), true);
        assert!(matches!(settled.state, SafeState::Lkg(_)));
        assert_eq!(network_step(&world), settled.state, "{target:?}");

        let settled = settle(Box::new(world.host.start_process()), false);
        assert!(matches!(settled.state, SafeState::Recovery(_)));
        assert_eq!(network_step(&world), nothing);
    }
}

/// A network step that somebody starts by hand while a change is open. The device has booted
/// the LKG, so only the open change tells that this is no boot.
#[test]
fn the_network_step_leaves_an_open_change_alone() {
    let open = SafeState::Recovery(RecoveryReason::ChangeOpen);
    let network_step = |world: &World| {
        let host = world.host.start_process();
        let state = selected(Box::new(host.clone()));
        host.kill();
        state
    };
    for target in TARGETS {
        let mut world = World::new(target);
        world.pending(100, &candidate(target, 1));
        assert_eq!(network_step(&world), open, "{target:?}");
        // The acknowledgement is enough.
        world.host.set_fault(Some(DiskFault::Hung));
        world.host.watch_reads();
        assert_eq!(network_step(&world), open);
        assert_eq!(world.host.reads(), 0);
        world.host.set_fault(None);
        world.host.start_process().remove(File::BootOk).unwrap();
        assert_eq!(network_step(&world), open);

        // After a decision there is nothing to protect any more.
        let mut world = World::new(target);
        world.pending(100, &candidate(target, 1));
        world.tick(secs(WINDOW.into()));
        world.converge();
        assert!(matches!(network_step(&world), SafeState::Lkg(_)));
        let next = world.pending(101, &candidate(target, 2));
        world.confirm(&next).unwrap();
        let stale = SafeState::Recovery(RecoveryReason::StaleSelection);
        assert_eq!(network_step(&world), stale);

        // `tx.json` is enough as well: without the acknowledgement, damaged, or unreadable.
        let mut world = World::new(target);
        world.pending(100, &candidate(target, 1));
        world.host.start_process().remove(File::GuardAck).unwrap();
        assert_eq!(network_step(&world), open);
        world.host.corrupt(File::Tx);
        assert_eq!(network_step(&world), open);
        for fault in [DiskFault::Unreadable, DiskFault::Hung] {
            world.host.set_fault(Some(fault));
            assert_eq!(network_step(&world), open, "{fault:?}");
        }
    }
}

/// At a boot `tx.json` can be left, if the settle step could not write. The LKG is loaded.
#[test]
fn the_network_step_of_a_boot_ignores_a_change_that_could_not_be_closed() {
    let target = Target::Linux;
    for unreadable in [false, true] {
        for soft in [false, true] {
            let mut world = World::new(target);
            world.pending(100, &candidate(target, 1));
            if unreadable {
                world.host.corrupt(File::Tx);
            }
            if soft {
                world.host.soft_reboot();
            } else {
                world.host.power_on();
            }
            world.host.set_fault(Some(DiskFault::ReadOnly));
            let settled = settle(Box::new(world.host.start_process()), true);
            assert!(matches!(settled.state, SafeState::Lkg(_)), "{settled:?}");
            assert!(world.host.peek(File::Tx).is_some());
            let selected = selected(Box::new(world.host.start_process()));
            assert_eq!(selected, settled.state, "{unreadable} {soft}");
        }
    }
}

/// A machine that was paused resumes in the window or after it.
#[test]
fn a_long_pause_ends_in_one_outcome() {
    let mut world = World::new(Target::Linux);
    let transaction = world.pending(100, &candidate(Target::Linux, 1));
    let evidence = world.signed();
    let params = world.confirm_request(&transaction, evidence);
    world.host.advance(Duration::from_secs(86_400));
    let e = world.send_confirm(&core(1), &params).unwrap_err();
    assert_eq!(e.code, ErrorCode::TransactionExpired);
    world.converge();
    world.assert_at_rest();
    assert_eq!(world.lkg(), 1);
}
