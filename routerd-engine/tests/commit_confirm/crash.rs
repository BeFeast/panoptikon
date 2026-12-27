//! Crashes and power cuts at every write and every step.

use routerd_engine::engine::commit::Progress;
use routerd_engine::host::{CrashPoint, File, Target};
use routerd_engine::settle::SafeState;
use routerd_engine::simulated_host::{Crash, Landed};
use routerd_engine::Host;
use routerd_protocol::common::ResourceKind;
use routerd_protocol::transaction::{EndReason, Phase, TransactionState};

use crate::provenance::assert_provenance;
use crate::support::*;

fn points() -> Vec<CrashPoint> {
    use CrashPoint::*;
    let mut points = vec![K1, K2, K3, K4, K5];
    points.extend((0..STEPS).map(K6));
    points.extend([K7, K8, K9]);
    points
}

/// Stage, apply and confirm, and stop where a process or the power ends.
fn run(world: &mut World) {
    let doc = candidate(world.target, 1);
    let staged = world.try_stage(100, &doc);
    if !world.routerd.is_running() {
        world.engine = None;
        return;
    }
    let transaction = staged.unwrap();
    if world.start_apply(&transaction) != Some(Progress::CloseSessions) {
        return;
    }
    world.host.advance(ms(10));
    if world.confirm(&transaction).is_ok() {
        world.tick(ms(10));
    }
}

/// Every crash leaves one valid outcome, and only K8 decides which.
#[test]
fn a_crash_at_every_point_converges() {
    for target in TARGETS {
        for crash in [Crash::Process, Crash::Power] {
            for point in points() {
                let what = format!("{target:?} {crash:?} {point:?}");
                let mut world = World::new(target);
                world.host.crash_at(point, crash);
                run(&mut world);
                assert!(world.host.reached().contains(&point), "{what}");
                let committed = point >= CrashPoint::K8;
                // This point is in the guard. Without routerd it is the same as K4.
                if point == CrashPoint::K5 && crash == Crash::Process {
                    // routerd went on, because the acknowledgement was there.
                    assert_eq!(world.lkg(), 2, "{what}");
                    continue;
                }
                assert_eq!(world.lkg(), if committed { 2 } else { 1 }, "{what}");
                let untouched = point < CrashPoint::K6(0);
                if untouched && world.host.is_powered() {
                    assert!(world.runs(&base_doc(target)), "{what}");
                }

                world.converge();
                world.assert_at_rest();
                let doc = if committed {
                    candidate(target, 1)
                } else {
                    base_doc(target)
                };
                assert!(world.runs(&doc), "{what}");
                let expected = match point {
                    // Nobody recorded the transaction, only its number is gone.
                    CrashPoint::K1 | CrashPoint::K2 => None,
                    _ if committed => Some(TransactionState::Confirmed),
                    _ => Some(TransactionState::Reverted),
                };
                assert_eq!(world.outcome(100), expected, "{what}");
                assert_eq!(
                    world.engine().transaction(&uuid(100)).ok().map(|t| t.state),
                    expected,
                    "{what}"
                );
                // The device takes the next change, with a new number.
                let next = world.pending(101, &candidate(target, 2));
                assert_eq!(next.generation, generation(3), "{what}");
            }
        }
    }
}

/// The guard does not wait for the deadline if routerd dies in the middle.
#[test]
fn a_dead_routerd_is_noticed_in_the_middle_of_an_apply() {
    for target in TARGETS {
        let steps = (0..STEPS).map(CrashPoint::K6);
        for point in std::iter::once(CrashPoint::K4).chain(steps) {
            let mut world = World::new(target);
            world.host.crash_at(point, Crash::Process);
            let transaction = world.stage(100, &candidate(target, 1));
            world.start_apply(&transaction);
            assert!(world.engine.is_none());
            for _ in 0..3 {
                world.tick(ms(500));
            }
            assert!(world.runs(&base_doc(target)), "{target:?} {point:?}");
            assert_eq!(world.host.peek(File::Tx), None);
            assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
        }
    }
}

fn cut_everywhere(target: Target, landed: Landed) {
    let mut world = World::new(target);
    let before = world.host.writes();
    run(&mut world);
    let writes = world.host.writes() - before;
    assert!(writes >= 12, "{writes} writes");

    let mut outcomes = [0, 0];
    for number in 1..=writes {
        let what = format!("{target:?} {landed:?} write {number}");
        let mut world = World::new(target);
        world.host.cut_at_write(number, landed);
        run(&mut world);
        assert!(!world.host.is_powered(), "{what}");
        let settled = world.boot();
        assert!(matches!(settled.state, SafeState::Lkg(_)), "{what}");
        // S1 before routerd or the guard has done anything.
        let lkg = world.lkg();
        let doc = match lkg {
            1 => base_doc(target),
            2 => candidate(target, 1),
            other => panic!("{what}: generation {other}"),
        };
        assert!(world.runs(&doc), "{what}");
        assert_eq!(world.host.peek(File::Tx), None, "{what}");
        assert_provenance(&world, true, &what);
        world.converge();
        world.assert_at_rest();
        assert_eq!(world.lkg(), lkg, "{what}");
        match world.outcome(100) {
            Some(TransactionState::Confirmed) => assert_eq!(lkg, 2, "{what}"),
            Some(TransactionState::Reverted) | None => assert_eq!(lkg, 1, "{what}"),
            other => panic!("{what}: {other:?}"),
        }
        outcomes[usize::from(lkg == 2)] += 1;
    }
    assert!(outcomes[0] > 0 && outcomes[1] > 0, "{outcomes:?}");
}

