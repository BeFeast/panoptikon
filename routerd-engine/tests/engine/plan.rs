use std::collections::BTreeSet;

use routerd_engine::canonical::digest;
use routerd_engine::diff::ResourcePlan;
use routerd_engine::engine::{signed_text, PlanContent};
use routerd_engine::keys::plan_message;
use routerd_engine::{Adapter, Context, Link, LocalPolicy, Probe, Profile, RouterdEngine};
use routerd_protocol::capabilities::Disruption;
use routerd_protocol::common::{ResourceKind, Text};
use routerd_protocol::desired_state::{DesiredState, Resources};
use routerd_protocol::transaction::{
    ConfigPlan, DeviceSignature, ExternalEffect, PlanReport, RiskClass,
};
use routerd_protocol::{ErrorCode, ProtocolError};
use serde_json::{json, Value};

use crate::support::*;

fn edited(edit: impl FnOnce(&mut Value)) -> Value {
    let mut doc = linux_json();
    edit(&mut doc["resources"]);
    doc
}

#[test]
fn an_unchanged_document_has_nothing_to_do() {
    let mut engine = linux();
    let report = plan(&mut engine, &linux_json());
    assert!(report.valid && report.no_change, "{:?}", codes(&report));
    assert!(report.affected.is_empty());
    assert!(!report.management_touched);
    // It has been compared, which `None` would not say.
    assert_eq!(report.state_diff, Some(Text::new("").unwrap()));
}

/// The resource, the field, the risk and the effects are the same for both.
#[test]
fn another_value_in_the_same_field_is_another_plan() {
    type Edit = fn(&mut Value, &str);
    let cases: [(Edit, [&str; 2], &str); 4] = [
        (
            |r, value| r["firewall.filter"]["rules"][0]["action"] = json!(value),
            ["drop", "reject"],
            "~ firewall.filter.rules[00000000-0000-4000-8000-000000000001].action: \"accept\" -> ",
        ),
        (
            |r, value| r["firewall.nat"]["port_forwards"][0]["target"] = json!(value),
            ["192.0.2.30", "192.0.2.31"],
            "~ firewall.nat.port_forwards[8d6a3f0c-1c1d-4c55-8a5b-7e0f1a2b3c4d].target: \
             \"192.0.2.20\" -> ",
        ),
        (
            |r, value| r["dns.resolver"]["upstreams"][1]["address"] = json!(value),
            ["203.0.113.54", "203.0.113.55"],
            "+ dns.resolver.upstreams[NEW]: added as 2 of 2",
        ),
        (
            |r, value| r["wan.pppoe"]["service_name"] = json!(value),
            ["isp_2", "isp_3"],
            "~ wan.pppoe.service_name: \"isp_1\" -> ",
        ),
    ];
    for (edit, values, line) in cases {
        let [wanted, other] = values.map(|value| {
            let report = plan(&mut linux(), &edited(|r| edit(r, value)));
            assert!(report.valid, "{value}: {:?}", codes(&report));
            let text = report.state_diff.clone().unwrap();
            let expected = if line.contains("NEW") {
                line.replace("NEW", value)
            } else {
                format!("{line}\"{value}\"")
            };
            assert!(text.as_str().lines().any(|l| l == expected), "{text:?}");
            report
        });
        assert_eq!(wanted.affected, other.affected);
        assert_eq!(wanted.risk, other.risk);
        assert_eq!(wanted.external_effects, other.external_effects);
        assert_ne!(wanted.state_diff, other.state_diff);
        assert_ne!(wanted.plan_digest, other.plan_digest);
    }
}

/// Every resource that a plan names has a line, and there is no line for another one.
#[test]
fn the_values_are_those_of_the_affected_resources() {
    // Without the interfaces the rest is not valid.
    for name in [
        "routes",
        "firewall.filter",
        "firewall.nat",
        "dhcp.v4",
        "dns.resolver",
    ] {
        let report = plan(
            &mut linux(),
            &edited(|r| r[name] = json!({"managed": false})),
        );
        assert!(report.valid, "{name}: {:?}", codes(&report));
        let text = report.state_diff.unwrap();
        let first = format!("- {name}: handed back to the platform");
        assert_eq!(text.as_str().lines().next(), Some(first.as_str()));
        let own = format!("- {name}");
        assert!(text.as_str().lines().all(|line| line.starts_with(&own)));
        let affected: Vec<_> = report
            .affected
            .iter()
            .map(|a| a.resource.as_str())
            .collect();
        assert_eq!(affected, [name]);
    }
}

