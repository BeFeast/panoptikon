//! Disks that hang, fill up, refuse writes or lose records.

use routerd_engine::guard::{GuardState, FENCE_GRACE, LOCK_PATIENCE};
use routerd_engine::host::{CrashPoint, File, Slot, Target};
use routerd_engine::settle::{settle, RecoveryReason, SafeState};
use routerd_engine::simulated_host::{Crash, DiskFault};
use routerd_protocol::common::ResourceKind;
use routerd_protocol::telemetry::{DriftState, WriteBlock};
use routerd_protocol::transaction::{Phase, TransactionState};
use routerd_protocol::ErrorCode;

use crate::support::*;

/// routerd hangs in the `fsync` of the confirm: `D` state, with the lock. Returns when
/// the guard has restored the live state.
fn hang_in_confirm(target: Target) -> World {
    let mut world = World::new(target);
    let transaction = world.stage(100, &candidate(target, 1));
    let deadline = world.now() + secs(WINDOW.into());
    world.start_apply(&transaction);
    world.host.advance(deadline - secs(1) - world.now());
    world.poll_guard();
    let evidence = world.signed();
    let params = world.confirm_request(&transaction, evidence);
    // The first write of a confirm is K8.
    world.host.hang_at_write(1);
    let e = world.send_confirm(&core(1), &params).unwrap_err();
    assert_eq!(e.code, ErrorCode::StoreUnavailable);
    assert!(world.routerd.is_blocked() && world.host.is_locked());

    let limit = deadline + LOCK_PATIENCE + FENCE_GRACE;
    loop {
        let report = world.poll_guard().unwrap();
        assert!(!report.reset);
        if report.state == GuardState::RestoredLive {
            break;
        }
        assert!(
            world.runs(&candidate(target, 1)),
            "nothing half-way while the guard waits"
        );
        assert!(world.now() < limit, "the guard waits too long");
        world.host.advance(report.next);
    }
    assert_eq!(world.now(), limit);
    world
}

/// P-35, first part: the guard neither waits for the lock nor reads the disk.
#[test]
fn p35_a_hung_fsync_does_not_delay_the_live_restore() {
    for target in TARGETS {
        let mut world = hang_in_confirm(target);
        assert!(world.routerd.is_blocked(), "SIGKILL waits for the disk");
        assert!(world.host.is_locked());
        assert!(world.runs(&base_doc(target)));
        assert!(world.host.peek(File::Taint).is_some());
        // It stays that way, and nothing else starts.
        for _ in 0..100 {
            let report = world.tick(secs(1)).0.unwrap();
            assert_eq!(report.state, GuardState::RestoredLive);
        }
        assert!(world.runs(&base_doc(target)));
        assert!(world.start_routerd().is_err());
    }
}

/// P-35, the write was lost: store and live state agree, so work goes on.
#[test]
fn p35_after_the_hang_a_lost_confirm_is_reverted() {
    for target in TARGETS {
        let mut world = hang_in_confirm(target);
        world.host.recover(false);
        assert!(!world.routerd.is_running() && !world.host.is_locked());
        world.engine = None;
        world.converge();
        world.assert_at_rest();
        assert_eq!(world.lkg(), 1);
        assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
        assert_eq!(world.host.peek(File::Taint), None);
        world.pending(101, &candidate(target, 2));
    }
}

