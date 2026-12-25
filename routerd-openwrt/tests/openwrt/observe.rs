//! From recorded output to the contract.

use routerd_openwrt::{ProbeError, ReadCommand, ServiceHealth, SystemFile, Tool};
use routerd_protocol::common::ResourceKind;
use serde_json::{json, Value};

use crate::support::*;

fn observed(host: Recorded) -> Value {
    serde_json::to_value(host.adapter().snapshot().resources()).unwrap()
}

/// Reasons for one resource.
fn reasons(host: Recorded, kind: ResourceKind) -> Vec<String> {
    let all = host.adapter().snapshot().undescribed();
    all.into_iter()
        .filter_map(|(of, reason)| (of == kind).then_some(reason))
        .collect()
}

fn unmanaged() -> Value {
    json!({"managed": false})
}

/// The section is unmanaged, and the only reason contains this text.
fn assert_not_described(host: Recorded, kind: ResourceKind, why: &str) {
    assert_eq!(observed(host.clone())[kind.as_str()], unmanaged(), "{why}");
    let reasons = reasons(host, kind);
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert!(reasons[0].contains(why), "{reasons:?}");
}

#[test]
fn interfaces_of_the_default_configuration() {
    // `wan` and `wan6` share a device.
    assert_eq!(
        observed(Recorded::er605_v1())["interfaces"],
        json!({"managed": true, "items": [
            {"name": "br-lan", "zone": "lan", "mtu": 1500, "enabled": true,
                "addresses": ["192.0.2.1/24", "fd00:db8:605::1/60"]},
            {"name": "lo", "zone": "unassigned", "enabled": true, "addresses": ["127.0.0.1/8"]},
            {"name": "wan", "zone": "wan", "mtu": 1500, "enabled": true,
                "addresses": ["198.51.100.23/24", "2001:db8:0:1::23/128"]},
        ]})
    );
}

#[test]
fn interfaces_with_vlans_and_pppoe() {
    assert_eq!(
        observed(Recorded::arm64())["interfaces"],
        json!({"managed": true, "items": [
            {"name": "guest20", "parent": "br-lan", "vlan": 20, "zone": "guest", "mtu": 1500,
                "enabled": true, "addresses": ["198.51.100.1/25"]},
            {"name": "br-lan", "zone": "lan", "mtu": 1500, "enabled": true,
                "addresses": ["192.0.2.1/24", "fd00:db8:77::1/60"]},
            {"name": "lo", "zone": "unassigned", "enabled": true, "addresses": ["127.0.0.1/8"]},
            {"name": "br-lan.99", "parent": "br-lan", "vlan": 99, "zone": "unassigned",
                "mtu": 1500, "enabled": true, "addresses": ["203.0.113.129/28"]},
            {"name": "pppoe-wan", "zone": "wan", "mtu": 1492, "enabled": true,
                "addresses": ["203.0.113.77/32"]},
        ]})
    );
    assert_eq!(
        reasons(Recorded::arm64(), ResourceKind::Interfaces),
        ["wg0: it has no device"]
    );
}

#[test]
fn an_interface_without_a_form_is_left_out_and_named() {
    let names = |host: Recorded| -> Vec<String> {
        let all = observed(host);
        let items = all["interfaces"]["items"].as_array().unwrap().iter();
        items
            .map(|i| i["name"].as_str().unwrap().to_owned())
            .collect()
    };
    for (command, from, to, why) in [
        (ReadCommand::Devices, "8021q", "8021ad", "guest: an 802.1ad"),
        (
            ReadCommand::Devices,
            "\"vid\": 20",
            "\"vid\": 0",
            "guest: the VLAN ID",
        ),
        (
            ReadCommand::UciFirewall,
            "name='guest'",
            "name='Guest-1'",
            "guest: the zone name",
        ),
    ] {
        let host = Recorded::arm64().edited(command, from, to);
        assert!(
            !names(host.clone()).contains(&"guest20".to_owned()),
            "{why}"
        );
        let reasons = reasons(host, ResourceKind::Interfaces);
        assert!(reasons.iter().any(|r| r.contains(why)), "{reasons:?}");
    }
    let host = Recorded::arm64().edited(
        ReadCommand::UciFirewall,
        "network='guest'",
        "network='guest' 'lan'",
    );
    assert!(!names(host.clone()).contains(&"br-lan".to_owned()));
    let two = "lan: the device is in two zones".to_owned();
    assert!(reasons(host, ResourceKind::Interfaces).contains(&two));
    // Zones that cannot be compared with a name hide all of them.
    let host = Recorded::arm64().edited(ReadCommand::UciFirewall, "network='guest'", "network='*'");
    assert_not_described(host, ResourceKind::Interfaces, "a pattern");
}

