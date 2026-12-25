//! What a Linux host runs, and its form in the contract.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use routerd_engine::telemetry::Reading;
use routerd_protocol::common::{IfName, Ip, MacAddr, Prefix, ZoneName};
use routerd_protocol::desired_state::{
    Interface, Interfaces, Mtu, Resources, Route, Routes, Section, VlanId,
};
use routerd_protocol::ProtocolError;

use crate::system::{ProbeError, Service, Tool};

/// Zone of every observed interface. The schema wants one and the kernel has none.
pub const UNASSIGNED_ZONE: &str = "unassigned";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub ip: IpAddr,
    pub prefix_length: u8,
    /// The IPv6 link-local address that the kernel makes by itself. Nobody configured it,
    /// so the contract does not get it. Older versions of `ip` do not tell.
    pub automatic: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VlanTag {
    /// `802.1Q` or `802.1ad`.
    pub protocol: String,
    pub id: u16,
    /// `None` if it is in another network namespace.
    pub parent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub name: String,
    /// `bridge`, `vlan`, `ppp` and so on. `None` for loopback and most hardware.
    pub kind: Option<String>,
    /// The bridge or bond it belongs to.
    pub master: Option<String>,
    pub vlan: Option<VlanTag>,
    /// Permanent address of a physical Ethernet port, as text. `None` for loopback and for
    /// every link that software made.
    pub hardware: Option<String>,
    pub mtu: u32,
    /// Administratively up. It says nothing about a carrier.
    pub enabled: bool,
    pub addresses: Vec<Address>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextHop {
    pub via: Option<IpAddr>,
    pub interface: Option<String>,
}

/// An entry of the main routing table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteEntry {
    pub destination: (IpAddr, u8),
    /// `unicast`, `unreachable`, `blackhole` and so on.
    pub kind: String,
    /// More than one for a multipath route.
    pub next_hops: Vec<NextHop>,
    pub metric: Option<u32>,
    /// Who added it, such as `kernel`, `static`, `dhcp` or `ra`.
    pub protocol: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub family: String,
    pub name: String,
}

/// Summary of the nftables ruleset. Rules of the legacy iptables are not in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Firewall {
    pub tables: Vec<Table>,
    /// Base chains that can drop or mark traffic.
    pub filter_chains: usize,
    pub nat_chains: usize,
    pub rules: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conntrack {
    pub count: u64,
    pub max: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceHealth {
    Active,
    /// Stopped, or there is no such unit.
    Inactive,
    /// On its way up or down.
    Changing,
    Failed,
    Unknown,
}

/// One look at the host. Each part has its own error, so that one broken tool does not
/// hide the rest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxState {
    pub tools: BTreeSet<Tool>,
    pub links: Result<Vec<Link>, ProbeError>,
    /// IPv4, then IPv6.
    pub routes: Result<Vec<RouteEntry>, ProbeError>,
    pub firewall: Result<Firewall, ProbeError>,
    /// [`ProbeError::Missing`] while the kernel module is not loaded.
    pub conntrack: Result<Conntrack, ProbeError>,
    pub services: Result<Vec<(Service, ServiceHealth)>, ProbeError>,
}

impl LinuxState {
    pub fn service(&self, service: Service) -> ServiceHealth {
        self.services
            .iter()
            .flatten()
            .find(|(known, _)| *known == service)
            .map_or(ServiceHealth::Unknown, |(_, health)| *health)
    }

    /// The state in the form of the contract. See the [crate documentation](crate) for
    /// what it leaves out.
    ///
    /// It fails if `ip` is there and does not work, because an incomplete list of
    /// interfaces or routes would look like a change of the device.
    pub fn resources(&self) -> Result<Resources, ProtocolError> {
        let there_is = |configured: bool| configured.then_some(());
        Ok(Resources {
            interfaces: Some(described(&self.links, |links| {
                Ok(Interfaces {
                    items: collect(links.iter().map(interface))?,
                })
            })?),
            routes: Some(described(&self.routes, |entries| {
                let items: Vec<Vec<Route>> = collect(entries.iter().map(routes))?;
                Ok(Routes {
                    items: items.into_iter().flatten().collect(),
                })
            })?),
            wan_pppoe: there_is(self.has_ppp_link() || self.has_daemon(Tool::Pppd, Service::Wan))
                .map(|()| Section::Unmanaged),
            firewall_filter: there_is(self.has_firewall(|f| f.filter_chains))
                .map(|()| Section::Unmanaged),
            firewall_nat: there_is(self.has_firewall(|f| f.nat_chains))
                .map(|()| Section::Unmanaged),
            dhcp_v4: there_is(self.has_daemon(Tool::Dnsmasq, Service::Dhcp))
                .map(|()| Section::Unmanaged),
            dns_resolver: there_is(self.has_daemon(Tool::UnboundControl, Service::Dns))
                .map(|()| Section::Unmanaged),
        })
    }

    /// Names of links that the contract cannot describe: a name outside of its rules, or
    /// a VLAN that is not 802.1Q.
    pub fn undescribed_links(&self) -> Vec<&str> {
        self.links
            .iter()
            .flatten()
            .filter(|link| !matches!(interface(link), Ok(Some(_))))
            .map(|link| link.name.as_str())
            .collect()
    }

