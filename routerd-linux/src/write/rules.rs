//! What a document has to fit on this host.
//!
//! The engine has checked the rules between the sections of a document. It cannot know the
//! interfaces here, because they still belong to the platform.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr};

use routerd_protocol::common::{IfName, Ip};
use routerd_protocol::desired_state::{DhcpScope, DhcpV4, DnsResolver, Resources, Section};
use routerd_protocol::{ErrorCode, ProtocolError};

use super::render::{is_dnsmasq_keyword, upstream_port};
use crate::state::Link;

const DNS: &str = "/resources/dns.resolver";
const DHCP: &str = "/resources/dhcp.v4";
/// Unbound listens here.
const DNS_PORT: u16 = 53;

/// The findings for the sections that this adapter manages, in document order.
pub(super) fn check(resources: &Resources, links: &[Link]) -> Vec<ProtocolError> {
    let mut host = Host {
        links,
        findings: Vec::new(),
    };
    let dns = managed(&resources.dns_resolver);
    if let Some(dns) = dns {
        host.dns(dns);
    }
    if let Some(dhcp) = managed(&resources.dhcp_v4) {
        host.dhcp(dhcp, dns);
    }
    host.findings
}

fn managed<T>(section: &Option<Section<T>>) -> Option<&T> {
    match section {
        Some(Section::Managed(section)) => Some(section),
        Some(Section::Unmanaged) | None => None,
    }
}

fn parse(ip: &Ip) -> Option<IpAddr> {
    ip.as_str().parse().ok()
}

/// `None` also for an IPv4 address in the form of an IPv6 one, as in the engine. dnsmasq would
/// not take that form.
fn parse_v4(ip: &Ip) -> Option<Ipv4Addr> {
    match parse(ip)? {
        IpAddr::V4(ip) => Some(ip),
        IpAddr::V6(_) => None,
    }
}

/// An IPv4 network with room for clients.
#[derive(Clone, Copy)]
struct Subnet {
    network: u32,
    broadcast: u32,
}

impl Subnet {
    fn of(own: Ipv4Addr, length: u8) -> Option<Self> {
        // Two addresses are for the network, one is for the device.
        if length > 30 {
            return None;
        }
        let hosts = u32::MAX.checked_shr(length.into())?;
        Some(Self {
            network: u32::from(own) & !hosts,
            broadcast: u32::from(own) | hosts,
        })
    }

    /// Whether a client can have this address.
    fn has(&self, ip: Ipv4Addr) -> bool {
        self.network < u32::from(ip) && u32::from(ip) < self.broadcast
    }
}

struct Host<'a> {
    links: &'a [Link],
    findings: Vec<ProtocolError>,
}

impl<'a> Host<'a> {
    fn require(&mut self, ok: bool, path: impl FnOnce() -> String, message: &str) {
        if !ok {
            let finding = ProtocolError::at(ErrorCode::AdapterCheckFailed, path(), message);
            self.findings.push(finding);
        }
    }