#[test]
fn a_pppoe_session_that_is_down_keeps_its_name() {
    let down = r#"{"interface":[{"interface":"wan","up":false,"pending":true,"available":true,
        "autostart":true,"dynamic":false,"proto":"pppoe","device":"eth0","data":{}}]}"#;
    let host = Recorded::arm64().answering(ReadCommand::Interfaces, Ok(down));
    let all = observed(host.clone());
    assert_eq!(
        all["interfaces"]["items"],
        json!([{"name": "pppoe-wan", "zone": "wan", "addresses": [], "mtu": 1492,
            "enabled": false}])
    );
    assert_eq!(all["routes"], json!({"managed": true, "items": []}));
    let sessions = host.adapter().snapshot().pppoe_sessions().unwrap();
    assert!(!sessions[0].up);
    assert_eq!(sessions[0].device, None);
}

#[test]
fn routes_have_the_metric_of_their_interface() {
    assert_eq!(
        observed(Recorded::arm64())["routes"],
        json!({"managed": true, "items": [
            {"destination": "10.20.0.0/16", "via": "192.0.2.2", "interface": "br-lan"},
            {"destination": "0.0.0.0/0", "via": "203.0.113.65", "interface": "pppoe-wan",
                "metric": 10},
        ]})
    );
    let with = |rest: &str| {
        let route = r#""nexthop": "192.0.2.2","#;
        let host = Recorded::arm64();
        host.edited(ReadCommand::Interfaces, route, &format!("{route} {rest},"))
    };
    let own = observed(with(r#""metric": 7"#));
    assert_eq!(own["routes"]["items"][0]["metric"], 7);
    for rest in [r#""table": 100"#, r#""type": 7"#] {
        let host = with(rest);
        assert_eq!(
            observed(host.clone())["routes"]["items"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(reasons(host, ResourceKind::Routes).len(), 1, "{rest}");
    }
    let host = with(r#""table": 254, "type": 1"#);
    assert_eq!(
        observed(host)["routes"]["items"].as_array().unwrap().len(),
        2
    );
}

#[test]
fn an_ipv6_route_for_some_sources_is_left_out() {
    assert_eq!(
        observed(Recorded::er605_v1())["routes"]["items"],
        json!([{"destination": "0.0.0.0/0", "via": "198.51.100.1", "interface": "wan"}])
    );
    assert_eq!(
        reasons(Recorded::er605_v1(), ResourceKind::Routes),
        ["wan6: a route for some source addresses has no form"]
    );
}

#[test]
fn pppoe_is_present_without_its_secrets() {
    assert_eq!(observed(Recorded::er605_v1()).get("wan.pppoe"), None);
    assert_not_described(Recorded::arm64(), ResourceKind::WanPppoe, "secret slot");

    let sessions = Recorded::arm64().adapter().snapshot().pppoe_sessions();
    let [session] = &sessions.unwrap()[..] else {
        panic!("not one session");
    };
    assert_eq!(session.name, "wan");
    assert_eq!(session.parent.as_deref(), Some("eth0"));
    assert_eq!(session.device.as_deref(), Some("pppoe-wan"));
    assert!(session.up && session.has_username && session.has_password);
}

#[test]
fn no_secret_gets_out() {
    let recorded = format!("{:?}", Recorded::arm64());
    assert!(recorded.matches("MARKER").count() >= 4);
    // Also when it stands where another value is expected.
    let odd = Recorded::arm64()
        .edited(
            ReadCommand::UciDhcp,
            "leasetime='30m'",
            "leasetime='MARKER'",
        )
        .edited(
            ReadCommand::UciFirewall,
            "src_dport='443'",
            "src_dport='MARKER'",
        )
        .edited(ReadCommand::Interfaces, "\"up\": true", "\"MARKER\": true");
    for host in [Recorded::arm64(), odd] {
        let adapter = host.adapter();
        let state = adapter.snapshot();
        let shown = format!("{:?} {:?}", state.resources(), state.undescribed());
        assert!(!shown.contains("MARKER"), "{shown}");
        assert!(!format!("{:?}", adapter.probe_capabilities()).contains("MARKER"));
    }
    let state = Recorded::arm64().adapter().snapshot();
    assert!(!format!("{state:?}").contains("MARKER"));
}

#[test]
fn port_forwards_and_masquerading() {
    let mut nat = observed(Recorded::arm64())["firewall.nat"].clone();
    let ids: Vec<Value> = nat["port_forwards"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .map(|forward| forward.as_object_mut().unwrap().remove("id").unwrap())
        .collect();
    // The one without a protocol is for both, and the disabled one is not there.
    assert_eq!(
        nat,
        json!({"managed": true, "masquerade_zones": ["wan"], "port_forwards": [
            {"from_zone": "wan", "protocol": "tcp", "port": 443, "target": "192.0.2.20",
                "target_port": 8443, "description": "Web server"},
            {"from_zone": "wan", "protocol": "tcp", "port": 27015, "target": "192.0.2.21",
                "target_port": 27015, "description": "Bob's game"},
            {"from_zone": "wan", "protocol": "udp", "port": 27015, "target": "192.0.2.21",
                "target_port": 27015, "description": "Bob's game"},
        ]})
    );
    assert!(ids[0] != ids[1] && ids[1] != ids[2] && ids[0] != ids[2]);
    // An ID stays when another entry comes or goes.
    let host = Recorded::arm64().edited(
        ReadCommand::UciFirewall,
        "src_dport='443'",
        "src_dport='444'",
    );
    let other = observed(host);
    let forwards = other["firewall.nat"]["port_forwards"].as_array().unwrap();
    assert_ne!(forwards[0]["id"], ids[0]);
    assert_eq!(forwards[1]["id"], ids[1]);

    assert_eq!(
        observed(Recorded::er605_v1())["firewall.nat"],
        json!({"managed": true, "masquerade_zones": ["wan"], "port_forwards": []})
    );
}

#[test]
fn nat_without_a_form_is_not_described() {
    let edited = |from, to| Recorded::arm64().edited(ReadCommand::UciFirewall, from, to);
    let more = |lines| Recorded::arm64().with(ReadCommand::UciFirewall, lines);
    for (host, why) in [
        // The range of the disabled entry.
        (
            edited("enabled='0'", "enabled='1'"),
            "src_dport is not one port",
        ),
        (edited("enabled='0'", "enabled='maybe'"), "no yes or no"),
        (edited("target='DNAT'", "target='SNAT'"), "no port forward"),
        (
            edited("dest_ip='192.0.2.21'", "dest_ip='!192.0.2.21'"),
            "dest_ip",
        ),
        (
            edited("src_dport='27015'", "src_dport='443'"),
            "forwarded twice",
        ),
        (
            edited(
                "proto='tcp'\nfirewall.@redirect[0].src_dport",
                "proto='gre'\nfirewall.@redirect[0].src_dport",
            ),
            "protocol",
        ),
        (
            edited("redirect[0].src='wan'", "redirect[0].src='dmz'"),
            "zone does not exist",
        ),
        (more("firewall.@redirect[2].src_ip='203.0.113.9'\n"), ""),
        (
            more(
                "firewall.r=redirect\nfirewall.r.src='wan'\nfirewall.r.src_dport='1'\n\
            firewall.r.dest_ip='192.0.2.9'\nfirewall.r.src_ip='203.0.113.9'\n",
            ),
            "option src_ip",
        ),
        (
            more("firewall.r=redirect\nfirewall.r.src='wan'\nfirewall.r.src_dport='1'\n"),
            "dest_ip",
        ),
        (more("firewall.n=nat\n"), "type nat"),
        (
            more("firewall.i=include\nfirewall.i.path='/etc/x'\n"),
            "type include",
        ),
        (
            more(
                "firewall.z=zone\nfirewall.z.name='z'\nfirewall.z.masq='1'\n\
            firewall.z.masq_src='192.0.2.0/24'\n",
            ),
            "masquerading",
        ),
    ] {
        if why.is_empty() {
            // A disabled entry can have anything.
            assert_eq!(observed(host)["firewall.nat"]["managed"], true);
        } else {
            assert_not_described(host, ResourceKind::FirewallNat, why);
        }
    }
}

#[test]
fn firewall_rules_are_only_present() {
    for host in [Recorded::er605_v1(), Recorded::arm64()] {
        assert_not_described(host, ResourceKind::FirewallFilter, "fw4");
    }
    let firewall = Recorded::arm64().adapter().snapshot().firewall.unwrap();
    assert_eq!(firewall.of_kind("rule").count(), 9);
    let zones: Vec<_> = firewall
        .of_kind("zone")
        .map(|zone| (zone.get("name").unwrap(), zone.get("forward").unwrap()))
        .collect();
    assert_eq!(
        zones,
        [("lan", "ACCEPT"), ("wan", "DROP"), ("guest", "REJECT")]
    );
    let forwardings: Vec<_> = firewall
        .of_kind("forwarding")
        .map(|f| (f.get("src").unwrap(), f.get("dest").unwrap()))
        .collect();
    assert_eq!(forwardings, [("lan", "wan"), ("guest", "wan")]);
}

/// The pools and hosts are those that the init script of OpenWrt wrote for `dnsmasq` from
/// this configuration.
#[test]
fn dhcp_pools_and_reservations() {
    assert_eq!(
        observed(Recorded::arm64())["dhcp.v4"],
        json!({"managed": true, "scopes": [
            {"interface": "br-lan", "range_start": "192.0.2.100", "range_end": "192.0.2.249",
                "lease_seconds": 43200, "reservations": [
                    {"mac": "02:00:00:00:0a:01", "ip": "192.0.2.20", "hostname": "nas"}]},
            {"interface": "guest20", "range_start": "198.51.100.10",
                "range_end": "198.51.100.126", "lease_seconds": 1800,
                "gateway": "198.51.100.1", "dns_servers": ["198.51.100.1", "203.0.113.5"],
                "reservations": [
                    {"mac": "02:00:00:00:0a:02", "ip": "198.51.100.30", "hostname": "printer"}]},
        ]})
    );
    assert_eq!(
        observed(Recorded::er605_v1())["dhcp.v4"]["scopes"],
        json!([{"interface": "br-lan", "range_start": "192.0.2.100", "range_end": "192.0.2.249",
            "lease_seconds": 43200, "reservations": []}])
    );
}

#[test]
fn pools_that_are_not_served_are_no_scopes() {
    let scopes = |host: Recorded| observed(host)["dhcp.v4"]["scopes"].clone();
    let stock = || Recorded::er605_v1();
    for host in [
        stock().edited(ReadCommand::UciDhcp, "dhcpv4='server'", "dhcpv4='disabled'"),
        stock().edited(ReadCommand::UciDhcp, "lan.start='100'", "lan.ignore='1'"),
        stock().edited(
            ReadCommand::UciDhcp,
            "lan.interface='lan'",
            "lan.interface='gone'",
        ),
        stock().edited(
            ReadCommand::UciDhcp,
            "lan.interface='lan'",
            "lan.interface='wan'",
        ),
        stock().edited(
            ReadCommand::UciDhcp,
            "localservice='1'",
            "localservice='1'\ndhcp.@dnsmasq[0].notinterface='lan'",
        ),
    ] {
        assert_eq!(scopes(host), json!([]));
    }
}

#[test]
fn dhcp_without_a_form_is_not_described() {
    let edited = |from, to| Recorded::arm64().edited(ReadCommand::UciDhcp, from, to);
    let more = |lines| Recorded::arm64().with(ReadCommand::UciDhcp, lines);
    for (host, why) in [
        (edited("maindhcp='0'", "maindhcp='1'"), "odhcpd"),
        (edited("start='10'", "start='ten'"), "start is no number"),
        (edited("leasetime='30m'", "leasetime='1m'"), "leasetime"),
        (edited("'3,198.51.100.1'", "'66,boot'"), "DHCP option"),
        (edited("'3,198.51.100.1'", "'3'"), "DHCP option"),
        (
            edited("limit='200'", "netmask='255.0.0.0'"),
            "option netmask",
        ),
        (
            edited("mac='02:00:00:00:0A:01'", "mac='02:00:00:*:*:*'"),
            "mac",
        ),
        (
            edited(
                "mac='02:00:00:00:0A:01'",
                "mac='02:00:00:00:00:01' '02:00:00:00:00:02'",
            ),
            "one MAC",
        ),
        (edited("ip='192.0.2.20'", "ip='ignore'"), "ip is not"),
        (
            edited("ip='192.0.2.20'", "ip='10.9.9.9'"),
            "no served subnet",
        ),
        (more("dhcp.b=boot\n"), "type boot"),
        (more("dhcp.second=dnsmasq\n"), "exactly one dnsmasq"),
    ] {
        assert_not_described(host, ResourceKind::DhcpV4, why);
    }
}

#[test]
fn dns_with_overrides() {
    assert_eq!(
        observed(Recorded::arm64())["dns.resolver"],
        json!({"managed": true, "listen": ["br-lan", "guest20"], "dnssec": false,
            "upstreams": [
                {"address": "203.0.113.5"},
                {"address": "203.0.113.6", "port": 5353}],
            "host_overrides": [
                {"name": "nas.lan", "addresses": ["192.0.2.20"]},
                {"name": "router.example.test", "addresses": ["192.0.2.1", "fd00:db8:77::1"]}],
            "domain_overrides": [{"domain": "corp.example.test", "server": "192.0.2.53"}]})
    );
    // By default it listens everywhere and asks the name servers of the WAN.
    assert_eq!(
        observed(Recorded::er605_v1())["dns.resolver"],
        json!({"managed": true, "listen": ["br-lan", "lo", "wan"], "dnssec": false,
            "upstreams": [{"address": "198.51.100.53"}, {"address": "2001:db8:0:1::53"}],
            "host_overrides": [], "domain_overrides": []})
    );
}

#[test]
fn dns_without_a_form_is_not_described() {
    let edited = |from, to| Recorded::arm64().edited(ReadCommand::UciDhcp, from, to);
    let more = |lines| Recorded::arm64().with(ReadCommand::UciDhcp, lines);
    let extra = |option| edited("nonwildcard='1'", option);
    for (host, why) in [
        // A wildcard, which an override for one name is not.
        (
            extra("address='/ads.example.test/192.0.2.9'"),
            "option address",
        ),
        (extra("addnhosts='/etc/blocked'"), "option addnhosts"),
        (extra("port='0'"), "option port"),
        (edited("filter_aaaa='0'", "filter_aaaa='1'"), "filter_aaaa"),
        (edited("'203.0.113.6#5353'", "'203.0.113.6#0'"), "a server"),
        (
            edited("'203.0.113.6#5353'", "'203.0.113.6@eth0'"),
            "a server",
        ),
        (
            edited("/corp.example.test/192.0.2.53", "/corp.example.test/"),
            "a server",
        ),
        (
            edited("/corp.example.test/192.0.2.53", "/#/192.0.2.53"),
            "domain of a server",
        ),
        (
            edited("noresolv='1'", "resolvfile='/etc/other'"),
            "another file",
        ),
        (more("dhcp.c=cname\n"), "type cname"),
    ] {
        assert_not_described(host, ResourceKind::DnsResolver, why);
    }
    // An alias says nothing about DHCP.
    let host = Recorded::arm64().with(ReadCommand::UciDhcp, "dhcp.c=cname\n");
    assert_eq!(observed(host)["dhcp.v4"]["managed"], true);
}

#[test]
fn dns_needs_the_name_servers_only_without_a_list() {
    let mut fixed = Recorded::arm64();
    fixed.files.remove(&SystemFile::Resolvers);
    assert_eq!(observed(fixed)["dns.resolver"]["managed"], true);
    let mut stock = Recorded::er605_v1();
    stock.files.remove(&SystemFile::Resolvers);
    assert_not_described(stock, ResourceKind::DnsResolver, "is not on this device");
}

#[test]
fn what_cannot_be_read_is_never_reported_as_absent() {
    let mut host = Recorded::arm64();
    for command in ReadCommand::ALL {
        let name = command.tool().name();
        host = host.answering(command, Err(ProbeError::Failed(name, Some(1))));
    }
    let broken = observed(host.clone());
    host.tools.clear();
    host.files.clear();
    for all in [broken, observed(host)] {
        for kind in ResourceKind::ALL {
            assert_eq!(all[kind.as_str()], unmanaged(), "{kind:?}");
        }
    }
}

/// Any part of the output can be cut off, and no section looks empty because of it.
#[test]
fn damaged_output_never_looks_like_an_empty_section() {
    for command in [
        ReadCommand::Interfaces,
        ReadCommand::Devices,
        ReadCommand::UciNetwork,
        ReadCommand::UciFirewall,
        ReadCommand::UciDhcp,
    ] {
        let whole = Recorded::arm64().commands[&command].clone().unwrap();
        let end = whole.trim_end().len();
        for cut in (0..end).step_by(97) {
            // At the end of a line of UCI nobody can tell, and the exit code has to.
            if command.tool() == Tool::Uci && (cut > 0 && whole.as_bytes()[cut - 1] == b'\n') {
                continue;
            }
            let state = Recorded::arm64()
                .answering(command, Ok(&whole[..cut]))
                .adapter()
                .snapshot();
            let failed = match command {
                ReadCommand::Interfaces => state.interfaces.is_err(),
                ReadCommand::Devices => state.devices.is_err(),
                ReadCommand::UciNetwork => state.network.is_err(),
                ReadCommand::UciFirewall => state.firewall.is_err(),
                _ => state.dhcp.is_err(),
            };
            // After the closing quote only the line break is missing.
            assert!(failed || whole[..cut].ends_with('\''), "{command:?} {cut}");
        }
    }
}

#[test]
fn services() {
    let state = Recorded::arm64().adapter().snapshot();
    let services = state.services.unwrap();
    assert_eq!(services["dnsmasq"], ServiceHealth::Running);
    assert_eq!(services["network"], ServiceHealth::Running);
    assert_eq!(services["firewall"], ServiceHealth::NoProcess);
    // The rest does not depend on them.
    let denied = Err(ProbeError::Failed("ubus", Some(6)));
    let host = Recorded::arm64().answering(ReadCommand::Services, denied);
    assert_eq!(observed(host), observed(Recorded::arm64()));
}
