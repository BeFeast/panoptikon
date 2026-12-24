use std::time::Duration;

use routerd_engine::engine::STAGE_TIMEOUT;
use routerd_engine::{History, Profile, ReplayLimits};
use routerd_protocol::common::{Generation, ResourceKind};
use routerd_protocol::telemetry::DriftState;
use routerd_protocol::transaction::{DesiredSource, EndReason, RiskClass, TransactionState};
use routerd_protocol::ErrorCode;
use serde_json::json;

use crate::support::*;

#[test]
fn a_candidate_waits_and_changes_nothing() {
    let mut engine = linux();
    let before = engine.adapter().running().clone();
    let result = stage(&mut engine, 100, &variant(1)).unwrap();
    let transaction = result.transaction.unwrap();
    assert_eq!(transaction.state, TransactionState::Validated);
    assert_eq!(transaction.generation, generation(2));
    assert_eq!(transaction.base_generation, generation(1));
    assert_eq!(transaction.risk, Some(RiskClass::Low));
    assert!(transaction.plan_digest.is_some());

    let status = engine.status(START).unwrap();
    assert_eq!(status.open_transaction, Some(transaction));
    assert_eq!(status.applied_generation, generation(1));
    assert_eq!(*engine.adapter().running(), before);
}

#[test]
fn a_candidate_expires_by_uptime_and_a_clock_that_goes_back_does_not_matter() {
    let mut engine = linux();
    stage(&mut engine, 100, &variant(1)).unwrap();
    let almost = START + STAGE_TIMEOUT - Duration::from_millis(1);
    assert!(engine.status(almost).unwrap().open_transaction.is_some());
    assert!(engine
        .status(Duration::ZERO)
        .unwrap()
        .open_transaction
        .is_some());
    let end = START + STAGE_TIMEOUT;
    assert_eq!(engine.status(end).unwrap().open_transaction, None);
    let transaction = engine.transaction(&uuid(100)).unwrap();
    assert_eq!(transaction.state, TransactionState::Reverted);
    assert_eq!(transaction.reason, Some(EndReason::StageExpired));

    // The number is gone for good.
    let next = stage(&mut engine, 101, &variant(1)).unwrap();
    assert_eq!(next.transaction.unwrap().generation, generation(3));
}

#[test]
fn a_failed_check_uses_a_number_and_unsupported_content_does_not() {
    let mut engine = linux();
    engine.adapter_mut().faults_mut().validate = Some(ResourceKind::DnsResolver);
    let result = stage(&mut engine, 100, &variant(1)).unwrap();
    let transaction = result.transaction.unwrap();
    assert_eq!(transaction.state, TransactionState::Failed);
    assert_eq!(transaction.reason, Some(EndReason::Validation));
    assert_eq!(transaction.risk, Some(RiskClass::High));
    assert_eq!(transaction.plan_digest, None);
    let error = transaction.error.unwrap();
    assert_eq!(error.code, ErrorCode::AdapterCheckFailed);
    assert_eq!(error.path(), Some("/desired/state/resources/dns.resolver"));
    let e = engine
        .abandon(&core(1), &revert_request(100, 2), START)
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::TransactionDecided);

    engine.adapter_mut().faults_mut().validate = None;
    let mut unsupported = variant(1);
    unsupported["requires"] = json!(["vpn.wireguard"]);
    let e = stage(&mut engine, 101, &unsupported).unwrap_err();
    assert_eq!(e.code, ErrorCode::CapabilityMissing);
    assert_eq!(engine.revision().head_generation, generation(2));
}

#[test]
fn a_document_that_changes_nothing_has_no_transaction() {
    let mut engine = linux();
    let request = stage_request(100, engine.revision(), &linux_json());
    for _ in 0..2 {
        let result = engine.stage(&core(1), &request, START).unwrap();
        assert!(result.no_change && result.transaction.is_none());
    }
    assert_eq!(engine.revision().head_generation, generation(1));

    // The ID is used up all the same.
    let e = stage(&mut engine, 100, &variant(1)).unwrap_err();
    assert_eq!(e.code, ErrorCode::IdempotencyConflict);
}

#[test]
fn drift_must_be_accepted_as_it_is() {
    let mut engine = linux();
    let edited = document(&variant(77)).resources.dns_resolver;
    engine.adapter_mut().running_mut().dns_resolver = edited;
    let drift = engine.status(START).unwrap().drift;
    assert_eq!(drift.state, DriftState::Detected);
    assert_eq!(drift.items.len(), 1);

    let mut request = stage_request(100, engine.revision(), &variant(1));
    let e = engine.stage(&core(1), &request, START).unwrap_err();
    assert_eq!(e.code, ErrorCode::DriftDetected);
    request.drift_digest = drift.digest;

    // The device changes again before the operator answers.
    let saved = engine.adapter().running().clone();
    engine.adapter_mut().running_mut().routes = None;
    let e = engine.stage(&core(1), &request, START).unwrap_err();
    assert_eq!(e.code, ErrorCode::DriftDetected);
    assert_eq!(engine.revision().head_generation, generation(1));

    *engine.adapter_mut().running_mut() = saved;
    let result = engine.stage(&core(1), &request, START).unwrap();
    assert_eq!(result.transaction.unwrap().generation, generation(2));
}

#[test]
fn going_back_to_the_confirmed_document_on_a_drifted_device_is_a_change() {
    let mut engine = linux();
    engine.adapter_mut().running_mut().routes = None;
    let mut request = stage_request(100, engine.revision(), &linux_json());
    request.drift_digest = engine.status(START).unwrap().drift.digest;
    let result = engine.stage(&core(1), &request, START).unwrap();
    let affected = result.transaction.unwrap().affected;
    assert_eq!(affected.len(), 1);
    assert_eq!(affected[0].as_str(), "routes");
}

