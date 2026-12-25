//! The state in the form of the contract.
//!
//! A section is described only if the contract has a field for everything that is set. A
//! section that is almost right would be wrong, and nobody could see it.

use std::collections::BTreeMap;
use std::fmt::Display;
use std::net::{IpAddr, Ipv4Addr};

use routerd_engine::canonical::digest;
use routerd_protocol::common::{
    DnsName, HostName, IfName, Ip, Label, MacAddr, NonEmpty, Port, Prefix, ResourceKind, Uuid,
    ZoneName,
};
use routerd_protocol::desired_state::{
    DhcpReservation, DhcpScope, DhcpV4, DnsResolver, DnsUpstream, DomainOverride, ForwardProtocol,
    HostOverride, Interface, Interfaces, LeaseSeconds, Mtu, Nat, PortForward, Resources, Section,
    VlanId,
};
use routerd_protocol::desired_state::{Route as ContractRoute, Routes};
use routerd_protocol::ProtocolError;
use serde_json::json;

use crate::state::{Address, LogicalInterface, OpenWrtState};
use crate::system::{ProbeError, SystemFile, Tool};
use crate::uci::{UciPackage, UciSection};

/// Zone of an interface that is in no zone of `fw4`. The schema wants one.
pub const UNASSIGNED_ZONE: &str = "unassigned";

/// In the contract this is the device and not a zone.
const SELF_ZONE: &str = "self";
/// Routing table `main` of the kernel.
const MAIN_TABLE: u32 = 254;
/// Route type `unicast` of the kernel.
const UNICAST: u32 = 1;

/// Why a section is not described.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Gap {
    Unreadable(ProbeError),
    /// It can be read, and the contract has no form for it.
    Inexpressible(String),
}

impl From<ProbeError> for Gap {
    fn from(error: ProbeError) -> Self {
        Self::Unreadable(error)
    }
}

type Described<T> = Result<T, Gap>;

/// `place` is the name of a section. A value never gets into the text.
fn gap<T>(place: impl Display, why: impl Display) -> Described<T> {
    Err(Gap::Inexpressible(format!("{place}: {why}")))
}

fn fits<T>(value: Result<T, ProtocolError>, place: &UciSection, option: &str) -> Described<T> {
    value.or_else(|_| gap(&place.name, format!("the value of {option} has no form")))
}

/// A list whose entries stand alone, and what is not in it.
struct Partial<T> {
    items: Vec<T>,
    left_out: Vec<String>,
}

/// A PPPoE interface. The contract wants names of secret slots, and UCI has the secrets
/// themselves, so this is only here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PppoeSession {
    /// Name of the interface in UCI.
    pub name: String,
    pub parent: Option<String>,
    /// The PPP device, while the session is up.
    pub device: Option<String>,
    pub up: bool,
    pub has_username: bool,
    pub has_password: bool,
}

struct Zone {
    name: String,
    networks: Vec<String>,
    devices: Vec<String>,
}

/// UCI accepts these words. Another one is not a guess of this adapter.
fn flag(section: &UciSection, option: &str, default: bool) -> Described<bool> {
    match section.get(option) {
        None if section.list(option).is_empty() => Ok(default),
        Some("1" | "on" | "true" | "yes" | "enabled") => Ok(true),
        Some("0" | "off" | "false" | "no" | "disabled") => Ok(false),
        _ => gap(&section.name, format!("{option} is no yes or no")),
    }
}

fn required<'a>(section: &'a UciSection, option: &str) -> Described<&'a str> {
    match section.get(option) {
        Some(value) => Ok(value),
        None => gap(&section.name, format!("{option} is not one value")),
    }
}

fn only(section: &UciSection, known: &[&str]) -> Described<()> {
    match section.options().find(|option| !known.contains(option)) {
        None => Ok(()),
        Some(option) => gap(&section.name, format!("option {option} has no field")),
    }
}

fn only_kinds(package: &UciPackage, known: &[&str]) -> Described<()> {
    match package
        .sections
        .iter()
        .find(|s| !known.contains(&s.kind.as_str()))
    {
        None => Ok(()),
        Some(other) => gap(
            &other.name,
            format!("a section of type {} has no form", other.kind),
        ),
    }
}

fn readable<T>(part: &Result<T, ProbeError>) -> Described<&T> {
    part.as_ref().map_err(|error| Gap::from(error.clone()))
}

fn prefix(address: Address) -> Result<Prefix, ProtocolError> {
    Prefix::new(format!("{}/{}", address.ip, address.prefix_length))
}

