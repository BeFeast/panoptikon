use std::collections::BTreeSet;

use routerd_engine::results::{GenerationList, GenerationRecord, ObservedState};
use routerd_engine::Profile;
use routerd_protocol::capabilities::CapabilityReport;
use routerd_protocol::handshake::Grant;
use routerd_protocol::telemetry::Status;
use routerd_protocol::transaction::{PlanReport, TransactionStatus};
use routerd_protocol::{ErrorCode, Operation};
use serde_json::{json, Value};

use crate::support::*;

/// Every operation with valid parameters.
fn requests(engine: &Engine) -> Vec<(&'static str, Value)> {
    let transaction = json!({"transaction_id": uuid(100)});
    let stage = stage_request(101, engine.revision(), &variant(1));
    let mut decide = json!({"transaction_id": uuid(100), "generation": 2, "actor": "operator"});
    let revert = decide.clone();
    decide["confirm_challenge"] = json!("4".repeat(32));
    decide["evidence"] = json!([{"type": "local"}]);
    let mut apply = revert.clone();
    apply["plan_digest"] = json!("3".repeat(64));
    apply["confirm_window_seconds"] = json!(300);
    vec![
        ("capabilities.get", json!({})),
        ("status.get", json!({})),
        ("state.observe", json!({})),
        ("generation.get", json!({"generation": 1})),
        ("generation.list", json!({"limit": 10})),
        ("logs.read", json!({"service": "dns", "lines": 10})),
        (
            "config.plan",
            json!({"expected": stage.expected, "desired": stage.desired}),
        ),
        ("tx.stage", serde_json::to_value(&stage).unwrap()),
        ("tx.apply", apply),
        ("tx.get", transaction),
        ("tx.confirm", decide),
        ("tx.revert", revert),
        ("exposure.reset", json!({})),
        (
            "action.run",
            json!({"action_id": uuid(5), "actor": "operator",
                "action": {"type": "service_restart", "service": "dns"}}),
        ),
        (
            "telemetry.subscribe",
            json!({"topics": [{"topic": "events"}]}),
        ),
        (
            "identity.core_pin",
            json!({"next_pin": format!("sha256/{}=", "A".repeat(43))}),
        ),
    ]
}

#[test]
fn every_operation_is_answered_or_refused_and_none_changes_anything() {
    let mut engine = linux();
    stage(&mut engine, 100, &variant(1)).unwrap();
    let requests = requests(&engine);
    let names: BTreeSet<_> = requests.iter().map(|(op, _)| *op).collect();
    assert_eq!(names, Operation::NAMES.iter().copied().collect());

    let history = engine.history();
    let status = engine.status(START).unwrap();
    let running = engine.adapter().running().clone();
    for (op, params) in requests {
        let response = call(&mut engine, &core(1), op, params.clone());
        let expected = match op {
            "tx.stage" | "tx.apply" | "tx.confirm" | "tx.revert" => Some(ErrorCode::WriteBlocked),
            // This is Core, and it has every grant.
            "exposure.reset" => Some(ErrorCode::GrantMissing),
            "logs.read" | "action.run" | "telemetry.subscribe" | "identity.core_pin" => {
                Some(ErrorCode::OperationUnsupported)
            }
            _ => None,
        };
        let error = response.error.as_ref();
        assert_eq!(error.map(|e| e.code.clone()), expected, "{op}");
        assert!(error.is_none_or(|e| !e.may_retry()));
        assert_eq!(call(&mut engine, &core(1), op, params), response, "{op}");
        assert_eq!(engine.history(), history, "{op}");
        assert_eq!(engine.status(START).unwrap(), status, "{op}");
        assert_eq!(*engine.adapter().running(), running, "{op}");
    }
}

/// The report offers exactly what is answered, apart from `tx.get`.
#[test]
fn the_report_lists_the_operations_that_work() {
    let mut engine = linux();
    stage(&mut engine, 100, &variant(1)).unwrap();
    let report = engine.capabilities().unwrap();
    for (op, params) in requests(&engine) {
        let works = call(&mut engine, &core(1), op, params).error.is_none();
        assert_eq!(
            works && op != "tx.get",
            report.supports_operation(op),
            "{op}"
        );
    }
}