/// P-35, the write reached the disk: the slot names the candidate and the old LKG runs.
/// The outcome is `confirmed`, the difference is drift, and a person decides.
#[test]
fn p35_after_the_hang_a_landed_confirm_is_drift_and_blocks_writes() {
    for target in TARGETS {
        let mut world = hang_in_confirm(target);
        world.host.recover(true);
        world.engine = None;
        world.converge();
        assert_eq!(world.lkg(), 2);
        assert_eq!(world.outcome(100), Some(TransactionState::Confirmed));
        assert_eq!(world.look(100).state, TransactionState::Confirmed);
        assert!(world.runs(&base_doc(target)), "nobody changes it unasked");
        for _ in 0..2 {
            let now = world.now();
            let status = world.engine().status(now).unwrap();
            assert_eq!(status.drift.state, DriftState::Detected);
            assert_eq!(status.write_block, Some(WriteBlock::StoreUnavailable));
            let e = world.try_stage(101, &candidate(target, 2)).unwrap_err();
            assert_eq!(e.code, ErrorCode::StoreUnavailable);
            // A restart is no decision.
            world.kill_routerd();
            world.start_routerd().unwrap();
            world.poll_guard();
        }

        let now = world.now();
        let e = world.engine().clear_taint(&core(1), now).unwrap_err();
        assert_eq!(e.code, ErrorCode::GrantMissing);
        world.engine().clear_taint(&local(), now).unwrap();
        // Applying the confirmed document again removes the drift.
        let transaction = world.pending(102, &candidate(target, 1));
        world.confirm(&transaction).unwrap();
        world.converge();
        world.assert_at_rest();
    }
}

/// A reset ends the disagreement: the machine boots what the slot names.
#[test]
fn p35_a_reset_during_the_hang_follows_the_slot() {
    for target in TARGETS {
        let mut world = hang_in_confirm(target);
        world.host.set_fault(None);
        world.boot();
        world.converge();
        world.assert_at_rest();
        assert_eq!(world.lkg(), 1);
        assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    }
}

/// The hang hits an apply step on OpenWrt, or the record of the finished apply.
#[test]
fn p35_a_hang_during_the_apply() {
    for target in TARGETS {
        let mut world = World::new(target);
        let transaction = world.stage(100, &candidate(target, 1));
        let params = world.apply_request(&transaction);
        world.try_apply(&core(1), &params).unwrap();
        for _ in 0..3 {
            world.tick(ms(50));
        }
        world.host.set_fault(Some(DiskFault::Hung));
        for _ in 0..STEPS + 1 {
            world.poll_routerd();
        }
        assert!(world.routerd.is_blocked());
        world.host.advance(secs(WINDOW.into()));
        for _ in 0..200 {
            world.host.advance(ms(50));
            world.poll_guard();
        }
        assert!(world.runs(&base_doc(target)), "{target:?}");
        world.host.recover(true);
        world.converge();
        world.assert_at_rest();
        assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    }
}

/// If the live state cannot be restored either, only a reset is left.
#[test]
fn p35_a_failed_live_restore_asks_for_a_reset() {
    let mut world = World::new(Target::Linux);
    world.pending(100, &candidate(Target::Linux, 1));
    world.host.set_fault(Some(DiskFault::Hung));
    world.live.lock().faults_mut().ignore = Some(ResourceKind::FirewallNat);
    world.host.advance(secs(WINDOW.into()));
    let report = world.poll_guard().unwrap();
    assert!(report.reset);

    // A guard that starts while the disk hangs has nothing in memory.
    let mut world = World::new(Target::Linux);
    world.pending(100, &candidate(Target::Linux, 1));
    world.kill_guard();
    world.host.set_fault(Some(DiskFault::Hung));
    world.start_guard();
    world.poll_guard();
    world.host.set_fault(None);
    world.boot();
    assert!(world.runs(&base_doc(Target::Linux)));
}

#[test]
fn a_full_disk_refuses_a_stage_and_does_not_stop_a_revert() {
    for target in TARGETS {
        let mut world = World::new(target);
        world.host.set_fault(Some(DiskFault::Full));
        let e = world.try_stage(100, &candidate(target, 1)).unwrap_err();
        assert_eq!(e.code, ErrorCode::StoreUnavailable);
        assert_eq!(world.engine().revision().head_generation, generation(1));
        world.host.set_fault(None);

        let transaction = world.pending(101, &candidate(target, 1));
        world.host.set_fault(Some(DiskFault::Full));
        let e = world.confirm(&transaction).unwrap_err();
        assert_eq!(e.code, ErrorCode::StoreUnavailable);
        assert_eq!(world.look(101).phase, Some(Phase::Applied));
        world.converge();
        world.assert_at_rest();
        assert_eq!(world.host.peek(File::Reserve), None);
        assert_eq!(world.outcome(101), Some(TransactionState::Reverted));
        let e = world.try_stage(102, &candidate(target, 2)).unwrap_err();
        assert_eq!(e.code, ErrorCode::StoreUnavailable, "no room for a revert");

        // A full overlay at boot is no reason for the recovery profile.
        world.host.set_fault(None);
        world.pending(103, &candidate(target, 2));
        world.host.set_fault(Some(DiskFault::Full));
        world.host.cut_power();
        let settled = world.boot();
        assert!(matches!(settled.state, SafeState::Lkg(_)), "{settled:?}");
        world.converge();
        world.assert_at_rest();
    }
}