/// The device of an interface, also while it is down.
fn device_of(interface: &LogicalInterface) -> Option<String> {
    if let Some(device) = &interface.l3_device {
        return Some(device.clone());
    }
    if interface.proto.as_deref() == Some("pppoe") {
        // `device` is the Ethernet device, and this is the name that `netifd` uses.
        return Some(format!("pppoe-{}", interface.name));
    }
    interface.device.clone()
}

/// Parent and ID, as `netifd` reads them from a name such as `eth0.20`.
fn vlan_name(name: &str) -> Option<(&str, u16)> {
    let (parent, id) = name.rsplit_once('.')?;
    let digits = !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit());
    digits.then(|| Some((parent, id.parse().ok()?)))?
}

/// A stable ID for something that has none in UCI.
fn derived_id(of: &serde_json::Value) -> Result<Uuid, ProtocolError> {
    let hex = digest(of)?;
    let hex = hex.as_str();
    // Version 8 is for IDs like this one.
    Uuid::new(format!(
        "{}-{}-8{}-8{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..32]
    ))
}

fn mask(length: u8) -> u32 {
    u32::MAX
        .checked_shl(32 - u32::from(length))
        .unwrap_or_default()
}

/// First and last address of a pool, with the limits that `ipcalc.sh` of OpenWrt has:
/// the pool ends with the subnet and does not start or end with the router itself.
fn pool(router: Ipv4Addr, length: u8, start: u32, limit: u32) -> Option<(Ipv4Addr, Ipv4Addr)> {
    let router = u64::from(u32::from(router));
    let mask = u64::from(mask(length));
    let host = u64::from(u32::MAX) ^ mask;
    let network = router & mask;
    let (lowest, highest) = match length {
        ..=30 => (network + 1, network + host - 1),
        31 => (network, network + host),
        _ => (network, network),
    };
    let mut first = (network | (u64::from(start) & host)).max(lowest);
    if first == router {
        first += 1;
    }
    let mut last = (first + u64::from(limit)).checked_sub(1)?.min(highest);
    if last == router {
        last = last.checked_sub(1)?;
    }
    let ip = |address: u64| u32::try_from(address).ok().map(Ipv4Addr::from);
    (first <= last).then_some((ip(first)?, ip(last)?))
}

fn number(section: &UciSection, option: &str, default: u32) -> Described<u32> {
    match section.get(option) {
        None if section.list(option).is_empty() => Ok(default),
        Some(value) if value.bytes().all(|b| b.is_ascii_digit()) => match value.parse() {
            Ok(value) => Ok(value),
            Err(_) => gap(&section.name, format!("{option} is too large")),
        },
        _ => gap(&section.name, format!("{option} is no number")),
    }
}

/// `12h`, `30m`, `3600` and so on, as `dnsmasq` reads them.
fn lease_seconds(text: &str) -> Option<LeaseSeconds> {
    if text == "infinite" {
        return LeaseSeconds::new(u32::MAX).ok();
    }
    let (value, unit) = match text.strip_suffix(['s', 'm', 'h', 'd', 'w']) {
        Some(value) => (value, text.as_bytes()[value.len()]),
        None => (text, b's'),
    };
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let factor = match unit {
        b's' => 1,
        b'm' => 60,
        b'h' => 60 * 60,
        b'd' => 24 * 60 * 60,
        _ => 7 * 24 * 60 * 60,
    };
    LeaseSeconds::new(value.parse::<u32>().ok()?.checked_mul(factor)?).ok()
}

/// `address` or `address#port`
fn server(text: &str) -> Option<(Ip, Option<Port>)> {
    let (address, port) = match text.split_once('#') {
        Some((address, port)) => (address, Some(Port::new(port.parse().ok()?).ok()?)),
        None => (text, None),
    };
    Some((Ip::new(address).ok()?, port))
}

/// Options of a `dnsmasq` section that this adapter understands, or that change nothing
/// the contract describes.
const DNSMASQ_OPTIONS: &[&str] = &[
    "authoritative",
    "boguspriv",
    "cachesize",
    "dnssec",
    "domain",
    "domainneeded",
    "ednspacket_max",
    "expandhosts",
    "filter_a",
    "filter_aaaa",
    "filterwin2k",
    "interface",
    "leasefile",
    "local",
    "localise_queries",
    "localservice",
    "nonegcache",
    "nonwildcard",
    "noresolv",
    "notinterface",
    "readethers",
    "rebind_domain",
    "rebind_localhost",
    "rebind_protection",
    "resolvfile",
    "server",
];

/// Of a pool. The options for IPv6 belong to no v1 resource.
const POOL_OPTIONS: &[&str] = &[
    "dhcp_option",
    "dhcpv4",
    "dhcpv6",
    "domain",
    "force",
    "ignore",
    "interface",
    "leasetime",
    "limit",
    "ndp",
    "ra",
    "ra_default",
    "ra_flags",
    "ra_management",
    "ra_slaac",
    "start",
];

