//! Compiles the owned table in the same JSON representation used by nft for readback.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use routerd_engine::{LocalPolicy, ManagementPath};
use routerd_protocol::common::{IfName, Prefix, ZoneName};
use routerd_protocol::desired_state::{
    DefaultVerdict, ForwardProtocol, IpProtocol, Match, Resources, RuleAction, Section,
};
use routerd_protocol::{ErrorCode, ProtocolError};
use serde_json::{json, Value};

pub(super) const TABLE: &str = "panoptikon";
pub(super) const FAMILY: &str = "inet";

const FILTER: &str = "/resources/firewall.filter";
const NAT: &str = "/resources/firewall.nat";
const INPUT: &str = "input";
const OUTPUT: &str = "output";
const FORWARD: &str = "forward";
const PREROUTING: &str = "prerouting";
const POSTROUTING: &str = "postrouting";
const DNS_PORT: u16 = 53;

fn managed<T>(section: &Option<Section<T>>) -> Option<&T> {
    match section {
        Some(Section::Managed(value)) => Some(value),
        _ => None,
    }
}

fn invalid(path: impl Into<String>, message: &str) -> ProtocolError {
    ProtocolError::at(ErrorCode::AdapterCheckFailed, path, message)
}

fn unsafe_path(message: impl Into<String>) -> ProtocolError {
    ProtocolError::at(ErrorCode::LocalPolicyViolation, FILTER, message)
}

fn cmp(left: Value, op: &str, right: Value) -> Value {
    json!({"match": {"left": left, "op": op, "right": right}})
}

fn meta(key: &str, right: impl Into<Value>) -> Value {
    cmp(json!({"meta": {"key": key}}), "==", right.into())
}

fn header(protocol: &str, field: &str, right: impl Into<Value>) -> Value {
    cmp(
        json!({"payload": {"protocol": protocol, "field": field}}),
        "==",
        right.into(),
    )
}

fn ct(key: &str, right: Value) -> Value {
    cmp(json!({"ct": {"key": key}}), "in", right)
}

fn default_policy(verdict: DefaultVerdict) -> &'static str {
    match verdict {
        DefaultVerdict::Drop => "drop",
    }
}

/// The kernel returns a literal for a singleton and a set for multiple values.
fn one_or_set(values: impl IntoIterator<Item = Value>) -> Option<Value> {
    let mut values = values.into_iter();
    let first = values.next()?;
    let mut rest = values.peekable();
    if rest.peek().is_none() {
        return Some(first);
    }
    Some(json!({"set": std::iter::once(first).chain(rest).collect::<Vec<_>>()}))
}

#[derive(Clone, Copy)]
enum Family {
    V4,
    V6,
}

impl Family {
    fn of(ip: IpAddr) -> Self {
        if ip.is_ipv4() {
            Self::V4
        } else {
            Self::V6
        }
    }

    fn accepts(self, ip: IpAddr) -> bool {
        ip.is_ipv4() == matches!(self, Self::V4)
    }

