//! One transaction without crashes: what is allowed when, and what is refused.

use routerd_engine::engine::commit::Progress;
use routerd_engine::guard::GuardState;
use routerd_engine::host::{File, Target};
use routerd_engine::{History, ManagementPath, Session};
use routerd_protocol::common::{IfName, Ip, NonEmpty, Port, Prefix, ResourceKind};
use routerd_protocol::telemetry::{DriftState, WriteBlock};
use routerd_protocol::transaction::{
    ConfirmEvidence, EndReason, EvidenceType, PathEvidence, Phase, RiskClass, TransactionState,
};
use routerd_protocol::{ErrorCode, Request, RequestEnvelope};
use serde_json::{json, Value};

use crate::support::*;

fn request(op: &str, params: &impl serde::Serialize) -> Request {
    let envelope = json!({"id": 7, "op": op, "params": params});
    serde_json::from_value::<RequestEnvelope>(envelope)
        .unwrap()
        .into_request()
        .unwrap()
}

/// The whole cycle through the request interface, as Core uses it.
#[test]
fn a_change_is_applied_and_confirmed_over_requests() {
    for target in TARGETS {
        let mut world = World::new(target);
        let doc = candidate(target, 1);
        let auth = core(1);
        let revision = world.engine().revision();
        let now = world.now();
        let session = Session {
            auth: &auth,
            opened: now,
        };
        let stage = request("tx.stage", &stage_request(100, revision, &doc));
        let response = world.engine().handle_session(session, &stage, now);
        assert_eq!(response.error, None);
        let transaction = world.look(100);
        assert_eq!(transaction.state, TransactionState::Validated);
        assert!(transaction.apply_challenge.is_some());

        let apply = request("tx.apply", &world.apply_request(&transaction));
        let response = world.engine().handle_session(session, &apply, now);
        assert_eq!(response.error, None);
        let applying = world.look(100);
        assert_eq!(applying.phase, Some(Phase::Applying));
        assert!(!applying.applied && applying.confirm_challenge.is_none());
        assert!(world.runs(&base_doc(target)), "the guard is not armed yet");

        assert_eq!(world.finish_apply(), Some(Progress::CloseSessions));
        assert!(world.runs(&doc));
        assert_eq!(world.lkg(), 1, "the LKG is what boots until the confirm");
        world.host.advance(ms(5));

        // The session from before the apply sees no challenge.
        let get = request("tx.get", &json!({"transaction_id": uuid(100)}));
        let now = world.now();
        let old: Value = serde_json::to_value(
            world
                .engine()
                .handle_session(session, &get, now)
                .result
                .unwrap(),
        )
        .unwrap();
        assert_eq!(old["applied"], json!(true));
        assert_eq!(old["confirm_challenge"], Value::Null);
        let shown = world.look(100);
        assert!(shown.confirm_challenge.is_some());
        assert!(shown.remaining_ms.unwrap() < u64::from(WINDOW) * 1000);
        let status = world.engine().status(now).unwrap();
        assert_eq!(status.applied_generation, generation(2));
        assert_eq!(status.drift.state, DriftState::None);

        let evidence = world.signed();
        let mut params = world.confirm_request(&transaction, evidence);
        params.confirm_challenge = shown.confirm_challenge.unwrap();
        let confirm = request("tx.confirm", &params);
        let now = world.now();
        let session = Session {
            auth: &auth,
            opened: now,
        };
        let response = world.engine().handle_session(session, &confirm, now);
        assert_eq!(response.error, None);
        assert_eq!(world.lkg(), 2);
        world.converge();
        world.assert_at_rest();
        assert!(world.runs(&doc));
        // The answer was lost, so Core asks again.
        let response = world.engine().handle_session(session, &confirm, now);
        assert_eq!(response.error, None);

        // A second change starts from the first.
        let next = world.pending(101, &candidate(target, 2));
        assert_eq!(next.base_generation, generation(2));
        world.confirm(&next).unwrap();
        assert_eq!(world.lkg(), 3);
        world.converge();
        world.assert_at_rest();
    }
}