/// A plan compares with what the device runs and not with what it should run.
#[test]
fn a_drift_that_a_change_would_undo_is_shown() {
    let mut engine = linux();
    let drifted = edited(|r| r["dns.resolver"]["dnssec"] = json!(false));
    let resources = document(&drifted).resources;
    engine.adapter_mut().apply(&resources).unwrap();
    let report = plan(&mut engine, &linux_json());
    assert!(!report.no_change);
    let expected = "~ dns.resolver.dnssec: false -> true";
    assert_eq!(report.state_diff.unwrap().as_str(), expected);
}

/// The device does not leave out a part in silence.
#[test]
fn a_change_that_is_too_long_to_describe_has_no_values() {
    let hosts = |count: usize| {
        edited(|r| {
            let hosts = (0..count).map(
                |n| json!({"name": format!("host-{n}.example.test"), "addresses": ["192.0.2.30"]}),
            );
            r["dns.resolver"]["host_overrides"] = hosts.collect();
        })
    };
    let report = plan(&mut linux(), &hosts(1000));
    let encoded = serde_json::to_string(&report).unwrap().len();
    assert!(
        report.state_diff.is_some() && encoded < 270_000,
        "{encoded}"
    );
    let report = plan(&mut linux(), &hosts(3000));
    assert!(report.valid && report.state_diff.is_none());
    // The transaction has the same digest, so it can be applied and signed with a warning.
    let mut engine = linux();
    let staged = stage(&mut engine, 100, &hosts(3000)).unwrap();
    assert_eq!(
        staged.transaction.unwrap().plan_digest,
        Some(report.plan_digest)
    );
}

/// Risk, management and effects follow from the changed fields.
#[test]
fn a_plan_names_what_a_change_does() {
    let mut engine = linux();
    type Edit = fn(&mut Value);
    let cases: [(&str, Edit, &str, RiskClass, bool, bool); 9] = [
        (
            "host override",
            |r| r["dns.resolver"]["host_overrides"] = json!([]),
            "dns.resolver",
            RiskClass::Low,
            false,
            false,
        ),
        (
            "reservation",
            |r| r["dhcp.v4"]["scopes"][0]["reservations"] = json!([]),
            "dhcp.v4",
            RiskClass::Low,
            false,
            true,
        ),
        (
            "lease time",
            |r| r["dhcp.v4"]["scopes"][0]["lease_seconds"] = json!(600),
            "dhcp.v4",
            RiskClass::High,
            false,
            true,
        ),
        (
            "upstream",
            |r| r["dns.resolver"]["upstreams"] = json!([{"address": "203.0.113.54"}]),
            "dns.resolver",
            RiskClass::High,
            false,
            false,
        ),
        (
            "port forward",
            |r| r["firewall.nat"]["port_forwards"] = json!([]),
            "firewall.nat",
            RiskClass::High,
            false,
            true,
        ),
        (
            "forward rule",
            |r| r["firewall.filter"]["rules"][0]["log"] = json!(true),
            "firewall.filter",
            RiskClass::High,
            false,
            true,
        ),
        (
            "rule for all traffic to the device",
            |r| r["firewall.filter"]["rules"][3]["log"] = json!(true),
            "firewall.filter",
            RiskClass::High,
            true,
            true,
        ),
        (
            "management MTU",
            |r| r["interfaces"]["items"][1]["mtu"] = json!(1400),
            "interfaces",
            RiskClass::High,
            true,
            true,
        ),
        (
            "firewall handed back",
            |r| r["firewall.filter"] = json!({"managed": false}),
            "firewall.filter",
            RiskClass::High,
            true,
            true,
        ),
    ];
    for (name, edit, resource, risk, touched, effects) in cases {
        let report = plan(&mut engine, &edited(edit));
        assert!(report.valid, "{name}: {:?}", codes(&report));
        assert!(!report.no_change, "{name}");
        let affected: Vec<_> = report
            .affected
            .iter()
            .map(|a| a.resource.as_str())
            .collect();
        assert_eq!(affected, [resource], "{name}");
        assert_eq!(report.risk, risk, "{name}");
        assert_eq!(report.management_touched, touched, "{name}");
        assert_eq!(!report.external_effects.is_empty(), effects, "{name}");
    }
}

#[test]
fn the_dhcp_effect_names_the_longest_lease() {
    let mut engine = linux();
    let report = plan(
        &mut engine,
        &edited(|r| r["dhcp.v4"]["scopes"][0]["lease_seconds"] = json!(600)),
    );
    assert!(report.external_effects[0].summary.contains("3600 s"));
}