#[test]
fn a_read_only_disk_does_not_stop_a_revert() {
    for target in TARGETS {
        let mut world = World::new(target);
        let transaction = world.pending(100, &candidate(target, 1));
        world.host.set_fault(Some(DiskFault::ReadOnly));
        let e = world.confirm(&transaction).unwrap_err();
        assert_eq!(e.code, ErrorCode::StoreUnavailable);
        let now = world.now();
        let shown = world
            .engine()
            .revert(&core(1), &revert_request(100, 2), now)
            .unwrap();
        assert_eq!(shown.phase, Some(Phase::Reverting));
        let report = world.tick(ms(1)).0.unwrap();
        assert_eq!(report.state, GuardState::RestoredLive);
        assert!(world.runs(&base_doc(target)));
        assert_eq!(world.look(100).phase, Some(Phase::Reverting));

        // The next boot also selects the LKG, or on OpenWrt nothing that is in doubt.
        let host = world.host.start_process();
        let settled = settle(Box::new(host), true);
        match target {
            Target::Linux => assert!(matches!(settled.state, SafeState::Lkg(_))),
            Target::OpenWrt => assert!(matches!(
                settled.state,
                SafeState::Recovery(RecoveryReason::Store(_))
            )),
        }
        world.host.cut_power();
        world.host.set_fault(None);
        world.converge();
        world.assert_at_rest();
        assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    }
}

/// The disk becomes writable again without a reboot.
#[test]
fn a_revert_is_recorded_when_the_disk_works_again() {
    for target in TARGETS {
        let mut world = World::new(target);
        world.pending(100, &candidate(target, 1));
        world.host.set_fault(Some(DiskFault::ReadOnly));
        world.tick(secs(WINDOW.into()));
        for _ in 0..10 {
            world.tick(secs(10));
        }
        assert!(world.runs(&base_doc(target)));
        assert_eq!(world.outcome(100), None);
        world.host.set_fault(None);
        world.converge();
        world.assert_at_rest();
        assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
        assert_eq!(world.host.peek(File::Taint), None);
    }
}

fn two_confirmed(target: Target) -> World {
    let mut world = World::new(target);
    let transaction = world.pending(100, &candidate(target, 1));
    world.confirm(&transaction).unwrap();
    world.converge();
    assert_eq!(world.lkg(), 2);
    world
}

#[test]
fn a_damaged_artifact_is_replaced_by_its_copy() {
    for target in TARGETS {
        let mut world = two_confirmed(target);
        world.host.corrupt(File::Artifact(generation(2)));
        world.boot();
        world.converge();
        world.assert_at_rest();
        assert!(world.runs(&candidate(target, 1)));
        // Also while a change is pending.
        world.pending(101, &candidate(target, 2));
        world.host.cut_power();
        let settled = world.boot();
        assert!(matches!(settled.state, SafeState::Lkg(_)));
        assert!(world.runs(&candidate(target, 1)));
    }
}

