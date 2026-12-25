//! Management access: local policy that a document can never override.
//!
//! The policy lives on the device. The compiler of a real adapter puts its rules in
//! front of everything a document asks for. This module refuses documents that would
//! still take a management path away, and tells whether a change touches one.

use routerd_protocol::common::{IfName, MacAddr, NonEmpty, Port, Prefix, ZoneName};
use routerd_protocol::desired_state::{
    Filter, FilterRule, Interface, IpProtocol, Match, PortForward, Pppoe, Resources, Route,
    RuleAction,
};
use routerd_protocol::{ErrorCode, ProtocolError};

use crate::adapter::Link;
use crate::net::Net;
use crate::sections::managed;

/// Zone name that means the device itself in a rule.
pub(crate) const SELF_ZONE: &str = "self";

/// One way to reach the device for management, or for the device to reach Core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagementPath {
    pub interface: IfName,
    /// Permanent address of the network port that carries this path: the interface itself,
    /// or the port below its VLAN, its PPPoE session or its bridge. The name says nothing
    /// about the port, because names can be swapped.
    pub hardware: MacAddr,
    /// Address that has to stay on the interface. `None` if it is assigned by the
    /// network, as on a WAN link.
    pub address: Option<Prefix>,
    /// TCP ports the device serves on this path. Empty for a path that only carries
    /// connections from the device to Core. If one interface has both, declare two paths.
    pub ports: Vec<Port>,
    /// The other ends. Name the real networks: with `0.0.0.0/0` every route that leaves
    /// through another interface is a conflict.
    pub peers: NonEmpty<Prefix>,
}

/// Rules of the device that Core cannot change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalPolicy {
    /// Without any path the engine cannot tell what a change touches, so it reports
    /// every network change as touching management.
    pub management: Vec<ManagementPath>,
}

fn violation(path: impl Into<String>, message: String) -> ProtocolError {
    ProtocolError::at(ErrorCode::LocalPolicyViolation, path, message)
}

fn nets(prefixes: &[Prefix]) -> Vec<Net> {
    prefixes.iter().filter_map(Net::parse).collect()
}

fn interface<'a>(resources: &'a Resources, name: &IfName) -> Option<&'a Interface> {
    managed(&resources.interfaces)?
        .items
        .iter()
        .find(|item| item.name == *name)
}

/// The interface and everything below it. The bound ends a parent cycle, which the
/// cross-resource rules report.
fn chain<'a>(resources: &'a Resources, name: &'a IfName) -> Vec<&'a Interface> {
    let limit = managed(&resources.interfaces).map_or(0, |s| s.items.len());
    std::iter::successors(interface(resources, name), |item| {
        interface(resources, item.parent.as_ref()?)
    })
    .take(limit)
    .collect()
}