#[test]
fn without_a_management_path_every_network_change_counts() {
    let base = document(&linux_json());
    let mut device = device(Profile::Linux);
    device.apply(&base.resources).unwrap();
    let config = config(LocalPolicy::default(), confirmed(&base));
    let mut engine = Engine::new(device, config).unwrap();
    let nat = edited(|r| r["firewall.nat"]["port_forwards"] = json!([]));
    assert!(plan(&mut engine, &nat).management_touched);
    assert!(!plan(&mut engine, &variant(1)).management_touched);
}

#[test]
fn the_digest_covers_revision_document_and_capabilities() {
    let mut engine = linux();
    let first = plan(&mut engine, &variant(1));
    assert_eq!(first, plan(&mut linux(), &variant(1)));
    let other_document = plan(&mut engine, &variant(2));

    stage(&mut engine, 100, &variant(1)).unwrap();
    let other_revision = plan(&mut engine, &variant(1));

    let mut engine = linux();
    engine.adapter_mut().probe_mut().backend.kernel = "other".to_owned();
    let other_capabilities = plan(&mut engine, &variant(1));
    assert_ne!(
        first.capability_digest,
        other_capabilities.capability_digest
    );

    let digests: std::collections::BTreeSet<_> =
        [first, other_document, other_revision, other_capabilities]
            .into_iter()
            .map(|report| report.plan_digest)
            .collect();
    assert_eq!(digests.len(), 4);
}

/// An operator decides by these, so another one of them is another plan.
#[test]
fn the_digest_covers_everything_that_a_plan_says_about_the_change() {
    let doc = variant(1);
    let report = plan(&mut linux(), &doc);
    let document_digest = digest(&document(&doc)).unwrap();
    let of = |report: &PlanReport| {
        let content = PlanContent::of(report, &document_digest);
        content.digest().unwrap()
    };
    assert_eq!(of(&report), report.plan_digest);
    type Edit = fn(&mut PlanReport);
    let edits: [Edit; 10] = [
        |r| r.affected.clear(),
        |r| r.affected[0].summary = None,
        |r| r.affected[0].disruption = Disruption::Link,
        |r| r.risk = RiskClass::High,
        |r| r.management_touched = true,
        |r| {
            r.external_effects.push(ExternalEffect {
                resource: r.affected[0].resource.clone(),
                summary: "x".to_owned(),
            })
        },
        |r| r.state_diff = Some(Text::new("x").unwrap()),
        |r| r.state_diff = Some(Text::new("").unwrap()),
        |r| r.state_diff = None,
        |r| r.base.head_generation = generation(9),
    ];
    let mut digests = std::collections::BTreeSet::from([report.plan_digest.clone()]);
    for edit in edits {
        let mut other = report.clone();
        edit(&mut other);
        digests.insert(of(&other));
    }
    assert_eq!(digests.len(), 11);
}

#[test]
fn a_transaction_has_the_digest_of_its_plan() {
    let mut engine = linux();
    let report = plan(&mut engine, &variant(1));
    let staged = stage(&mut engine, 100, &variant(1)).unwrap();
    // The number moves with the stage. The plan it was validated with does not.
    assert_eq!(
        staged.transaction.unwrap().plan_digest,
        Some(report.plan_digest)
    );
}

#[test]
fn the_signature_covers_the_report() {
    let doc = document(&linux_json());
    let mut device = device(Profile::Linux);
    device.apply(&doc.resources).unwrap();
    let mut config = config(lan_policy(), confirmed(&doc));
    config.signer = Box::new(approver("the device"));
    let mut engine = Engine::new(device, config).unwrap();
    let first = plan(&mut engine, &variant(1));
    let second = plan(&mut engine, &variant(2));
    let key = approver("the device").public().clone();
    let fits = |report: &PlanReport, signature: &DeviceSignature| {
        let message = plan_message(&signed_text(report).unwrap());
        signature.key_id == *key.key_id() && key.verify(&message, &signature.signature).is_ok()
    };
    assert!(fits(&first, &first.device_signature) && fits(&second, &second.device_signature));
    assert!(!fits(&first, &second.device_signature));
    assert!(!signed_text(&first).unwrap().contains("device_signature"));
    let mut harmless = first.clone();
    harmless.affected.clear();
    assert!(!fits(&harmless, &first.device_signature));
}

