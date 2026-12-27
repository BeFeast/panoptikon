//! Section 8.4 of the protocol ADR: one test per row, named after the row.
//!
//! Each of them runs a whole connection against the engine. None of them may change the
//! device, except where an operator does.

use routerd_core_client::manager::{Answer, Outcome, StageRequest};
use routerd_core_client::reconcile::Owner;
use routerd_core_client::record::KnownConfig;
use routerd_core_client::snapshot::{recovery_step, BlockReason, ConfirmState, WriteAccess};
use routerd_core_client::{reconcile, CoreEvent, DeviceRecord, Finding, Refused};
use routerd_engine::host::{File, Host, Target};
use routerd_protocol::common::Sha256;
use routerd_protocol::telemetry::WriteBlock;
use routerd_protocol::transaction::{ApprovalPurpose, TransactionState};
use routerd_protocol::ErrorCode;

use crate::base::source;
use crate::link::*;
use crate::support::*;

const TARGET: Target = Target::Linux;

fn other_digest() -> Option<Sha256> {
    Some(Sha256::new("ab".repeat(32)).unwrap())
}

/// Try to stage while changes are blocked for this reason.
fn assert_no_stage(link: &mut Link, id: u64, reason: BlockReason) {
    let result = link.try_stage(id, &candidate(TARGET, 9), None);
    assert_eq!(result.unwrap_err(), Refused::WritesBlocked(reason));
}

/// The same while the device can run something that nobody has confirmed. It refuses a plan
/// then, and this Core refuses the stage without asking for one.
fn assert_no_plan_and_no_stage(link: &mut Link, id: u64, reason: BlockReason, code: ErrorCode) {
    let desired = source(&document(&candidate(TARGET, 9)));
    let request = link.core.plan(desired, link.time).unwrap();
    match link.answer(request) {
        Answer::Refused(error) => assert_eq!(error.code, code),
        other => panic!("{other:?}"),
    }
    let request = StageRequest {
        transaction_id: uuid(id),
        plan_digest: other_digest().unwrap(),
        drift_digest: None,
        actor: actor(),
        comment: None,
    };
    let refused = link.core.prepare_stage(request, link.time).unwrap_err();
    assert_eq!(refused, Refused::WritesBlocked(reason));
}

/// Row 1: a different `store_epoch`. The device was reset or replaced.
#[test]
fn row_1_another_store_epoch_blocks_writes_until_an_operator_adopts_the_device() {
    let world = World::new(TARGET);
    let mut record = record_of(&world);
    record.known.as_mut().unwrap().store_epoch = uuid(0xf);
    record.known.as_mut().unwrap().generation = generation(12);
    let mut link = Link::new(world, record.clone());
    link.settle();

    assert_eq!(link.rows(), [1]);
    let snapshot = link.snapshot();
    assert_eq!(
        snapshot.finding,
        Some(Finding::StoreReplaced {
            known: uuid(0xf),
            found: uuid(0xe),
        })
    );
    link.assert_blocked(BlockReason::StoreReplaced);
    assert_no_stage(&mut link, 100, BlockReason::StoreReplaced);
    link.run(secs(120));
    assert_eq!(link.saved, record, "Core keeps its record until then");
    link.assert_only_read();

    // The operator has to have seen the current state.
    let mut seen = KnownConfig::from(&snapshot.device.unwrap());
    let old = record.known.unwrap();
    let e = link.core.adopt_device(&old, link.time).unwrap_err();
    assert_eq!(e, Refused::NothingToAdopt);
    seen.store_epoch = uuid(0xe);
    link.core.adopt_device(&seen, link.time).unwrap();
    link.settle();
    assert_eq!(link.fetched(), [1]);
    link.assert_only_read();
    link.assert_in_sync();
}