impl ManagementPath {
    fn pppoe<'a>(&self, resources: &'a Resources) -> Option<&'a Pppoe> {
        managed(&resources.wan_pppoe).filter(|p| p.interface == self.interface)
    }

    /// `None` if the document does not say, which matches every zone.
    fn zone<'a>(&self, resources: &'a Resources) -> Option<&'a ZoneName> {
        interface(resources, &self.interface).map(|item| &item.zone)
    }

    /// Whether a rule in this position can decide about management traffic.
    fn may_match(&self, rule: &Match, zone: Option<&ZoneName>) -> bool {
        let address = self.address.as_ref().and_then(Net::parse);
        !self.ports.is_empty()
            && zone_fits(rule.from_zone.as_ref(), zone)
            && rule
                .to_zone
                .as_ref()
                .is_none_or(|z| z.as_str() == SELF_ZONE)
            && rule.protocol.is_none_or(|p| p == IpProtocol::Tcp)
            && rule.source.as_ref().is_none_or(|sources| {
                let peers = nets(&self.peers);
                nets(sources)
                    .iter()
                    .any(|s| peers.iter().any(|p| p.overlaps(s)))
            })
            && rule.destination.as_ref().is_none_or(|destinations| {
                address.is_none_or(|a| nets(destinations).iter().any(|d| d.contains(&a.to_host())))
            })
            && rule
                .destination_ports
                .as_ref()
                .is_none_or(|ports| ports.iter().any(|p| self.ports.contains(p)))
    }

    /// Whether a rule matches all management traffic, so that later rules never see it.
    fn covered_by(&self, rule: &Match, zone: Option<&ZoneName>) -> bool {
        self.may_match(rule, zone)
            && (rule.from_zone.is_none() || rule.from_zone.as_ref() == zone)
            && rule.source.as_ref().is_none_or(|sources| {
                let sources = nets(sources);
                nets(&self.peers)
                    .iter()
                    .all(|p| sources.iter().any(|s| s.contains(p)))
            })
            && (rule.destination.is_none() || self.address.is_some())
            && rule
                .destination_ports
                .as_ref()
                .is_none_or(|ports| self.ports.iter().all(|p| ports.contains(p)))
    }

    fn captured_by(&self, forward: &PortForward, zone: Option<&ZoneName>) -> bool {
        use routerd_protocol::desired_state::ForwardProtocol;
        forward.protocol == ForwardProtocol::Tcp
            && self.ports.contains(&forward.port)
            && zone_fits(Some(&forward.from_zone), zone)
    }

    /// Whether the next hop of a route is certain to be behind this interface.
    fn carries(&self, route: &Route) -> bool {
        match (&route.interface, &route.via) {
            (Some(interface), _) => *interface == self.interface,
            (None, Some(via)) => {
                let own = self.address.as_ref().and_then(Net::parse);
                own.zip(Net::host(via)).is_some_and(|(a, v)| a.contains(&v))
            }
            (None, None) => false,
        }
    }

    /// Whether an interface stands on the port of this path once the document is applied.
    /// The document decides about the interfaces it lists, the device about the others.
    fn is_on_port<'a>(
        &self,
        name: &'a IfName,
        resources: &'a Resources,
        links: &'a [Link],
        seen: &mut Vec<&'a IfName>,
    ) -> bool {
        if seen.contains(&name) {
            return false;
        }
        seen.push(name);
        let link = links.iter().find(|link| link.name == *name);
        if link.is_some_and(|link| link.hardware.as_ref() == Some(&self.hardware)) {
            return true;
        }
        let session = managed(&resources.wan_pppoe).filter(|p| p.interface == *name);
        let below =
            session
                .map(|pppoe| &pppoe.parent)
                .or_else(|| match interface(resources, name) {
                    Some(item) => item.parent.as_ref(),
                    None => link?.parent.as_ref(),
                });
        let members = links
            .iter()
            .filter(|link| link.master.as_ref() == Some(name))
            .map(|link| &link.name);
        below
            .into_iter()
            .chain(members)
            .any(|lower| self.is_on_port(lower, resources, links, seen))
    }

    fn check_port(&self, resources: &Resources, links: &[Link]) -> Result<(), ProtocolError> {
        let same = |link: &&Link| link.hardware.as_ref() == Some(&self.hardware);
        let is_unique = links.iter().filter(same).count() == 1;
        if is_unique && self.is_on_port(&self.interface, resources, links, &mut Vec::new()) {
            return Ok(());
        }
        Err(violation(
            "/resources/interfaces",
            format!(
                "{} is not on the network port that local policy names",
                self.interface
            ),
        ))
    }

    fn check_interface(&self, resources: &Resources) -> Result<(), ProtocolError> {
        const PATH: &str = "/resources/interfaces";
        let Some(section) = managed(&resources.interfaces) else {
            return Ok(());
        };
        let name = &self.interface;
        if interface(resources, name).is_none() {
            let dynamic = self.address.is_none();
            // The platform may still run this session, which is not visible here.
            let elsewhere = dynamic && managed(&resources.wan_pppoe).is_none();
            if elsewhere || (dynamic && self.pppoe(resources).is_some()) {
                return Ok(());
            }
            return Err(violation(
                PATH,
                format!("the management interface {name} is missing"),
            ));
        }
        for item in chain(resources, name) {
            if !item.enabled {
                let index = section.items.iter().position(|i| i.name == item.name);
                return Err(violation(
                    format!("{PATH}/items/{}/enabled", index.unwrap_or_default()),
                    format!("{} carries the management interface {name}", item.name),
                ));
            }
        }
        let kept = |address: &Prefix| {
            let wanted = Net::parse(address);
            interface(resources, name)
                .is_some_and(|i| i.addresses.iter().any(|a| Net::parse(a) == wanted))
        };
        match &self.address {
            Some(address) if !kept(address) => Err(violation(
                PATH,
                format!("the management address {address} on {name} is missing"),
            )),
            _ => Ok(()),
        }
    }

    /// Longest prefix match for each peer, with ties counted as conflicts.
    fn check_routes(&self, resources: &Resources) -> Result<(), ProtocolError> {
        let own = self.address.as_ref().and_then(Net::parse);
        // Networks connected to other interfaces win over a shorter route as well.
        let connected = managed(&resources.interfaces)
            .into_iter()
            .flat_map(|section| section.items.iter().enumerate())
            .filter(|(_, item)| item.enabled && item.name != self.interface)
            .flat_map(|(i, item)| {
                item.addresses.iter().filter_map(move |a| {
                    let path = format!("/resources/interfaces/items/{i}/addresses");
                    Some((Net::parse(a)?, false, path))
                })
            });
        let routed = managed(&resources.routes)
            .into_iter()
            .flat_map(|section| section.items.iter().enumerate())
            .filter_map(|(i, route)| {
                let path = format!("/resources/routes/items/{i}");
                Some((Net::parse(&route.destination)?, self.carries(route), path))
            });
        let hops: Vec<(Net, bool, String)> = connected.chain(routed).collect();

        for peer in nets(&self.peers) {
            let on_link = own.filter(|own| own.contains(&peer)).map(|own| own.len);
            let best = hops
                .iter()
                .filter(|(net, ..)| net.contains(&peer))
                .map(|(net, ..)| net.len)
                .chain(on_link)
                .max();
            if best.is_none() && managed(&resources.routes).is_some() {
                return Err(violation(
                    "/resources/routes",
                    format!("no route to a management peer of {}", self.interface),
                ));
            }
            let detour = hops.iter().find(|(net, carried, _)| {
                !carried && net.overlaps(&peer) && best.is_none_or(|best| net.len >= best)
            });
            if let Some((.., path)) = detour {
                return Err(violation(
                    path.clone(),
                    format!(
                        "sends traffic for a management peer away from {}",
                        self.interface
                    ),
                ));
            }
        }
        Ok(())
    }

    fn check_filter(&self, filter: &Filter, zone: Option<&ZoneName>) -> Result<(), ProtocolError> {
        for (i, rule) in filter.rules.iter().enumerate() {
            if rule.action == RuleAction::Accept {
                if self.covered_by(&rule.matches, zone) {
                    return Ok(());
                }
                continue;
            }
            // A rule without any condition only repeats the default verdict.
            if rule.matches != Match::default() && self.may_match(&rule.matches, zone) {
                return Err(violation(
                    format!("/resources/firewall.filter/rules/{i}"),
                    format!("blocks management access on {}", self.interface),
                ));
            }
        }
        Ok(())
    }

    fn check(&self, resources: &Resources) -> Result<(), ProtocolError> {
        self.check_interface(resources)?;
        self.check_routes(resources)?;
        let zone = self.zone(resources);
        if let Some(filter) = managed(&resources.firewall_filter) {
            self.check_filter(filter, zone)?;
        }
        if let Some(nat) = managed(&resources.firewall_nat) {
            let captured = |f: &PortForward| self.captured_by(f, zone);
            if let Some(i) = nat.port_forwards.iter().position(captured) {
                return Err(violation(
                    format!("/resources/firewall.nat/port_forwards/{i}"),
                    format!("redirects a management port on {}", self.interface),
                ));
            }
        }
        Ok(())
    }

    fn view<'a>(&'a self, resources: &'a Resources) -> View<'a> {
        let zone = self.zone(resources);
        let peers = nets(&self.peers);
        View {
            interfaces: managed(&resources.interfaces).map(|_| chain(resources, &self.interface)),
            pppoe: self.pppoe(resources),
            carrier: self
                .pppoe(resources)
                .map(|p| chain(resources, &p.parent))
                .unwrap_or_default(),
            routes: managed(&resources.routes).map(|s| {
                let to_peer = |route: &&Route| {
                    Net::parse(&route.destination)
                        .is_none_or(|net| peers.iter().any(|p| p.overlaps(&net)))
                };
                s.items.iter().filter(to_peer).collect()
            }),
            rules: managed(&resources.firewall_filter).map(|s| {
                s.rules
                    .iter()
                    .filter(|r| self.may_match(&r.matches, zone))
                    .collect()
            }),
            forwards: managed(&resources.firewall_nat).map(|s| {
                s.port_forwards
                    .iter()
                    .filter(|f| self.captured_by(f, zone))
                    .collect()
            }),
        }
    }
}

