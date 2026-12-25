//! From recorded output to the contract.

use routerd_engine::Adapter;
use routerd_linux::{ProbeError, ReadCommand, Service, ServiceHealth, SystemFile, Tool};
use routerd_protocol::ErrorCode;
use serde_json::{json, Value};

use crate::support::*;

fn observed(host: Recorded) -> Value {
    serde_json::to_value(host.adapter().observe().unwrap()).unwrap()
}

#[test]
fn interfaces_with_addresses_vlans_and_bridges() {
    let item = |name: &str, addresses: Value| {
        json!({"name": name, "zone": "unassigned", "addresses": addresses,
            "mtu": 1500, "enabled": true})
    };
    let mut loopback = item("lo", json!(["127.0.0.1/8", "::1/128"]));
    loopback.as_object_mut().unwrap().remove("mtu");
    let mut vlan = item("eth0.20", json!(["203.0.113.1/25"]));
    vlan["parent"] = json!("eth0");
    vlan["vlan"] = json!(20);
    assert_eq!(
        observed(Recorded::router())["interfaces"],
        json!({"managed": true, "items": [
            loopback,
            item("eth0", json!(["198.51.100.2/24"])),
            item("eth1", json!([])),
            item("br-lan", json!(["192.0.2.1/24", "2001:db8:1::1/64"])),
            vlan,
        ]})
    );
}

#[test]
fn the_snapshot_keeps_what_the_contract_has_no_field_for() {
    let state = Recorded::router().adapter().snapshot();
    // An 802.1ad VLAN, and a name that the contract does not allow.
    assert_eq!(state.undescribed_links(), ["svc30", "_odd"]);
    let links = state.links.as_ref().unwrap();
    let link = |name: &str| links.iter().find(|link| link.name == name).unwrap();
    assert_eq!(link("br-lan").kind.as_deref(), Some("bridge"));
    assert_eq!(link("eth1").master.as_deref(), Some("br-lan"));
    assert_eq!(link("lo").mtu, 65536);
    assert!(!link("_odd").enabled);
    assert!(link("eth0").addresses.iter().any(|a| a.automatic));

    let routes = state.routes.as_ref().unwrap();
    assert_eq!(routes.len(), 8 + 9);
    assert!(routes.iter().any(|route| route.kind == "unreachable"));

    let firewall = state.firewall.as_ref().unwrap();
    let tables: Vec<_> = firewall
        .tables
        .iter()
        .map(|t| (t.family.as_str(), t.name.as_str()))
        .collect();
    assert_eq!(tables, [("inet", "edge"), ("ip", "nat")]);
    assert_eq!((firewall.filter_chains, firewall.nat_chains), (1, 1));
    assert_eq!(firewall.rules, 4);

    assert_eq!(state.service(Service::Dns), ServiceHealth::Active);
    assert_eq!(state.service(Service::Ntp), ServiceHealth::Failed);
}

#[test]
fn routes_of_both_families_without_those_of_the_kernel() {
    assert_eq!(
        observed(Recorded::router())["routes"],
        json!({"managed": true, "items": [
            {"destination": "0.0.0.0/0", "via": "198.51.100.1", "interface": "eth0", "metric": 100},
            {"destination": "10.0.0.0/8", "via": "192.0.2.2", "interface": "br-lan"},
            {"destination": "10.0.0.0/8", "via": "192.0.2.3", "interface": "br-lan"},
            {"destination": "100.64.0.0/10", "via": "2001:db8:1::9", "interface": "br-lan"},
            {"destination": "192.0.2.200/32", "interface": "br-lan"},
            {"destination": "2001:db8:ffff::/48", "via": "2001:db8:1::3", "interface": "br-lan",
                "metric": 1024},
            {"destination": "::/0", "via": "2001:db8:1::2", "interface": "br-lan", "metric": 1024},
        ]})
    );
}

#[test]
fn a_kernel_without_ipv6_is_not_asked_for_its_routes() {
    let mut host = Recorded::router();
    host.files.remove(&SystemFile::Ipv6Addresses);
    let host = host.answering(
        ReadCommand::RoutesV6,
        Err(ProbeError::Failed("ip", Some(2))),
    );
    let routes = host.adapter().snapshot().routes.unwrap();
    assert_eq!(routes.len(), 8);
}

#[test]
fn other_resources_are_present_or_absent() {
    let unmanaged = json!({"managed": false});
    let all = observed(Recorded::router());
    for id in ["firewall.filter", "firewall.nat", "dhcp.v4", "dns.resolver"] {
        assert_eq!(all[id], unmanaged, "{id}");
    }
    assert_eq!(all.get("wan.pppoe"), None);

    let idle = observed(
        Recorded::router()
            .answering(
                ReadCommand::Ruleset,
                Ok(include_str!("../fixtures/nft-empty.json")),
            )
            .answering(ReadCommand::Services, Ok(&"inactive\n".repeat(5))),
    );
    let ids: Vec<&String> = idle.as_object().unwrap().keys().collect();
    assert_eq!(ids, ["interfaces", "routes"]);
}

