//! Cross-resource rules that no single daemon can check.
//!
//! A name that belongs to a section the platform owns cannot be judged here. The
//! adapter compares those with what exists on the device.

use std::collections::BTreeSet;

use routerd_protocol::common::{IfName, Ip, ZoneName};
use routerd_protocol::desired_state::{Interfaces, IpProtocol, Resources};
use routerd_protocol::{ErrorCode, ProtocolError};

use crate::net::Net;
use crate::policy::SELF_ZONE;
use crate::sections::managed;

struct Findings(Vec<ProtocolError>);

impl Findings {
    fn add(&mut self, path: impl Into<String>, message: impl Into<String>) {
        self.0
            .push(ProtocolError::at(ErrorCode::SchemaInvalid, path, message));
    }

    fn require(&mut self, ok: bool, path: impl FnOnce() -> String, message: &str) {
        if !ok {
            self.add(path(), message);
        }
    }
}

/// Findings of all rules, in document order.
pub(crate) fn check(resources: &Resources) -> Vec<ProtocolError> {
    let mut found = Findings(Vec::new());
    let names = known_interfaces(resources);
    let zones: Option<BTreeSet<&ZoneName>> = managed(&resources.interfaces)
        .map(|section| section.items.iter().map(|item| &item.zone).collect());
    let known = |name: &IfName| names.as_ref().is_none_or(|names| names.contains(name));
    let known_zone = |zone: &ZoneName| zones.as_ref().is_none_or(|zones| zones.contains(zone));

    if let Some(section) = managed(&resources.interfaces) {
        interfaces(section, &mut found);
    }
    routes(resources, &known, &mut found);
    if let Some(pppoe) = managed(&resources.wan_pppoe) {
        const PATH: &str = "/resources/wan.pppoe";
        let is_item = |name: &IfName| {
            managed(&resources.interfaces).is_some_and(|s| s.items.iter().any(|i| i.name == *name))
        };
        found.require(
            pppoe.parent != pppoe.interface && known(&pppoe.parent),
            || format!("{PATH}/parent"),
            "the parent interface does not exist",
        );
        found.require(
            !is_item(&pppoe.interface),
            || format!("{PATH}/interface"),
            "the name is used by another interface",
        );
    }
    filter(resources, &known_zone, &mut found);
    nat(resources, &known_zone, &mut found);
    dhcp(resources, &known, &mut found);
    dns(resources, &known, &mut found);
    found.0
}

/// Names a document may refer to. `None` if part of them belongs to the platform.
fn known_interfaces(resources: &Resources) -> Option<BTreeSet<&IfName>> {
    let items = managed(&resources.interfaces)?;
    let pppoe = managed(&resources.wan_pppoe)?;
    Some(
        items
            .items
            .iter()
            .map(|item| &item.name)
            .chain([&pppoe.interface])
            .collect(),
    )
}

fn interfaces(section: &Interfaces, found: &mut Findings) {
    let path = |i: usize, field: &str| format!("/resources/interfaces/items/{i}/{field}");
    let by_name = |name: &IfName| section.items.iter().find(|item| item.name == *name);
    let mut names = BTreeSet::new();
    let mut used: Vec<Net> = Vec::new();

    for (i, item) in section.items.iter().enumerate() {
        found.require(
            names.insert(&item.name),
            || path(i, "name"),
            "the interface is listed twice",
        );
        found.require(
            item.zone.as_str() != SELF_ZONE,
            || path(i, "zone"),
            "self is the device and not a zone",
        );
        found.require(
            item.vlan.is_none() || item.parent.is_some(),
            || path(i, "vlan"),
            "a VLAN needs a parent",
        );
        if let Some(parent) = &item.parent {
            // A parent without a parent of its own also rules out a cycle.
            let parent = by_name(parent).filter(|p| p.parent.is_none());
            found.require(
                parent.is_some(),
                || path(i, "parent"),
                "the parent must be a listed interface without a parent",
            );
            let fits = parent
                .and_then(|p| p.mtu)
                .zip(item.mtu)
                .is_none_or(|(parent, own)| own <= parent);
            found.require(fits, || path(i, "mtu"), "larger than the MTU of the parent");
        }
        for net in item.addresses.iter().filter_map(Net::parse) {
            found.require(
                !used.iter().any(|other| other.overlaps(&net)),
                || path(i, "addresses"),
                "the prefix overlaps another one",
            );
            used.push(net);
        }
    }
}

