//! A compromised Core: it can ask for everything and prove nothing.

use routerd_engine::confirm::SimulatedApprovers;
use routerd_engine::host::Target;
use routerd_protocol::telemetry::WriteBlock;
use routerd_protocol::transaction::{
    Approval, ApprovalPurpose, ConfirmEvidence, EvidenceType, RiskClass, TransactionState,
};
use routerd_protocol::ErrorCode;

use crate::support::*;

const TARGET: Target = Target::Linux;

fn evidence(world: &World, kind: EvidenceType, approval: Option<Approval>) -> ConfirmEvidence {
    ConfirmEvidence {
        kind,
        policy_id: None,
        approval,
        path: Some(world.connect()),
    }
}

/// P-31. Nothing that Core can make up confirms a change.
#[test]
fn core_cannot_confirm_without_an_approval() {
    let mut world = World::new(TARGET);
    let transaction = world.stage(100, &candidate(TARGET, 1));
    assert_eq!(transaction.risk, Some(RiskClass::High));
    // Everything it could collect before the apply.
    let early = world.sign(OPERATOR, ApprovalPurpose::Apply);
    world.start_apply(&transaction);
    world.host.advance(ms(10));

    for kind in [
        EvidenceType::Operator,
        EvidenceType::Local,
        EvidenceType::HealthPolicy,
    ] {
        let claim = evidence(&world, kind, None);
        let params = world.confirm_request(&transaction, claim);
        let e = world.send_confirm(&core(1), &params).unwrap_err();
        assert_eq!(e.code, ErrorCode::EvidenceInsufficient, "{kind:?}");
    }

    let good = world
        .engine()
        .approval_statement(ApprovalPurpose::Confirm)
        .unwrap();
    let mut forged = vec![
        early,
        SimulatedApprovers::sign("key of the attacker", &good).unwrap(),
    ];
    // The right operator signed something else.
    let mut other = good.clone();
    other.device_id = uuid(0xdd);
    forged.push(SimulatedApprovers::sign(OPERATOR, &other).unwrap());
    let mut other = good.clone();
    other.boot_id = uuid(0xbb);
    forged.push(SimulatedApprovers::sign(OPERATOR, &other).unwrap());
    let mut other = good.clone();
    other.document_digest = other.plan_digest.clone();
    forged.push(SimulatedApprovers::sign(OPERATOR, &other).unwrap());
    let mut other = good.clone();
    other.purpose = ApprovalPurpose::Apply;
    forged.push(SimulatedApprovers::sign(OPERATOR, &other).unwrap());
    // Under the name of the enrolled key.
    let mut renamed = forged[1].clone();
    renamed.key_id = forged[0].key_id.clone();
    forged.push(renamed);
    for approval in forged {
        let claim = evidence(&world, EvidenceType::OperatorSigned, Some(approval));
        let params = world.confirm_request(&transaction, claim);
        let e = world.send_confirm(&core(1), &params).unwrap_err();
        assert_eq!(e.code, ErrorCode::ApprovalInvalid);
    }
    assert_eq!(world.lkg(), 1);
    world.converge();
    world.assert_at_rest();
}

/// An approval is good for one apply only.
#[test]
fn an_approval_cannot_be_replayed() {
    let mut world = World::new(TARGET);
    world.pending(100, &candidate(TARGET, 1));
    let old = world.signed();
    world.tick(secs(WINDOW.into()));
    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    let transaction = world.pending(101, &candidate(TARGET, 1));
    let mut replay = old;
    replay.path = Some(world.connect());
    let params = world.confirm_request(&transaction, replay);
    let e = world.send_confirm(&core(1), &params).unwrap_err();
    assert_eq!(e.code, ErrorCode::ApprovalInvalid);
}

fn revert_one(world: &mut World, id: u64) {
    world.pending(id, &candidate(TARGET, id));
    let number = world.look(id).generation.get();
    let now = world.now();
    world
        .engine()
        .revert(&core(1), &revert_request(id, number), now)
        .unwrap();
    world.tick(ms(1));
    assert_eq!(world.outcome(id), Some(TransactionState::Reverted));
}