#[test]
fn a_power_cut_in_every_write_on_linux_with_the_old_content() {
    cut_everywhere(Target::Linux, Landed::Old);
}

#[test]
fn a_power_cut_in_every_write_on_linux_with_the_new_content() {
    cut_everywhere(Target::Linux, Landed::New);
}

#[test]
fn a_power_cut_in_every_write_on_linux_with_a_torn_append() {
    cut_everywhere(Target::Linux, Landed::Torn);
}

#[test]
fn a_power_cut_in_every_write_on_openwrt_with_the_old_content() {
    cut_everywhere(Target::OpenWrt, Landed::Old);
}

#[test]
fn a_power_cut_in_every_write_on_openwrt_with_the_new_content() {
    cut_everywhere(Target::OpenWrt, Landed::New);
}

#[test]
fn a_power_cut_in_every_write_on_openwrt_with_a_torn_append() {
    cut_everywhere(Target::OpenWrt, Landed::Torn);
}

/// H-12. The LKG slot names the candidate and `tx.json` is still there. The old copy of
/// the LKG must not win.
#[test]
fn h12_a_power_cut_between_k8_and_k9_on_openwrt_keeps_the_confirmed_change() {
    let target = Target::OpenWrt;
    let mut world = World::new(target);
    world.host.crash_at(CrashPoint::K8, Crash::Power);
    run(&mut world);
    assert!(!world.host.is_powered());
    let old_copy = world.host.peek(File::LkgCopy).unwrap();
    assert!(world.host.peek(File::Tx).is_some());
    // The worst case: an interrupted sync left one file of the old configuration.
    let old = document(&base_doc(target)).resources.dns_resolver;
    let old = routerd_engine::canonical::to_canonical(&old).unwrap();
    world
        .host
        .edit(File::Uci(ResourceKind::DnsResolver), Some(old));

    let settled = world.boot();
    let decided = settled.decided.unwrap();
    assert_eq!(decided.state, TransactionState::Confirmed);
    assert_eq!(decided.generation, generation(2));
    assert!(world.runs(&candidate(target, 1)));
    let store = world.store();
    let lkg = store.lkg().unwrap().unwrap();
    assert_eq!(lkg.record.generation, generation(2));
    let boots = store.boot_config().unwrap().resources;
    assert_eq!(boots, document(&candidate(target, 1)).resources);
    assert_ne!(world.host.peek(File::LkgCopy).unwrap(), old_copy);
    // The copy is good enough to stand in for the generation.
    world.host.corrupt(File::Artifact(generation(2)));
    assert!(world.store().artifact(&lkg).is_ok());
    assert_eq!(world.host.peek(File::Tx), None);
    world.converge();
    assert_eq!(world.look(100).state, TransactionState::Confirmed);
}

/// The other half of the rule: before K8 the old LKG wins, although `/etc/config` has
/// the complete candidate.
#[test]
fn a_power_cut_before_k8_on_openwrt_brings_the_old_configuration_back() {
    let target = Target::OpenWrt;
    for unreadable in [false, true] {
        let mut world = World::new(target);
        world.pending(100, &candidate(target, 1));
        let boots = world.store().boot_config().unwrap().resources;
        assert_eq!(boots, document(&candidate(target, 1)).resources);
        world.host.cut_power();
        if unreadable {
            world.host.corrupt(File::Tx);
        }
        let settled = world.boot();
        let decided = settled.decided.unwrap();
        assert_eq!(decided.state, TransactionState::Reverted);
        assert_eq!(decided.reason, Some(EndReason::Reboot));
        assert!(world.runs(&base_doc(target)));
        world.converge();
        world.assert_at_rest();
    }
}

/// An emergency edit on the console survives a boot without an open transaction.
#[test]
fn settle_on_openwrt_leaves_a_manual_edit_alone() {
    let target = Target::OpenWrt;
    let mut world = World::new(target);
    let edited = document(&low_risk(target, 7)).resources.dns_resolver;
    let edited = routerd_engine::canonical::to_canonical(&edited).unwrap();
    let file = File::Uci(ResourceKind::DnsResolver);
    world.host.edit(file, Some(edited.clone()));
    world.boot();
    assert_eq!(world.host.peek(file), Some(edited));
    world.poll_guard();
    assert!(world.runs(&low_risk(target, 7)));
    world.start_routerd().unwrap();
    let now = world.now();
    let drift = world.engine().status(now).unwrap().drift;
    assert_eq!(drift.items.len(), 1);
}