const HOST_OPTIONS: &[&str] = &["dns", "duid", "enable", "hostid", "ip", "mac", "name"];

const REDIRECT_OPTIONS: &[&str] = &[
    "dest",
    "dest_ip",
    "dest_port",
    "enabled",
    "family",
    "name",
    "proto",
    "src",
    "src_dport",
    "target",
];

impl OpenWrtState {
    /// The state in the form of the contract. A section that cannot be read or has no
    /// form is `Unmanaged`, see [`undescribed`](Self::undescribed).
    pub fn resources(&self) -> Resources {
        fn section<T>(described: Described<T>) -> Option<Section<T>> {
            Some(described.map_or(Section::Unmanaged, Section::Managed))
        }
        Resources {
            interfaces: section(
                self.interface_items()
                    .map(|p| Interfaces { items: p.items }),
            ),
            routes: section(self.route_items().map(|p| Routes { items: p.items })),
            wan_pppoe: match self.pppoe() {
                Ok(()) => None,
                Err(_) => Some(Section::Unmanaged),
            },
            firewall_filter: section(self.filter().map(|never| match never {})),
            firewall_nat: section(self.nat()),
            dhcp_v4: section(self.dhcp_v4()),
            dns_resolver: section(self.dns()),
        }
    }

    /// Everything that is not in [`resources`](Self::resources), with the reason. For
    /// interfaces and routes it can be a single entry, for the others it is the section.
    pub fn undescribed(&self) -> Vec<(ResourceKind, String)> {
        ResourceKind::ALL
            .into_iter()
            .flat_map(|kind| {
                let reasons = match self.gap(kind) {
                    Some(Gap::Unreadable(error)) => vec![error.to_string()],
                    Some(Gap::Inexpressible(why)) => vec![why],
                    None => match kind {
                        ResourceKind::Interfaces => self
                            .interface_items()
                            .map_or(Vec::new(), |partial| partial.left_out),
                        ResourceKind::Routes => self
                            .route_items()
                            .map_or(Vec::new(), |partial| partial.left_out),
                        _ => Vec::new(),
                    },
                };
                reasons.into_iter().map(move |reason| (kind, reason))
            })
            .collect()
    }

    /// Why a resource cannot be read at all.
    pub(crate) fn unreadable(&self, kind: ResourceKind) -> Option<ProbeError> {
        match self.gap(kind) {
            Some(Gap::Unreadable(error)) => Some(error),
            _ => None,
        }
    }

    fn gap(&self, kind: ResourceKind) -> Option<Gap> {
        match kind {
            ResourceKind::Interfaces => self.interface_items().err(),
            ResourceKind::Routes => self.route_items().err(),
            ResourceKind::WanPppoe => self.pppoe().err(),
            ResourceKind::FirewallFilter => self.filter().err(),
            ResourceKind::FirewallNat => self.nat().err(),
            ResourceKind::DhcpV4 => self.dhcp_v4().err(),
            ResourceKind::DnsResolver => self.dns().err(),
        }
    }

    fn need(&self, tool: Tool) -> Described<()> {
        if self.installed.contains(&tool) {
            Ok(())
        } else {
            Err(ProbeError::Missing(tool.name()).into())
        }
    }

    /// Without `fw4` there are none.
    fn zones(&self) -> Described<Vec<Zone>> {
        if self.need(Tool::Fw4).is_err() {
            return Ok(Vec::new());
        }
        let mut zones = Vec::new();
        for zone in readable(&self.firewall)?.of_kind("zone") {
            if !flag(zone, "enabled", true)? {
                continue;
            }
            if zone.options().any(|option| option == "subnet") {
                return gap(&zone.name, "a zone of addresses has no form");
            }
            let words = |option| zone.words(option).map(str::to_owned).collect::<Vec<_>>();
            let (networks, devices) = (words("network"), words("device"));
            let is_plain = |name: &String| {
                name.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-@".contains(&b))
            };
            if !networks.iter().chain(&devices).all(is_plain) {
                return gap(&zone.name, "a pattern for interfaces has no form");
            }
            zones.push(Zone {
                name: required(zone, "name")?.to_owned(),
                networks,
                devices,
            });
        }
        Ok(zones)
    }