/// Three changes that nobody confirmed are enough. A reboot does not reset the count.
#[test]
fn unconfirmed_changes_use_up_a_budget_that_survives_a_reboot() {
    let mut world = World::new(TARGET);
    revert_one(&mut world, 100);
    revert_one(&mut world, 101);
    // The third ends with a power cut, which counts too.
    world.pending(102, &candidate(TARGET, 3));
    world.host.cut_power();
    world.converge();

    let now = world.now();
    let status = world.engine().status(now).unwrap();
    assert_eq!(status.write_block, Some(WriteBlock::UnconfirmedBudget));
    let transaction = world.stage(103, &candidate(TARGET, 4));
    let mut params = world.apply_request(&transaction);
    let e = world.try_apply(&core(1), &params).unwrap_err();
    assert_eq!(e.code, ErrorCode::UnconfirmedBudget);
    assert!(world.runs(&base_doc(TARGET)));

    let statement = world
        .engine()
        .approval_statement(ApprovalPurpose::Apply)
        .unwrap();
    params.approval = Some(SimulatedApprovers::sign("another key", &statement).unwrap());
    let e = world.try_apply(&core(1), &params).unwrap_err();
    assert_eq!(e.code, ErrorCode::ApprovalInvalid);

    // An operator lets this one through. That is not a confirm.
    params.approval = Some(world.sign(OPERATOR, ApprovalPurpose::Apply));
    world.try_apply(&core(1), &params).unwrap();
    world.finish_apply();
    world.host.advance(ms(10));
    let now = world.now();
    let status = world.engine().status(now).unwrap();
    assert_eq!(status.write_block, Some(WriteBlock::UnconfirmedBudget));
    world.confirm(&transaction).unwrap();
    world.converge();
    world.assert_at_rest();
    // Now the next one is free again.
    world.pending(104, &candidate(TARGET, 5));
}

#[test]
fn the_total_time_of_unconfirmed_changes_is_limited_too() {
    let mut world = World::new(TARGET);
    world.rules.max_reverted = 100;
    world.rules.max_pending = secs(500);
    world.kill_routerd();
    world.start_routerd().unwrap();
    for id in [100, 101] {
        world.pending(id, &candidate(TARGET, id));
        world.tick(secs(WINDOW.into()));
        assert_eq!(world.outcome(id), Some(TransactionState::Reverted));
    }
    let transaction = world.stage(102, &candidate(TARGET, 3));
    let params = world.apply_request(&transaction);
    let e = world.try_apply(&core(1), &params).unwrap_err();
    assert_eq!(e.code, ErrorCode::UnconfirmedBudget);

    // On the device itself nothing is limited, and only there it can be reset.
    let now = world.now();
    let e = world.engine().reset_exposure(&core(1), now).unwrap_err();
    assert_eq!(e.code, ErrorCode::GrantMissing);
    world.engine().reset_exposure(&local(), now).unwrap();
    world.try_apply(&core(1), &params).unwrap();
}

/// Nobody can tell what is missing from a damaged journal, so it counts as used up.
#[test]
fn a_damaged_journal_uses_up_the_budget() {
    let mut world = World::new(TARGET);
    revert_one(&mut world, 100);
    let file = routerd_engine::host::File::Journal;
    let journal = world.host.peek(file).unwrap();
    let mut lines: Vec<&str> = journal.lines().collect();
    lines.remove(lines.len() - 2);
    world.host.edit(file, Some(lines.join("\n") + "\n"));
    let now = world.now();
    let status = world.engine().status(now).unwrap();
    assert_eq!(status.write_block, Some(WriteBlock::UnconfirmedBudget));
}

/// The owner of the device may trust Core for a DNS record, and for nothing else.
#[test]
fn the_word_of_core_counts_only_for_low_risk_and_only_if_allowed() {
    for trusted in [false, true] {
        let mut world = World::new(TARGET);
        world.rules.trust_core_for_low_risk = trusted;
        world.kill_routerd();
        world.start_routerd().unwrap();
        for (id, doc) in [(100, candidate(TARGET, 1)), (101, low_risk(TARGET, 2))] {
            let transaction = world.pending(id, &doc);
            let low = transaction.risk == Some(RiskClass::Low);
            let claim = evidence(&world, EvidenceType::Operator, None);
            let params = world.confirm_request(&transaction, claim);
            let answer = world.send_confirm(&core(1), &params);
            assert_eq!(answer.is_ok(), low && trusted, "{id} {trusted}");
            world.converge();
            world.assert_at_rest();
        }
    }
}

#[test]
fn local_policy_can_ask_for_an_approval_of_every_apply() {
    let mut world = World::new(TARGET);
    world.rules.approve_every_apply = true;
    world.kill_routerd();
    world.start_routerd().unwrap();
    let transaction = world.stage(100, &candidate(TARGET, 1));
    let mut params = world.apply_request(&transaction);
    let e = world.try_apply(&core(1), &params).unwrap_err();
    assert_eq!(e.code, ErrorCode::ApprovalInvalid);
    params.approval = Some(world.sign(OPERATOR, ApprovalPurpose::Apply));
    world.try_apply(&core(1), &params).unwrap();
}