#[test]
fn a_ppp_session_is_a_wan() {
    // As `ip -d -j addr` shows a session of pppd: an address with a peer.
    let host = Recorded::router().without(Tool::Pppd).answering(
        ReadCommand::Addresses,
        Ok(
            r#"[{"ifindex":9,"ifname":"ppp0","flags":["POINTOPOINT","MULTICAST","NOARP","UP",
            "LOWER_UP"],"mtu":1492,"operstate":"UNKNOWN","link_type":"ppp",
            "linkinfo":{"info_kind":"ppp"},"addr_info":[{"family":"inet",
            "local":"198.51.100.2","address":"198.51.100.1","prefixlen":32,"scope":"global"}]}]"#,
        ),
    );
    let all = observed(host);
    assert_eq!(all["wan.pppoe"], json!({"managed": false}));
    assert_eq!(
        all["interfaces"]["items"],
        json!([{"name": "ppp0", "zone": "unassigned", "addresses": ["198.51.100.2/32"],
            "mtu": 1492, "enabled": true}])
    );
}

#[test]
fn what_cannot_be_read_is_never_reported_as_absent() {
    let unmanaged = json!({"managed": false});
    let refused = ProbeError::Failed("nft", Some(1));
    let all = observed(
        Recorded::router()
            .answering(ReadCommand::Ruleset, Err(refused))
            .answering(ReadCommand::Services, Ok("")),
    );
    for id in [
        "firewall.filter",
        "firewall.nat",
        "dhcp.v4",
        "dns.resolver",
        "wan.pppoe",
    ] {
        assert_eq!(all[id], unmanaged, "{id}");
    }
}

#[test]
fn an_empty_host_is_no_error() {
    let mut host = Recorded::router();
    host.tools.clear();
    host.files.clear();
    let adapter = host.adapter();
    let state = adapter.snapshot();
    assert_eq!(state.links, Err(ProbeError::Missing("ip")));
    assert!(state.conntrack_reading().is_none());
    assert!(state.service_readings().is_empty());
    let all = serde_json::to_value(adapter.observe().unwrap()).unwrap();
    assert_eq!(all["interfaces"], json!({"managed": false}));
    assert_eq!(all["routes"], json!({"managed": false}));
    assert_eq!(all.get("dhcp.v4"), None);
}

#[test]
fn a_broken_ip_fails_the_observation() {
    for (command, answer, code) in [
        (
            ReadCommand::Addresses,
            Ok("[{\"ifname\":"),
            ErrorCode::AdapterCheckFailed,
        ),
        (
            ReadCommand::RoutesV4,
            Ok("Error: x"),
            ErrorCode::AdapterCheckFailed,
        ),
        (
            ReadCommand::RoutesV6,
            Err(ProbeError::Timeout("ip")),
            ErrorCode::Timeout,
        ),
    ] {
        let adapter = Recorded::router().answering(command, answer).adapter();
        assert_eq!(adapter.observe().unwrap_err().code, code, "{command:?}");
        // The rest can still be read.
        assert!(adapter.snapshot().conntrack.is_ok());
    }
}

#[test]
fn readings_for_telemetry() {
    let state = Recorded::router().adapter().snapshot();
    let conntrack = state.conntrack_reading().unwrap();
    assert_eq!(
        json!(conntrack.values),
        json!({"count": 3438, "max": 262_144})
    );
    let services: Vec<Value> = state
        .service_readings()
        .iter()
        .map(|r| json!([r.labels["service"], r.values["active"], r.values["failed"]]))
        .collect();
    assert_eq!(
        json!(services),
        json!([
            ["firewall", 1, 0],
            ["dns", 1, 0],
            ["dhcp", 1, 0],
            ["ntp", 0, 1],
            ["wan", 0, 0]
        ])
    );
}

/// P-15: which link is which port, as the engine compares it with local policy.
#[test]
fn links_tell_ports_from_what_software_made() {
    let link = |name: &str, rest: &str| {
        format!(
            r#"{{"ifname":"{name}","flags":["UP"],"mtu":1500,"link_type":"ether","address":"02:00:00:00:00:01"{rest}}}"#
        )
    };
    let text = format!(
        "[{},{},{},{}]",
        link(
            "eth1",
            r#","permaddr":"02:00:00:00:00:02","master":"br-lan""#
        ),
        link("br-lan", r#","linkinfo":{"info_kind":"bridge"}"#),
        link(
            "lan20",
            r#","link":"br-lan","linkinfo":{"info_kind":"vlan","info_data":{"protocol":"802.1Q","id":20}}"#
        ),
        link("_odd", ""),
    );
    let host = Recorded::router().answering(ReadCommand::Addresses, Ok(&text));
    let links = host.adapter().links().unwrap();
    let shown: Vec<_> = links
        .iter()
        .map(|link| {
            let name = |name: &Option<routerd_protocol::common::IfName>| {
                name.as_ref().map(|name| name.as_str().to_owned())
            };
            (
                link.name.as_str(),
                link.hardware.as_ref().map(|address| address.as_str()),
                name(&link.parent),
                name(&link.master),
            )
        })
        .collect();
    let br_lan = || Some("br-lan".to_owned());
    assert_eq!(
        shown,
        [
            ("eth1", Some("02:00:00:00:00:02"), None, br_lan()),
            ("br-lan", None, None, None),
            ("lan20", None, br_lan(), None),
        ]
    );

    let broken = Recorded::router().answering(ReadCommand::Addresses, Ok("["));
    assert!(broken.adapter().links().is_err());
}