    /// One entry per device, because the contract has no name for `wan` and `wan6` on it.
    fn interface_items(&self) -> Described<Partial<Interface>> {
        self.need(Tool::Netifd)?;
        let interfaces = readable(&self.interfaces)?;
        readable(&self.devices)?;
        let zones = self.zones()?;
        let mut devices: Vec<(String, Vec<&LogicalInterface>)> = Vec::new();
        let mut left_out = Vec::new();
        for interface in interfaces {
            let Some(device) = device_of(interface) else {
                left_out.push(format!("{}: it has no device", interface.name));
                continue;
            };
            match devices.iter_mut().find(|(name, _)| *name == device) {
                Some((_, users)) => users.push(interface),
                None => devices.push((device, vec![interface])),
            }
        }
        let mut items = Vec::new();
        for (device, users) in &devices {
            match self.interface(device, users, &zones) {
                Ok(item) => items.push(item),
                Err(why) => left_out.push(format!("{}: {why}", users[0].name)),
            }
        }
        Ok(Partial { items, left_out })
    }

    fn interface(
        &self,
        device: &str,
        users: &[&LogicalInterface],
        zones: &[Zone],
    ) -> Result<Interface, &'static str> {
        let name = IfName::new(device).map_err(|_| "the device name has no form")?;
        let known = self.devices.as_ref().ok().and_then(|all| all.get(device));
        let vlan = match known.map(|known| (known.kind.as_deref(), known)) {
            Some((Some("8021q"), known)) => Some(
                known
                    .parent
                    .as_deref()
                    .zip(known.vlan_id)
                    .ok_or("a VLAN without its parent or ID")?,
            ),
            Some((Some("8021ad"), _)) => return Err("an 802.1ad VLAN has no form"),
            // Made by `netifd` because of its name, or not there yet.
            Some((Some("VLAN"), _)) | None => vlan_name(device),
            Some(_) => None,
        };
        let (parent, vlan) = match vlan {
            None => (None, None),
            Some((parent, id)) => (
                Some(IfName::new(parent).map_err(|_| "the parent has no form")?),
                Some(VlanId::new(id).map_err(|_| "the VLAN ID has no form")?),
            ),
        };
        let mut found = zones.iter().filter(|zone| {
            zone.devices.iter().any(|name| name == device)
                || users.iter().any(|user| zone.networks.contains(&user.name))
        });
        let zone = found
            .next()
            .map_or(UNASSIGNED_ZONE, |zone| zone.name.as_str());
        if found.next().is_some() {
            return Err("the device is in two zones");
        }
        let addresses = users
            .iter()
            .flat_map(|user| &user.addresses)
            .map(|address| prefix(*address))
            .collect::<Result<_, _>>()
            .map_err(|_| "an address has no form")?;
        Ok(Interface {
            name,
            parent,
            vlan,
            zone: zone_name(zone).ok_or("the zone name has no form")?,
            addresses,
            // Loopback has 65536, which is no value of the contract.
            mtu: known
                .and_then(|known| u16::try_from(known.mtu?).ok())
                .and_then(|mtu| Mtu::new(mtu).ok()),
            enabled: users.iter().any(|user| user.up),
        })
    }

    fn route_items(&self) -> Described<Partial<ContractRoute>> {
        self.need(Tool::Netifd)?;
        let (mut items, mut left_out) = (Vec::new(), Vec::new());
        for interface in readable(&self.interfaces)?.iter().filter(|i| i.up) {
            for route in &interface.routes {
                let mut leave = |why| left_out.push(format!("{}: {why}", interface.name));
                if route.source_limited {
                    leave("a route for some source addresses has no form");
                    continue;
                }
                if route.table.is_some_and(|table| table != MAIN_TABLE)
                    || route.kind.is_some_and(|kind| kind != UNICAST)
                {
                    leave("a route of another table or type has no form");
                    continue;
                }
                let device = interface.l3_device.as_deref().map(IfName::new);
                let via = route.via.map(|via| Ip::new(via.to_string())).transpose();
                let (Some(Ok(device)), Ok(destination), Ok(via)) =
                    (device, prefix(route.destination), via)
                else {
                    leave("the device name has no form");
                    continue;
                };
                items.push(ContractRoute {
                    destination,
                    via,
                    interface: Some(device),
                    metric: route.metric,
                });
            }
        }
        Ok(Partial { items, left_out })
    }

    /// The PPPoE interfaces in UCI.
    pub fn pppoe_sessions(&self) -> Result<Vec<PppoeSession>, ProbeError> {
        let network = self.network.as_ref().map_err(Clone::clone)?;
        Ok(network
            .of_kind("interface")
            .filter(|section| section.get("proto") == Some("pppoe"))
            .map(|section| {
                let running = self
                    .interfaces
                    .iter()
                    .flatten()
                    .find(|interface| interface.name == section.name);
                let is_set = |name: &str| section.withheld().any(|option| option == name);
                PppoeSession {
                    name: section.name.clone(),
                    parent: section.get("device").map(str::to_owned),
                    device: running.and_then(|interface| interface.l3_device.clone()),
                    up: running.is_some_and(|interface| interface.up),
                    has_username: is_set("username"),
                    has_password: is_set("password"),
                }
            })
            .collect())
    }

    /// `Ok` if there is none.
    fn pppoe(&self) -> Described<()> {
        self.need(Tool::Netifd)?;
        self.need(Tool::Pppd)?;
        match self.pppoe_sessions()?.first() {
            None => Ok(()),
            Some(session) => gap(
                &session.name,
                "the credentials are in UCI and not in a secret slot",
            ),
        }
    }

    /// Never described: `fw4` has a policy per zone, a verdict for output and matches
    /// that the contract does not have, and every device uses them.
    fn filter(&self) -> Described<std::convert::Infallible> {
        self.need(Tool::Fw4)?;
        readable(&self.firewall)?;
        gap("firewall", "zone policies and rules of fw4 have no form")
    }

    fn nat(&self) -> Described<Nat> {
        self.need(Tool::Fw4)?;
        let firewall = readable(&self.firewall)?;
        only_kinds(
            firewall,
            &[
                "defaults",
                "zone",
                "forwarding",
                "rule",
                "redirect",
                "ipset",
            ],
        )?;
        let mut zones = Vec::new();
        let mut masquerade_zones = Vec::new();
        for zone in firewall.of_kind("zone") {
            if !flag(zone, "enabled", true)? {
                continue;
            }
            let special = |option: &str| option.starts_with("masq") && option != "masq";
            if zone.options().any(special) {
                return gap(&zone.name, "a limited or IPv6 masquerading has no form");
            }
            let Some(name) = zone_name(required(zone, "name")?) else {
                return gap(&zone.name, "the zone name has no form");
            };
            if flag(zone, "masq", false)? {
                masquerade_zones.push(name.clone());
            }
            zones.push(name);
        }
        let mut port_forwards: Vec<PortForward> = Vec::new();
        for redirect in firewall.of_kind("redirect") {
            if !flag(redirect, "enabled", true)? {
                continue;
            }
            for forward in port_forward(redirect, &zones)? {
                let same = |other: &PortForward| {
                    other.from_zone == forward.from_zone
                        && other.protocol == forward.protocol
                        && other.port == forward.port
                };
                if port_forwards.iter().any(same) {
                    return gap(&redirect.name, "the port is forwarded twice");
                }
                port_forwards.push(forward);
            }
        }
        Ok(Nat {
            masquerade_zones,
            port_forwards,
        })
    }

    /// The `dhcp` package, and its `dnsmasq` section.
    fn dnsmasq(&self) -> Described<(&UciPackage, &UciSection)> {
        self.need(Tool::Dnsmasq)?;
        let package = readable(&self.dhcp)?;
        let mut instances = package.of_kind("dnsmasq");
        let (Some(instance), None) = (instances.next(), instances.next()) else {
            return gap("dhcp", "not exactly one dnsmasq");
        };
        only(instance, DNSMASQ_OPTIONS)?;
        Ok((package, instance))
    }

    fn running(&self, name: &str) -> Described<Option<&LogicalInterface>> {
        let interfaces = readable(&self.interfaces)?;
        Ok(interfaces.iter().find(|i| i.up && i.name == name))
    }

    /// Devices on which `dnsmasq` answers. Without a list it is every device.
    fn listening(&self, dnsmasq: &UciSection) -> Described<Vec<String>> {
        // As in the init script, a name that is no interface is a device.
        let devices = |option| -> Described<Vec<String>> {
            dnsmasq
                .words(option)
                .map(|name| {
                    let running = self.running(name)?.and_then(device_of);
                    Ok(running.unwrap_or_else(|| name.to_owned()))
                })
                .collect()
        };
        let mut wanted = devices("interface")?;
        if wanted.is_empty() {
            let interfaces = readable(&self.interfaces)?.iter();
            wanted = interfaces.filter(|i| i.up).filter_map(device_of).collect();
        }
        let except = devices("notinterface")?;
        let mut found: Vec<String> = Vec::new();
        for device in wanted {
            if !except.contains(&device) && !found.contains(&device) {
                found.push(device);
            }
        }
        Ok(found)
    }

    fn dhcp_v4(&self) -> Described<DhcpV4> {
        let (package, dnsmasq) = self.dnsmasq()?;
        only_kinds(
            package,
            &[
                "cname",
                "dhcp",
                "dnsmasq",
                "dnsrr",
                "domain",
                "host",
                "hostrecord",
                "ipset",
                "mxhost",
                "odhcpd",
                "srvhost",
            ],
        )?;
        for odhcpd in package.of_kind("odhcpd") {
            if flag(odhcpd, "maindhcp", false)? {
                return gap(&odhcpd.name, "odhcpd serves DHCPv4");
            }
        }
        let listening = self.listening(dnsmasq)?;
        let mut scopes = Vec::new();
        for section in package.of_kind("dhcp") {
            if flag(section, "ignore", false)? || section.get("dhcpv4") == Some("disabled") {
                continue;
            }
            only(section, POOL_OPTIONS)?;
            // Like the init script: a pool is for an interface that is up and static.
            let Some(interface) = self
                .running(required(section, "interface")?)?
                .filter(|interface| interface.proto.as_deref() == Some("static"))
            else {
                continue;
            };
            let subnet = interface.addresses.iter().find_map(|a| match a.ip {
                IpAddr::V4(ip) => Some((ip, a.prefix_length)),
                IpAddr::V6(_) => None,
            });
            let (Some(device), Some(subnet)) = (device_of(interface), subnet) else {
                continue;
            };
            if listening.contains(&device) {
                scopes.push((subnet, dhcp_scope(section, &device, subnet)?));
            }
        }
        for host in package.of_kind("host") {
            if !flag(host, "enable", true)? {
                continue;
            }
            let (ip, reservation) = reservation(host)?;
            let scope = scopes.iter_mut().find(|((router, length), _)| {
                let mask = mask(*length);
                u32::from(ip) & mask == u32::from(*router) & mask
            });
            match scope {
                Some((_, scope)) => scope.reservations.push(reservation),
                None => return gap(&host.name, "the address is in no served subnet"),
            }
        }
        Ok(DhcpV4 {
            scopes: scopes.into_iter().map(|(_, scope)| scope).collect(),
        })
    }

    fn dns(&self) -> Described<DnsResolver> {
        let (package, dnsmasq) = self.dnsmasq()?;
        only_kinds(package, &["dhcp", "dnsmasq", "domain", "host", "odhcpd"])?;
        for option in ["filter_a", "filter_aaaa", "filterwin2k"] {
            if flag(dnsmasq, option, false)? {
                return gap(&dnsmasq.name, format!("option {option} has no field"));
            }
        }
        let no_form = |what: &str| gap(&dnsmasq.name, format!("{what} has no form"));

        let mut upstreams = Vec::new();
        if !flag(dnsmasq, "noresolv", false)? {
            let file = SystemFile::Resolvers.path();
            if dnsmasq.words("resolvfile").any(|other| other != file) {
                return no_form("another file with name servers");
            }
            for address in readable(&self.resolvers)? {
                let Ok(address) = Ip::new(address.as_str()) else {
                    return no_form("a name server of the WAN");
                };
                upstreams.push(DnsUpstream {
                    address,
                    port: None,
                    tls_name: None,
                });
            }
        }
        let mut domain_overrides = Vec::new();
        for entry in dnsmasq.words("server") {
            // `/domain/address`, also with several domains.
            let (domains, address) = match entry.strip_prefix('/') {
                Some(rest) => match rest.rsplit_once('/') {
                    Some((domains, address)) => (Some(domains), address),
                    None => return no_form("a server"),
                },
                None => (None, entry),
            };
            let Some((address, port)) = server(address) else {
                return no_form("a server");
            };
            let Some(domains) = domains else {
                upstreams.push(DnsUpstream {
                    address,
                    port,
                    tls_name: None,
                });
                continue;
            };
            for domain in domains.split('/') {
                let Ok(domain) = DnsName::new(domain.to_ascii_lowercase()) else {
                    return no_form("the domain of a server");
                };
                domain_overrides.push(DomainOverride {
                    domain,
                    server: address.clone(),
                    port,
                });
            }
        }

        let Ok(listen) = self
            .listening(dnsmasq)?
            .into_iter()
            .map(IfName::new)
            .collect::<Result<Vec<_>, _>>()
        else {
            return no_form("a device name");
        };
        Ok(DnsResolver {
            listen,
            dnssec: Some(flag(dnsmasq, "dnssec", false)?),
            upstreams,
            host_overrides: host_overrides(package, dnsmasq)?,
            domain_overrides,
        })
    }
}

