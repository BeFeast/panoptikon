//! Whole changes through Core, sessions, framing and the engine.

use routerd_core_client::manager::{Answer, Outcome, RevertRequest, StageRequest};
use routerd_core_client::snapshot::{
    BlockReason, ConfirmState, Connection, Disconnect, WriteAccess,
};
use routerd_core_client::{Finding, Refused};
use routerd_engine::host::Target;
use routerd_protocol::handshake::CloseCode;
use routerd_protocol::telemetry::DriftState;
use routerd_protocol::transaction::{
    ConfirmEvidence, EndReason, EvidenceType, Phase, TransactionState,
};
use routerd_protocol::ErrorCode;

use crate::link::*;
use crate::support::*;

const TARGET: Target = Target::Linux;

/// Connect, plan, stage, apply, connect again, confirm.
#[test]
fn a_change_is_confirmed_in_a_new_session_and_both_sides_agree() {
    let mut link = Link::in_sync();
    let doc = candidate(TARGET, 1);
    let transaction = link.stage(100, &doc);
    let first = session_id(&mut link);
    link.core
        .apply(Link::apply_request(&transaction), link.time)
        .unwrap();
    link.pump();
    let own = link.saved.unfinished(&uuid(100)).unwrap();
    assert_eq!(own.apply_session, Some(first.clone()));
    let pending = link.pending();
    assert_eq!(pending.transaction.phase, Some(Phase::Applying));
    assert_eq!(pending.confirm, ConfirmState::NotApplied);
    assert_eq!(
        link.send_confirm_without_evidence(100),
        Refused::NotConfirmable(ConfirmState::NotApplied)
    );

    // The device closes every session when the change is made.
    while link.is_connected() {
        link.step(ms(50));
    }
    let snapshot = link.snapshot();
    assert_eq!(
        snapshot.connection,
        Connection::Offline {
            reason: Disconnect::ClosedByDevice {
                code: CloseCode::PostApply
            },
            retry_in_ms: 0,
        }
    );
    assert!(snapshot.stale);
    assert_eq!(snapshot.writes, WriteAccess::Blocked(BlockReason::Offline));
    assert_eq!(snapshot.pending.unwrap().confirm, ConfirmState::Offline);

    link.step(ms(50));
    assert_ne!(session_id(&mut link), first);
    let snapshot = link.snapshot();
    assert_eq!(snapshot.active_generation, Some(generation(2)));
    assert_eq!(
        snapshot.device.unwrap().confirmed_generation,
        generation(1),
        "the last-known-good is the old one until the confirm"
    );
    let pending = link.pending();
    assert_eq!(pending.confirm, ConfirmState::Ready);
    assert!(pending.can_revert);
    assert!(pending.transaction.confirm_challenge.is_some());
    assert_eq!(pending.transaction.affected.len(), STEPS);
    // Counted down locally, and never more than the device has left.
    let left = pending.transaction.remaining_ms.unwrap();
    link.time += ms(700);
    assert_eq!(link.pending().transaction.remaining_ms, Some(left - 700));

    // What Core can make up itself is refused before it is sent.
    let claim = ConfirmEvidence {
        kind: EvidenceType::Operator,
        policy_id: None,
        approval: None,
        path: Some(link.world.connect()),
    };
    let request = link.confirm_request(100, claim);
    match link.core.confirm(request, link.time).unwrap_err() {
        Refused::Protocol(e) => assert_eq!(e.code, ErrorCode::EvidenceInsufficient),
        other => panic!("{other:?}"),
    }

    link.take_events();
    let request = link.send_confirm(100).unwrap();
    match link.answer(request) {
        Answer::Transaction(t) => assert_eq!(t.state, TransactionState::Confirmed),
        other => panic!("{other:?}"),
    }
    link.settle();
    assert_eq!(link.changes(), ["tx.stage", "tx.apply", "tx.confirm"]);
    assert_eq!(link.decided(100).state, TransactionState::Confirmed);
    assert_eq!(link.world.lkg(), 2);
    assert_eq!(link.saved.known.as_ref().unwrap().generation, generation(2));
    assert_eq!(link.fetched(), [2]);
    assert!(link.world.runs(&doc));
    link.assert_in_sync();
    link.change(101, &candidate(TARGET, 2));
}