#[test]
fn an_unconfirmed_change_is_reverted_at_the_deadline_and_not_before() {
    for target in TARGETS {
        let mut world = World::new(target);
        let transaction = world.stage(100, &candidate(target, 1));
        let armed = world.now();
        world.start_apply(&transaction);
        let deadline = armed + secs(WINDOW.into());
        let left = deadline - world.now();
        world.tick(left - ms(1));
        assert!(world.runs(&candidate(target, 1)));
        let (report, _) = world.tick(ms(1));
        let decided = report.unwrap().decided.unwrap();
        assert_eq!(decided.state, TransactionState::Reverted);
        assert_eq!(decided.reason, Some(EndReason::Deadline));
        assert!(world.runs(&base_doc(target)));
        world.converge();
        world.assert_at_rest();
        assert_eq!(world.look(100).reason, Some(EndReason::Deadline));
    }
}

#[test]
fn a_revert_needs_no_approval_and_no_working_disk_path_in_routerd() {
    let mut world = World::new(Target::Linux);
    let transaction = world.pending(100, &candidate(Target::Linux, 1));
    let now = world.now();
    let shown = world
        .engine()
        .revert(&core(1), &revert_request(100, 2), now)
        .unwrap();
    assert_eq!(shown.phase, Some(Phase::Reverting));
    // From now on a confirm loses.
    let params = |world: &mut World| {
        let mut evidence = world.connect();
        evidence.accepted_boot_ms += 1;
        ConfirmEvidence {
            kind: EvidenceType::Local,
            policy_id: None,
            approval: None,
            path: Some(evidence),
        }
    };
    let evidence = params(&mut world);
    let request = routerd_protocol::transaction::ConfigConfirm {
        transaction_id: transaction.transaction_id.clone(),
        generation: transaction.generation,
        confirm_challenge: routerd_protocol::common::Challenge::new("0".repeat(32)).unwrap(),
        evidence: vec![evidence],
        actor: routerd_protocol::common::Actor::new("operator").unwrap(),
    };
    let e = world.send_confirm(&local(), &request).unwrap_err();
    assert_eq!(e.code, ErrorCode::ConfirmNotReady);

    world.tick(ms(1));
    let reverted = world.look(100);
    assert_eq!(reverted.state, TransactionState::Reverted);
    assert_eq!(reverted.reason, Some(EndReason::Requested));
    world.assert_at_rest();
    // Repeating it is fine, and the opposite is not.
    let now = world.now();
    let again = world
        .engine()
        .revert(&core(1), &revert_request(100, 2), now)
        .unwrap();
    assert_eq!(again.state, TransactionState::Reverted);
    let e = world.send_confirm(&local(), &request).unwrap_err();
    assert_eq!(e.code, ErrorCode::TransactionDecided);
}

#[test]
fn nothing_is_applied_without_the_guard() {
    for target in TARGETS {
        let mut world = World::new(target);
        world.kill_guard();
        let transaction = world.stage(100, &candidate(target, 1));
        let writes = world.live.lock().running().clone();
        world.start_apply(&transaction);
        let ended = world.look(100);
        assert_eq!(ended.state, TransactionState::Failed);
        assert_eq!(ended.reason, Some(EndReason::ArmFailed));
        assert_eq!(*world.live.lock().running(), writes);
        world.start_guard();
        world.converge();
        world.assert_at_rest();
        // It did not use up anything but the number.
        let next = world.pending(101, &candidate(target, 1));
        assert_eq!(next.generation, generation(3));
    }
}

/// Repeating `tx.apply` neither applies twice nor restarts the window.
#[test]
fn a_repeated_apply_returns_the_transaction_as_it_is() {
    let mut world = World::new(Target::Linux);
    let transaction = world.pending(100, &candidate(Target::Linux, 1));
    let params = world.apply_request(&transaction);
    world.tick(secs(100));
    let before = world.look(100).remaining_ms.unwrap();
    assert!(before <= 200_000);
    let again = world.try_apply(&core(1), &params).unwrap();
    assert_eq!(again.remaining_ms, Some(before));
    world.tick(secs(200));
    let after = world.try_apply(&core(1), &params).unwrap();
    assert_eq!(after.state, TransactionState::Reverted);
    assert!(world.runs(&base_doc(Target::Linux)));
}

