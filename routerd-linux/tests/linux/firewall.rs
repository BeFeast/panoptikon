//! CC-8b against the same engine, guard and write adapter used by the service tests.

use std::fs;
use std::path::Path;
use std::process::Command;

use routerd_engine::adapter::{Adapter, Context, WriteAdapter};
use routerd_engine::engine::commit::Progress;
use routerd_engine::host::{File, Host, StoreFault};
use routerd_engine::settle::{settle, RecoveryReason, SafeState};
use routerd_engine::store::{BootOk, BootTransition, Image};
use routerd_linux::write::ConntrackFamily::{self, V4, V6};
use routerd_linux::write::{Daemon, NftArtifact, WritePoint};
use routerd_linux::{HostProbe, SystemProbe, Tool};
use routerd_protocol::common::IfName;
use routerd_protocol::transaction::{TransactionState, TransactionStatus};
use routerd_protocol::ErrorCode;
use serde_json::{json, Value};

use crate::machine::{
    base_doc, both_changed, document, firewall_policy, firewall_zones, FirewallFault, Machine,
    World, APPLY_REALTIME_NS,
};
use crate::support::uuid;

fn own_rule(id: u64, port: u16, action: &str) -> Value {
    json!({
        "id": uuid(id),
        "match": {
            "from_zone": "lan", "to_zone": "self", "protocol": "tcp",
            "destination_ports": [port],
        },
        "action": action,
    })
}

fn forward(id: u64, protocol: &str, port: u16, target: &str, target_port: u16) -> Value {
    json!({
        "id": uuid(id), "from_zone": "wan", "protocol": protocol, "port": port,
        "target": target, "target_port": target_port,
    })
}

fn firewall(doc: &mut Value) {
    let resources = &mut doc["resources"];
    resources["firewall.filter"] = json!({
        "managed": true, "default_input": "drop", "default_forward": "drop",
        "rules": [
            own_rule(1, 9443, "accept"),
            {
                "id": uuid(2), "match": {
                    "from_zone": "lan", "to_zone": "wan", "protocol": "tcp",
                    "source": ["192.0.2.0/25", "192.0.2.128/26", "2001:db8::/64"],
                    "destination_ports": [80, 443],
                },
                "action": "accept",
            },
            {
                "id": uuid(3), "match": {"from_zone": "guest", "to_zone": "lan"},
                "action": "drop", "log": true,
            },
            {
                "id": uuid(6), "match": {
                    "from_zone": "guest", "to_zone": "wan", "protocol": "icmp",
                    "source": ["198.51.100.0/25"],
                },
                "action": "reject",
            },
            {
                "id": uuid(7), "match": {
                    "from_zone": "guest", "to_zone": "wan", "protocol": "icmpv6",
                },
                "action": "reject", "log": true,
            },
            {
                "id": uuid(8), "match": {
                    "from_zone": "guest", "to_zone": "wan", "protocol": "tcp",
                    "destination_ports": [10001],
                },
                "action": "reject",
            },
        ],
    });
    resources["firewall.nat"] = json!({
        "managed": true, "masquerade_zones": ["wan"],
        "port_forwards": [
            forward(4, "tcp", 8443, "192.0.2.20", 443),
            forward(5, "udp", 5443, "2001:db8::20", 443),
        ],
    });
}

fn base() -> Value {
    let mut doc = base_doc();
    firewall(&mut doc);
    doc
}

fn changed() -> Value {
    let mut doc = both_changed();
    firewall(&mut doc);
    let resources = &mut doc["resources"];
    resources["firewall.filter"]["rules"][0]["match"]["destination_ports"] = json!([9444]);
    resources["firewall.nat"]["port_forwards"][0]["target_port"] = json!(8081);
    doc
}

fn artifact(doc: &Value) -> NftArtifact {
    let links = ["lo", "eth0", "eth1", "eth2", "eth3"].map(|name| IfName::new(name).unwrap());
    NftArtifact::compile(
        &document(doc).resources,
        &firewall_policy(),
        &links,
        &firewall_zones(),
    )
    .unwrap()
    .unwrap()
}

fn image(doc: &Value) -> Image {
    Image::managed(&document(doc).resources)
}

