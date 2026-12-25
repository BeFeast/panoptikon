//! Documents that would cut the management path, and ones that only look like it.

use routerd_engine::{LocalPolicy, ManagementPath};
use routerd_protocol::common::{IfName, NonEmpty, Port, Prefix};
use routerd_protocol::ErrorCode;
use serde_json::{json, Value};

use crate::support::*;

fn path(interface: &str, address: Option<&str>, ports: &[u16], peer: &str) -> ManagementPath {
    ManagementPath {
        interface: IfName::new(interface).unwrap(),
        address: address.map(|a| Prefix::new(a).unwrap()),
        ports: ports.iter().map(|p| Port::new(*p).unwrap()).collect(),
        peers: NonEmpty::new(vec![Prefix::new(peer).unwrap()]).unwrap(),
    }
}

fn violations(policy: &LocalPolicy, edit: impl FnOnce(&mut Value)) -> Vec<String> {
    let mut doc = linux_json();
    edit(&mut doc["resources"]);
    policy
        .check(&document(&doc).resources)
        .into_iter()
        .map(|e| {
            assert_eq!(e.code, ErrorCode::LocalPolicyViolation);
            e.path().unwrap().to_owned()
        })
        .collect()
}

/// Rule in front of the others of the fixture.
fn first_rule(r: &mut Value, matches: Value, action: &str) {
    let rules = r["firewall.filter"]["rules"].as_array_mut().unwrap();
    let rule = json!({"id": uuid(0xf00 + rules.len() as u64), "match": matches, "action": action});
    rules.insert(0, rule);
}

fn add_route(r: &mut Value, destination: &str, interface: &str) {
    r["routes"]["items"]
        .as_array_mut()
        .unwrap()
        .push(json!({"destination": destination, "interface": interface}));
}

#[test]
fn a_document_cannot_take_the_management_path_away() {
    type Edit = fn(&mut Value);
    let cases: [(&str, Edit, &str); 15] = [
        (
            "removed",
            |r| {
                r["interfaces"]["items"].as_array_mut().unwrap().remove(1);
            },
            "interfaces",
        ),
        (
            "renamed",
            |r| r["interfaces"]["items"][1]["name"] = json!("eth9"),
            "interfaces",
        ),
        (
            "disabled",
            |r| r["interfaces"]["items"][1]["enabled"] = json!(false),
            "interfaces/items/1/enabled",
        ),
        (
            "other address",
            |r| r["interfaces"]["items"][1]["addresses"] = json!(["192.0.2.2/24"]),
            "interfaces",
        ),
        (
            "other prefix length",
            |r| r["interfaces"]["items"][1]["addresses"] = json!(["192.0.2.1/25"]),
            "interfaces",
        ),
        (
            "half of the peers routed away",
            |r| add_route(r, "192.0.2.128/25", "ppp0"),
            "routes/items/2",
        ),
        (
            "same prefix routed away",
            |r| add_route(r, "192.0.2.0/24", "ppp0"),
            "routes/items/2",
        ),
        (
            "peers on another interface",
            |r| r["interfaces"]["items"][2]["addresses"] = json!(["192.0.2.129/25"]),
            "interfaces/items/2/addresses",
        ),
        (
            "SSH dropped",
            |r| {
                first_rule(
                    r,
                    json!({"to_zone": "self", "protocol": "tcp", "destination_ports": [22]}),
                    "drop",
                )
            },
            "firewall.filter/rules/0",
        ),
        (
            "zone rejected",
            |r| first_rule(r, json!({"from_zone": "lan"}), "reject"),
            "firewall.filter/rules/0",
        ),
        (
            "one peer dropped",
            |r| first_rule(r, json!({"source": ["192.0.2.7/32"]}), "drop"),
            "firewall.filter/rules/0",
        ),
        (
            "device address dropped",
            |r| first_rule(r, json!({"destination": ["192.0.2.1/32"]}), "drop"),
            "firewall.filter/rules/0",
        ),
        (
            "accept that covers only one port",
            |r| {
                first_rule(r, json!({"from_zone": "lan", "to_zone": "self"}), "drop");
                first_rule(
                    r,
                    json!({"from_zone": "lan", "to_zone": "self", "protocol": "tcp",
                        "destination_ports": [22]}),
                    "accept",
                );
            },
            "firewall.filter/rules/1",
        ),
        (
            "HTTPS redirected",
            |r| r["firewall.nat"]["port_forwards"][0]["from_zone"] = json!("lan"),
            "firewall.nat/port_forwards/0",
        ),
        (
            "HTTPS redirected, zone unknown",
            |r| r["interfaces"] = json!({"managed": false}),
            "firewall.nat/port_forwards/0",
        ),
    ];
    for (name, edit, path) in cases {
        let expected = format!("/resources/{path}");
        assert_eq!(violations(&lan_policy(), edit), [expected], "{name}");
    }
}