/// Power cuts during the settle step itself, five in a row.
#[test]
fn repeated_power_cuts_during_settle_change_nothing() {
    for target in TARGETS {
        for (point, lkg) in [
            (CrashPoint::K6(1), 1),
            (CrashPoint::K7, 1),
            (CrashPoint::K8, 2),
        ] {
            for landed in [Landed::Old, Landed::New, Landed::Torn] {
                for write in 1..=8 {
                    let mut world = World::new(target);
                    world.host.crash_at(point, Crash::Power);
                    run(&mut world);
                    for _ in 0..5 {
                        world.host.power_on();
                        world.host.cut_at_write(write, landed);
                        world.finish_boot();
                        if world.host.is_powered() {
                            // The settle step needed fewer writes than this.
                            break;
                        }
                    }
                    let settled = world.boot();
                    assert!(matches!(settled.state, SafeState::Lkg(_)));
                    world.converge();
                    world.assert_at_rest();
                    let what = format!("{target:?} {point:?} {landed:?} {write}");
                    assert_eq!(world.lkg(), lkg, "{what}");
                    let expected = if lkg == 2 {
                        TransactionState::Confirmed
                    } else {
                        TransactionState::Reverted
                    };
                    assert_eq!(world.outcome(100), Some(expected), "{what}");
                }
            }
        }
    }
}

/// Core dies. The device neither needs it nor confirms by itself.
#[test]
fn a_core_crash_before_and_after_the_apply() {
    for target in TARGETS {
        // Between stage and apply.
        let mut world = World::new(target);
        world.stage(100, &candidate(target, 1));
        world.tick(secs(301));
        assert_eq!(world.look(100).reason, Some(EndReason::StageExpired));
        world.assert_at_rest();

        // After the apply, for good.
        let mut world = World::new(target);
        world.pending(100, &candidate(target, 1));
        world.converge();
        world.assert_at_rest();
        assert_eq!(world.look(100).reason, Some(EndReason::Deadline));

        // After the apply, and back in time.
        let mut world = World::new(target);
        let transaction = world.pending(100, &candidate(target, 1));
        world.tick(secs(200));
        assert_eq!(world.look(100).phase, Some(Phase::Applied));
        assert_eq!(world.lkg(), 1);
        world.confirm(&transaction).unwrap();
        world.converge();
        world.assert_at_rest();
        assert_eq!(world.lkg(), 2);
    }
}

/// A restarted routerd continues the window, with a new challenge and the old deadline.
#[test]
fn a_routerd_restart_after_the_apply_keeps_the_window() {
    for target in TARGETS {
        let mut world = World::new(target);
        let transaction = world.pending(100, &candidate(target, 1));
        let evidence = world.signed();
        let old = world.confirm_request(&transaction, evidence);
        world.tick(secs(100));
        let left = world.look(100).remaining_ms;
        world.kill_routerd();
        world.poll_guard();
        assert!(world.runs(&candidate(target, 1)), "the window stays open");
        world.start_routerd().unwrap();
        world.host.advance(ms(1));
        let shown = world.look(100);
        assert_eq!(shown.remaining_ms, left.map(|left| left - 1));
        assert_ne!(shown.confirm_challenge, Some(old.confirm_challenge.clone()));
        let e = world.send_confirm(&core(1), &old).unwrap_err();
        assert_eq!(e.code, routerd_protocol::ErrorCode::ConfirmChallengeInvalid);
        world.confirm(&transaction).unwrap();
        world.converge();
        world.assert_at_rest();
        assert_eq!(world.lkg(), 2);

        // It stays down: the guard needs nobody.
        let mut world = World::new(target);
        world.pending(100, &candidate(target, 1));
        world.kill_routerd();
        world.tick(secs(WINDOW.into()));
        assert!(world.runs(&base_doc(target)));
        assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    }
}

/// routerd dies right after the guard has acknowledged, before the first step.
#[test]
fn a_routerd_crash_after_the_acknowledgement_changes_nothing() {
    for target in TARGETS {
        let mut world = World::new(target);
        let transaction = world.stage(100, &candidate(target, 1));
        let params = world.apply_request(&transaction);
        world.try_apply(&core(1), &params).unwrap();
        world.poll_guard();
        assert!(world.host.reached().contains(&CrashPoint::K5));
        world.kill_routerd();
        world.poll_guard();
        assert!(world.runs(&base_doc(target)));
        assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
        world.converge();
        world.assert_at_rest();
    }
}

/// The guard died between two removals of its cleanup. What it left behind belongs to
/// the old transaction and must not decide the next one.
#[test]
fn a_leftover_revert_request_does_not_touch_the_next_transaction() {
    let target = Target::Linux;
    let mut world = World::new(target);
    world.pending(100, &candidate(target, 1));
    let now = world.now();
    let request = revert_request(100, 2);
    world.engine().revert(&core(1), &request, now).unwrap();
    let left = world.host.peek(File::RevertRequest).unwrap();
    world.converge();
    world
        .host
        .start_process()
        .replace(File::RevertRequest, &left)
        .unwrap();
    let transaction = world.pending(101, &candidate(target, 2));
    world.tick(secs(1));
    world.confirm(&transaction).unwrap();
    world.converge();
    world.assert_at_rest();
    assert_eq!(world.outcome(101), Some(TransactionState::Confirmed));
}