#[test]
fn an_apply_checks_everything_again() {
    let doc = candidate(Target::Linux, 1);
    let mut world = World::new(Target::Linux);
    let transaction = world.stage(100, &doc);
    let good = world.apply_request(&transaction);

    let mut other_plan = good.clone();
    other_plan.plan_digest = routerd_protocol::common::Sha256::new("3".repeat(64)).unwrap();
    let e = world.try_apply(&core(1), &other_plan).unwrap_err();
    assert_eq!(e.code, ErrorCode::PlanChanged);
    let mut other_generation = good.clone();
    other_generation.generation = generation(9);
    let e = world.try_apply(&core(1), &other_generation).unwrap_err();
    assert_eq!(e.code, ErrorCode::StaleGeneration);

    let probe = world.live.lock().probe_mut().clone();
    world.live.lock().probe_mut().resources.pop();
    let e = world.try_apply(&core(1), &good).unwrap_err();
    assert_eq!(e.code, ErrorCode::CapabilityChanged);
    *world.live.lock().probe_mut() = probe;

    world.live.lock().faults_mut().validate = Some(ResourceKind::Routes);
    let e = world.try_apply(&core(1), &good).unwrap_err();
    assert_eq!(e.code, ErrorCode::AdapterCheckFailed);
    world.live.lock().faults_mut().validate = None;

    let running = world.live.lock().running().clone();
    world.live.lock().running_mut().routes = None;
    let e = world.try_apply(&core(1), &good).unwrap_err();
    assert_eq!(e.code, ErrorCode::DriftDetected);
    *world.live.lock().running_mut() = running;

    assert_eq!(world.host.peek(File::Tx), None);
    world.try_apply(&core(1), &good).unwrap();
}

/// A failed step ends the apply, and everything goes back.
#[test]
fn a_failed_step_reverts_all_resources() {
    for target in TARGETS {
        for kind in [
            ResourceKind::FirewallFilter,
            ResourceKind::FirewallNat,
            ResourceKind::DnsResolver,
            ResourceKind::DhcpV4,
        ] {
            for silent in [false, true] {
                let mut world = World::new(target);
                let transaction = world.stage(100, &candidate(target, 1));
                if silent {
                    world.live.lock().faults_mut().ignore = Some(kind);
                } else {
                    let mut live = world.live.lock();
                    live.faults_mut().apply = Some(kind);
                    live.faults_mut().apply_failures = Some(1);
                }
                assert_eq!(world.start_apply(&transaction), Some(Progress::Pending));
                world.live.lock().faults_mut().ignore = None;
                world.converge();
                world.assert_at_rest();
                let ended = world.look(100);
                assert_eq!(ended.state, TransactionState::Reverted, "{kind:?}");
                assert_eq!(ended.reason, Some(EndReason::ApplyError));
                assert_eq!(ended.error.unwrap().code, ErrorCode::ApplyFailed);
                assert!(world.runs(&base_doc(target)));
            }
        }
    }
}

/// `failed` is final for the transaction and not for the device.
#[test]
fn a_failed_restore_blocks_writes_and_is_repeated_until_it_works() {
    for target in TARGETS {
        let mut world = World::new(target);
        world.pending(100, &candidate(target, 1));
        world.live.lock().faults_mut().ignore = Some(ResourceKind::DnsResolver);
        let now = world.now();
        world
            .engine()
            .revert(&core(1), &revert_request(100, 2), now)
            .unwrap();
        let (report, _) = world.tick(ms(1));
        assert_eq!(report.unwrap().state, GuardState::Restoring);
        assert_eq!(world.look(100).state, TransactionState::Failed);
        let now = world.now();
        let status = world.engine().status(now).unwrap();
        assert_eq!(status.write_block, Some(WriteBlock::RestoreFailed));
        let e = world.try_stage(101, &candidate(target, 2)).unwrap_err();
        assert_eq!(e.code, ErrorCode::WriteBlocked);
        // The change is decided, and the device still runs a part of it.
        let e = world.plan(&candidate(target, 2)).unwrap_err();
        assert_eq!(e.code, ErrorCode::WriteBlocked);

        // The time between attempts grows and has a bound.
        let mut waits = Vec::new();
        for _ in 0..9 {
            let next = world.poll_guard().unwrap().next;
            waits.push(next.as_secs());
            world.host.advance(next);
            assert_eq!(world.poll_guard().unwrap().state, GuardState::Restoring);
        }
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60, 60]);

        world.live.lock().faults_mut().ignore = None;
        world.converge();
        world.assert_at_rest();
        assert_eq!(world.outcome(100), Some(TransactionState::Failed));
        assert_eq!(world.look(100).reason, Some(EndReason::RestoreFailed));
        world.pending(102, &candidate(target, 2));
    }
}