#[test]
fn harmless_documents_pass() {
    type Edit = fn(&mut Value);
    let cases: [(&str, Edit); 8] = [
        ("unchanged", |_| {}),
        ("default drop repeated", |r| {
            first_rule(r, json!({}), "drop")
        }),
        ("another zone", |r| {
            first_rule(r, json!({"from_zone": "guest", "to_zone": "self"}), "drop")
        }),
        ("another port", |r| {
            first_rule(
                r,
                json!({"to_zone": "self", "protocol": "tcp", "destination_ports": [23]}),
                "drop",
            )
        }),
        ("UDP", |r| {
            first_rule(r, json!({"to_zone": "self", "protocol": "udp"}), "drop")
        }),
        ("forwarded traffic", |r| {
            first_rule(r, json!({"from_zone": "lan", "to_zone": "wan"}), "drop")
        }),
        ("accepted before the drop", |r| {
            first_rule(r, json!({"from_zone": "lan", "to_zone": "self"}), "drop");
            first_rule(
                r,
                json!({"from_zone": "lan", "protocol": "tcp", "destination_ports": [443, 22]}),
                "accept",
            );
        }),
        ("default route", |r| add_route(r, "0.0.0.0/1", "ppp0")),
    ];
    for (name, edit) in cases {
        let none: [String; 0] = [];
        assert_eq!(violations(&lan_policy(), edit), none, "{name}");
    }
}

#[test]
fn a_disabled_parent_takes_its_vlan_down() {
    let policy = LocalPolicy {
        management: vec![path(
            "eth1.20",
            Some("198.51.100.1/24"),
            &[22],
            "198.51.100.0/24",
        )],
    };
    assert_eq!(
        violations(&policy, |r| {
            // Rule 2 of the fixture rejects part of this zone. It is not the subject.
            r["firewall.filter"] = json!({"managed": false});
            r["interfaces"]["items"][1]["enabled"] = json!(false);
        }),
        ["/resources/interfaces/items/1/enabled"]
    );
}

/// The way to a remote Core over PPPoE, with an address the provider assigns.
#[test]
fn the_route_to_core_is_kept() {
    let policy = LocalPolicy {
        management: vec![path("ppp0", None, &[], "203.0.114.10/32")],
    };
    let none: [String; 0] = [];
    assert_eq!(violations(&policy, |_| {}), none);
    let no_default = |r: &mut Value| {
        r["routes"]["items"].as_array_mut().unwrap().remove(1);
    };
    assert_eq!(violations(&policy, no_default), ["/resources/routes"]);
    assert_eq!(
        violations(&policy, |r| add_route(r, "203.0.114.0/24", "eth1")),
        ["/resources/routes/items/2"]
    );
    assert_eq!(
        violations(&policy, |r| r["wan.pppoe"]["interface"] = json!("ppp1")),
        ["/resources/interfaces"]
    );
    // Without the sections the platform decides, and nothing can be said.
    assert_eq!(
        violations(&policy, |r| {
            r["wan.pppoe"] = json!({"managed": false});
            r["routes"] = json!({"managed": false});
        }),
        none
    );
}