fn ruleset(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn objects(doc: &mut Value) -> &mut Vec<Value> {
    doc["nftables"].as_array_mut().unwrap()
}

fn running(world: &World, doc: &Value) {
    let live = world.live.lock();
    let expected = image(doc);
    assert!(live.verify(&expected), "{:?}", world.machine.state().nft);
    assert!(expected
        .differences(&live.observe().unwrap())
        .unwrap()
        .is_empty());
}

fn step_log(machine: &Machine) -> Vec<String> {
    machine
        .state()
        .log
        .iter()
        .filter(|s| s.as_str() == "apply firewall" || s.starts_with("restart "))
        .cloned()
        .collect()
}

fn clear_log(machine: &Machine) {
    machine.state().log.clear();
}

fn refused_before_arm(world: &World, stage: TransactionStatus, code: ErrorCode) {
    assert_eq!(stage.state, TransactionState::Failed, "{stage:?}");
    assert_eq!(stage.error.unwrap().code, code);
    assert!(
        !world.is_open(),
        "tx.json exists for a refused configuration"
    );
    assert!(step_log(&world.machine).is_empty());
}

fn foreign(hook: &str, kind: &str, verdict: Option<Value>) -> Vec<Value> {
    let mut objects = vec![
        json!({"table": {"family": "inet", "name": "other"}}),
        json!({"chain": {
            "family": "inet", "table": "other", "name": "first",
            "type": kind, "hook": hook, "prio": -100, "policy": "accept",
        }}),
    ];
    if let Some(verdict) = verdict {
        objects.push(json!({"rule": {
            "family": "inet", "table": "other", "chain": "first",
            "expr": [
                {"match": {"left": {"meta": {"key": "iifname"}}, "op": "==", "right": "eth1"}},
                {"match": {"left": {"payload": {"protocol": "tcp", "field": "dport"}}, "op": "==", "right": 443}},
                verdict,
            ],
        }}));
    }
    objects
}

#[test]
fn p12_documents_cannot_drop_or_redirect_a_management_port() {
    let updates: [fn(&mut Value); 2] = [
        |doc| {
            doc["resources"]["firewall.filter"]["rules"]
                .as_array_mut()
                .unwrap()
                .insert(0, own_rule(9, 443, "drop"));
        },
        |doc| {
            doc["resources"]["firewall.nat"]["port_forwards"][0]["port"] = json!(443);
            doc["resources"]["firewall.nat"]["port_forwards"][0]["from_zone"] = json!("lan");
        },
    ];
    for update in updates {
        let mut world = World::firewall(&base());
        let mut doc = changed();
        update(&mut doc);
        let staged = world.stage(100, &doc);
        refused_before_arm(&world, staged, ErrorCode::LocalPolicyViolation);
        running(&world, &base());
    }
}

#[test]
fn p12_foreign_base_chains_that_drop_or_redirect_are_refused_again_before_arming() {
    for extra in [
        foreign("input", "filter", None),
        foreign("prerouting", "filter", Some(json!({"drop": null}))),
        foreign(
            "prerouting",
            "nat",
            Some(json!({"redirect": {"port": 8443}})),
        ),
    ] {
        let mut world = World::firewall(&base());
        let staged = world.stage(100, &changed());
        assert_eq!(staged.state, TransactionState::Validated, "{staged:?}");
        objects(&mut world.machine.state().nft).extend(extra);
        let error = world.begin_apply_as_core(staged).unwrap_err();
        assert_eq!(error.code, ErrorCode::LocalPolicyViolation, "{error}");
        assert!(!world.is_open());
        assert!(step_log(&world.machine).is_empty());
    }
}

#[test]
fn p12_management_requires_the_early_accepts_and_both_ipv6_neighbour_rules() {
    let expected = artifact(&base());
    let mut no_input = ruleset(expected.ruleset());
    let rule = objects(&mut no_input)
        .iter_mut()
        .find(|item| item["rule"]["chain"] == "input")
        .unwrap();
    *rule["rule"]["expr"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap() = json!({"drop": null});
    let mut no_nd = ruleset(expected.ruleset());
    objects(&mut no_nd).retain(|item| !item["rule"]["expr"].to_string().contains("nd-neighbor"));
    let mut no_reply = ruleset(expected.ruleset());
    let rule = objects(&mut no_reply)
        .iter_mut()
        .find(|item| item["rule"]["chain"] == "output")
        .unwrap();
    *rule["rule"]["expr"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap() = json!({"drop": null});
    for altered in [no_input, no_nd, no_reply] {
        let altered = altered.to_string();
        let findings = firewall_policy().check_ruleset(&altered);
        assert!(!findings.is_empty(), "{altered}");
        assert_eq!(findings[0].code, ErrorCode::LocalPolicyViolation);
        assert!(!expected.matches(&altered, &firewall_policy()));
    }
}

#[test]
fn bad_interface_and_the_real_checker_error_prevent_arming() {
    let mut world = World::firewall(&base());
    let mut bad = changed();
    bad["resources"]["firewall.filter"]["rules"][0]["match"]["from_zone"] = json!("missing");
    let staged = world.stage(100, &bad);
    refused_before_arm(&world, staged, ErrorCode::AdapterCheckFailed);

    world.machine.state().nft_check_refuses = true;
    let staged = world.stage(101, &changed());
    refused_before_arm(&world, staged, ErrorCode::AdapterCheckFailed);
    assert!(world
        .machine
        .state()
        .log
        .iter()
        .any(|line| line == "check firewall"));
}

#[test]
fn p13_old_session_old_connection_and_undeclared_path_cannot_confirm() {
    let mut world = World::firewall(&base());
    let old = world.connect("192.0.2.50", 443);
    assert_eq!(world.apply(100, &changed()), Progress::CloseSessions);
    world.step();
    let declared = world.connect("192.0.2.51", 443);
    let undeclared = world.connect("198.51.100.50", 443);
    for (path, old_session, code) in [
        (declared, true, ErrorCode::ConfirmNotReady),
        (old, false, ErrorCode::PathEvidenceInsufficient),
        (undeclared, false, ErrorCode::PathEvidenceInsufficient),
    ] {
        let error = world.confirm_from_core(100, path, old_session).unwrap_err();
        assert_eq!(error.code, code, "{error}");
        assert!(world.is_open());
    }
    world.wait();
    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    running(&world, &base());
}

#[test]
fn p14_confirmed_access_loss_is_restorable_from_console() {
    let mut world = World::firewall(&base());
    let live = |machine: &Machine| machine.state().nft.to_string();
    let old = live(&world.machine);
    assert!(old.contains("9443"));
    assert_eq!(world.apply(100, &changed()), Progress::CloseSessions);
    world.confirm(100).unwrap();
    assert_eq!(world.outcome(100), Some(TransactionState::Confirmed));
    assert!(!live(&world.machine).contains("9443"));
    assert!(live(&world.machine).contains("9444"));

    assert_eq!(world.restore_generation(101, 1), Progress::CloseSessions);
    world.confirm(101).unwrap();
    assert_eq!(world.outcome(101), Some(TransactionState::Confirmed));
    assert_eq!(live(&world.machine), old);
    running(&world, &base());
}

#[test]
fn changing_only_dns_listeners_applies_the_firewall_first() {
    let mut world = World::firewall(&base());
    let mut doc = base();
    doc["resources"]["dns.resolver"]["listen"] = json!(["eth1", "eth2"]);
    assert_eq!(world.apply(100, &doc), Progress::CloseSessions);
    assert_eq!(
        step_log(&world.machine),
        ["apply firewall", "restart unbound.service"]
    );
    assert_ne!(artifact(&doc).digest(), artifact(&base()).digest());
    running(&world, &doc);

    world.wait();
    running(&world, &base());
}

#[test]
fn failed_firewall_readback_stops_the_apply_before_the_resolver() {
    let mut world = World::firewall(&base());
    world.machine.state().nft_apply_fault = Some(FirewallFault::Ignored);
    clear_log(&world.machine);
    assert_eq!(world.apply(100, &changed()), Progress::Pending);
    assert_eq!(step_log(&world.machine), ["apply firewall"]);
    world.wait();
    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    running(&world, &base());
}

#[test]
fn platform_dns_and_nat_keep_their_ownership_under_a_managed_filter() {
    let mut world = World::firewall_adopted();
    let mut doc = base();
    for section in ["dns.resolver", "dhcp.v4", "firewall.nat"] {
        doc["resources"][section] = json!({"managed": false});
    }
    doc["resources"]["firewall.filter"]["rules"]
        .as_array_mut()
        .unwrap()
        .push(own_rule(9, 53, "accept"));
    assert_eq!(world.apply(100, &doc), Progress::CloseSessions);
    world.confirm(100).unwrap();
    let observed = world.live.lock().observe().unwrap();
    assert_eq!(
        observed.firewall_nat,
        Some(routerd_protocol::desired_state::Section::Unmanaged)
    );
    let listing = world.machine.state().nft.to_string();
    assert_eq!(listing.matches(r#""right":53"#).count(), 1, "{listing}");
}

#[test]
fn handing_nat_back_to_the_platform_plans_one_conntrack_effect() {
    let world = World::firewall(&base());
    let capabilities = world.engine.capabilities().unwrap();
    let policy = firewall_policy();
    let context = Context {
        capabilities: &capabilities,
        policy: &policy,
    };
    let current = document(&base()).resources;
    let mut desired = current.clone();
    desired.firewall_nat = Some(routerd_protocol::desired_state::Section::Unmanaged);
    let plan = world.live.lock().plan(context, &current, &desired).unwrap();
    let steps: Vec<_> = plan
        .affected
        .iter()
        .map(|item| item.resource.as_str())
        .collect();
    assert_eq!(steps, ["firewall.filter", "firewall.nat"]);
    assert_eq!(plan.external_effects.len(), 1);
    assert_eq!(plan.external_effects[0].resource.as_str(), "firewall.nat");
}

#[test]
fn explicit_wan_is_refused_even_with_a_platform_filter() {
    let mut world = World::firewall_adopted();
    let mut doc = base_doc();
    doc["resources"]["dns.resolver"]["listen"] = json!(["eth1", "eth0"]);
    let status = world.stage(100, &doc);
    assert!(status
        .error
        .as_ref()
        .is_some_and(|error| error.message.contains("cannot listen on a WAN")));
    refused_before_arm(&world, status, ErrorCode::AdapterCheckFailed);
}

#[test]
fn a_managed_resolver_cannot_outlive_its_ingress_rules() {
    let mut world = World::firewall(&base());
    let mut doc = base();
    doc["resources"]["dns.resolver"] = json!({"managed": false});
    let status = world.stage(100, &doc);
    refused_before_arm(&world, status, ErrorCode::OperationUnsupported);
}

#[test]
fn readback_detects_drift_in_the_owned_rules_and_foreign_input_chains() {
    let alterations: [fn(&mut Value); 2] = [
        |live| {
            let chain = objects(live)
                .iter_mut()
                .find(|item| item["chain"]["hook"] == "forward")
                .unwrap();
            chain["chain"]["policy"] = json!("accept");
        },
        |live| objects(live).extend(foreign("input", "filter", None)),
    ];
    for alter in alterations {
        let mut world = World::firewall(&base());
        assert_eq!(world.apply(100, &changed()), Progress::CloseSessions);
        alter(&mut world.machine.state().nft);
        assert!(!world.live.lock().verify(&image(&changed())));
        assert_eq!(
            world.confirm(100).unwrap_err().code,
            ErrorCode::DriftDetected
        );
    }
    assert!(!artifact(&changed()).matches(artifact(&base()).ruleset(), &firewall_policy()));
}

#[test]
fn firewall_readback_cannot_confirm_with_a_corrupted_artifact() {
    let mut world = World::firewall(&base());
    let lkg = artifact(&base());
    let candidate = artifact(&changed());
    let artifacts = world.root().join("etc/panoptikon-routerd/nftables");
    let previous = artifacts.join(lkg.digest().as_str());
    let current = artifacts.join(candidate.digest().as_str());
    assert_eq!(world.apply(100, &changed()), Progress::CloseSessions);
    assert!(previous.join("manifest.json").is_file());
    assert_eq!(
        fs::read_to_string(current.join("apply.json")).unwrap(),
        candidate.batch()
    );
    assert_eq!(
        fs::read_to_string(current.join("ruleset.json")).unwrap(),
        candidate.ruleset()
    );
    fs::write(current.join("apply.json"), "{}").unwrap();
    assert!(!world.live.lock().verify(&image(&changed())));
    assert_eq!(
        world.confirm(100).unwrap_err().code,
        ErrorCode::DriftDetected
    );
    world.wait();
    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    running(&world, &base());
}

const PRE_APPLY_FLOWS: [(ConntrackFamily, u32); 2] = [(V4, 8), (V6, 9)];

fn conntrack(machine: &Machine, timestamps: Option<bool>) {
    let mut device = machine.state();
    device.conntrack_timestamps = timestamps;
    let before = Some(APPLY_REALTIME_NS - 10_000_000_000);
    device.conntrack = [
        ((V4, 8), before),
        ((V4, 9), Some(APPLY_REALTIME_NS)),
        ((V6, 8), Some(APPLY_REALTIME_NS + 1)),
        ((V6, 9), before),
        ((V6, 10), Some(APPLY_REALTIME_NS + 2)),
    ]
    .into();
}

fn flows(machine: &Machine) -> Vec<(ConntrackFamily, u32)> {
    machine.state().conntrack.keys().copied().collect()
}

fn advance_conntrack_clock(machine: &Machine) {
    let mut device = machine.state();
    device.conntrack_clock.0 += 1_000_000_000;
    device.conntrack_clock.1 += 1_000_000_000;
}

#[test]
fn p32_a_fault_in_each_resource_restores_in_forward_order_and_cleans_conntrack() {
    for timestamps in [Some(true), Some(false), None] {
        for fault in [None, Some(Daemon::Dns), Some(Daemon::Dhcp)] {
            let mut world = World::firewall(&base());
            let expected_apply: &[&str] = match fault {
                None => {
                    world.machine.state().nft_apply_fault = Some(FirewallFault::After);
                    &["apply firewall"][..]
                }
                Some(daemon) => {
                    world.machine.state().fails_after = Some((daemon, WritePoint::Restarted));
                    if daemon == Daemon::Dns {
                        &["apply firewall", "restart unbound.service"]
                    } else {
                        &[
                            "apply firewall",
                            "restart unbound.service",
                            "restart dnsmasq.service",
                        ]
                    }
                }
            };
            conntrack(&world.machine, timestamps);
            assert_eq!(world.apply(100, &changed()), Progress::Pending, "{fault:?}");
            assert_eq!(step_log(&world.machine), expected_apply, "{fault:?}");
            advance_conntrack_clock(&world.machine);
            clear_log(&world.machine);
            world.restart_guard();
            world.wait();
            assert_eq!(
                world.outcome(100),
                Some(TransactionState::Reverted),
                "{fault:?}"
            );
            assert_eq!(step_log(&world.machine), expected_apply, "{fault:?}");
            running(&world, &base());
            let device = world.machine.state();
            let ids: Vec<_> = device.conntrack.keys().copied().collect();
            let cleanup: &[_] = if timestamps == Some(true) {
                // The same ID identifies separate IPv4 and IPv6 flows.
                assert_eq!(ids, PRE_APPLY_FLOWS, "{fault:?}");
                &[
                    "delete conntrack V4 9",
                    "delete conntrack V6 8",
                    "delete conntrack V6 10",
                ]
            } else {
                assert!(ids.is_empty(), "{fault:?}");
                &["flush conntrack"]
            };
            let restore_steps: Vec<_> = device
                .log
                .iter()
                .filter(|line| {
                    line.as_str() == "apply firewall"
                        || line.starts_with("restart ")
                        || line.contains(" conntrack")
                })
                .map(String::as_str)
                .collect();
            let expected_restore = [&expected_apply[..1], cleanup, &expected_apply[1..]].concat();
            assert_eq!(restore_steps, expected_restore, "{fault:?}");
        }
    }
}

#[test]
fn p32_a_flow_expiring_between_list_and_delete_does_not_stop_cleanup() {
    let mut world = World::firewall(&base());
    assert_eq!(world.apply(100, &changed()), Progress::CloseSessions);
    conntrack(&world.machine, Some(true));
    advance_conntrack_clock(&world.machine);
    world.machine.state().conntrack_expire_on_delete = Some((V6, 8));
    world.wait();

    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    assert_eq!(flows(&world.machine), PRE_APPLY_FLOWS);
    assert_eq!(world.machine.state().conntrack_expire_on_delete, None);
    running(&world, &base());
}

#[test]
fn p32_an_unattributable_receipt_flushes_conntrack_after_restoring_the_firewall() {
    use routerd_protocol::common::ResourceKind::*;

    let mut world = World::firewall_adopted();
    let platform = world.machine.state().nft.clone();
    let resources = world.live.lock().observe().unwrap();
    let prior = Image::of(&resources, |kind| {
        matches!(kind, FirewallFilter | FirewallNat | DnsResolver | DhcpV4)
    });
    assert_eq!(world.apply(100, &base()), Progress::CloseSessions);
    conntrack(&world.machine, Some(true));
    assert!(world.live.lock().restore_transaction(&prior, None));
    assert_eq!(world.machine.state().nft, platform);
    assert!(world.machine.state().conntrack.is_empty());
}

#[test]
fn p32_a_corrupt_receipt_is_flushed_and_removed_after_a_successful_retry() {
    let mut world = World::firewall(&base());
    assert_eq!(world.apply(100, &changed()), Progress::CloseSessions);
    conntrack(&world.machine, Some(true));
    let receipt = world
        .root()
        .join("run/panoptikon-routerd/firewall/conntrack.json");
    fs::write(&receipt, [0xff]).unwrap();
    world.machine.state().conntrack_cleanup_refuses = true;
    clear_log(&world.machine);

    world.wait();
    assert_eq!(fs::read(&receipt).unwrap(), [0xff]);
    assert_eq!(world.outcome(100), Some(TransactionState::Failed));
    assert!(world.is_open());
    running(&world, &base());
    assert_eq!(world.machine.state().conntrack.len(), 5);
    assert!(world
        .machine
        .state()
        .log
        .iter()
        .any(|line| line == "flush conntrack"));

    world.machine.state().conntrack_cleanup_refuses = false;
    world.wait();
    assert!(!world.is_open());
    assert!(world.machine.state().conntrack.is_empty());
    assert!(!receipt.exists());
}

#[test]
fn p32_arming_replaces_a_corrupt_leftover_receipt() {
    let mut world = World::firewall(&base());
    let receipt = world
        .root()
        .join("run/panoptikon-routerd/firewall/conntrack.json");
    fs::write(&receipt, "{").unwrap();
    assert_eq!(world.apply(100, &changed()), Progress::CloseSessions);
    let armed = ruleset(&fs::read_to_string(&receipt).unwrap());
    assert_eq!(armed["transaction"], json!(uuid(100)));
    world.confirm(100).unwrap();
    assert!(!receipt.exists());
}

#[test]
fn p32_firewall_rollback_uses_tmpfs_when_the_persistent_artifacts_are_unavailable() {
    let mut world = World::firewall(&base());
    assert_eq!(world.apply(100, &changed()), Progress::CloseSessions);
    conntrack(&world.machine, Some(true));
    advance_conntrack_clock(&world.machine);
    let permanent = world.root().join("etc/panoptikon-routerd/nftables");
    fs::rename(&permanent, permanent.with_extension("offline")).unwrap();
    fs::write(&permanent, "").unwrap();
    world.restart_guard();

    world.wait();
    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    assert_eq!(flows(&world.machine), PRE_APPLY_FLOWS);
    running(&world, &base());
    assert!(world
        .root()
        .join("run/panoptikon-routerd/firewall/artifacts")
        .join(artifact(&base()).digest().as_str())
        .join("apply.json")
        .is_file());
}

#[test]
fn p32_rollback_to_a_platform_firewall_does_not_need_the_address_probe() {
    let mut world = World::firewall(&base_doc());
    let platform = world.machine.state().nft.clone();
    assert_eq!(world.apply(100, &base()), Progress::CloseSessions);
    conntrack(&world.machine, Some(true));
    advance_conntrack_clock(&world.machine);
    world.machine.state().addresses = Value::Null;

    world.wait();
    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    assert_eq!(world.machine.state().nft, platform);
    assert_eq!(flows(&world.machine), PRE_APPLY_FLOWS);
}

#[test]
fn p32_restore_continues_after_failed_firewall_and_service_steps() {
    let mut world = World::firewall(&base());
    assert_eq!(world.apply(100, &changed()), Progress::CloseSessions);
    conntrack(&world.machine, Some(true));
    advance_conntrack_clock(&world.machine);
    world.restart_guard();
    {
        let mut device = world.machine.state();
        device.nft_apply_fault = Some(FirewallFault::Before);
        device.load_refuses = Some((Daemon::Dns, "192.0.2.20"));
        device.conntrack_cleanup_refuses = true;
    }
    clear_log(&world.machine);
    for _ in 0..310 {
        world.step();
        if step_log(&world.machine).len() >= 3 {
            break;
        }
    }
    assert_eq!(
        step_log(&world.machine),
        [
            "apply firewall",
            "restart unbound.service",
            "restart dnsmasq.service"
        ]
    );
    assert_eq!(world.machine.runs(Daemon::Dns), None);
    assert!(world
        .machine
        .runs(Daemon::Dhcp)
        .unwrap()
        .contains("192.0.2.20"));
    assert!(world.is_open());

    world.machine.state().load_refuses = None;
    // A later attempt loads the firewall and both services. Cleanup still has to succeed.
    for _ in 0..80 {
        world.step();
    }
    running(&world, &base());
    assert!(
        world.is_open(),
        "restore was committed before conntrack cleanup"
    );
    advance_conntrack_clock(&world.machine);
    let after_restore = world.machine.state().conntrack_clock.0;
    world
        .machine
        .state()
        .conntrack
        .insert((V6, 11), Some(after_restore));
    world.machine.state().conntrack_cleanup_refuses = false;
    world.restart_guard();
    world.wait();
    assert!(!world.is_open());
    assert_eq!(flows(&world.machine), [(V4, 8), (V6, 9), (V6, 11)]);
}

#[test]
fn p32_first_takeover_reverts_to_the_platform_and_dns_only_revert_skips_conntrack() {
    let mut world = World::firewall_adopted();
    let platform = world.machine.state().nft.clone();
    assert_eq!(world.apply(100, &base()), Progress::CloseSessions);
    conntrack(&world.machine, Some(true));
    advance_conntrack_clock(&world.machine);
    world.wait();
    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    assert_eq!(world.machine.state().nft, platform);
    assert_eq!(flows(&world.machine), PRE_APPLY_FLOWS);

    assert_eq!(world.apply(101, &base()), Progress::CloseSessions);
    let receipt = world
        .root()
        .join("run/panoptikon-routerd/firewall/conntrack.json");
    assert!(receipt.is_file());
    world.confirm(101).unwrap();
    assert!(!receipt.exists());
    let mut dns_only = base();
    dns_only["resources"]["dns.resolver"]["host_overrides"][0]["addresses"] = json!(["192.0.2.72"]);
    conntrack(&world.machine, Some(true));
    assert_eq!(world.apply(102, &dns_only), Progress::CloseSessions);
    clear_log(&world.machine);
    world.wait();
    assert_eq!(world.outcome(102), Some(TransactionState::Reverted));
    assert!(!world
        .machine
        .state()
        .log
        .iter()
        .any(|line| line.contains(" conntrack")));
    assert_eq!(world.machine.state().conntrack.len(), 5);
    running(&world, &base());
}

fn boot_state(world: &World) -> BootOk {
    let sealed: Value = serde_json::from_str(&world.host.peek(File::BootOk).unwrap()).unwrap();
    serde_json::from_value(sealed["record"].clone()).unwrap()
}

#[test]
fn p32_same_boot_settle_cleans_up_when_it_cannot_close_the_transaction() {
    let mut world = World::firewall_adopted();
    let boot_id = world.host.boot_id();
    let platform = world.machine.state().nft.clone();
    assert_eq!(world.apply(100, &base()), Progress::CloseSessions);
    conntrack(&world.machine, Some(true));
    advance_conntrack_clock(&world.machine);

    world
        .host
        .fail_writes(Some((File::Journal, 0, StoreFault::ReadOnly)));
    world.reload_network();
    assert_eq!(world.outcome(100), None);
    assert!(world.is_open());
    assert_eq!(
        boot_state(&world).transition,
        Some(BootTransition::Revert(Some(uuid(100))))
    );
    assert_eq!(world.machine.state().nft, platform);
    assert_eq!(flows(&world.machine), PRE_APPLY_FLOWS);

    world.host.fail_writes(None);
    world.reload_network();
    world.step();
    assert_eq!(world.host.boot_id(), boot_id);
    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    assert!(!world.is_open());
    assert!(!boot_state(&world).verify);
    assert_eq!(flows(&world.machine), PRE_APPLY_FLOWS);
}

#[test]
fn p32_settle_keeps_the_open_transaction_if_boot_selection_cannot_be_saved() {
    let mut world = World::firewall_adopted();
    let platform = world.machine.state().nft.clone();
    assert_eq!(world.apply(100, &base()), Progress::CloseSessions);
    conntrack(&world.machine, Some(true));
    advance_conntrack_clock(&world.machine);
    assert!(!boot_state(&world).verify);
    world
        .host
        // Let settle clear the old selection before refusing the replacement.
        .fail_writes(Some((File::BootOk, 1, StoreFault::ReadOnly)));

    let settled = settle(Box::new(world.host.start_process()), true);
    assert_eq!(
        settled.state,
        SafeState::Recovery(RecoveryReason::Store(StoreFault::ReadOnly))
    );
    assert!(world.is_open());
    assert_eq!(world.outcome(100), None);

    world.host.fail_writes(None);
    world.reload_network();
    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    assert_eq!(world.machine.state().nft, platform);
    assert_eq!(flows(&world.machine), PRE_APPLY_FLOWS);
}

#[test]
fn p32_same_boot_settle_preserves_cleanup_for_the_guard_retry() {
    let mut world = World::firewall_adopted();
    let boot_id = world.host.boot_id();
    let platform = world.machine.state().nft.clone();
    assert_eq!(world.apply(100, &base()), Progress::CloseSessions);
    conntrack(&world.machine, Some(true));
    advance_conntrack_clock(&world.machine);
    world.machine.state().conntrack_cleanup_refuses = true;

    world.reload_network();
    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    assert!(!world.is_open());
    assert_eq!(world.machine.state().nft, platform);
    let first = boot_state(&world);
    assert!(first.verify);
    assert_eq!(
        first.transition,
        Some(BootTransition::Revert(Some(uuid(100))))
    );
    assert!(!first.taken.is_empty());
    assert_eq!(world.machine.state().conntrack.len(), 5);

    // A new settle has no pending tx.json to recover its identity and takeover baseline from.
    world.reload_network();
    assert_eq!(world.host.boot_id(), boot_id);
    assert_eq!(boot_state(&world), first);
    assert_eq!(world.machine.state().nft, platform);

    world.machine.state().conntrack_cleanup_refuses = false;
    world.step();
    let verified = boot_state(&world);
    assert!(!verified.verify);
    assert_eq!(verified.transition, None);
    assert_eq!(flows(&world.machine), PRE_APPLY_FLOWS);
}

#[test]
fn nft_checks_the_golden_artifact_and_reads_it_back() {
    let expected = artifact(&base());
    let golden = include_str!("../fixtures/nft-write.json");
    assert_eq!(ruleset(expected.batch()), ruleset(golden));
    let required = std::env::var_os("PANOPTIKON_REQUIRE_CHECKERS").is_some_and(|v| v == "1");
    if !HostProbe::default().installed(Tool::Nft) {
        assert!(!required, "nft is not installed");
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let batch = directory.path().join("compiled.nft.json");
    fs::write(&batch, golden).unwrap();
    let checker = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/check-routerd-nft.sh");
    let out = Command::new("bash")
        .arg(checker)
        .arg(batch)
        .output()
        .unwrap();
    if out.status.code() == Some(77) && !required {
        eprintln!("{}", String::from_utf8_lossy(&out.stderr));
        return;
    }
    assert!(
        out.status.success(),
        "{:?}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let readback = std::str::from_utf8(&out.stdout).unwrap();
    assert!(
        firewall_policy().check_ruleset(readback).is_empty(),
        "{readback}"
    );
    assert!(expected.matches(readback, &firewall_policy()), "{readback}");
}