    fn header(self) -> &'static str {
        match self {
            Self::V4 => "ip",
            Self::V6 => "ip6",
        }
    }

    fn number(self) -> Value {
        let name = match self {
            Self::V4 => "ipv4",
            Self::V6 => "ipv6",
        };
        meta("nfproto", name)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Network {
    ip: IpAddr,
    length: u8,
}

impl Network {
    fn parse(prefix: &Prefix) -> Result<Self, ProtocolError> {
        let bad = || ProtocolError::new(ErrorCode::Internal, "invalid checked address prefix");
        let (ip, length) = prefix.as_str().split_once('/').ok_or_else(bad)?;
        Ok(Self {
            ip: ip.parse().map_err(|_| bad())?,
            length: length.parse().map_err(|_| bad())?,
        })
    }

    fn base(self) -> IpAddr {
        match self.ip {
            IpAddr::V4(ip) => {
                let hosts = u32::MAX.checked_shr(self.length.into()).unwrap_or(0);
                Ipv4Addr::from(u32::from(ip) & !hosts).into()
            }
            IpAddr::V6(ip) => {
                let hosts = u128::MAX.checked_shr(self.length.into()).unwrap_or(0);
                Ipv6Addr::from(u128::from(ip) & !hosts).into()
            }
        }
    }

    fn expression(self) -> Value {
        let host_length = if self.ip.is_ipv4() { 32 } else { 128 };
        if self.length == host_length {
            return json!(self.ip.to_string());
        }
        json!({"prefix": {"addr": self.base().to_string(), "len": self.length}})
    }

    fn contains(self, other: Self) -> bool {
        self.ip.is_ipv4() == other.ip.is_ipv4()
            && self.length <= other.length
            && self.base()
                == Self {
                    length: self.length,
                    ..other
                }
                .base()
    }
}

struct Ruleset {
    objects: Vec<Value>,
}

impl Ruleset {
    fn new() -> Self {
        Self {
            objects: vec![json!({"table": {"family": FAMILY, "name": TABLE}})],
        }
    }

    fn chain(&mut self, name: &str, kind: &str, priority: i32, policy: &str) {
        self.objects.push(json!({"chain": {
            "family": FAMILY, "table": TABLE, "name": name, "type": kind, "hook": name,
            "prio": priority, "policy": policy,
        }}));
    }

    fn rule(&mut self, chain: &str, expr: impl IntoIterator<Item = Value>) {
        let expr: Vec<_> = expr.into_iter().collect();
        self.objects.push(json!({"rule": {
            "family": FAMILY, "table": TABLE, "chain": chain, "expr": expr,
        }}));
    }

    fn management(&mut self, path: &ManagementPath) -> Result<(), ProtocolError> {
        let own = path.address.as_ref().map(Network::parse).transpose()?;
        let iface = path.interface.as_str();
        let ports = BTreeSet::from_iter(path.ports.iter().map(|port| port.get()));
        let ports = one_or_set(ports.into_iter().map(Value::from));
        let mut ipv6 = false;
        for peer in &*path.peers {
            let peer = Network::parse(peer)?;
            let family = Family::of(peer.ip);
            ipv6 |= peer.ip.is_ipv6();
            let own = own.filter(|own| family.accepts(own.ip));
            let mut input = vec![meta("iifname", iface)];
            let mut output = vec![meta("oifname", iface)];
            input.push(header(family.header(), "saddr", peer.expression()));
            output.push(header(family.header(), "daddr", peer.expression()));
            if let Some(own) = own {
                input.push(header(family.header(), "daddr", own.ip.to_string()));
                output.push(header(family.header(), "saddr", own.ip.to_string()));
            }
            let established = ct("state", json!("established"));
            if let Some(ports) = &ports {
                input.push(header("tcp", "dport", ports.clone()));
                output.push(header("tcp", "sport", ports.clone()));
                output.push(established);
            } else {
                input.push(meta("l4proto", 6));
                output.push(meta("l4proto", 6));
                input.push(established);
            }
            self.accept(INPUT, input);
            self.accept(OUTPUT, output);
        }
        if ipv6 {
            let messages = json!({"set": ["nd-neighbor-solicit", "nd-neighbor-advert"]});
            for (chain, key) in [(INPUT, "iifname"), (OUTPUT, "oifname")] {
                self.accept(
                    chain,
                    [meta(key, iface), header("icmpv6", "type", messages.clone())],
                );
            }
        }
        Ok(())
    }

    fn accept(&mut self, chain: &str, tests: impl IntoIterator<Item = Value>) {
        self.rule(chain, tests.into_iter().chain([json!({"accept": null})]));
    }

    fn resolver(&mut self, listeners: &BTreeSet<&IfName>) {
        let incoming = one_or_set(listeners.iter().map(|name| json!(name.as_str())));
        for protocol in ["tcp", "udp"] {
            let port = header(protocol, "dport", DNS_PORT);
            if let Some(incoming) = &incoming {
                self.accept(INPUT, [meta("iifname", incoming.clone()), port.clone()]);
            }
            self.rule(INPUT, [port, json!({"drop": null})]);
        }
    }

    fn drop_invalid(&mut self) {
        for chain in [INPUT, OUTPUT, FORWARD] {
            self.rule(
                chain,
                [ct("state", json!("invalid")), json!({"drop": null})],
            );
        }
    }

    fn accept_established(&mut self) {
        for chain in [INPUT, FORWARD] {
            self.accept(chain, [ct("state", json!(["established", "related"]))]);
        }
    }
}

struct Links<'a> {
    host: &'a [IfName],
    sections: &'a Resources,
    platform: &'a BTreeMap<ZoneName, Vec<IfName>>,
}