/// The rule holds in Core too, whatever the device says.
#[test]
fn core_does_not_confirm_in_the_session_that_applied() {
    let mut link = Link::in_sync();
    link.apply(100, &candidate(TARGET, 1));
    assert_eq!(link.pending().confirm, ConfirmState::Ready);
    // As if this session had sent the apply.
    let mut record = link.saved.clone();
    let now = session_id(&mut link);
    record.unfinished[0].apply_session = Some(now.clone());
    link.restart_core(record);
    link.reuse_session_id(&now);
    link.settle();
    assert_eq!(session_id(&mut link), now);
    let pending = link.pending();
    assert!(pending.transaction.confirm_challenge.is_some());
    assert_eq!(pending.confirm, ConfirmState::ReconnectRequired);
    assert_eq!(
        link.send_confirm(100).unwrap_err(),
        Refused::NotConfirmable(ConfirmState::ReconnectRequired)
    );
    // A new one is allowed to.
    link.core.reconnect(link.time);
    link.settle();
    assert_eq!(link.pending().confirm, ConfirmState::Ready);
    link.send_confirm(100).unwrap();
    link.settle();
    link.assert_in_sync();
}

#[test]
fn an_operator_reverts_a_pending_change() {
    let mut link = Link::in_sync();
    link.apply(100, &candidate(TARGET, 1));
    let request = RevertRequest {
        transaction_id: uuid(100),
        actor: actor(),
        comment: None,
    };
    link.core.revert(request, link.time).unwrap();
    link.pump();
    assert_eq!(link.pending().confirm, ConfirmState::Reverting);
    link.settle();
    assert_eq!(link.decided(100).reason, Some(EndReason::Requested));
    link.assert_in_sync();
}

/// Core dies while a change is pending. The new one finds it and lets the operator
/// decide, or the device goes back at its own deadline.
#[test]
fn a_core_crash_during_a_pending_change() {
    for confirms in [true, false] {
        let mut link = Link::in_sync();
        let doc = candidate(TARGET, 1);
        link.apply(100, &doc);
        let before = link.pending().transaction.remaining_ms.unwrap();
        let saved = link.saved.clone();
        link.restart_core(saved);
        assert_eq!(link.snapshot().pending, None, "nothing is known yet");
        link.run(secs(20));
        let pending = link.pending();
        assert!(pending.transaction.remaining_ms.unwrap() <= before - 20_000);
        assert_eq!(pending.transaction.affected.len(), STEPS);
        assert_eq!(pending.confirm, ConfirmState::Ready);
        if confirms {
            link.send_confirm(100).unwrap();
            link.settle();
            assert!(link.world.runs(&doc));
        } else {
            link.run(secs(WINDOW.into()));
            assert_eq!(link.decided(100).reason, Some(EndReason::Deadline));
            assert!(link.world.runs(&base_doc(TARGET)));
        }
        link.assert_in_sync();
    }
}

