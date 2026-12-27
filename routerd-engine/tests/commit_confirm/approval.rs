//! A compromised Core: it can ask for everything and prove nothing.

use routerd_engine::confirm::{signed_message, ConfirmRules};
use routerd_engine::engine::PlanContent;
use routerd_engine::host::Target;
use routerd_engine::Passkey;
use routerd_protocol::common::{RequestId, Text};
use routerd_protocol::frame::NoParams;
use routerd_protocol::handshake::Grant;
use routerd_protocol::telemetry::{Status, WriteBlock};
use routerd_protocol::transaction::{
    Approval, ApprovalPurpose, ApprovalScheme, ConfirmEvidence, EvidenceType, PlanReport,
    RiskClass, TransactionState,
};
use routerd_protocol::{ErrorCode, Operation, Request};

use crate::authenticator::{Assertion, Authenticator, ORIGIN, RP_ID};
use crate::base::approver;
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
    let mut forged = vec![early, approver("the attacker").approve(&good).unwrap()];
    // The right operator signed something else.
    let mut other = good.clone();
    other.device_id = uuid(0xdd);
    forged.push(approver(OPERATOR).approve(&other).unwrap());
    let mut other = good.clone();
    other.boot_id = uuid(0xbb);
    forged.push(approver(OPERATOR).approve(&other).unwrap());
    let mut other = good.clone();
    other.document_digest = other.plan_digest.clone();
    forged.push(approver(OPERATOR).approve(&other).unwrap());
    let mut other = good.clone();
    other.purpose = ApprovalPurpose::Apply;
    forged.push(approver(OPERATOR).approve(&other).unwrap());
    let mut other = good.clone();
    other.store_epoch = uuid(0xee);
    forged.push(approver(OPERATOR).approve(&other).unwrap());
    let mut other = good.clone();
    other.plan_digest = other.document_digest.clone();
    forged.push(approver(OPERATOR).approve(&other).unwrap());
    // The key of the operator under another name for how it signs.
    let mut passkey = approver(OPERATOR).approve(&good).unwrap();
    passkey.scheme = ApprovalScheme::Webauthn;
    passkey.authenticator_data = Some(Text::new("x").unwrap());
    passkey.client_data = Some(Text::new("x").unwrap());
    forged.push(passkey);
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
    world.confirm(&transaction).unwrap();
    assert_eq!(world.lkg(), 2);
    world.converge();
    world.assert_at_rest();
}

/// The document of [`candidate`] with one more change of low risk.
fn with_a_host(target: Target) -> serde_json::Value {
    let mut doc = candidate(target, 1);
    let hosts = &mut doc["resources"]["dns.resolver"]["host_overrides"];
    hosts[0]["addresses"] = serde_json::json!(["192.0.2.99"]);
    doc
}

fn names(plan: &PlanReport) -> Vec<&str> {
    plan.affected.iter().map(|a| a.resource.as_str()).collect()
}

/// Core applies the harmful part of a document without an approval. A plan for all of it would
/// then show the harmless rest only, signed by the device, and an operator would confirm that.
#[test]
fn there_is_no_plan_against_a_change_that_nobody_has_confirmed() {
    for target in [Target::Linux, Target::OpenWrt] {
        let mut world = World::new(target);
        let (hidden, all) = (candidate(target, 1), with_a_host(target));
        let refused = |world: &mut World, when: &str| {
            for doc in [&all, &hidden] {
                let e = world.plan(doc).expect_err(when);
                assert_eq!(e.code, ErrorCode::TransactionOpen, "{when}");
            }
        };
        let transaction = world.stage(100, &hidden);
        // Nothing has changed on the device yet.
        assert!(names(&world.plan(&all).unwrap()).contains(&"firewall.filter"));
        let params = world.apply_request(&transaction);
        world.try_apply(&core(1), &params).unwrap();
        refused(&mut world, "before the first step");
        world.finish_apply();
        assert!(world.runs(&hidden));
        refused(&mut world, "after the last step");
        let now = world.now();
        world
            .engine()
            .revert(&core(1), &revert_request(100, 2), now)
            .unwrap();
        refused(&mut world, "before the guard has reverted it");
        world.converge();
        assert!(world.runs(&base_doc(target)));

        let plan = world.plan(&all).unwrap();
        assert_eq!(plan.risk, RiskClass::High);
        for resource in ["firewall.filter", "firewall.nat", "dhcp.v4", "dns.resolver"] {
            assert!(names(&plan).contains(&resource), "{resource}");
        }
        let staged = world.stage(101, &all);
        assert_eq!(staged.plan_digest, Some(plan.plan_digest));
    }
}