/// Generation 0 has no document. The first change takes sections over from the
/// platform, and a revert gives them back as they were.
#[test]
fn the_first_change_can_be_reverted_to_the_platform_configuration() {
    for target in TARGETS {
        let mut own = document(&base_doc(target)).resources;
        own.dhcp_v4 = None;
        for power_cut in [false, true] {
            let mut world = World::with(target, History::adopted(), own.clone());
            let transaction = world.stage(100, &candidate(target, 1));
            assert_eq!(transaction.base_generation, generation(0));
            assert!(transaction.management_touched);
            assert_eq!(
                world.start_apply(&transaction),
                Some(Progress::CloseSessions)
            );
            assert!(world.runs(&candidate(target, 1)));
            if power_cut {
                world.host.cut_power();
            }
            world.converge();
            world.assert_at_rest();
            assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
            assert_eq!(*world.live.lock().running(), own, "{target:?} {power_cut}");
        }
    }
}

#[test]
fn a_confirm_needs_a_session_from_after_the_apply() {
    let mut world = World::new(Target::Linux);
    let before = world.now();
    let transaction = world.pending(100, &candidate(Target::Linux, 1));
    let evidence = world.signed();
    let params = world.confirm_request(&transaction, evidence);
    let now = world.now();
    let auth = core(1);
    let old = Session {
        auth: &auth,
        opened: before,
    };
    let e = world.engine().confirm(old, &params, now).unwrap_err();
    assert_eq!(e.code, ErrorCode::ConfirmNotReady);
    assert_eq!(world.lkg(), 1);
    world.send_confirm(&auth, &params).unwrap();
    assert_eq!(world.lkg(), 2);
}

/// A co-located Core proves nothing with its own socket.
#[test]
fn a_confirm_needs_a_new_connection_over_an_untouched_management_path() {
    let mut world = World::new(Target::Linux);
    let old = world.connect();
    let transaction = world.pending(100, &candidate(Target::Linux, 1));
    let good = world.signed();

    let mut unknown = good.path.clone().unwrap();
    unknown.peer_address = Ip::new("192.0.2.51").unwrap();
    let mut elsewhere = good.path.clone().unwrap();
    elsewhere.local_address = Ip::new("127.0.0.1").unwrap();
    for path in [None, Some(old), Some(unknown), Some(elsewhere)] {
        let evidence = ConfirmEvidence {
            path,
            ..good.clone()
        };
        let params = world.confirm_request(&transaction, evidence);
        let e = world.send_confirm(&core(1), &params).unwrap_err();
        assert_eq!(e.code, ErrorCode::PathEvidenceInsufficient);
    }
    let params = world.confirm_request(&transaction, good);
    world.send_confirm(&core(1), &params).unwrap();

    // This change touches the only path, so the console has to confirm it.
    let mut doc = candidate(Target::Linux, 1);
    doc["resources"]["interfaces"]["items"][1]["mtu"] = json!(1400);
    let transaction = world.pending(101, &doc);
    assert!(transaction.management_touched);
    let e = world.confirm(&transaction).unwrap_err();
    assert_eq!(e.code, ErrorCode::PathEvidenceInsufficient);
    let console = ConfirmEvidence {
        kind: EvidenceType::Local,
        policy_id: None,
        approval: None,
        path: None,
    };
    let params = world.confirm_request(&transaction, console);
    world.send_confirm(&local(), &params).unwrap();
    assert_eq!(world.lkg(), 3);
}