/// `None` also for the name that means the device itself.
fn zone_name(name: &str) -> Option<ZoneName> {
    ZoneName::new(name).ok().filter(|_| name != SELF_ZONE)
}

/// One per protocol, because `fw4` accepts several and the contract one.
fn port_forward(redirect: &UciSection, zones: &[ZoneName]) -> Described<Vec<PortForward>> {
    only(redirect, REDIRECT_OPTIONS)?;
    let place = &redirect.name;
    if !redirect
        .get("target")
        .unwrap_or("DNAT")
        .eq_ignore_ascii_case("DNAT")
    {
        return gap(place, "a redirect that is no port forward has no form");
    }
    if !matches!(redirect.get("family"), None | Some("any" | "ipv4")) {
        return gap(place, "a redirect for IPv6 has no form");
    }
    let from_zone = fits(ZoneName::new(required(redirect, "src")?), redirect, "src")?;
    if !zones.contains(&from_zone) {
        return gap(place, "the zone does not exist");
    }
    let port = |option| -> Described<Port> {
        match required(redirect, option)?.parse().map(Port::new) {
            Ok(Ok(port)) => Ok(port),
            _ => gap(place, format!("{option} is not one port")),
        }
    };
    let from_port = port("src_dport")?;
    let target_port = if redirect.list("dest_port").is_empty() {
        from_port
    } else {
        port("dest_port")?
    };
    let Ok(target) = required(redirect, "dest_ip")?.parse::<Ipv4Addr>() else {
        return gap(place, "dest_ip is not one IPv4 address");
    };
    let mut protocols: Vec<&str> = redirect.words("proto").collect();
    if protocols.is_empty() {
        protocols = vec!["tcp", "udp"];
    }
    let mut forwards = Vec::new();
    for name in protocols {
        for protocol in match name {
            "tcp" => &[ForwardProtocol::Tcp][..],
            "udp" => &[ForwardProtocol::Udp],
            "tcpudp" => &[ForwardProtocol::Tcp, ForwardProtocol::Udp],
            _ => return gap(place, "the protocol has no form"),
        } {
            let id = derived_id(&json!([from_zone, protocol, from_port]));
            forwards.push(PortForward {
                id: fits(id, redirect, "src_dport")?,
                from_zone: from_zone.clone(),
                protocol: *protocol,
                port: from_port,
                target: fits(Ip::new(target.to_string()), redirect, "dest_ip")?,
                target_port,
                description: redirect.get("name").and_then(|name| Label::new(name).ok()),
            });
        }
    }
    Ok(forwards)
}