    /// The link that a daemon listens on. Without an address on it no daemon would start.
    fn listener(&mut self, name: &IfName, path: impl Fn() -> String) -> Option<&'a Link> {
        // Both daemons would take such a name for an address.
        let is_address = name.as_str().parse::<IpAddr>().is_ok();
        self.require(
            !is_address,
            &path,
            "the name of the interface is an address",
        );
        let found = self.links.iter().find(|link| link.name == name.as_str());
        self.require(found.is_some(), &path, "the device has no such interface");
        let link = found?;
        self.require(link.enabled, &path, "the interface is down");
        self.require(
            !link.addresses.is_empty(),
            &path,
            "the interface has no address",
        );
        Some(link)
    }

    /// The address, with a finding if it is not one for DHCP.
    fn v4(&mut self, ip: &Ip, path: impl Fn() -> String) -> Option<Ipv4Addr> {
        let found = parse_v4(ip);
        self.require(
            found.is_some(),
            path,
            "DHCP for IPv4 needs an IPv4 address here",
        );
        found
    }

    fn is_own(&self, ip: IpAddr) -> bool {
        let mut own = self.links.iter().flat_map(|link| &link.addresses);
        ip.is_loopback() || own.any(|address| address.ip == ip)
    }

    fn dns_address(&mut self, ip: IpAddr, path: impl Fn() -> String) {
        self.require(
            !matches!(ip, IpAddr::V6(ip) if ip.to_ipv4_mapped().is_some()),
            path,
            "an IPv4 address has to be written as one",
        );
    }

    fn server(&mut self, ip: &Ip, port: u16, path: impl Fn() -> String) {
        let Some(ip) = parse(ip) else {
            return;
        };
        self.dns_address(ip, &path);
        self.require(
            !ip.is_unspecified() && !ip.is_multicast(),
            &path,
            "this is not the address of a server",
        );
        self.require(
            port != DNS_PORT || !self.is_own(ip),
            &path,
            "the resolver would ask itself",
        );
    }

    fn dns(&mut self, dns: &DnsResolver) {
        self.require(
            !dns.listen.is_empty(),
            || format!("{DNS}/listen"),
            "the resolver needs an interface to listen on",
        );
        let mut listed = BTreeSet::new();
        for (i, name) in dns.listen.iter().enumerate() {
            let path = || format!("{DNS}/listen/{i}");
            self.require(listed.insert(name), path, "the interface is listed twice");
            self.listener(name, path);
        }
        let encrypted = dns.upstreams.iter().filter(|u| u.tls_name.is_some());
        let encrypted = encrypted.count();
        self.require(
            encrypted == 0 || encrypted == dns.upstreams.len(),
            || format!("{DNS}/upstreams"),
            "encrypted and unencrypted upstream servers cannot be mixed",
        );
        for (i, upstream) in dns.upstreams.iter().enumerate() {
            let path = || format!("{DNS}/upstreams/{i}/address");
            self.server(&upstream.address, upstream_port(upstream), path);
        }
        for (i, domain) in dns.domain_overrides.iter().enumerate() {
            let port = domain.port.map_or(DNS_PORT, |port| port.get());
            let path = || format!("{DNS}/domain_overrides/{i}/server");
            self.server(&domain.server, port, path);
        }
        for (i, host) in dns.host_overrides.iter().enumerate() {
            for (j, address) in host.addresses.iter().enumerate() {
                if let Some(ip) = parse(address) {
                    self.dns_address(ip, || format!("{DNS}/host_overrides/{i}/addresses/{j}"));
                }
            }
        }
    }

    fn dhcp(&mut self, dhcp: &DhcpV4, dns: Option<&DnsResolver>) {
        let mut ranges: Vec<(u32, u32)> = Vec::new();
        let mut reserved = BTreeSet::new();
        for (i, scope) in dhcp.scopes.iter().enumerate() {
            let path = |field: &str| format!("{DHCP}/scopes/{i}/{field}");
            let ends = parse_v4(&scope.range_start).zip(parse_v4(&scope.range_end));
            // The engine reports a range that is not IPv4 or ends before it starts.
            let Some((start, end)) = ends.filter(|(start, end)| start <= end) else {
                continue;
            };
            let (first, last) = (u32::from(start), u32::from(end));
            self.require(
                !ranges.iter().any(|(a, b)| first <= *b && *a <= last),
                || path("range_start"),
                "the range overlaps the one of another scope",
            );
            ranges.push((first, last));
            for (j, reservation) in scope.reservations.iter().enumerate() {
                let path = |field: &str| path(&format!("reservations/{j}/{field}"));
                if let Some(ip) = self.v4(&reservation.ip, || path("ip")) {
                    self.require(
                        reserved.insert(ip),
                        || path("ip"),
                        "the address is reserved twice",
                    );
                }
                let name = reservation.hostname.as_ref().map(|name| name.as_str());
                self.require(
                    !name.is_some_and(is_dnsmasq_keyword),
                    || path("hostname"),
                    "dnsmasq would not take this for a name",
                );
            }
            // Without a ping dnsmasq would not notice that somebody has the address.
            let gateway = scope.gateway.as_ref();
            let gateway = gateway.and_then(|ip| self.v4(ip, || path("gateway")));
            self.require(
                !gateway.is_some_and(|ip| (start..=end).contains(&ip)),
                || path("gateway"),
                "a client could get the address of the gateway",
            );
            let mut own = self.links.iter().flat_map(|link| &link.addresses);
            let has_own = own.any(|own| match own.ip {
                IpAddr::V4(ip) => (start..=end).contains(&ip),
                IpAddr::V6(_) => false,
            });
            self.require(
                !has_own,
                || path("range_start"),
                "the range has an address of this device",
            );
            if let Some(link) = self.listener(&scope.interface, || path("interface")) {
                self.scope(scope, link, (start, end), &path);
            }
            for (j, server) in scope.dns_servers.iter().flatten().enumerate() {
                self.dns_server(server, dns, || path(&format!("dns_servers/{j}")));
            }
        }
    }

    /// The addresses of a scope against those of its interface.
    fn scope(
        &mut self,
        scope: &DhcpScope,
        link: &Link,
        (start, end): (Ipv4Addr, Ipv4Addr),
        path: &dyn Fn(&str) -> String,
    ) {
        let subnets = link
            .addresses
            .iter()
            .filter_map(|address| match address.ip {
                IpAddr::V4(ip) => Subnet::of(ip, address.prefix_length),
                IpAddr::V6(_) => None,
            });
        let subnet = subnets.into_iter().find(|s| s.has(start) && s.has(end));
        self.require(
            subnet.is_some(),
            || path("range_start"),
            "the range is outside the prefixes of the interface",
        );
        let Some(subnet) = subnet else {
            return;
        };
        // What is not IPv4 has a finding already.
        if let Some(gateway) = scope.gateway.as_ref().and_then(parse_v4) {
            self.require(
                subnet.has(gateway),
                || path("gateway"),
                "the gateway is outside the prefix of the range",
            );
        }
        for (j, reservation) in scope.reservations.iter().enumerate() {
            let Some(ip) = parse_v4(&reservation.ip) else {
                continue;
            };
            let path = || path(&format!("reservations/{j}/ip"));
            self.require(
                subnet.has(ip),
                path,
                "the address is outside the prefix of the range",
            );
            let own = self.is_own(ip.into());
            self.require(!own, path, "the device itself has this address");
        }
    }

    /// Clients that are sent to this device need a resolver there.
    fn dns_server(&mut self, server: &Ip, dns: Option<&DnsResolver>, path: impl Fn() -> String) {
        let Some(ip) = self.v4(server, &path).map(IpAddr::V4) else {
            return;
        };
        // dnsmasq replaces 0.0.0.0 with its own address.
        self.require(
            !ip.is_unspecified() && !ip.is_loopback() && !ip.is_multicast(),
            &path,
            "clients cannot ask this address",
        );
        // Without the section nobody here knows where the platform answers.
        let Some(dns) = dns else {
            return;
        };
        let holds = |link: &&Link| link.addresses.iter().any(|address| address.ip == ip);
        let holder = self.links.iter().find(holds);
        let listens = |link: &Link| dns.listen.iter().any(|name| name.as_str() == link.name);
        self.require(
            holder.is_none_or(listens),
            &path,
            "the resolver of this device does not listen on this address",
        );
    }
}