#[test]
fn a_platform_that_cannot_be_read_gets_no_candidate() {
    let mut engine = linux();
    engine.adapter_mut().faults_mut().observe = true;
    let status = engine.status(START).unwrap();
    assert_eq!(status.drift.state, DriftState::Unknown);
    let e = stage(&mut engine, 100, &variant(1)).unwrap_err();
    assert_eq!(e.code, ErrorCode::AdapterCheckFailed);
    assert_eq!(engine.revision().head_generation, generation(1));
}

#[test]
fn restoring_an_old_generation_takes_a_new_number() {
    let mut engine = linux();
    stage(&mut engine, 100, &variant(1)).unwrap();
    engine
        .abandon(&core(1), &revert_request(100, 2), START)
        .unwrap();
    let mut request = stage_request(101, engine.revision(), &variant(1));
    request.desired = DesiredSource::Restore(generation(2));
    let transaction = engine
        .stage(&core(1), &request, START)
        .unwrap()
        .transaction
        .unwrap();
    assert_eq!(transaction.generation, generation(3));
    let digests: Vec<_> = [2, 3]
        .map(|n| {
            let stored = engine.history().generations;
            let found = stored.into_iter().find(|g| g.generation == generation(n));
            routerd_engine::canonical::digest(&found.unwrap().document).unwrap()
        })
        .into();
    assert_eq!(digests[0], digests[1]);

    request.transaction_id = uuid(102);
    request.expected = engine.revision();
    engine
        .abandon(&core(1), &revert_request(101, 3), START)
        .unwrap();
    request.desired = DesiredSource::Restore(generation(900));
    let e = engine.stage(&core(1), &request, START).unwrap_err();
    assert_eq!(e.path(), Some("/desired/restore_generation"));
}

#[test]
fn a_wrong_digest_is_refused() {
    let mut engine = linux();
    let mut request = stage_request(100, engine.revision(), &variant(1));
    let DesiredSource::Document { state, .. } = request.desired else {
        unreachable!()
    };
    request.desired = DesiredSource::Document {
        state,
        digest: routerd_engine::canonical::digest(&json!("other")).unwrap(),
    };
    let e = engine.stage(&core(1), &request, START).unwrap_err();
    assert_eq!(e.path(), Some("/desired/digest"));
    assert_eq!(engine.revision().head_generation, generation(1));
}

#[test]
fn a_device_that_was_not_adopted_takes_no_candidate() {
    let history = History {
        adopted: false,
        ..History::adopted()
    };
    let mut engine = Engine::new(device(Profile::Linux), config(lan_policy(), history)).unwrap();
    let e = stage(&mut engine, 100, &linux_json()).unwrap_err();
    assert_eq!(e.code, ErrorCode::WriteBlocked);

    // After the adoption the first document takes everything over.
    let mut engine = Engine::new(
        device(Profile::Linux),
        config(lan_policy(), History::adopted()),
    )
    .unwrap();
    let result = stage(&mut engine, 100, &linux_json()).unwrap();
    let transaction = result.transaction.unwrap();
    assert_eq!(transaction.generation, generation(1));
    assert_eq!(transaction.affected.len(), 7);
    assert_eq!(engine.revision().confirmed_digest, None);
}

#[test]
fn records_stay_for_the_documented_time() {
    let limits = ReplayLimits::default();
    let mut engine = linux();
    let mut requests = Vec::new();
    for id in 0..70 {
        let request = stage_request(100 + id, engine.revision(), &variant(id));
        engine.stage(&core(1), &request, START).unwrap();
        let revert = revert_request(100 + id, 2 + id);
        engine.abandon(&core(1), &revert, START).unwrap();
        requests.push(request);
    }
    let mut known = |at| {
        engine.status(at).unwrap();
        (0..70)
            .filter(|id| engine.transaction(&uuid(100 + id)).is_ok())
            .count()
    };
    assert_eq!(known(START + limits.min_age - Duration::from_secs(1)), 70);
    assert_eq!(known(START + limits.min_age), limits.min_records);

    let e = engine
        .stage(&core(1), &requests[0], START + limits.min_age)
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::StaleGeneration);
    assert_eq!(e.revision.as_deref(), Some(&engine.revision()));
}

#[test]
fn numbers_end_before_they_repeat() {
    let base = document(&linux_json());
    let mut history = confirmed(&base);
    history.head = Generation::MAX;
    let mut device = device(Profile::Linux);
    device.apply(&base.resources).unwrap();
    let mut engine = Engine::new(device, config(lan_policy(), history)).unwrap();
    let e = stage(&mut engine, 100, &variant(1)).unwrap_err();
    assert_eq!(e.code, ErrorCode::Internal);
    assert_eq!(engine.revision().head_generation, Generation::MAX);
}

#[test]
fn a_history_that_contradicts_itself_is_refused() {
    let good = confirmed(&document(&linux_json()));
    let mut lost_head = good.clone();
    lost_head.head = generation(0);
    let mut missing = good.clone();
    missing.generations.clear();
    let mut unconfirmed = good.clone();
    unconfirmed.generations[0].state = TransactionState::Reverted;
    let mut open = good.clone();
    open.generations[0].state = TransactionState::Validated;
    let mut twice = good.clone();
    twice.generations.push(good.generations[0].clone());
    for (name, history) in [
        ("lost head", lost_head),
        ("missing", missing),
        ("unconfirmed", unconfirmed),
        ("open", open),
        ("twice", twice),
    ] {
        let engine = Engine::new(device(Profile::Linux), config(lan_policy(), history));
        let code = engine.err().map(|e| e.code);
        assert_eq!(code, Some(ErrorCode::StoreUnavailable), "{name}");
    }
}