/// Both copies of the LKG are gone. Generation 1 is intact, and nobody may take it: it
/// could open what was closed since.
#[test]
fn two_damaged_copies_start_the_recovery_profile() {
    for target in TARGETS {
        for pending in [false, true] {
            let mut world = two_confirmed(target);
            if pending {
                world.pending(101, &candidate(target, 2));
            }
            world.host.corrupt(File::Artifact(generation(2)));
            world.host.corrupt(File::LkgCopy);
            world.host.cut_power();
            let settled = world.boot();
            assert_eq!(
                settled.state,
                SafeState::Recovery(RecoveryReason::ArtifactDamaged),
                "{target:?} {pending}"
            );
            assert!(world.live.lock().in_recovery());
            assert_eq!(*world.live.lock().running(), Default::default());
            assert_eq!(world.poll_guard().unwrap().state, GuardState::Recovery);
            assert_eq!(world.host.peek(File::BootOk), None);
            world.start_routerd().unwrap();
            let now = world.now();
            let status = world.engine().status(now).unwrap();
            assert_eq!(status.write_block, Some(WriteBlock::RecoveryProfile));
        }
    }
}

/// Both copies are lost while the guard has the LKG in memory, and when it has not.
#[test]
fn a_revert_uses_the_copy_in_memory() {
    for target in TARGETS {
        let mut world = two_confirmed(target);
        world.pending(101, &candidate(target, 2));
        world.host.corrupt(File::Artifact(generation(2)));
        world.host.corrupt(File::LkgCopy);
        world.tick(secs(WINDOW.into()));
        assert!(world.runs(&candidate(target, 1)));
        assert!(!world.live.lock().in_recovery());

        let mut world = two_confirmed(target);
        world.pending(101, &candidate(target, 2));
        world.host.corrupt(File::Artifact(generation(2)));
        world.host.corrupt(File::LkgCopy);
        world.kill_guard();
        world.start_guard();
        assert_eq!(world.poll_guard().unwrap().state, GuardState::Unready);
        world.tick(secs(WINDOW.into()));
        assert!(world.live.lock().in_recovery());
        assert_eq!(world.outcome(101), Some(TransactionState::Failed));
    }
}

#[test]
fn a_damaged_slot_leaves_the_other_one() {
    for target in TARGETS {
        // The older slot does not matter.
        let mut world = two_confirmed(target);
        world.host.corrupt(File::Lkg(Slot::A));
        let settled = world.boot();
        assert!(settled.slot_damaged);
        assert_eq!(world.lkg(), 2);

        // Without the newer one the previous LKG is the last that was confirmed.
        let mut world = two_confirmed(target);
        world.host.corrupt(File::Lkg(Slot::B));
        assert!(world.boot().slot_damaged);
        assert_eq!(world.lkg(), 1);

        world.host.corrupt(File::Lkg(Slot::A));
        let settled = world.boot();
        assert_eq!(settled.state, SafeState::Recovery(RecoveryReason::NoLkg));
        assert!(world.live.lock().in_recovery());
    }
}

/// `tx.json` is damaged while the device runs. Nobody knows the deadline any more.
#[test]
fn an_unreadable_transaction_is_reverted_at_once() {
    for target in TARGETS {
        let mut world = World::new(target);
        let transaction = world.pending(100, &candidate(target, 1));
        world.host.corrupt(File::Tx);
        let evidence = world.signed();
        let params = world.confirm_request(&transaction, evidence);
        assert!(world.send_confirm(&core(1), &params).is_err());
        world.tick(ms(1));
        assert!(world.runs(&base_doc(target)));
        world.converge();
        world.assert_at_rest();
        assert_eq!(world.outcome(100), Some(TransactionState::Reverted));

        // After K8 the slot still tells the truth.
        let transaction = world.pending(101, &candidate(target, 2));
        world.host.crash_at(CrashPoint::K8, Crash::Process);
        assert!(world.confirm(&transaction).is_err());
        world.host.corrupt(File::Tx);
        world.converge();
        world.assert_at_rest();
        assert_eq!(world.outcome(101), Some(TransactionState::Confirmed));
        assert!(world.runs(&candidate(target, 2)));
    }
}

/// The boot does not go on with the wrong ports.
#[test]
fn an_unknown_management_interface_starts_the_recovery_profile() {
    let mut world = World::new(Target::Linux);
    world.host.power_on();
    let settled = settle(Box::new(world.host.start_process()), false);
    assert_eq!(
        settled.state,
        SafeState::Recovery(RecoveryReason::ManagementMissing)
    );
    assert_eq!(world.host.peek(File::BootOk), None);
}
