//! P-15 and P-18 on the write path: a document that fails a check never reaches the guard.
//!
//! Input that breaks the schema gets no generation at all. That is tested with the
//! contract and in the engine tests.

use routerd_engine::host::{File, Target};
use routerd_protocol::common::{IfName, ResourceKind, Sha256};
use routerd_protocol::transaction::TransactionState;
use routerd_protocol::ErrorCode;
use serde_json::{json, Value};

use crate::support::*;

type Edit = fn(&mut Value);

/// Stage the document and try to apply it. Returns the error of the transaction.
fn refused(world: &mut World, id: u64, doc: &Value) -> (ErrorCode, String) {
    let before = world.live.lock().running().clone();
    let transaction = world.try_stage(id, doc).unwrap();
    assert_eq!(transaction.state, TransactionState::Failed, "{doc}");

    let mut valid = transaction.clone();
    valid.plan_digest = Some(Sha256::new("0".repeat(64)).unwrap());
    let request = world.apply_request(&valid);
    let after = world.try_apply(&core(1), &request).unwrap();
    assert_eq!(after.state, TransactionState::Failed);
    world.tick(secs(1));
    assert_eq!(world.host.peek(File::Tx), None, "armed: {doc}");
    assert_eq!(*world.live.lock().running(), before, "changed: {doc}");
    assert_eq!(world.lkg(), 1);

    let error = transaction.error.unwrap();
    let path = error.path().unwrap_or_default();
    let path = path.trim_start_matches("/desired/state/resources/");
    (error.code.clone(), path.to_owned())
}

fn assert_refused(cases: &[(Edit, ErrorCode, &str)]) {
    let mut world = World::new(Target::Linux);
    for ((edit, code, path), id) in cases.iter().zip(100..) {
        let mut doc = base_doc(Target::Linux);
        edit(&mut doc["resources"]);
        let expected = (code.clone(), (*path).to_owned());
        assert_eq!(refused(&mut world, id, &doc), expected);
    }
}

/// Every place where a document can name an interface.
#[test]
fn p15_an_unknown_interface_is_refused_before_arming() {
    use ErrorCode::{AdapterCheckFailed, SchemaInvalid};
    // Without a complete list in the document only the device can tell.
    fn elsewhere(r: &mut Value) {
        r["interfaces"] = json!({"managed": false});
        // Without a zone for the LAN, its port forward could be for management.
        r["firewall.nat"] = json!({"managed": false});
    }
    assert_refused(&[
        (
            |r| r["interfaces"]["items"][0]["name"] = json!("typo0"),
            SchemaInvalid,
            "wan.pppoe/parent",
        ),
        (
            |r| {
                let port = json!({"name": "typo0", "zone": "x", "addresses": [], "enabled": true});
                r["interfaces"]["items"].as_array_mut().unwrap().push(port);
            },
            AdapterCheckFailed,
            "interfaces/items/3/name",
        ),
        (
            |r| r["interfaces"]["items"][2]["parent"] = json!("typo0"),
            SchemaInvalid,
            "interfaces/items/2/parent",
        ),
        (
            |r| r["routes"]["items"][1]["interface"] = json!("typo0"),
            SchemaInvalid,
            "routes/items/1/interface",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["interface"] = json!("typo0"),
            SchemaInvalid,
            "dhcp.v4/scopes/0/interface",
        ),
        (
            |r| r["dns.resolver"]["listen"] = json!(["typo0"]),
            SchemaInvalid,
            "dns.resolver/listen/0",
        ),
        (
            |r| {
                elsewhere(r);
                r["routes"]["items"][1]["interface"] = json!("typo0");
            },
            AdapterCheckFailed,
            "routes/items/1/interface",
        ),
        (
            |r| {
                elsewhere(r);
                r["wan.pppoe"]["parent"] = json!("typo0");
            },
            AdapterCheckFailed,
            "wan.pppoe/parent",
        ),
        (
            |r| {
                elsewhere(r);
                r["dhcp.v4"]["scopes"][0]["interface"] = json!("typo0");
            },
            AdapterCheckFailed,
            "dhcp.v4/scopes/0/interface",
        ),
        (
            |r| {
                elsewhere(r);
                r["dns.resolver"]["listen"] = json!(["typo0"]);
            },
            AdapterCheckFailed,
            "dns.resolver/listen/0",
        ),
    ]);
}

/// The names stay and the ports behind them change, before the stage or after it.
#[test]
fn p15_swapped_wan_and_lan_are_refused_before_arming() {
    let (eth0, eth1) = (IfName::new("eth0").unwrap(), IfName::new("eth1").unwrap());
    let doc = candidate(Target::Linux, 1);
    let violation = ErrorCode::LocalPolicyViolation;

    let mut world = World::new(Target::Linux);
    world.live.lock().swap_ports(&eth0, &eth1);
    let expected = (violation.clone(), "interfaces".to_owned());
    assert_eq!(refused(&mut world, 100, &doc), expected);

    let mut world = World::new(Target::Linux);
    let transaction = world.stage(100, &doc);
    world.live.lock().swap_ports(&eth0, &eth1);
    let request = world.apply_request(&transaction);
    let error = world.try_apply(&core(1), &request).unwrap_err();
    assert_eq!(error.code, violation);
    world.tick(secs(1));
    assert_eq!(world.host.peek(File::Tx), None);
    assert!(world.runs(&base_doc(Target::Linux)));
}