/// The second defense, without the first one: somebody else has put the harmful part on the
/// device. The signed plan for all of the document is harmless and true at that moment.
#[test]
fn a_plan_from_another_state_of_the_device_is_not_the_plan_of_the_change() {
    for target in [Target::Linux, Target::OpenWrt] {
        let mut world = World::new(target);
        let all = with_a_host(target);
        let running = world.live.lock().running().clone();
        let hidden = document(&candidate(target, 1)).resources;
        *world.live.lock().running_mut() = hidden;
        let harmless = world.plan(&all).unwrap();
        assert!(harmless.valid && !harmless.no_change && !harmless.management_touched);
        assert_eq!(harmless.risk, RiskClass::Low);
        assert_eq!(names(&harmless), ["dns.resolver"]);

        *world.live.lock().running_mut() = running;
        let staged = world.stage(100, &all);
        assert_eq!(staged.risk, Some(RiskClass::High));
        let honest = PlanReport {
            plan_digest: staged.plan_digest.clone().unwrap(),
            ..harmless.clone()
        };
        let digest = |plan: &PlanReport| {
            let content = PlanContent::of(plan, &staged.document_digest);
            content.digest().unwrap()
        };
        // The base, the document and the capabilities are the same ones.
        assert_eq!(digest(&harmless), harmless.plan_digest);
        assert_ne!(digest(&honest), honest.plan_digest);
        assert_ne!(Some(harmless.plan_digest), staged.plan_digest);
    }
}

