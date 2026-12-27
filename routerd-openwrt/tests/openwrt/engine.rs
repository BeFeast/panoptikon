//! The engine on the adapter: reads work and nothing can be changed.

use std::time::Duration;

use routerd_engine::store::Image;
use routerd_engine::{Adapter, WriteAdapter};
use routerd_protocol::capabilities::CapabilityReport;
use routerd_protocol::common::ResourceKind;
use routerd_protocol::desired_state::DesiredState;
use routerd_protocol::results::ObservedState;
use routerd_protocol::transaction::PlanReport;
use routerd_protocol::{ErrorCode, Wire};
use serde_json::{json, Value};

use crate::support::*;

fn document(text: &str) -> DesiredState {
    let fixture: Value = serde_json::from_str(text).unwrap();
    let state = fixture.get("state").unwrap_or(&fixture).clone();
    DesiredState::from_value(state).unwrap()
}

fn full() -> DesiredState {
    document(include_str!(
        "../../../routerd-protocol/tests/fixtures/valid/desired_state/linux-full.json"
    ))
}

#[test]
fn both_targets_can_be_asked() {
    for host in [Recorded::er605_v1(), Recorded::arm64()] {
        let mut engine = engine(host.adapter());
        let report: CapabilityReport = ask(&mut engine, "capabilities.get", json!({}))
            .into_result()
            .unwrap();
        assert_eq!(report, engine.capabilities().unwrap());
        let state: ObservedState = ask(&mut engine, "state.observe", json!({}))
            .into_result()
            .unwrap();
        assert_eq!(state.resources, engine.adapter().observe().unwrap());
        let nat: ObservedState = ask(
            &mut engine,
            "state.observe",
            json!({"resources": ["firewall.nat"]}),
        )
        .into_result()
        .unwrap();
        assert!(nat.resources.firewall_nat.is_some());
        assert!(nat.resources.interfaces.is_none());
    }
}

#[test]
fn every_change_is_refused() {
    let mut engine = engine(Recorded::arm64().adapter());
    let (digest, id) = ("3".repeat(64), uuid(100));
    let decide = json!({"transaction_id": id, "generation": 1, "actor": "operator"});
    let mut apply = decide.clone();
    apply["plan_digest"] = json!(digest);
    apply["confirm_window_seconds"] = json!(300);
    let mut confirm = decide.clone();
    confirm["confirm_challenge"] = json!("4".repeat(32));
    confirm["evidence"] = json!([{"type": "local"}]);
    let state = full();
    let stage = json!({
        "transaction_id": id,
        "expected": engine.revision(),
        "desired": {"state": state, "digest": routerd_engine::canonical::digest(&state).unwrap()},
        "actor": "operator",
    });
    for (op, params) in [
        ("tx.stage", stage.clone()),
        ("tx.apply", apply),
        ("tx.confirm", confirm),
        ("tx.revert", decide),
    ] {
        let error = ask(&mut engine, op, params).error.unwrap();
        assert_eq!(error.code, ErrorCode::WriteBlocked, "{op}");
    }

    // A plan says why the document cannot be used.
    let plan: PlanReport = ask(
        &mut engine,
        "config.plan",
        json!({"expected": stage["expected"], "desired": stage["desired"]}),
    )
    .into_result()
    .unwrap();
    assert!(!plan.valid);
    let refused = plan
        .diagnostics
        .iter()
        .find(|finding| finding.code == ErrorCode::CapabilityMissing)
        .unwrap();
    for kind in ResourceKind::ALL {
        let named = |id: &str| id == kind.as_str();
        let mut ids = refused.details.iter().filter_map(|d| d.capability.as_ref());
        assert!(ids.any(|id| named(id.as_str())), "{kind:?}");
    }
}

#[test]
fn the_adapter_itself_refuses_too() {
    let mut adapter = Recorded::arm64().adapter();
    let running = adapter.observe().unwrap();
    let image = Image::managed(&running);
    assert!(!image.kinds.is_empty());
    for kind in ResourceKind::ALL {
        let error = adapter.apply_step(&image, kind, Duration::from_secs(1));
        assert_eq!(error.unwrap_err().code, ErrorCode::WriteBlocked);
    }
    // The router runs exactly this image, and it is still no success.
    assert!(adapter.verify(&image));
    assert!(!adapter.restore(&image));
    assert!(adapter.enter_recovery().is_err());
    assert_eq!(adapter.observe().unwrap(), running);
}

#[test]
fn no_managed_section_is_valid() {
    let adapter = Recorded::arm64().adapter();
    let engine = engine(adapter.clone());
    let capabilities = engine.capabilities().unwrap();
    let context = routerd_engine::Context {
        capabilities: &capabilities,
        policy: &config().policy,
    };
    let blocked = adapter
        .validate(context, &full())
        .into_iter()
        .filter(|finding| finding.code == ErrorCode::WriteBlocked)
        .count();
    assert_eq!(blocked, ResourceKind::ALL.len());

    let nothing = document(include_str!(
        "../../../routerd-protocol/tests/fixtures/valid/desired_state/linux-everything-unmanaged.json"
    ));
    assert_eq!(adapter.validate(context, &nothing), []);
}