fn routes(resources: &Resources, known: &dyn Fn(&IfName) -> bool, found: &mut Findings) {
    let Some(section) = managed(&resources.routes) else {
        return;
    };
    let mut seen: Vec<(Net, Option<u32>)> = Vec::new();
    for (i, route) in section.items.iter().enumerate() {
        let path = |field: &str| format!("/resources/routes/items/{i}{field}");
        if let Some(interface) = &route.interface {
            found.require(
                known(interface),
                || path("/interface"),
                "the interface does not exist",
            );
        }
        let Some(destination) = Net::parse(&route.destination) else {
            continue;
        };
        found.require(
            !seen.iter().any(|(net, metric)| {
                *metric == route.metric && net.len == destination.len && net.contains(&destination)
            }),
            || path("/destination"),
            "another route has the same destination and metric",
        );
        seen.push((destination, route.metric));

        let Some(via) = route.via.as_ref().and_then(Net::host) else {
            continue;
        };
        found.require(
            via.is_v4() == destination.is_v4(),
            || path("/via"),
            "the next hop belongs to another address family",
        );
        // Without an interface in the document the next hop cannot be judged here.
        let Some(interfaces) = managed(&resources.interfaces) else {
            continue;
        };
        let mut candidates = interfaces
            .items
            .iter()
            .filter(|item| {
                route
                    .interface
                    .as_ref()
                    .is_none_or(|name| *name == item.name)
            })
            .peekable();
        if candidates.peek().is_some() {
            let on_link = candidates
                .filter(|item| item.enabled)
                .flat_map(|item| item.addresses.iter().filter_map(Net::parse))
                .any(|net| net.contains(&via));
            found.require(on_link, || path("/via"), "the next hop is not on-link");
        }
    }
}

fn filter(resources: &Resources, known: &dyn Fn(&ZoneName) -> bool, found: &mut Findings) {
    let Some(section) = managed(&resources.firewall_filter) else {
        return;
    };
    let mut ids = BTreeSet::new();
    for (i, rule) in section.rules.iter().enumerate() {
        let path = |field: &str| format!("/resources/firewall.filter/rules/{i}/{field}");
        found.require(
            ids.insert(&rule.id),
            || path("id"),
            "another rule has this ID",
        );
        let matches = &rule.matches;
        found.require(
            matches
                .from_zone
                .as_ref()
                .is_none_or(|z| z.as_str() != SELF_ZONE && known(z)),
            || path("match/from_zone"),
            "the zone does not exist",
        );
        found.require(
            matches
                .to_zone
                .as_ref()
                .is_none_or(|z| z.as_str() == SELF_ZONE || known(z)),
            || path("match/to_zone"),
            "the zone does not exist",
        );
        found.require(
            matches.destination_ports.is_none()
                || matches!(
                    matches.protocol,
                    Some(IpProtocol::Tcp) | Some(IpProtocol::Udp)
                ),
            || path("match/destination_ports"),
            "ports need protocol tcp or udp",
        );
    }
}

fn nat(resources: &Resources, known: &dyn Fn(&ZoneName) -> bool, found: &mut Findings) {
    let Some(section) = managed(&resources.firewall_nat) else {
        return;
    };
    const PATH: &str = "/resources/firewall.nat";
    let usable = |zone: &ZoneName| zone.as_str() != SELF_ZONE && known(zone);
    for (i, zone) in section.masquerade_zones.iter().enumerate() {
        found.require(
            usable(zone),
            || format!("{PATH}/masquerade_zones/{i}"),
            "the zone does not exist",
        );
    }
    let mut ids = BTreeSet::new();
    let mut entries = Vec::new();
    for (i, forward) in section.port_forwards.iter().enumerate() {
        let path = |field: &str| format!("{PATH}/port_forwards/{i}/{field}");
        found.require(
            ids.insert(&forward.id),
            || path("id"),
            "another port forward has this ID",
        );
        found.require(
            usable(&forward.from_zone),
            || path("from_zone"),
            "the zone does not exist",
        );
        let entry = (&forward.from_zone, forward.protocol, forward.port);
        found.require(
            !entries.contains(&entry),
            || path("port"),
            "the port is forwarded twice",
        );
        entries.push(entry);
    }
}