/// The two kinds of key are worth the same, and a passkey is held to the same statement.
#[test]
fn a_passkey_approves_exactly_one_step_of_one_change() {
    let mut world = World::new(TARGET);
    let key = Authenticator::first();
    let passkey = Passkey::new(&key.public_key(), RP_ID, vec![ORIGIN.to_owned()]);
    assert!(world.approvers.enroll_passkey(passkey.unwrap()).unwrap());
    world.kill_routerd();
    world.start_routerd().unwrap();
    let transaction = world.stage(100, &candidate(TARGET, 1));
    let sign = |world: &mut World, purpose| {
        let statement = world.engine().approval_statement(purpose).unwrap();
        key.approve(&signed_message(&statement).unwrap())
    };
    let apply = sign(&mut world, ApprovalPurpose::Apply);
    let mut params = world.apply_request(&transaction);
    params.approval = Some(apply.clone());
    world.try_apply(&core(1), &params).unwrap();
    world.finish_apply();
    world.host.advance(ms(10));

    let good = sign(&mut world, ApprovalPurpose::Confirm);
    let statement = world
        .engine()
        .approval_statement(ApprovalPurpose::Confirm)
        .unwrap();
    let message = signed_message(&statement).unwrap();
    let stranger = Authenticator::second().approve(&message);
    let mut renamed = stranger.clone();
    renamed.key_id = good.key_id.clone();
    let mut elsewhere = Assertion::new(&message);
    elsewhere.client["origin"] = "https://evil.test".into();
    let mut unverified = Assertion::new(&message);
    unverified.set_flags(0x01);
    for approval in [
        apply,
        stranger,
        renamed,
        key.sign(&elsewhere),
        key.sign(&unverified),
    ] {
        let claim = evidence(&world, EvidenceType::OperatorSigned, Some(approval));
        let params = world.confirm_request(&transaction, claim);
        let e = world.send_confirm(&core(1), &params).unwrap_err();
        assert_eq!(e.code, ErrorCode::ApprovalInvalid);
    }
    assert_eq!(world.lkg(), 1);
    let claim = evidence(&world, EvidenceType::OperatorSigned, Some(good));
    let params = world.confirm_request(&transaction, claim.clone());
    world.send_confirm(&core(1), &params).unwrap();
    assert_eq!(world.lkg(), 2);
    world.converge();

    let transaction = world.pending(101, &candidate(TARGET, 2));
    let replay = evidence(&world, EvidenceType::OperatorSigned, claim.approval);
    let params = world.confirm_request(&transaction, replay);
    let e = world.send_confirm(&core(1), &params).unwrap_err();
    assert_eq!(e.code, ErrorCode::ApprovalInvalid);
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
    params.approval = Some(approver("somebody else").approve(&statement).unwrap());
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

/// Two changes that nobody confirmed, one that ends in some way, and another one that nobody
/// confirms.
#[test]
fn only_an_operator_or_the_device_resets_the_budget() {
    #[derive(Debug, PartialEq)]
    enum Way {
        /// The word of Core, for a change where the owner of the device accepts it.
        Operator,
        Signed,
        Local,
        Ctl,
    }
    for way in [Way::Operator, Way::Signed, Way::Local, Way::Ctl] {
        let mut world = World::new(TARGET);
        world.rules.trust_core_for_low_risk = true;
        world.kill_routerd();
        world.start_routerd().unwrap();
        revert_one(&mut world, 100);
        revert_one(&mut world, 101);
        if way == Way::Ctl {
            let now = world.now();
            let e = world.engine().reset_exposure(&core(1), now).unwrap_err();
            assert_eq!(e.code, ErrorCode::GrantMissing);
            world.engine().reset_exposure(&local(), now).unwrap();
        } else {
            let transaction = world.pending(102, &low_risk(TARGET, 1));
            let (auth, evidence) = match way {
                Way::Operator => (core(1), evidence(&world, EvidenceType::Operator, None)),
                Way::Local => (local(), evidence(&world, EvidenceType::Local, None)),
                _ => (core(1), world.signed()),
            };
            let params = world.confirm_request(&transaction, evidence);
            world.send_confirm(&auth, &params).unwrap();
        }
        world.converge();
        revert_one(&mut world, 103);
        // What is left of the count is on the disk.
        world.host.cut_power();
        world.converge();
        let now = world.now();
        let block = world.engine().status(now).unwrap().write_block;
        let expected = (way == Way::Operator).then_some(WriteBlock::UnconfirmedBudget);
        assert_eq!(block, expected, "{way:?}");
    }
}

/// One hour in total, with a reboot in between.
#[test]
fn the_default_limits_are_three_changes_and_one_hour() {
    let rules = ConfirmRules::default();
    assert_eq!((rules.max_reverted, rules.max_pending), (3, secs(3600)));
    let mut world = World::new(TARGET);
    world.rules.max_reverted = 100;
    world.kill_routerd();
    world.start_routerd().unwrap();
    let mut changes = 0;
    loop {
        let now = world.now();
        match world.engine().status(now).unwrap().write_block {
            None => {}
            Some(block) => break assert_eq!(block, WriteBlock::UnconfirmedBudget),
        }
        changes += 1;
        assert!(changes < 20, "there is no limit");
        world.pending(100 + changes, &candidate(TARGET, changes));
        world.tick(secs(WINDOW.into()));
        if changes == 6 {
            world.host.cut_power();
            world.converge();
        }
    }
    assert_eq!(changes, 3600 / u64::from(WINDOW));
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
    let reset = Request {
        id: RequestId::MIN,
        operation: Operation::ExposureReset(NoParams {}),
    };
    // It has every grant.
    let answer = world.engine().handle(&core(1), &reset, now);
    assert_eq!(answer.error.unwrap().code, ErrorCode::GrantMissing);
    let e = world.try_apply(&core(1), &params).unwrap_err();
    assert_eq!(e.code, ErrorCode::UnconfirmedBudget);
    let answer = world.engine().handle(&local(), &reset, now);
    let status: Status = answer.into_result().unwrap();
    assert_eq!(status.write_block, None);
    world.try_apply(&core(1), &params).unwrap();
    // Not while a change is open.
    let answer = world.engine().handle(&local(), &reset, now);
    assert_eq!(answer.error.unwrap().code, ErrorCode::TransactionOpen);
}

/// Being the administrator is one thing and the grant another, also for a caller in this process.
#[test]
fn a_local_decision_needs_the_grant_too() {
    let mut world = World::new(TARGET);
    let now = world.now();
    let mut auth = local();
    auth.grants.remove(&Grant::Decide);
    let engine = world.engine();
    for refused in [
        engine.reset_exposure(&auth, now),
        engine.clear_taint(&auth, now),
    ] {
        assert_eq!(refused.unwrap_err().code, ErrorCode::GrantMissing);
    }
    engine.reset_exposure(&local(), now).unwrap();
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