/// routerd dies while a change is pending. The deadline does not move.
#[test]
fn a_routerd_crash_during_a_pending_change() {
    for confirms in [true, false] {
        let mut link = Link::in_sync();
        let doc = candidate(TARGET, 1);
        link.apply(100, &doc);
        let before = link.pending().transaction.remaining_ms.unwrap();
        link.world.kill_routerd();
        link.run(secs(10));
        let snapshot = link.snapshot();
        assert!(matches!(snapshot.connection, Connection::Offline { .. }));
        assert!(snapshot.stale);
        let pending = snapshot.pending.unwrap();
        assert_eq!(pending.confirm, ConfirmState::Offline);
        assert!(pending.transaction.remaining_ms.unwrap() <= before - 10_000);
        assert_eq!(pending.transaction.confirm_challenge, None);

        link.world.start_routerd().unwrap();
        link.run(secs(20));
        assert_eq!(link.pending().confirm, ConfirmState::Ready);
        assert!(link.pending().transaction.remaining_ms.unwrap() <= before - 30_000);
        if confirms {
            link.send_confirm(100).unwrap();
            link.settle();
            assert!(link.world.runs(&doc));
        } else {
            link.run(secs(WINDOW.into()));
            assert_eq!(link.decided(100).reason, Some(EndReason::Deadline));
            assert!(link.world.runs(&base_doc(TARGET)));
        }
        link.assert_in_sync();
    }
}

/// The countdown ends while the device is out of reach. Core claims no outcome.
#[test]
fn a_countdown_that_ended_offline_waits_for_the_device() {
    let mut link = Link::in_sync();
    link.apply(100, &candidate(TARGET, 1));
    link.up = false;
    link.cut();
    link.run(secs(WINDOW.into()));
    let pending = link.pending();
    assert_eq!(pending.transaction.remaining_ms, Some(0));
    assert_eq!(pending.transaction.state, TransactionState::AppliedPending);
    assert_eq!(link.outcome(100), None);
    link.up = true;
    link.run(secs(61));
    assert_eq!(link.decided(100).reason, Some(EndReason::Deadline));
    link.assert_in_sync();
}

/// Someone fixes something on the console. Core shows it and leaves it alone.
#[test]
fn manual_drift_blocks_writes_and_is_never_overwritten() {
    let mut link = Link::in_sync();
    let fixed = document(&low_risk(TARGET, 40)).resources;
    *link.world.live.lock().running_mut() = fixed.clone();
    link.run(secs(31));

    let snapshot = link.snapshot();
    assert_eq!(snapshot.finding, Some(Finding::InSync), "same generation");
    assert_eq!(snapshot.writes, WriteAccess::Blocked(BlockReason::Drift));
    let drift = snapshot.drift.unwrap();
    assert_eq!(drift.state, DriftState::Detected);
    assert_eq!(drift.items.len(), 1);

    // Neither time nor a reconnect nor a restart of either side touches it.
    link.run(secs(600));
    link.cut();
    link.settle();
    let saved = link.saved.clone();
    link.restart_core(saved);
    link.settle();
    link.world.start_routerd().unwrap();
    link.cut();
    link.run(secs(61));
    link.assert_blocked(BlockReason::Drift);
    link.assert_only_read();
    assert_eq!(*link.world.live.lock().running(), fixed);

    let doc = candidate(TARGET, 1);
    for digest in [None, link.saved.known.clone().unwrap().digest] {
        let e = link.try_stage(100, &doc, digest).unwrap_err();
        assert_eq!(e, Refused::WritesBlocked(BlockReason::Drift));
    }
    link.assert_only_read();
    assert_eq!(*link.world.live.lock().running(), fixed);

    // The operator has seen the difference and agrees to overwrite it.
    let answer = link.try_stage(100, &doc, drift.digest).unwrap();
    assert!(matches!(answer, Answer::Stage(_)));
    assert_eq!(
        link.pending().transaction.state,
        TransactionState::Validated
    );
}