/// The configuration of the LAN on the WAN port and the other way round.
#[test]
fn p15_a_document_that_swaps_wan_and_lan_is_refused() {
    assert_refused(&[(
        |r| {
            r["interfaces"]["items"][0]["name"] = json!("eth1");
            r["interfaces"]["items"][1]["name"] = json!("eth0");
        },
        ErrorCode::LocalPolicyViolation,
        "interfaces",
    )]);
}

#[test]
fn p18_invalid_input_of_every_resource_is_refused() {
    use ErrorCode::{SchemaInvalid, SecretMissing};
    assert_refused(&[
        (
            |r| r["interfaces"]["items"][2]["mtu"] = json!(9000),
            SchemaInvalid,
            "interfaces/items/2/mtu",
        ),
        (
            |r| r["routes"]["items"][0]["via"] = json!("203.0.113.1"),
            SchemaInvalid,
            "routes/items/0/via",
        ),
        (
            |r| r["wan.pppoe"]["password"]["secret_ref"] = json!("empty-slot"),
            SecretMissing,
            "wan.pppoe/password/secret_ref",
        ),
        (
            |r| r["firewall.filter"]["rules"][1]["match"]["protocol"] = json!("icmp"),
            SchemaInvalid,
            "firewall.filter/rules/1/match/destination_ports",
        ),
        (
            |r| r["firewall.nat"]["masquerade_zones"] = json!(["typo"]),
            SchemaInvalid,
            "firewall.nat/masquerade_zones/0",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["range_end"] = json!("198.51.100.9"),
            SchemaInvalid,
            "dhcp.v4/scopes/0/range_start",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["dns_servers"] = json!(["2001:db8::1"]),
            SchemaInvalid,
            "dhcp.v4/scopes/0/dns_servers/0",
        ),
        (
            |r| {
                let first = r["dns.resolver"]["host_overrides"][0].clone();
                let all = r["dns.resolver"]["host_overrides"].as_array_mut();
                all.unwrap().push(first);
            },
            SchemaInvalid,
            "dns.resolver/host_overrides/1/name",
        ),
    ]);
}

/// A checker that says no and a checker that is not there are the same: no.
#[test]
fn p18_a_missing_checker_is_refused() {
    let changes: [(ResourceKind, Edit); 7] = [
        (ResourceKind::Interfaces, |r| {
            r["interfaces"]["items"][2]["mtu"] = json!(1400)
        }),
        (ResourceKind::Routes, |r| {
            r["routes"]["items"][0]["metric"] = json!(50)
        }),
        (ResourceKind::WanPppoe, |r| {
            r["wan.pppoe"]["mtu"] = json!(1480)
        }),
        (ResourceKind::FirewallFilter, |r| {
            r["firewall.filter"]["rules"][2]["log"] = json!(false)
        }),
        (ResourceKind::FirewallNat, |r| {
            r["firewall.nat"]["port_forwards"][0]["target_port"] = json!(9000)
        }),
        (ResourceKind::DhcpV4, |r| {
            r["dhcp.v4"]["scopes"][0]["lease_seconds"] = json!(7200)
        }),
        (ResourceKind::DnsResolver, |r| {
            r["dns.resolver"]["dnssec"] = json!(false)
        }),
    ];
    let mut world = World::new(Target::Linux);
    for ((kind, edit), id) in changes.into_iter().zip((100..).step_by(2)) {
        let mut doc = base_doc(Target::Linux);
        edit(&mut doc["resources"]);
        let expected = (ErrorCode::AdapterCheckFailed, kind.as_str().to_owned());

        world.live.lock().faults_mut().checker_missing = Some(kind);
        assert_eq!(refused(&mut world, id, &doc), expected);
        world.live.lock().faults_mut().checker_missing = None;

        world.live.lock().faults_mut().validate = Some(kind);
        assert_eq!(refused(&mut world, id + 1, &doc), expected);
        world.live.lock().faults_mut().validate = None;
    }

    // Only what changes needs its checker, and it still needs it at the apply.
    world.live.lock().faults_mut().checker_missing = Some(ResourceKind::Routes);
    let transaction = world.stage(200, &candidate(Target::Linux, 1));
    world.live.lock().faults_mut().checker_missing = Some(ResourceKind::DhcpV4);
    let request = world.apply_request(&transaction);
    let error = world.try_apply(&core(1), &request).unwrap_err();
    assert_eq!(error.code, ErrorCode::AdapterCheckFailed);
    assert_eq!(world.host.peek(File::Tx), None);
}