/// Row 2: `write_block` is set. Every value matches, and two of them come from the engine.
#[test]
fn row_2_a_write_block_blocks_writes_and_shows_the_recovery_step() {
    let world = World::new(TARGET);
    let record = record_of(&world);
    let mut link = Link::new(world, record.clone());
    let mut status = link.world.engine().status(secs(1)).unwrap();
    for block in [
        WriteBlock::NotAdopted,
        WriteBlock::RestoreFailed,
        WriteBlock::LkgSchemaUnsupported,
        WriteBlock::CoreInstanceConflict,
        WriteBlock::StoreUnavailable,
        WriteBlock::UnconfirmedBudget,
        WriteBlock::RecoveryProfile,
    ] {
        status.write_block = Some(block);
        let finding = reconcile(&record, &uuid(1), &status);
        assert_eq!(finding.row(), 2, "{block:?}");
        assert!(!recovery_step(block).is_empty());
    }

    // The live state was restored without the store.
    let mut files = link.world.host.start_process();
    files.replace(File::Taint, "{}").unwrap();
    link.settle();
    assert_eq!(link.rows(), [2]);
    let blocked = BlockReason::Device(WriteBlock::StoreUnavailable);
    link.assert_blocked(blocked);
    assert_eq!(
        link.snapshot().recovery_step,
        Some(recovery_step(WriteBlock::StoreUnavailable))
    );
    assert_no_plan_and_no_stage(&mut link, 100, blocked, ErrorCode::StoreUnavailable);
    link.assert_only_read();

    // The settle step did not finish, so the device runs the recovery profile.
    files.remove(File::BootOk).unwrap();
    link.run(secs(31));
    let blocked = BlockReason::Device(WriteBlock::RecoveryProfile);
    link.assert_blocked(blocked);
    assert_no_plan_and_no_stage(&mut link, 100, blocked, ErrorCode::WriteBlocked);
    link.assert_only_read();
}

/// Row 2 with `unconfirmed_budget`: only a signed approval lets an apply through, and
/// the rows below still count.
#[test]
fn row_2_a_used_up_budget_needs_a_signed_apply() {
    let mut link = Link::in_sync();
    for id in 100..103 {
        link.apply(id, &candidate(TARGET, id));
        let request = routerd_core_client::manager::RevertRequest {
            transaction_id: uuid(id),
            actor: actor(),
            comment: None,
        };
        link.core.revert(request, link.time).unwrap();
        link.settle();
        assert_eq!(link.decided(id).state, TransactionState::Reverted);
    }
    let snapshot = link.snapshot();
    assert_eq!(snapshot.finding.as_ref().unwrap().row(), 2);
    assert_eq!(snapshot.writes, WriteAccess::ApprovalRequired);
    assert!(snapshot.recovery_step.is_some());

    let doc = candidate(TARGET, 7);
    let transaction = link.stage(103, &doc);
    // A status after the stage still has the block.
    link.run(secs(31));
    let mut request = Link::apply_request(&transaction);
    let e = link.core.apply(request.clone(), link.time).unwrap_err();
    assert_eq!(e, Refused::ApprovalRequired);
    request.approval = Some(link.world.sign(OPERATOR, ApprovalPurpose::Apply));
    link.core.apply(request, link.time).unwrap();
    link.settle();
    link.send_confirm(103).unwrap();
    link.settle();
    link.assert_in_sync();

    // A diverged history below the block is not hidden by it.
    let mut status = link.world.engine().status(secs(1)).unwrap();
    status.write_block = Some(WriteBlock::UnconfirmedBudget);
    let mut record = link.saved.clone();
    record.known.as_mut().unwrap().generation = generation(50);
    let finding = reconcile(&record, &uuid(1), &status);
    assert!(matches!(finding.deciding(), Finding::Diverged { .. }));
}