/// Core is restored from a backup that is older than the device.
#[test]
fn a_core_from_an_old_backup_changes_nothing_on_the_device() {
    let mut link = Link::in_sync();
    let backup = link.saved.clone();
    link.change(100, &candidate(TARGET, 1));
    link.change(101, &candidate(TARGET, 2));
    // The device was restored too, or Core wrote its own history: same number, other
    // content.
    let mut diverged = backup.clone();
    let known = diverged.known.as_mut().unwrap();
    known.generation = generation(3);

    link.restart_core(diverged);
    link.requests.clear();
    let running = link.world.live.lock().running().clone();
    link.settle();
    assert_eq!(link.rows(), [7]);
    link.assert_blocked(BlockReason::Diverged);
    let e = link
        .try_stage(102, &candidate(TARGET, 3), None)
        .unwrap_err();
    assert_eq!(e, Refused::WritesBlocked(BlockReason::Diverged));
    link.run(secs(300));
    link.assert_only_read();
    assert_eq!(link.world.lkg(), 3);
    assert_eq!(*link.world.live.lock().running(), running);

    // A backup that is only old catches up, and also changes nothing.
    link.restart_core(backup);
    link.settle();
    assert_eq!(link.rows(), [6, 5]);
    link.assert_only_read();
    assert_eq!(*link.world.live.lock().running(), running);
    link.assert_in_sync();
}

/// A draft from before a reconnect or before another change needs a new plan.
#[test]
fn a_plan_is_good_for_one_session_and_one_revision() {
    let mut link = Link::in_sync();
    let doc = candidate(TARGET, 1);
    let plan = link.plan(&doc);
    let request = StageRequest {
        transaction_id: uuid(100),
        plan_digest: plan.plan_digest,
        drift_digest: None,
        actor: actor(),
        comment: None,
    };
    link.cut();
    link.settle();
    let e = link.core.prepare_stage(request.clone(), link.time);
    assert_eq!(e.unwrap_err(), Refused::PlanOutdated);

    // The device changes between the plan and the stage, and Core has not seen it.
    let e = {
        link.plan(&doc);
        let prepared = link.core.prepare_stage(request, link.time).unwrap();
        let transaction = link.world.pending(200, &candidate(TARGET, 2));
        link.world.confirm(&transaction).unwrap();
        let sent = link.core.commit_stage(prepared, link.time).unwrap();
        match link.answer(sent) {
            Answer::Refused(e) => e,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(e.code, ErrorCode::StaleGeneration);
    link.settle();
    assert_eq!(link.outcome(100), Some(Outcome::Forgotten));
    assert_eq!(link.rows(), [5, 6, 5]);
    link.assert_in_sync();
}

/// Core stops after it saved a change and before it sent it.
#[test]
fn a_prepared_change_that_was_never_sent_is_cleaned_up() {
    let mut link = Link::in_sync();
    let plan = link.plan(&candidate(TARGET, 1));
    let request = StageRequest {
        transaction_id: uuid(100),
        plan_digest: plan.plan_digest,
        drift_digest: None,
        actor: actor(),
        comment: None,
    };
    let prepared = link.core.prepare_stage(request.clone(), link.time).unwrap();
    // Reading the status in between does not give it up.
    link.run(secs(40));
    assert_eq!(link.outcome(100), None);
    link.cut();
    let e = link.core.commit_stage(prepared, link.time).unwrap_err();
    assert_eq!(e, Refused::SessionChanged);
    link.settle();
    assert_eq!(link.outcome(100), Some(Outcome::NeverHappened));
    link.assert_in_sync();

    link.plan(&candidate(TARGET, 1));
    let prepared = link.core.prepare_stage(request, link.time).unwrap();
    link.core.discard_stage(prepared);
    link.take_events();
    link.assert_in_sync();
    link.assert_only_read();
}

/// A lost answer to an apply. Core does not send it again and finds the change pending.
#[test]
fn a_lost_apply_answer_is_resolved_by_reading() {
    let mut link = Link::in_sync();
    let transaction = link.stage(100, &candidate(TARGET, 1));
    link.lose = Some(("tx.apply", true));
    let request = link
        .core
        .apply(Link::apply_request(&transaction), link.time)
        .unwrap();
    assert_eq!(link.answer(request), Answer::Lost);
    link.settle();
    assert_eq!(link.changes(), ["tx.stage", "tx.apply"]);
    assert_eq!(link.pending().confirm, ConfirmState::Ready);
    link.send_confirm(100).unwrap();
    link.settle();
    link.assert_in_sync();
}