fn dhcp_scope(
    section: &UciSection,
    device: &str,
    (router, length): (Ipv4Addr, u8),
) -> Described<DhcpScope> {
    let place = &section.name;
    let (start, limit) = (
        number(section, "start", 100)?,
        number(section, "limit", 150)?,
    );
    let Some((first, last)) = pool(router, length, start, limit) else {
        return gap(place, "the pool is empty");
    };
    let Some(lease_seconds) = lease_seconds(section.get("leasetime").unwrap_or("12h")) else {
        return gap(place, "leasetime has no form");
    };
    let mut scope = DhcpScope {
        interface: fits(IfName::new(device), section, "interface")?,
        range_start: fits(Ip::new(first.to_string()), section, "start")?,
        range_end: fits(Ip::new(last.to_string()), section, "limit")?,
        lease_seconds,
        gateway: None,
        dns_servers: None,
        domain: None,
        reservations: Vec::new(),
    };
    for option in section.words("dhcp_option") {
        let (code, value) = option.split_once(',').unwrap_or((option, ""));
        let ips = || -> Option<Vec<Ip>> {
            value
                .split(',')
                .map(|ip| Ip::new(ip.parse::<Ipv4Addr>().ok()?.to_string()).ok())
                .collect()
        };
        let known = match code {
            "3" if scope.gateway.is_none() => match ips().as_deref() {
                Some([gateway]) => {
                    scope.gateway = Some(gateway.clone());
                    true
                }
                _ => false,
            },
            "6" if scope.dns_servers.is_none() => {
                scope.dns_servers = ips();
                scope.dns_servers.is_some()
            }
            "15" if scope.domain.is_none() => {
                scope.domain = DnsName::new(value).ok();
                scope.domain.is_some()
            }
            _ => false,
        };
        if !known {
            return gap(place, "a DHCP option has no form");
        }
    }
    Ok(scope)
}