/// Row 3: an open transaction Core knows. It is resumed and never confirmed by Core.
#[test]
fn row_3_a_known_open_transaction_is_resumed_and_never_confirmed_by_core() {
    let mut link = Link::in_sync();
    let doc = candidate(TARGET, 1);
    link.apply(100, &doc);
    let saved = link.saved.clone();
    link.restart_core(saved);
    link.requests.clear();
    link.settle();

    assert_eq!(link.rows(), [3]);
    assert!(link.asked_for("tx.get") >= 1);
    link.assert_blocked(BlockReason::TransactionOpen);
    let pending = link.pending();
    assert_eq!(pending.transaction.transaction_id, uuid(100));
    assert_eq!(pending.other_owner, None);
    assert_eq!(pending.confirm, ConfirmState::Ready);
    assert_eq!(pending.transaction.affected.len(), STEPS);
    link.run(secs(60));
    link.assert_only_read();
    assert_eq!(link.world.lkg(), 1);

    // Nobody confirms, so the device goes back.
    link.run(secs(WINDOW.into()));
    link.assert_only_read();
    assert_eq!(link.decided(100).state, TransactionState::Reverted);
    link.assert_in_sync();
}

/// Row 4: an open transaction Core does not know. Core shows it and waits.
#[test]
fn row_4_an_unknown_open_transaction_is_shown_and_not_decided() {
    // Someone on the console, and this Core before it lost its database.
    for (auth, owner) in [(local(), Owner::Local), (core(1), Owner::ThisCore)] {
        let mut link = Link::in_sync();
        let now = link.world.now();
        let revision = link.world.engine().revision();
        let params = stage_request(200, revision, &candidate(TARGET, 2));
        let result = link.world.engine().stage(&auth, &params, now).unwrap();
        let apply = link.world.apply_request(&result.transaction.unwrap());
        link.world.try_apply(&auth, &apply).unwrap();
        link.settle();
        link.run(secs(31));

        // An event tells it at once, and the session after the apply finds it again.
        assert_eq!(link.rows(), [4, 4]);
        link.assert_blocked(BlockReason::TransactionOpen);
        let pending = link.pending();
        assert_eq!(pending.other_owner, Some(owner));
        assert_eq!(pending.confirm, ConfirmState::NotOwn);
        assert!(!pending.can_revert);
        let e = link.send_confirm(200).unwrap_err();
        assert_eq!(e, Refused::NotOwnTransaction);
        let blocked = BlockReason::TransactionOpen;
        assert_no_plan_and_no_stage(&mut link, 100, blocked, ErrorCode::TransactionOpen);

        link.run(secs(WINDOW.into()));
        link.assert_only_read();
        assert_eq!(link.rows(), [4, 4, 5]);
        assert_eq!(link.decided(200).state, TransactionState::Reverted);
        link.assert_in_sync();
    }

    // Another Core.
    let mut world = World::new(TARGET);
    let record = record_of(&world);
    world.pending(300, &candidate(TARGET, 3));
    let status = world.engine().status(secs(1)).unwrap();
    let finding = reconcile(&record, &uuid(2), &status);
    assert_eq!(
        finding,
        Finding::UnknownTransaction {
            transaction_id: uuid(300),
            owner: Owner::Foreign,
        }
    );
}

/// Row 5: same generation and digest. Core only finds out about its unfinished calls.
#[test]
fn row_5_the_same_generation_is_in_sync_and_resolves_unfinished_calls() {
    // The stage never arrived.
    let mut link = Link::in_sync();
    link.lose = Some(("tx.stage", false));
    let lost = link.try_stage(100, &candidate(TARGET, 1), None).unwrap();
    assert_eq!(lost, Answer::Lost);
    assert!(link.saved.unfinished(&uuid(100)).is_some());
    link.requests.clear();
    link.settle();
    assert_eq!(link.rows(), [5]);
    assert_eq!(link.asked_for("tx.get"), 1);
    assert_eq!(link.outcome(100), Some(Outcome::NeverHappened));
    link.assert_only_read();
    link.assert_in_sync();

    // The transaction ended while Core was away.
    link.apply(101, &candidate(TARGET, 1));
    link.up = false;
    link.cut();
    link.run(secs(WINDOW.into()));
    link.up = true;
    link.take_events();
    link.requests.clear();
    link.run(secs(61));
    assert_eq!(link.rows(), [5]);
    assert_eq!(link.decided(101).state, TransactionState::Reverted);
    link.assert_only_read();
    link.assert_in_sync();
}