#[test]
fn cross_resource_mistakes_are_found() {
    let mut engine = linux();
    type Edit = fn(&mut Value);
    let cases: [(Edit, &str); 17] = [
        (
            |r| r["interfaces"]["items"][2]["parent"] = json!("eth7"),
            "interfaces/items/2/parent",
        ),
        (
            |r| r["interfaces"]["items"][2]["mtu"] = json!(9000),
            "interfaces/items/2/mtu",
        ),
        (
            |r| {
                r["interfaces"]["items"][2]["addresses"] =
                    json!(["203.0.113.1/24", "203.0.113.9/28"])
            },
            "interfaces/items/2/addresses",
        ),
        (
            |r| r["interfaces"]["items"][2]["name"] = json!("eth0"),
            "interfaces/items/2/name",
        ),
        (
            |r| r["interfaces"]["items"][2]["zone"] = json!("self"),
            "interfaces/items/2/zone",
        ),
        (
            |r| r["routes"]["items"][0]["via"] = json!("203.0.113.1"),
            "routes/items/0/via",
        ),
        (
            |r| r["routes"]["items"][0]["via"] = json!("2001:db8::2"),
            "routes/items/0/via",
        ),
        (
            |r| r["routes"]["items"][1]["interface"] = json!("typo0"),
            "routes/items/1/interface",
        ),
        (
            |r| r["wan.pppoe"]["parent"] = json!("typo0"),
            "wan.pppoe/parent",
        ),
        (
            |r| r["firewall.filter"]["rules"][0]["match"]["from_zone"] = json!("typo"),
            "firewall.filter/rules/0/match/from_zone",
        ),
        (
            |r| {
                r["firewall.filter"]["rules"][1]["match"]["protocol"] = json!("icmp");
            },
            "firewall.filter/rules/1/match/destination_ports",
        ),
        (
            |r| r["firewall.nat"]["masquerade_zones"] = json!(["typo"]),
            "firewall.nat/masquerade_zones/0",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["range_end"] = json!("192.0.2.50"),
            "dhcp.v4/scopes/0/range_end",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["gateway"] = json!("198.51.100.1"),
            "dhcp.v4/scopes/0/gateway",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["dns_servers"] = json!(["192.0.2.1", "2001:db8::1"]),
            "dhcp.v4/scopes/0/dns_servers/1",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["reservations"][1]["ip"] = json!("192.0.2.20"),
            "dhcp.v4/scopes/0/reservations/1",
        ),
        (
            |r| r["dns.resolver"]["listen"] = json!(["typo0"]),
            "dns.resolver/listen/0",
        ),
    ];
    for (edit, path) in cases {
        let report = plan(&mut engine, &edited(edit));
        let expected = (ErrorCode::SchemaInvalid, format!("/resources/{path}"));
        assert!(!report.valid, "{path}");
        assert_eq!(report.state_diff, None, "{path}");
        assert_eq!(report.risk, RiskClass::High, "{path}");
        assert!(
            codes(&report).contains(&expected),
            "{path}: {:?}",
            codes(&report)
        );
    }
}

/// An adapter that calls every change harmless.
struct Careless(routerd_engine::SimulatorAdapter);

impl Adapter for Careless {
    fn probe(&self) -> Probe {
        self.0.probe()
    }
    fn observe(&self) -> Result<Resources, ProtocolError> {
        self.0.observe()
    }
    fn links(&self) -> Result<Vec<Link>, ProtocolError> {
        self.0.links()
    }
    fn checkers(&self) -> BTreeSet<ResourceKind> {
        self.0.checkers()
    }
    fn validate(&self, _: Context<'_>, _: &DesiredState) -> Vec<ProtocolError> {
        Vec::new()
    }
    fn plan(
        &self,
        _: Context<'_>,
        _: &Resources,
        _: &Resources,
    ) -> Result<ResourcePlan, ProtocolError> {
        Ok(ResourcePlan {
            affected: Vec::new(),
            risk: RiskClass::Low,
            management_touched: false,
            external_effects: Vec::new(),
        })
    }
}

#[test]
fn an_adapter_cannot_play_a_change_down() {
    let base = document(&linux_json());
    let mut device = device(Profile::Linux);
    device.apply(&base.resources).unwrap();
    let mut engine =
        RouterdEngine::new(Careless(device), config(lan_policy(), confirmed(&base))).unwrap();
    let mut check = |doc: &Value| {
        let params = ConfigPlan {
            expected: engine.revision(),
            desired: source(&document(doc)),
        };
        engine.plan(&core(1), &params, START).unwrap()
    };

    let report = check(&edited(|r| {
        r["interfaces"]["items"][1]["mtu"] = json!(1400);
    }));
    assert!(report.valid);
    assert_eq!(report.risk, RiskClass::High);
    assert!(report.management_touched);
    assert_eq!(report.affected[0].disruption, Disruption::Link);

    let report = check(&edited(|r| {
        r["interfaces"]["items"][1]["enabled"] = json!(false);
    }));
    assert!(!report.valid);
    assert_eq!(report.diagnostics[0].code, ErrorCode::LocalPolicyViolation);
}