fn dhcp(resources: &Resources, known: &dyn Fn(&IfName) -> bool, found: &mut Findings) {
    let Some(section) = managed(&resources.dhcp_v4) else {
        return;
    };
    let mut served = BTreeSet::new();
    for (i, scope) in section.scopes.iter().enumerate() {
        let path = |field: &str| format!("/resources/dhcp.v4/scopes/{i}/{field}");
        found.require(
            known(&scope.interface),
            || path("interface"),
            "the interface does not exist",
        );
        found.require(
            served.insert(&scope.interface),
            || path("interface"),
            "the interface has two scopes",
        );
        let host = |ip: &Ip| Net::host(ip).filter(Net::is_v4);
        let (Some(start), Some(end)) = (host(&scope.range_start), host(&scope.range_end)) else {
            found.add(path("range_start"), "the range must be IPv4");
            continue;
        };
        found.require(
            start.address() <= end.address(),
            || path("range_end"),
            "the range ends before it starts",
        );
        for (j, server) in scope.dns_servers.iter().flatten().enumerate() {
            found.require(
                host(server).is_some(),
                || path(&format!("dns_servers/{j}")),
                "DHCP for IPv4 can only name IPv4 servers",
            );
        }
        if let Some(interface) = managed(&resources.interfaces)
            .and_then(|s| s.items.iter().find(|item| item.name == scope.interface))
        {
            let subnet = interface
                .addresses
                .iter()
                .filter_map(Net::parse)
                .find(|net| net.contains(&start));
            let inside = |ip: &Net| subnet.is_some_and(|net| net.contains(ip));
            found.require(
                inside(&start) && inside(&end),
                || path("range_start"),
                "the range is outside the prefixes of the interface",
            );
            if let Some(gateway) = &scope.gateway {
                found.require(
                    host(gateway).is_some_and(|ip| inside(&ip)),
                    || path("gateway"),
                    "the gateway is outside the prefix of the range",
                );
            }
            for (j, reservation) in scope.reservations.iter().enumerate() {
                found.require(
                    host(&reservation.ip).is_some_and(|ip| inside(&ip)),
                    || path(&format!("reservations/{j}/ip")),
                    "the address is outside the prefix of the range",
                );
            }
        }
        let (mut macs, mut ips) = (BTreeSet::new(), BTreeSet::new());
        for (j, reservation) in scope.reservations.iter().enumerate() {
            let ip = host(&reservation.ip).map(|ip| ip.address());
            found.require(
                macs.insert(&reservation.mac) && ips.insert(ip),
                || path(&format!("reservations/{j}")),
                "the MAC or IP address is reserved twice",
            );
        }
    }
}

fn dns(resources: &Resources, known: &dyn Fn(&IfName) -> bool, found: &mut Findings) {
    let Some(section) = managed(&resources.dns_resolver) else {
        return;
    };
    const PATH: &str = "/resources/dns.resolver";
    for (i, name) in section.listen.iter().enumerate() {
        found.require(
            known(name),
            || format!("{PATH}/listen/{i}"),
            "the interface does not exist",
        );
    }
    let mut names = BTreeSet::new();
    for (i, host) in section.host_overrides.iter().enumerate() {
        found.require(
            names.insert(&host.name),
            || format!("{PATH}/host_overrides/{i}/name"),
            "the name has two overrides",
        );
    }
    let mut domains = BTreeSet::new();
    for (i, domain) in section.domain_overrides.iter().enumerate() {
        found.require(
            domains.insert(&domain.domain),
            || format!("{PATH}/domain_overrides/{i}/domain"),
            "the domain has two overrides",
        );
    }
}