/// Row 6: a higher confirmed generation. Core fetches what it missed.
#[test]
fn row_6_a_higher_generation_is_fetched_and_adopted() {
    // Changes made on the console while Core was away.
    let mut link = Link::in_sync();
    link.up = false;
    link.cut();
    for id in 200..203 {
        let transaction = link.world.pending(id, &candidate(TARGET, id));
        link.world.confirm(&transaction).unwrap();
        link.world.converge();
    }
    link.up = true;
    link.run(secs(61));
    assert_eq!(link.rows(), [6, 5]);
    assert_eq!(link.fetched(), [2, 3, 4], "oldest first");
    assert_eq!(link.saved.known.as_ref().unwrap().generation, generation(4));
    link.assert_only_read();
    link.assert_in_sync();

    // The answer to a confirm was lost.
    link.apply(100, &candidate(TARGET, 1));
    link.take_events();
    link.requests.clear();
    link.lose = Some(("tx.confirm", true));
    let request = link.send_confirm(100).unwrap();
    assert_eq!(link.answer(request), Answer::Lost);
    link.settle();
    assert_eq!(link.rows(), [6, 5]);
    assert_eq!(link.fetched(), [5]);
    assert_eq!(link.decided(100).state, TransactionState::Confirmed);
    assert_eq!(link.changes(), ["tx.confirm"], "sent once");
    link.assert_in_sync();
}

/// Row 7: a lower generation, or the same number with another digest.
#[test]
fn row_7_a_diverged_history_blocks_writes_until_an_operator_picks_one() {
    for number in [5, 1] {
        let mut link = Link::new(World::new(TARGET), DeviceRecord::default());
        let mut record = record_of(&link.world);
        let known = record.known.as_mut().unwrap();
        known.generation = generation(number);
        known.digest = other_digest();
        link.restart_core(record.clone());
        link.settle();

        assert_eq!(link.rows(), [7]);
        link.assert_blocked(BlockReason::Diverged);
        assert_no_stage(&mut link, 100, BlockReason::Diverged);
        link.run(secs(120));
        link.assert_only_read();
        assert_eq!(link.saved.known, record.known);

        // The device moves on past the number that Core knows, and Core restarts. The
        // histories are still two different ones.
        for id in 200..206 {
            let transaction = link.world.pending(id, &candidate(TARGET, id));
            link.world.confirm(&transaction).unwrap();
            link.world.converge();
        }
        let saved = link.saved.clone();
        assert!(saved.diverged);
        link.restart_core(saved);
        link.settle();
        assert_eq!(link.rows(), [7]);
        link.assert_blocked(BlockReason::Diverged);

        let seen = KnownConfig::from(&link.snapshot().device.unwrap());
        link.core.adopt_device(&seen, link.time).unwrap();
        link.settle();
        link.assert_only_read();
        link.assert_in_sync();
        // Core's version goes the way of every other change.
        link.change(100, &candidate(TARGET, 1));
    }
}

/// Between rows 6 and 7: the number is higher, and the generation that Core knows is
/// not part of that history.
#[test]
fn row_7_is_also_found_below_a_higher_generation() {
    let mut world = World::new(TARGET);
    let mut record = record_of(&world);
    record.known.as_mut().unwrap().digest = other_digest();
    let transaction = world.pending(200, &candidate(TARGET, 2));
    world.confirm(&transaction).unwrap();
    world.converge();
    let mut link = Link::new(world, record);
    link.settle();
    assert_eq!(link.rows(), [6, 7]);
    assert_eq!(link.fetched(), Vec::<u64>::new());
    link.assert_blocked(BlockReason::Diverged);
    link.assert_only_read();
    assert!(link.saved.diverged);
}

/// A device that is new to Core is read and never written.
#[test]
fn a_new_core_adopts_what_the_device_has() {
    let mut link = Link::new(World::new(TARGET), DeviceRecord::default());
    link.settle();
    assert_eq!(link.rows(), [6, 5]);
    assert_eq!(link.fetched(), [1]);
    assert_eq!(link.saved.device_id, Some(uuid(0xd)));
    assert!(link.events.contains(&CoreEvent::RecordChanged));
    link.assert_only_read();
    link.assert_in_sync();
}