#[test]
fn every_operation_needs_its_grant() {
    let mut engine = linux();
    let mut auth = core(1);
    for (op, params) in requests(&engine) {
        let envelope = json!({"id": 1, "op": op, "params": params});
        let request = serde_json::from_value::<routerd_protocol::RequestEnvelope>(envelope)
            .unwrap()
            .into_request()
            .unwrap();
        auth.grants = core(1).grants;
        auth.grants.remove(&request.operation.required_grant());
        let e = engine.handle(&auth, &request, START).error.unwrap();
        assert_eq!(e.code, ErrorCode::GrantMissing, "{op}");
    }
}

#[test]
fn the_library_calls_check_the_grant_on_a_repeat_too() {
    let mut engine = linux();
    let request = stage_request(100, engine.revision(), &variant(1));
    engine.stage(&core(1), &request, START).unwrap();
    let mut auth = core(1);
    auth.grants = BTreeSet::from([Grant::Observe, Grant::Plan]);
    let e = engine.stage(&auth, &request, START).unwrap_err();
    assert_eq!(e.code, ErrorCode::GrantMissing);
    let e = engine
        .abandon(&auth, &revert_request(100, 2), START)
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::GrantMissing);
}

/// What Core needs to reconcile after a connect.
#[test]
fn results_decode_and_agree_with_each_other() {
    let mut engine = linux();
    stage(&mut engine, 100, &variant(1)).unwrap();
    let auth = core(1);
    let status: Status = call(&mut engine, &auth, "status.get", json!({}))
        .into_result()
        .unwrap();
    let report: CapabilityReport = call(&mut engine, &auth, "capabilities.get", json!({}))
        .into_result()
        .unwrap();
    assert_eq!(report, engine.capabilities().unwrap());
    let transaction: TransactionStatus = call(
        &mut engine,
        &auth,
        "tx.get",
        json!({"transaction_id": uuid(100)}),
    )
    .into_result()
    .unwrap();
    assert_eq!(status.open_transaction, Some(transaction));

    let list: GenerationList = call(&mut engine, &auth, "generation.list", json!({"limit": 1}))
        .into_result()
        .unwrap();
    assert_eq!(list.items[0].generation, status.revision.head_generation);
    let older = json!({"limit": 5, "before": 2});
    let list: GenerationList = call(&mut engine, &auth, "generation.list", older)
        .into_result()
        .unwrap();
    assert_eq!(list.items.len(), 1);
    let record: GenerationRecord = call(
        &mut engine,
        &auth,
        "generation.get",
        json!({"generation": 1}),
    )
    .into_result()
    .unwrap();
    assert_eq!(record.summary, list.items[0]);
    assert_eq!(
        Some(record.summary.document_digest),
        status.revision.confirmed_digest
    );
    assert_eq!(record.document, document(&linux_json()));

    for number in [0, 9] {
        let response = call(
            &mut engine,
            &auth,
            "generation.get",
            json!({"generation": number}),
        );
        assert_eq!(response.error.unwrap().path(), Some("/generation"));
    }
    let unknown = json!({"transaction_id": uuid(999)});
    let e = call(&mut engine, &auth, "tx.get", unknown).error.unwrap();
    assert_eq!(e.code, ErrorCode::TransactionUnknown);
}

#[test]
fn observing_returns_what_was_asked_for() {
    let mut engine = running(Profile::OpenWrtReadOnly, &openwrt_json());
    let mut observe = |params| call(&mut engine, &core(1), "state.observe", params);
    let all: ObservedState = observe(json!({})).into_result().unwrap();
    assert_eq!(all.resources, document(&openwrt_json()).resources);
    let one: ObservedState = observe(json!({"resources": ["routes"]}))
        .into_result()
        .unwrap();
    assert_eq!(one.resources.routes, all.resources.routes);
    assert_eq!(one.resources.interfaces, None);
    let e = observe(json!({"resources": ["wan.pppoe"]})).error.unwrap();
    assert_eq!(e.code, ErrorCode::CapabilityMissing);
}

#[test]
fn a_config_plan_response_is_a_plan_report() {
    let mut engine = linux();
    let expected = plan(&mut engine, &variant(1));
    let desired = source(&document(&variant(1)));
    let params = json!({"expected": engine.revision(), "desired": desired});
    let report: PlanReport = call(&mut engine, &core(1), "config.plan", params)
        .into_result()
        .unwrap();
    assert_eq!(report, expected);
}