impl Links<'_> {
    fn usable(&self, name: &IfName) -> bool {
        let documented = managed(&self.sections.interfaces)
            .and_then(|section| section.items.iter().find(|link| link.name == *name));
        self.host.contains(name) && documented.is_none_or(|link| link.enabled)
    }

    fn zone(&self, zone: &ZoneName, at: impl Into<String>) -> Result<Value, ProtocolError> {
        let names: BTreeSet<_> = if let Some(document) = managed(&self.sections.interfaces) {
            document
                .items
                .iter()
                .filter(|link| link.zone == *zone)
                .map(|link| &link.name)
                .collect()
        } else {
            self.platform.get(zone).into_iter().flatten().collect()
        };
        if zone.as_str() == "self"
            || names.is_empty()
            || names.iter().any(|name| !self.usable(name))
        {
            return Err(invalid(
                at,
                "the zone must name existing, enabled interfaces",
            ));
        }
        one_or_set(names.into_iter().map(|name| json!(name.as_str())))
            .ok_or_else(|| ProtocolError::new(ErrorCode::Internal, "empty zone"))
    }

    fn is_wan(&self, name: &IfName) -> bool {
        if managed(&self.sections.wan_pppoe)
            .is_some_and(|pppoe| &pppoe.interface == name || &pppoe.parent == name)
        {
            return true;
        }
        if let Some(interfaces) = managed(&self.sections.interfaces) {
            return interfaces
                .items
                .iter()
                .any(|link| &link.name == name && link.zone.as_str() == "wan");
        }
        self.platform
            .iter()
            .any(|(zone, links)| zone.as_str() == "wan" && links.contains(name))
    }
}

fn networks(list: Option<&[Prefix]>) -> Result<Vec<Network>, ProtocolError> {
    list.unwrap_or_default()
        .iter()
        .map(Network::parse)
        .collect()
}

/// A CIDR set may not contain overlapping intervals. From a valid address set, only the
/// widest matching CIDRs are needed. The nft compiler can then order the distinct elements.
fn address_set(networks: &[Network], family: Family) -> Option<Value> {
    let family_networks: BTreeSet<_> = networks
        .iter()
        .filter(|net| family.accepts(net.ip))
        .map(|net| Network {
            ip: net.base(),
            ..*net
        })
        .collect();
    let mut distinct: Vec<Network> = Vec::new();
    for network in family_networks {
        if !distinct.last().is_some_and(|last| last.contains(network)) {
            distinct.push(network);
        }
    }
    one_or_set(distinct.into_iter().map(Network::expression))
}

fn transport(protocol: IpProtocol) -> (&'static str, u8) {
    match protocol {
        IpProtocol::Tcp => ("tcp", 6),
        IpProtocol::Udp => ("udp", 17),
        IpProtocol::Icmp => ("icmp", 1),
        IpProtocol::Icmpv6 => ("icmpv6", 58),
    }
}

