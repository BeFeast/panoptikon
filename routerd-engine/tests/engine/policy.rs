//! Documents that would cut the management path, and ones that only look like it.

use routerd_engine::{Link, LocalPolicy, ManagementPath};
use routerd_protocol::common::{IfName, NonEmpty, Port, Prefix};
use routerd_protocol::ErrorCode;
use serde_json::{json, Value};

use crate::support::*;

fn path(interface: &str, address: Option<&str>, ports: &[u16], peer: &str) -> ManagementPath {
    ManagementPath {
        interface: IfName::new(interface).unwrap(),
        // PPPoE runs on eth0, everything else on eth1.
        hardware: port_address(if interface == "ppp0" { 1 } else { 2 }),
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

/// A link as the kernel shows it: name, number of the port, interface below, bridge.
fn link(name: &str, port: Option<u8>, parent: Option<&str>, master: Option<&str>) -> Link {
    let name_of = |name| IfName::new(name).unwrap();
    Link {
        name: name_of(name),
        hardware: port.map(port_address),
        parent: parent.map(name_of),
        master: master.map(name_of),
    }
}

/// P-15: the management interface is known by its port, whatever stands on it.
#[test]
fn p15_the_management_interface_is_found_by_its_hardware() {
    let ports = |eth0, eth1| {
        vec![
            link("eth0", Some(eth0), None, None),
            link("eth1", Some(eth1), None, None),
        ]
    };
    let check = |interface: &str, links: &[Link], edit: fn(&mut Value)| {
        let mut doc = linux_json();
        edit(&mut doc["resources"]);
        let policy = LocalPolicy {
            management: vec![path(interface, None, &[], "192.0.2.0/24")],
        };
        let found = policy.check_ports(&document(&doc).resources, links);
        assert!(found
            .iter()
            .all(|e| e.code == ErrorCode::LocalPolicyViolation));
        found.is_empty()
    };
    let unmanaged = |r: &mut Value| {
        r["interfaces"] = json!({"managed": false});
        r["wan.pppoe"] = json!({"managed": false});
    };

    // The port itself, a VLAN and a PPPoE session of the document.
    for interface in ["eth1", "eth1.20", "ppp0"] {
        assert!(check(interface, &ports(1, 2), |_| {}), "{interface}");
        assert!(!check(interface, &ports(2, 1), |_| {}), "{interface}");
        assert!(!check(interface, &[], |_| {}), "{interface}");
    }
    // The document moves something to the other port.
    assert!(!check("eth1.20", &ports(1, 2), |r| {
        r["interfaces"]["items"][2]["parent"] = json!("eth0");
    }));
    assert!(!check("ppp0", &ports(1, 2), |r| {
        r["wan.pppoe"]["parent"] = json!("eth1");
    }));
    // The document takes a VLAN off its port. What the device has now does not count.
    let mut links = ports(1, 2);
    links.push(link("eth1.20", None, Some("eth1"), None));
    assert!(check("eth1.20", &links, |_| {}));
    assert!(!check("eth1.20", &links, |r| {
        let item = r["interfaces"]["items"][2].as_object_mut().unwrap();
        item.remove("parent");
        item.remove("vlan");
    }));

    // Interfaces of the platform.
    let mut links = ports(1, 2);
    links.push(link("lan0", None, None, None));
    links.push(link("vlan20", None, Some("eth1"), None));
    assert!(check("vlan20", &links, unmanaged));
    assert!(!check("lan0", &links, unmanaged));
    links[1].master = Some(IfName::new("lan0").unwrap());
    assert!(check("lan0", &links, unmanaged));
    links[1].hardware = Some(port_address(7));
    assert!(!check("lan0", &links, unmanaged));

    // Two ports with the same address, and interfaces that stand on each other.
    assert!(!check("eth1", &ports(2, 2), |_| {}));
    let ring = [
        link("eth0", Some(2), None, None),
        link("a", None, Some("b"), None),
        link("b", None, Some("a"), None),
    ];
    assert!(!check("a", &ring, unmanaged));
}

/// P-15: the engine asks the device on every plan.
#[test]
fn p15_swapped_or_unreadable_ports_make_a_document_invalid() {
    let mut engine = linux();
    let (eth0, eth1) = (IfName::new("eth0").unwrap(), IfName::new("eth1").unwrap());
    assert!(plan(&mut engine, &variant(1)).valid);

    engine.adapter_mut().swap_ports(&eth0, &eth1);
    let violation = (
        ErrorCode::LocalPolicyViolation,
        "/resources/interfaces".to_owned(),
    );
    assert_eq!(codes(&plan(&mut engine, &variant(1))), [violation]);

    engine.adapter_mut().swap_ports(&eth0, &eth1);
    engine.adapter_mut().faults_mut().links = true;
    let unreadable = (ErrorCode::AdapterCheckFailed, String::new());
    assert_eq!(codes(&plan(&mut engine, &variant(1))), [unreadable]);
}