fn reservation(host: &UciSection) -> Described<(Ipv4Addr, DhcpReservation)> {
    only(host, HOST_OPTIONS)?;
    let mut macs = host.words("mac");
    let (Some(mac), None) = (macs.next(), macs.next()) else {
        return gap(&host.name, "not exactly one MAC address");
    };
    let Ok(ip) = required(host, "ip")?.parse::<Ipv4Addr>() else {
        return gap(&host.name, "ip is not one IPv4 address");
    };
    let hostname = host
        .get("name")
        .map(|name| fits(HostName::new(name.to_ascii_lowercase()), host, "name"))
        .transpose()?;
    let reservation = DhcpReservation {
        mac: fits(MacAddr::new(mac.to_ascii_lowercase()), host, "mac")?,
        ip: fits(Ip::new(ip.to_string()), host, "ip")?,
        hostname,
    };
    Ok((ip, reservation))
}

/// The names that the init script writes for `dnsmasq`: of reservations with `dns`, which
/// get the local domain, and of `domain` sections.
fn host_overrides(package: &UciPackage, dnsmasq: &UciSection) -> Described<Vec<HostOverride>> {
    let mut found: BTreeMap<DnsName, Vec<Ip>> = BTreeMap::new();
    let mut add = |section: &UciSection, name: String, ip: &str| -> Described<()> {
        let name = fits(DnsName::new(name.to_ascii_lowercase()), section, "name")?;
        let addresses = found.entry(name).or_default();
        let ip = fits(Ip::new(ip), section, "ip")?;
        if !addresses.contains(&ip) {
            addresses.push(ip);
        }
        Ok(())
    };
    for host in package.of_kind("host") {
        if !flag(host, "enable", true)? || !flag(host, "dns", false)? {
            continue;
        }
        if let (Some(name), Some(ip)) = (host.get("name"), host.get("ip")) {
            let domain = dnsmasq.get("domain").map(|domain| format!(".{domain}"));
            add(host, format!("{name}{}", domain.unwrap_or_default()), ip)?;
        }
    }
    for domain in package.of_kind("domain") {
        only(domain, &["ip", "name"])?;
        if let Some(ip) = domain.get("ip") {
            for name in domain.words("name") {
                add(domain, name.to_owned(), ip)?;
            }
        }
    }
    found
        .into_iter()
        .map(|(name, addresses)| {
            let addresses = NonEmpty::new(addresses)
                .or_else(|_| gap("dhcp", "a name without an address has no form"))?;
            Ok(HostOverride { name, addresses })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pools_are_those_of_ipcalc() {
        let show = |router: &str, length, start, limit| {
            pool(router.parse().unwrap(), length, start, limit)
                .map(|(first, last)| format!("{first}-{last}"))
        };
        for (router, length, start, limit, expected) in [
            ("192.0.2.1", 24, 100, 150, Some("192.0.2.100-192.0.2.249")),
            // It ends with the subnet.
            ("192.0.2.1", 24, 100, 900, Some("192.0.2.100-192.0.2.254")),
            // Neither the network nor the router starts it, and the router does not end it.
            ("192.0.2.1", 24, 0, 10, Some("192.0.2.2-192.0.2.11")),
            ("192.0.2.254", 24, 250, 10, Some("192.0.2.250-192.0.2.253")),
            ("192.0.2.129", 25, 10, 5, Some("192.0.2.138-192.0.2.142")),
            // Only the host bits of the start count.
            ("192.0.2.1", 24, 256 + 7, 1, Some("192.0.2.7-192.0.2.7")),
            ("192.0.2.1", 24, 100, 0, None),
            ("192.0.2.1", 32, 1, 1, None),
            ("10.0.0.1", 0, 5, 1, Some("0.0.0.5-0.0.0.5")),
        ] {
            assert_eq!(
                show(router, length, start, limit).as_deref(),
                expected,
                "{router}/{length} {start} {limit}"
            );
        }
    }

    #[test]
    fn lease_times() {
        let seconds = |text| lease_seconds(text).map(LeaseSeconds::get);
        for (text, expected) in [
            ("12h", Some(43200)),
            ("30m", Some(1800)),
            ("7d", Some(604_800)),
            ("3600", Some(3600)),
            ("infinite", Some(u32::MAX)),
            ("60", None),
            ("", None),
            ("h", None),
            ("-1h", None),
            ("1h30m", None),
            ("99999999w", None),
        ] {
            assert_eq!(seconds(text), expected, "{text}");
        }
    }

    #[test]
    fn vlan_names() {
        assert_eq!(vlan_name("br-lan.99"), Some(("br-lan", 99)));
        assert_eq!(vlan_name("eth0.1.2"), Some(("eth0.1", 2)));
        for name in ["eth0", "eth0.", "eth0.x", "eth0.+1", "eth0.70000"] {
            assert_eq!(vlan_name(name), None, "{name}");
        }
    }

    #[test]
    fn derived_ids_are_stable_and_different() {
        let a = derived_id(&json!(["wan", "tcp", 443])).unwrap();
        assert_eq!(a, derived_id(&json!(["wan", "tcp", 443])).unwrap());
        assert_ne!(a, derived_id(&json!(["wan", "udp", 443])).unwrap());
    }
}