impl Ruleset {
    fn filter(
        &mut self,
        matches: &Match,
        effect: RuleAction,
        log: bool,
        links: &Links<'_>,
        index: usize,
    ) -> Result<(), ProtocolError> {
        let at = |field: &str| format!("{FILTER}/rules/{index}/match/{field}");
        let mut common = Vec::new();
        if let Some(zone) = &matches.from_zone {
            common.push(meta("iifname", links.zone(zone, at("from_zone"))?));
        }
        let chains = match &matches.to_zone {
            Some(zone) if zone.as_str() == "self" => &[INPUT][..],
            Some(zone) => {
                common.push(meta("oifname", links.zone(zone, at("to_zone"))?));
                &[FORWARD][..]
            }
            None => &[INPUT, FORWARD][..],
        };

        let sources = networks(matches.source.as_deref())?;
        let destinations = networks(matches.destination.as_deref())?;
        let prefixes = !sources.is_empty() || !destinations.is_empty();
        let protocol = matches.protocol.map(transport);
        let mut variants = Vec::new();
        if prefixes {
            for family in [Family::V4, Family::V6] {
                if matches!(
                    (family, matches.protocol),
                    (Family::V4, Some(IpProtocol::Icmpv6)) | (Family::V6, Some(IpProtocol::Icmp))
                ) {
                    continue;
                }
                let parts = [
                    (sources.as_slice(), "saddr"),
                    (destinations.as_slice(), "daddr"),
                ];
                let mut variant = common.clone();
                let mut compatible = true;
                for (nets, field) in parts {
                    if nets.is_empty() {
                        continue;
                    }
                    let Some(addresses) = address_set(nets, family) else {
                        compatible = false;
                        break;
                    };
                    variant.push(header(family.header(), field, addresses));
                }
                if compatible {
                    variants.push((Some(family), variant));
                }
            }
        } else {
            let family = match matches.protocol {
                Some(IpProtocol::Icmp) => Some(Family::V4),
                Some(IpProtocol::Icmpv6) => Some(Family::V6),
                _ => None,
            };
            variants.push((family, common));
        }
        if variants.is_empty() {
            return Err(invalid(
                at("destination"),
                "no address family can match this rule",
            ));
        }
        let ports = matches.destination_ports.as_ref().and_then(|ports| {
            let ports = BTreeSet::from_iter(ports.iter().map(|port| port.get()));
            one_or_set(ports.into_iter().map(Value::from))
        });

        for (family, mut rule) in variants {
            match (protocol, &ports) {
                (Some((protocol @ ("tcp" | "udp"), _)), Some(ports)) => {
                    rule.push(header(protocol, "dport", ports.clone()));
                }
                (Some((_, number)), None) => rule.push(meta("l4proto", number)),
                (None, None) => {}
                _ => return Err(invalid(at("destination_ports"), "ports need TCP or UDP")),
            }
            // A family-specific reject supplies its own protocol dependency. A log
            // statement needs the family match before it, as do ordinary verdicts.
            if !prefixes && (effect != RuleAction::Reject || log) {
                rule.extend(family.map(Family::number));
            }
            if log {
                rule.push(json!({"log": {"prefix": "panoptikon "}}));
            }
            rule.push(match effect {
                RuleAction::Accept => json!({"accept": null}),
                RuleAction::Drop => json!({"drop": null}),
                RuleAction::Reject => {
                    let kind = match family {
                        Some(Family::V4) => "icmp",
                        Some(Family::V6) => "icmpv6",
                        None => "icmpx",
                    };
                    json!({"reject": {"type": kind, "expr": "port-unreachable"}})
                }
            });
            for chain in chains {
                self.rule(chain, rule.clone());
            }
        }
        Ok(())
    }
}