fn zone_fits(rule: Option<&ZoneName>, zone: Option<&ZoneName>) -> bool {
    match (rule, zone) {
        (Some(rule), Some(zone)) => rule == zone,
        _ => true,
    }
}

/// The part of a configuration that decides about one management path. `None` means
/// that the platform owns it.
#[derive(PartialEq)]
struct View<'a> {
    interfaces: Option<Vec<&'a Interface>>,
    pppoe: Option<&'a Pppoe>,
    carrier: Vec<&'a Interface>,
    routes: Option<Vec<&'a Route>>,
    rules: Option<Vec<&'a FilterRule>>,
    forwards: Option<Vec<&'a PortForward>>,
}

impl LocalPolicy {
    /// Refuse a document that takes a management path away. One finding per path.
    pub fn check(&self, resources: &Resources) -> Vec<ProtocolError> {
        self.management
            .iter()
            .filter_map(|path| path.check(resources).err())
            .collect()
    }

    /// Refuse a document if a management interface is not on its port, as after WAN and
    /// LAN were swapped. A port that is missing, that exists twice or that cannot be found
    /// below the interface is refused too. One finding per path.
    pub fn check_ports(&self, resources: &Resources, links: &[Link]) -> Vec<ProtocolError> {
        self.management
            .iter()
            .filter_map(|path| path.check_port(resources, links).err())
            .collect()
    }

    /// Whether a change touches a management path. Anything uncertain counts.
    pub fn touched(&self, current: &Resources, desired: &Resources) -> bool {
        if self.management.is_empty() {
            return current.interfaces != desired.interfaces
                || current.routes != desired.routes
                || current.wan_pppoe != desired.wan_pppoe
                || current.firewall_filter != desired.firewall_filter
                || current.firewall_nat != desired.firewall_nat;
        }
        self.management
            .iter()
            .any(|path| path.view(current) != path.view(desired))
    }
}