/// Each of these connections exists, and it is new and declared as far as the policy goes.
#[test]
fn a_connection_from_the_device_itself_or_beside_the_policy_shows_no_path() {
    let mut world = World::new(Target::Linux);
    let transaction = world.pending(100, &candidate(Target::Linux, 1));
    let good = world.signed();
    let refusal = |world: &mut World, path: PathEvidence| {
        let evidence = ConfirmEvidence {
            path: Some(path),
            ..good.clone()
        };
        let params = world.confirm_request(&transaction, evidence);
        let e = world.send_confirm(&core(1), &params).unwrap_err();
        assert_eq!(e.code, ErrorCode::PathEvidenceInsufficient);
        e.message
    };
    for (peer, local) in [
        ("127.0.0.1", "127.0.0.1"),
        ("127.8.9.10", "127.0.0.1"),
        ("::1", "::1"),
        ("::ffff:127.0.0.1", "::ffff:127.0.0.1"),
        // A proxy on the device that goes to the address of the LAN.
        ("192.0.2.1", "192.0.2.1"),
        ("127.0.0.1", "192.0.2.1"),
        ("198.51.100.1", "192.0.2.1"),
        ("2001:db8::1", "2001:db8::1"),
    ] {
        let path = world.connect_from(peer, local, 443);
        let error = refusal(&mut world, path);
        assert!(
            error.contains("from this device"),
            "{peer} {local}: {error}"
        );
    }
    for (peer, local, port) in [
        ("192.0.2.50", "192.0.2.1", 8080),
        ("198.51.100.50", "192.0.2.1", 443),
        ("192.0.2.50", "198.51.100.1", 443),
        ("2001:db8::50", "2001:db8::1", 443),
    ] {
        let path = world.connect_from(peer, local, port);
        let error = refusal(&mut world, path);
        assert!(error.contains("declared"), "{peer} {local}: {error}");
    }
    let mut early = world.connect();
    early.accepted_boot_ms += 60_000;
    world.sockets.add(early.clone());
    assert!(refusal(&mut world, early).contains("future"));
    assert_eq!(world.lkg(), 1);
    // The way a socket for both families shows the same address.
    let mapped = world.connect_from("::ffff:192.0.2.50", "::ffff:192.0.2.1", 443);
    let evidence = ConfirmEvidence {
        path: Some(mapped),
        ..good.clone()
    };
    let params = world.confirm_request(&transaction, evidence);
    world.send_confirm(&core(1), &params).unwrap();
    assert_eq!(world.lkg(), 2);
}

/// The addresses of DHCP, PPPoE and WireGuard are in no document and in no policy. A reverse
/// proxy that connects from one of them fits a declared path in everything else.
#[test]
fn an_address_that_only_the_platform_knows_is_an_own_address_too() {
    let mut world = World::new(Target::Linux);
    let transaction = world.pending(100, &candidate(Target::Linux, 1));
    let good = world.signed();
    let confirm = |world: &mut World, peer: &str| {
        let evidence = ConfirmEvidence {
            path: Some(world.connect_from(peer, "192.0.2.1", 443)),
            ..good.clone()
        };
        let params = world.confirm_request(&transaction, evidence);
        world.send_confirm(&core(1), &params)
    };
    let refused = |world: &mut World, peer: &str, reason: &str| {
        let error = confirm(world, peer).unwrap_err();
        assert_eq!(error.code, ErrorCode::PathEvidenceInsufficient);
        assert!(error.message.contains(reason), "{peer}: {error}");
        assert_eq!(world.lkg(), 1);
    };
    // The second one is a whole prefix that ends on this device.
    let own = ["192.0.2.200/32", "192.0.2.208/29", "2001:db8:1::9/128"];
    world.sockets.set_own(Some(&own));
    for peer in ["192.0.2.200", "::ffff:192.0.2.200", "192.0.2.215"] {
        refused(&mut world, peer, "from this device");
    }
    // Nobody knows whether this is the operator.
    world.sockets.set_own(None);
    refused(&mut world, "192.0.2.50", "its own");
    // A neighbour of an own address is not this device.
    world.sockets.set_own(Some(&own));
    confirm(&mut world, "192.0.2.201").unwrap();
    assert_eq!(world.lkg(), 2);
}

