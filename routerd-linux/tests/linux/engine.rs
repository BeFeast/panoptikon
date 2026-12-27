//! The engine on the adapter: reads work and nothing can be changed.

use std::time::Duration;

use routerd_engine::store::Image;
use routerd_engine::{Adapter, WriteAdapter};
use routerd_linux::{LinuxReadOnlyAdapter, ProbeError, ReadCommand, Reading, Tool};
use routerd_protocol::capabilities::{Access, BackendKind, CapabilityReport};
use routerd_protocol::common::ResourceKind;
use routerd_protocol::desired_state::DesiredState;
use routerd_protocol::results::ObservedState;
use routerd_protocol::transaction::PlanReport;
use routerd_protocol::{ErrorCode, Wire};
use serde_json::{json, Value};

use crate::support::*;

fn fixture(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn document() -> Value {
    fixture(include_str!(
        "../../../routerd-protocol/tests/fixtures/valid/desired_state/linux-full.json"
    ))["state"]
        .clone()
}

#[test]
fn capabilities_are_read_only() {
    let mut engine = engine(Recorded::router().adapter());
    let report: CapabilityReport = ask(&mut engine, "capabilities.get", json!({}))
        .into_result()
        .unwrap();
    assert_eq!(report.backend.family, BackendKind::NativeLinux);
    assert_eq!(report.backend.os, "Example Linux 13");
    assert_eq!(report.backend.kernel, "6.12.0-test");
    assert_eq!(report.resources.len(), ResourceKind::ALL.len());
    assert!(report.resources.iter().all(|r| r.access == Access::Read));
    assert!(report.recovery.revert_survives.is_empty());
    assert!(!report.operations.iter().any(|op| op.starts_with("tx.")));
}

#[test]
fn a_missing_tool_takes_its_resources_away() {
    for (tool, ids) in [
        (Tool::Ip, &["interfaces", "routes"][..]),
        (Tool::Nft, &["firewall.filter", "firewall.nat"]),
        (Tool::Pppd, &["wan.pppoe"]),
        (Tool::Dnsmasq, &["dhcp.v4"]),
        (Tool::UnboundControl, &["dns.resolver"]),
        (Tool::Systemctl, &[]),
    ] {
        let engine = engine(Recorded::router().without(tool).adapter());
        let report = engine.capabilities().unwrap();
        let none: Vec<&str> = report
            .resources
            .iter()
            .filter(|r| r.access == Access::None)
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(none, ids, "{tool:?}");
        assert!(report.resources.iter().all(|r| r.reason.is_some()));
    }
}

#[test]
fn without_net_admin_the_firewall_cannot_be_read() {
    let refused = Err(ProbeError::Failed("nft", Some(1)));
    let host = Recorded::router().answering(ReadCommand::Ruleset, refused);
    let mut engine = engine(host.adapter());
    let report = engine.capabilities().unwrap();
    let filter = report.resource("firewall.filter").unwrap();
    assert_eq!(filter.access, Access::None);
    assert!(filter.reason.as_ref().unwrap().contains("CAP_NET_ADMIN"));

    let asked = ask(
        &mut engine,
        "state.observe",
        json!({"resources": ["firewall.filter"]}),
    );
    assert_eq!(asked.error.unwrap().code, ErrorCode::CapabilityMissing);
    let all: ObservedState = ask(&mut engine, "state.observe", json!({}))
        .into_result()
        .unwrap();
    assert!(all.resources.firewall_filter.is_none());
    assert!(all.resources.interfaces.is_some());
}

#[test]
fn the_state_can_be_observed() {
    let mut engine = engine(Recorded::router().adapter());
    let state: ObservedState = ask(&mut engine, "state.observe", json!({}))
        .into_result()
        .unwrap();
    assert_eq!(state.resources, engine.adapter().observe().unwrap());
    let routes: ObservedState = ask(
        &mut engine,
        "state.observe",
        json!({"resources": ["routes"]}),
    )
    .into_result()
    .unwrap();
    assert!(routes.resources.routes.is_some());
    assert!(routes.resources.interfaces.is_none());
}

#[test]
fn every_change_is_refused() {
    let mut engine = engine(Recorded::router().adapter());
    let (digest, id) = ("3".repeat(64), uuid(100));
    let decide = json!({"transaction_id": id, "generation": 1, "actor": "operator"});
    let mut apply = decide.clone();
    apply["plan_digest"] = json!(digest);
    apply["confirm_window_seconds"] = json!(300);
    let mut confirm = decide.clone();
    confirm["confirm_challenge"] = json!("4".repeat(32));
    confirm["evidence"] = json!([{"type": "local"}]);
    let state = DesiredState::from_value(document()).unwrap();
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
    assert!(plan
        .diagnostics
        .iter()
        .any(|finding| finding.code == ErrorCode::CapabilityMissing));
}

#[test]
fn the_adapter_itself_refuses_too() {
    let mut adapter = Recorded::router().adapter();
    let running = adapter.observe().unwrap();
    let image = Image::managed(&running);
    assert!(!image.kinds.is_empty());
    for kind in ResourceKind::ALL {
        let error = adapter.apply_step(&image, kind, Duration::from_secs(1));
        assert_eq!(error.unwrap_err().code, ErrorCode::WriteBlocked);
    }
    // The host runs exactly this image, and it is still no success.
    assert!(adapter.verify(&image));
    assert!(!adapter.restore(&image));
    assert!(adapter.enter_recovery().is_err());
    assert_eq!(adapter.observe().unwrap(), running);
}

#[test]
fn no_managed_section_is_valid() {
    let adapter = Recorded::router().adapter();
    let engine = engine(adapter.clone());
    let capabilities = engine.capabilities().unwrap();
    let context = routerd_engine::Context {
        capabilities: &capabilities,
        policy: &config().policy,
    };
    let full = DesiredState::from_value(document()).unwrap();
    let blocked = adapter
        .validate(context, &full)
        .into_iter()
        .filter(|finding| finding.code == ErrorCode::WriteBlocked)
        .count();
    assert_eq!(blocked, ResourceKind::ALL.len());

    let nothing = fixture(include_str!(
        "../../../routerd-protocol/tests/fixtures/valid/desired_state/linux-everything-unmanaged.json"
    ));
    let nothing = nothing.get("state").unwrap_or(&nothing).clone();
    let nothing = DesiredState::from_value(nothing).unwrap();
    assert_eq!(adapter.validate(context, &nothing), []);
}

#[test]
fn a_reading_answers_like_the_host() {
    let host = Recorded::router();
    let reading = Reading::of(&host);
    let on_reading = LinuxReadOnlyAdapter::new(reading.clone());
    let adapter = host.adapter();
    assert_eq!(on_reading.probe(), adapter.probe());
    assert_eq!(on_reading.observe(), adapter.observe());

    // The host has stopped to answer. What is installed does not change with that.
    let silent = LinuxReadOnlyAdapter::new(reading.unanswered());
    let probe = silent.probe();
    assert_eq!(probe.backend, adapter.probe().backend);
    for resource in &probe.resources {
        let expected = if resource.id.as_str().starts_with("firewall.") {
            assert!(resource.reason.as_ref().unwrap().contains("in time"));
            Access::None
        } else {
            Access::Read
        };
        assert_eq!(resource.access, expected, "{}", resource.id.as_str());
    }
    assert_eq!(silent.observe().unwrap_err().code, ErrorCode::Timeout);
}