pub(super) fn compile(
    resources: &Resources,
    policy: &LocalPolicy,
    host_links: &[IfName],
    platform_zones: &BTreeMap<ZoneName, Vec<IfName>>,
) -> Result<Value, ProtocolError> {
    let links = Links {
        host: host_links,
        sections: resources,
        platform: platform_zones,
    };
    let listeners = if let Some(dns) = managed(&resources.dns_resolver) {
        let mut listeners = BTreeSet::new();
        for (i, name) in dns.listen.iter().enumerate() {
            if !links.usable(name) {
                return Err(invalid(
                    format!("/resources/dns.resolver/listen/{i}"),
                    "the listener must name an existing, enabled interface",
                ));
            }
            if links.is_wan(name) {
                return Err(invalid(
                    format!("/resources/dns.resolver/listen/{i}"),
                    "the resolver cannot listen on a WAN interface",
                ));
            }
            listeners.insert(name);
        }
        Some(listeners)
    } else {
        None
    };
    let Some(filter) = managed(&resources.firewall_filter) else {
        if managed(&resources.firewall_nat).is_some() {
            return Err(invalid(NAT, "NAT needs a managed firewall filter"));
        }
        return Ok(json!({"nftables": []}));
    };
    let mut ruleset = Ruleset::new();
    ruleset.chain(INPUT, "filter", 0, default_policy(filter.default_input));
    ruleset.chain(OUTPUT, "filter", 0, "accept");
    ruleset.chain(FORWARD, "filter", 0, default_policy(filter.default_forward));

    for path in &policy.management {
        if !links.usable(&path.interface) {
            return Err(unsafe_path(format!(
                "management interface {} is unavailable",
                path.interface
            )));
        }
        if listeners.as_ref().is_some_and(|listeners| {
            path.ports.iter().any(|port| port.get() == DNS_PORT)
                && !listeners.contains(&path.interface)
        }) {
            return Err(unsafe_path(format!(
                "management port 53 on {} would bypass resolver isolation",
                path.interface
            )));
        }
        ruleset.management(path)?;
    }
    ruleset.drop_invalid();
    ruleset.accept(INPUT, [meta("iifname", "lo")]);
    if let Some(listeners) = listeners {
        ruleset.resolver(&listeners);
    }
    ruleset.accept_established();
    for (index, rule) in filter.rules.iter().enumerate() {
        ruleset.filter(
            &rule.matches,
            rule.action,
            rule.log.unwrap_or(false),
            &links,
            index,
        )?;
    }

    if let Some(nat) = managed(&resources.firewall_nat) {
        ruleset.chain(PREROUTING, "nat", -100, "accept");
        ruleset.chain(POSTROUTING, "nat", 100, "accept");
        for (index, forward) in nat.port_forwards.iter().enumerate() {
            let at = |field: &str| format!("{NAT}/port_forwards/{index}/{field}");
            let target: IpAddr = forward
                .target
                .as_str()
                .parse()
                .map_err(|_| invalid(at("target"), "invalid DNAT target address"))?;
            if target.is_unspecified()
                || target.is_multicast()
                || target.is_loopback()
                || matches!(target, IpAddr::V6(ip) if ip.to_ipv4_mapped().is_some())
            {
                return Err(invalid(
                    at("target"),
                    "DNAT needs a unicast target outside loopback",
                ));
            }
            let family = Family::of(target);
            let target = target.to_string();
            let iface = links.zone(&forward.from_zone, at("from_zone"))?;
            let incoming = meta("iifname", iface);
            let protocol = match forward.protocol {
                ForwardProtocol::Tcp => "tcp",
                ForwardProtocol::Udp => "udp",
            };
            let port = forward.port.get();
            let target_port = forward.target_port.get();
            // Limit the redirect to addresses assigned to this ingress interface.
            ruleset.rule(PREROUTING, [
                incoming.clone(),
                family.number(),
                header(protocol, "dport", port),
                cmp(json!({"fib": {"result": "type", "flags": ["daddr", "iif"]}}),
                    "==", json!("local")),
                json!({"dnat": {"family": family.header(), "addr": target, "port": target_port}}),
            ]);
            ruleset.accept(
                FORWARD,
                [
                    incoming,
                    header(family.header(), "daddr", target),
                    header(protocol, "dport", target_port),
                    ct("status", json!("dnat")),
                    cmp(
                        json!({"ct": {"key": "proto-dst", "dir": "original"}}),
                        "==",
                        json!(port),
                    ),
                ],
            );
        }
        for (index, zone) in nat.masquerade_zones.iter().enumerate() {
            let outgoing = links.zone(zone, format!("{NAT}/masquerade_zones/{index}"))?;
            // As on Gateway v0, outbound masquerading is IPv4 only.
            ruleset.rule(
                POSTROUTING,
                [
                    meta("oifname", outgoing),
                    Family::V4.number(),
                    json!({"masquerade": null}),
                ],
            );
        }
    }
    Ok(json!({"nftables": ruleset.objects}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use routerd_protocol::common::{MacAddr, NonEmpty, Port};

    fn names(values: &[&str]) -> Vec<IfName> {
        values
            .iter()
            .map(|name| IfName::new(*name).unwrap())
            .collect()
    }

    type Example = (
        Resources,
        LocalPolicy,
        Vec<IfName>,
        BTreeMap<ZoneName, Vec<IfName>>,
    );

    fn example() -> Example {
        let resources = serde_json::from_value(json!({
            "firewall.filter": {
                "managed": true,
                "default_forward": "drop",
                "default_input": "drop",
                "rules": [
                    {
                        "id": "00000000-0000-0000-0000-000000000001",
                        "match": {
                            "from_zone": "lan",
                            "to_zone": "wan",
                            "source": ["192.0.2.2/24", "192.0.2.5/32", "2001:db8::/64"],
                            "protocol": "tcp",
                            "destination_ports": [443, 80],
                        },
                        "action": "accept",
                    },
                    {
                        "id": "00000000-0000-0000-0000-000000000002",
                        "match": {"to_zone": "self", "protocol": "icmp"},
                        "action": "reject",
                        "log": true,
                        "description": "A description is not a directive.",
                    },
                ]
            },
            "firewall.nat": {
                "managed": true,
                "masquerade_zones": ["wan"],
                "port_forwards": [
                    {
                        "id": "00000000-0000-0000-0000-000000000003",
                        "from_zone": "wan",
                        "protocol": "tcp",
                        "port": 9443,
                        "target": "192.0.2.10",
                        "target_port": 443,
                    },
                    {
                        "id": "00000000-0000-0000-0000-000000000004",
                        "from_zone": "wan",
                        "protocol": "udp",
                        "port": 1194,
                        "target": "2001:db8::10",
                        "target_port": 1194,
                    }
                ]
            },
            "dns.resolver": {
                "managed": true,
                "listen": ["lan0"],
                "upstreams": [],
                "host_overrides": [],
                "domain_overrides": [],
            },
        }))
        .unwrap();
        let path = |name, address: Option<&str>, ports: &[u16], peer| ManagementPath {
            interface: IfName::new(name).unwrap(),
            hardware: MacAddr::new("02:00:00:00:00:01").unwrap(),
            address: address.map(|prefix| Prefix::new(prefix).unwrap()),
            ports: ports.iter().map(|port| Port::new(*port).unwrap()).collect(),
            peers: NonEmpty::new(vec![Prefix::new(peer).unwrap()]).unwrap(),
        };
        let policy = LocalPolicy {
            management: vec![
                path("lan0", Some("192.0.2.1/24"), &[443, 22], "192.0.2.0/24"),
                path("lan0", Some("2001:db8::1/64"), &[443], "2001:db8::/64"),
                path("wan0", None, &[], "203.0.113.1/32"),
            ],
        };
        let host = names(&["lan0", "wan0", "wan1"]);
        let zones = [
            (ZoneName::new("lan").unwrap(), names(&["lan0"])),
            (ZoneName::new("wan").unwrap(), names(&["wan1", "wan0"])),
        ]
        .into_iter()
        .collect();
        (resources, policy, host, zones)
    }

    fn expressions(ruleset: &Value, chain: &str) -> Vec<Vec<Value>> {
        ruleset["nftables"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|object| object["rule"]["chain"] == chain)
            .map(|object| object["rule"]["expr"].as_array().unwrap().clone())
            .collect()
    }

    #[test]
    fn management_rules_cover_both_directions_and_precede_all_other_verdicts() {
        let (resources, policy, host, zones) = example();
        let ruleset = compile(&resources, &policy, &host, &zones).unwrap();
        assert!(policy.check_ruleset(&ruleset.to_string()).is_empty());
        let input = expressions(&ruleset, INPUT);
        let output = expressions(&ruleset, OUTPUT);
        for (rules, key) in [(&input, "iifname"), (&output, "oifname")] {
            assert_eq!(rules[0][0], meta(key, "lan0"));
            assert_eq!(rules[1][0], meta(key, "lan0"));
            assert_eq!(rules[2][0], meta(key, "lan0"));
            assert_eq!(rules[3][0], meta(key, "wan0"));
            assert_eq!(
                rules[2][1],
                header(
                    "icmpv6",
                    "type",
                    json!({"set": ["nd-neighbor-solicit", "nd-neighbor-advert"]})
                )
            );
            for rule in rules.iter().take(4) {
                assert_eq!(rule.last(), Some(&json!({"accept": null})));
            }
        }
        assert_eq!(input[3][3], ct("state", json!("established")));
        assert_eq!(output[0][4], ct("state", json!("established")));
        assert_eq!(output[4][0], ct("state", json!("invalid")));
    }

    #[test]
    fn resolver_allows_loopback_and_checks_ingress_before_established() {
        let (mut resources, policy, host, zones) = example();
        let input = expressions(&compile(&resources, &policy, &host, &zones).unwrap(), INPUT);
        assert_eq!(input[4][0], ct("state", json!("invalid")));
        assert_eq!(input[5], [meta("iifname", "lo"), json!({"accept": null})]);
        for (offset, protocol) in [(6, "tcp"), (8, "udp")] {
            assert_eq!(
                input[offset],
                [
                    meta("iifname", "lan0"),
                    header(protocol, "dport", 53),
                    json!({"accept": null})
                ]
            );
            assert_eq!(
                input[offset + 1],
                [header(protocol, "dport", 53), json!({"drop": null})]
            );
        }
        assert_eq!(input[10][0], ct("state", json!(["established", "related"])));
        let mut conflicting = policy.clone();
        conflicting.management[2].ports.push(Port::new(53).unwrap());
        let error = compile(&resources, &conflicting, &host, &zones).unwrap_err();
        assert_eq!(error.code, ErrorCode::LocalPolicyViolation);
        if let Some(Section::Managed(dns)) = &mut resources.dns_resolver {
            dns.listen.push(IfName::new("wan0").unwrap());
        }
        let error = compile(&resources, &policy, &host, &zones).unwrap_err();
        assert_eq!(error.path(), Some("/resources/dns.resolver/listen/1"));
        resources.firewall_filter = Some(Section::Unmanaged);
        resources.firewall_nat = Some(Section::Unmanaged);
        let error = compile(&resources, &policy, &host, &zones).unwrap_err();
        assert_eq!(error.path(), Some("/resources/dns.resolver/listen/1"));
    }

    #[test]
    fn platform_dns_uses_document_rules_without_automatic_port_53_rules() {
        let (mut resources, mut policy, host, zones) = example();
        policy.management[2].ports.push(Port::new(53).unwrap());
        for dns in [None, Some(Section::Unmanaged)] {
            resources.dns_resolver = dns;
            let ruleset = compile(&resources, &policy, &host, &zones).unwrap();
            assert!(policy.check_ruleset(&ruleset.to_string()).is_empty());
            let input = expressions(&ruleset, INPUT);
            assert_eq!(input.len(), 8);
            assert_eq!(input[3][2], header("tcp", "dport", DNS_PORT));
            assert_eq!(input[4][0], ct("state", json!("invalid")));
            assert_eq!(input[5], [meta("iifname", "lo"), json!({"accept": null})]);
            assert_eq!(input[6][0], ct("state", json!(["established", "related"])));
        }
    }

    #[test]
    fn forwarding_uses_translated_and_original_tuple_and_preserves_filter_order() {
        let (resources, policy, host, zones) = example();
        let ruleset = compile(&resources, &policy, &host, &zones).unwrap();
        let pre = expressions(&ruleset, PREROUTING);
        assert_eq!(pre.len(), 2);
        assert_eq!(pre[0][0], meta("iifname", json!({"set": ["wan0", "wan1"]})));
        assert_eq!(pre[0][1], Family::V4.number());
        assert_eq!(pre[1][1], Family::V6.number());
        assert_eq!(
            pre[0][3],
            cmp(
                json!({"fib": {"result": "type", "flags": ["daddr", "iif"]}}),
                "==",
                json!("local")
            )
        );
        assert_eq!(
            pre[0][4],
            json!({"dnat": {"family": "ip", "addr": "192.0.2.10", "port": 443}})
        );
        assert_eq!(
            pre[1][4],
            json!({"dnat": {"family": "ip6", "addr": "2001:db8::10", "port": 1194}})
        );
        let post = expressions(&ruleset, POSTROUTING);
        assert_eq!(
            post,
            [vec![
                meta("oifname", json!({"set": ["wan0", "wan1"]})),
                Family::V4.number(),
                json!({"masquerade": null}),
            ]]
        );
        let forward = expressions(&ruleset, FORWARD);
        assert_eq!(forward.len(), 6);
        assert_eq!(
            forward[2][2],
            header(
                "ip",
                "saddr",
                json!({"prefix": {"addr": "192.0.2.0", "len": 24}})
            )
        );
        assert_eq!(
            forward[3][2],
            header(
                "ip6",
                "saddr",
                json!({"prefix": {"addr": "2001:db8::", "len": 64}})
            )
        );
        assert_eq!(
            forward[4],
            [
                meta("iifname", json!({"set": ["wan0", "wan1"]})),
                header("ip", "daddr", "192.0.2.10"),
                header("tcp", "dport", 443),
                ct("status", json!("dnat")),
                cmp(
                    json!({"ct": {"key": "proto-dst", "dir": "original"}}),
                    "==",
                    json!(9443)
                ),
                json!({"accept": null}),
            ]
        );
        let input = expressions(&ruleset, INPUT);
        assert_eq!(
            input.last().unwrap(),
            &[
                meta("l4proto", 1),
                Family::V4.number(),
                json!({"log": {"prefix": "panoptikon "}}),
                json!({"reject": {"type": "icmp", "expr": "port-unreachable"}}),
            ]
        );
        assert!(!ruleset.to_string().contains("description"));
    }

    #[test]
    fn reject_uses_the_family_selected_by_the_protocol_or_prefix() {
        let resources = serde_json::from_value(json!({
            "firewall.filter": {
                "managed": true, "default_forward": "drop", "default_input": "drop",
                "rules": [
                    {
                        "id": "00000000-0000-0000-0000-000000000001",
                        "match": {"source": ["192.0.2.0/24", "2001:db8::/64"]},
                        "action": "reject",
                    },
                    {
                        "id": "00000000-0000-0000-0000-000000000002",
                        "match": {"protocol": "icmpv6"},
                        "action": "reject",
                    },
                    {
                        "id": "00000000-0000-0000-0000-000000000003",
                        "match": {"protocol": "udp"},
                        "action": "reject",
                    },
                    {
                        "id": "00000000-0000-0000-0000-000000000004",
                        "match": {"protocol": "icmpv6"},
                        "action": "drop",
                    },
                    {
                        "id": "00000000-0000-0000-0000-000000000005",
                        "match": {"protocol": "icmp"},
                        "action": "accept",
                    },
                ],
            },
        }))
        .unwrap();
        let ruleset = compile(&resources, &LocalPolicy::default(), &[], &BTreeMap::new()).unwrap();
        let forward = expressions(&ruleset, FORWARD);
        let types: Vec<_> = forward
            .iter()
            .filter_map(|rule| rule.last()?["reject"]["type"].as_str())
            .collect();
        assert_eq!(types, ["icmp", "icmpv6", "icmpv6", "icmpx"]);
        assert_eq!(
            forward[6],
            [
                meta("l4proto", 58),
                Family::V6.number(),
                json!({"drop": null})
            ]
        );
        assert_eq!(
            forward[7],
            [
                meta("l4proto", 1),
                Family::V4.number(),
                json!({"accept": null})
            ]
        );
    }

    #[test]
    fn missing_interfaces_and_nat_without_filter_are_rejected() {
        let (mut resources, policy, mut host, zones) = example();
        host.pop();
        let error = compile(&resources, &policy, &host, &zones).unwrap_err();
        assert_eq!(
            error.path(),
            Some("/resources/firewall.filter/rules/0/match/to_zone")
        );
        resources.firewall_filter = None;
        let error = compile(&resources, &policy, &host, &zones).unwrap_err();
        assert_eq!(error.path(), Some(NAT));
        let empty = compile(&Resources::default(), &policy, &host, &zones).unwrap();
        assert_eq!(empty, json!({"nftables": []}));
    }
}