/// The LAN with the management address, and the guest network with another one.
#[test]
fn a_change_of_one_management_path_is_confirmed_over_the_other() {
    let mut world = World::new(Target::Linux);
    let guests = ManagementPath {
        interface: IfName::new("eth1.20").unwrap(),
        address: Some(Prefix::new("198.51.100.1/24").unwrap()),
        peers: NonEmpty::new(vec![Prefix::new("198.51.100.0/24").unwrap()]).unwrap(),
        ports: vec![Port::new(8443).unwrap()],
        ..world.policy.management[0].clone()
    };
    world.policy.management.push(guests);
    world.kill_routerd();
    world.start_routerd().unwrap();
    let mut doc = base_doc(Target::Linux);
    doc["resources"]["interfaces"]["items"][2]["mtu"] = json!(1400);
    let transaction = world.pending(100, &doc);
    assert!(transaction.management_touched);
    let good = world.signed();
    let mut touched = good.clone();
    touched.path = Some(world.connect_from("198.51.100.50", "198.51.100.1", 8443));
    let params = world.confirm_request(&transaction, touched);
    let e = world.send_confirm(&core(1), &params).unwrap_err();
    assert_eq!(e.code, ErrorCode::PathEvidenceInsufficient);
    assert!(e.message.contains("touches this management path"), "{e}");
    assert_eq!(world.lkg(), 1);
    let params = world.confirm_request(&transaction, good);
    world.send_confirm(&core(1), &params).unwrap();
    assert_eq!(world.lkg(), 2);
}

#[test]
fn a_device_that_was_edited_while_pending_is_not_confirmed() {
    let mut world = World::new(Target::Linux);
    let transaction = world.pending(100, &candidate(Target::Linux, 1));
    world.live.lock().running_mut().routes = None;
    let e = world.confirm(&transaction).unwrap_err();
    assert_eq!(e.code, ErrorCode::DriftDetected);
    world.converge();
    world.assert_at_rest();
    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
}

#[test]
fn a_candidate_that_is_not_applied_ends_after_the_stage_timeout() {
    let mut world = World::new(Target::Linux);
    let transaction = world.stage(100, &candidate(Target::Linux, 1));
    assert_eq!(transaction.risk, Some(RiskClass::High));
    world.tick(secs(300));
    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    assert_eq!(world.look(100).reason, Some(EndReason::StageExpired));
    world.assert_at_rest();
}

#[test]
fn a_stale_core_changes_nothing() {
    let mut world = World::new(Target::Linux);
    let old = world.engine().revision();
    let transaction = world.pending(100, &candidate(Target::Linux, 1));
    let evidence = world.signed();
    let late = world.confirm_request(&transaction, evidence);
    let apply = world.apply_request(&transaction);
    world.send_confirm(&core(1), &late).unwrap();

    let now = world.now();
    let request = stage_request(200, old, &candidate(Target::Linux, 9));
    let e = world.engine().stage(&core(1), &request, now).unwrap_err();
    assert_eq!(e.code, ErrorCode::StaleGeneration);

    let transaction = world.pending(101, &candidate(Target::Linux, 2));
    // The old apply and the old confirm are about a transaction that is over.
    assert_eq!(
        world.try_apply(&core(1), &apply).unwrap().state,
        TransactionState::Confirmed
    );
    world.send_confirm(&core(1), &late).unwrap();
    assert_eq!(world.lkg(), 2);
    // The old challenge does not fit the new one.
    let mut replay = late.clone();
    replay.transaction_id = transaction.transaction_id.clone();
    replay.generation = transaction.generation;
    let e = world.send_confirm(&core(1), &replay).unwrap_err();
    assert_eq!(e.code, ErrorCode::ConfirmChallengeInvalid);
    assert_eq!(world.lkg(), 2);
}

#[test]
fn the_capability_report_lists_the_write_operations() {
    let world = World::new(Target::Linux);
    let report = world.engine.as_ref().unwrap().capabilities().unwrap();
    for op in ["tx.stage", "tx.apply", "tx.get", "tx.confirm", "tx.revert"] {
        assert!(report.supports_operation(op), "{op}");
    }
}