    /// For the topic `conntrack_summary`.
    pub fn conntrack_reading(&self) -> Option<Reading> {
        let conntrack = self.conntrack.as_ref().ok()?;
        Some(Reading {
            labels: BTreeMap::new(),
            values: BTreeMap::from([
                ("count".to_owned(), conntrack.count.into()),
                ("max".to_owned(), conntrack.max.into()),
            ]),
        })
    }

    /// For the topic `service_state`. An unknown state is left out, not reported as down.
    pub fn service_readings(&self) -> Vec<Reading> {
        self.services
            .iter()
            .flatten()
            .filter(|(_, health)| *health != ServiceHealth::Unknown)
            .map(|(service, health)| Reading {
                labels: BTreeMap::from([("service".to_owned(), service.name().to_owned())]),
                values: BTreeMap::from([
                    (
                        "active".to_owned(),
                        u8::from(*health == ServiceHealth::Active).into(),
                    ),
                    (
                        "failed".to_owned(),
                        u8::from(*health == ServiceHealth::Failed).into(),
                    ),
                ]),
            })
            .collect()
    }

    fn has_ppp_link(&self) -> bool {
        self.links
            .iter()
            .flatten()
            .any(|link| link.kind.as_deref() == Some("ppp"))
    }

    /// Also true if nobody knows.
    fn has_firewall(&self, chains: fn(&Firewall) -> usize) -> bool {
        match &self.firewall {
            Ok(firewall) => chains(firewall) > 0,
            Err(_) => true,
        }
    }

    /// Also true if the program is there and its state is unknown.
    fn has_daemon(&self, tool: Tool, service: Service) -> bool {
        self.tools.contains(&tool) && self.service(service) != ServiceHealth::Inactive
    }
}

/// Without the tool there is nothing to describe, and that is no error.
fn described<T, U>(
    read: &Result<T, ProbeError>,
    describe: impl FnOnce(&T) -> Result<U, ProtocolError>,
) -> Result<Section<U>, ProtocolError> {
    match read {
        Ok(value) => describe(value).map(Section::Managed),
        Err(ProbeError::Missing(_)) => Ok(Section::Unmanaged),
        Err(error) => Err(error.clone().into()),
    }
}

/// Drops what has no form in the contract.
fn collect<T>(
    items: impl Iterator<Item = Result<Option<T>, ProtocolError>>,
) -> Result<Vec<T>, ProtocolError> {
    items.filter_map(Result::transpose).collect()
}

fn prefix(ip: IpAddr, length: u8) -> Result<Prefix, ProtocolError> {
    Prefix::new(format!("{ip}/{length}"))
}

/// Which port a link is, or `None` if its name has no form in the contract. A management
/// path cannot name such a link either.
pub(crate) fn identity(link: &Link) -> Option<routerd_engine::Link> {
    let name = |text: &String| IfName::new(text.as_str()).ok();
    Some(routerd_engine::Link {
        name: name(&link.name)?,
        hardware: link
            .hardware
            .as_ref()
            .and_then(|text| MacAddr::new(text.as_str()).ok()),
        parent: link
            .vlan
            .as_ref()
            .and_then(|vlan| vlan.parent.as_ref())
            .and_then(name),
        master: link.master.as_ref().and_then(name),
    })
}

fn interface(link: &Link) -> Result<Option<Interface>, ProtocolError> {
    let Ok(name) = IfName::new(link.name.as_str()) else {
        return Ok(None);
    };
    let (mut parent, mut vlan) = (None, None);
    if let Some(tag) = &link.vlan {
        let named = tag.parent.as_deref().map(IfName::new).transpose();
        let (Ok(id), Ok(named), "802.1Q") = (VlanId::new(tag.id), named, tag.protocol.as_str())
        else {
            return Ok(None);
        };
        (parent, vlan) = (named, Some(id));
    }
    let addresses = link
        .addresses
        .iter()
        .filter(|address| !address.automatic)
        .map(|address| prefix(address.ip, address.prefix_length))
        .collect::<Result<_, _>>()?;
    Ok(Some(Interface {
        name,
        parent,
        vlan,
        zone: ZoneName::new(UNASSIGNED_ZONE)?,
        addresses,
        // Loopback has 65536, which is no value of the contract.
        mtu: u16::try_from(link.mtu)
            .ok()
            .and_then(|mtu| Mtu::new(mtu).ok()),
        enabled: link.enabled,
    }))
}

/// One route per next hop, or `None` for a route that the kernel derives from an address
/// and for one that forwards nothing.
fn routes(entry: &RouteEntry) -> Result<Option<Vec<Route>>, ProtocolError> {
    if entry.kind != "unicast" || entry.protocol.as_deref() == Some("kernel") {
        return Ok(None);
    }
    let (ip, length) = entry.destination;
    let mut routes = Vec::new();
    for hop in &entry.next_hops {
        let interface = hop.interface.as_deref().map(IfName::new).transpose();
        let Ok(interface) = interface else {
            // The link is not described either.
            continue;
        };
        if hop.via.is_none() && interface.is_none() {
            continue;
        }
        routes.push(Route {
            destination: prefix(ip, length)?,
            via: hop.via.map(|via| Ip::new(via.to_string())).transpose()?,
            interface,
            metric: entry.metric,
        });
    }
    Ok(Some(routes))
}
