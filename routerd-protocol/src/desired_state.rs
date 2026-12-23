//! The desired-state document, schema `panoptikon.routerd/v1`.
//!
//! A document is complete, not a patch, and every object in it is closed. It has no
//! field for a command, script, path or raw daemon configuration. It also has no
//! management policy: management access is local policy of the device, which Core
//! can read and never change. Generation numbers are not part of a document either,
//! because routerd allocates them when it stages one.

use std::fmt;
use std::marker::PhantomData;

use serde::de::{self, Deserializer, MapAccess, Visitor};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::common::{
    CapabilityId, DnsName, ErrorCode, HostName, IfName, Ip, Label, MacAddr, NonEmpty, Port, Prefix,
    ProtocolError, ResourceKind, ServiceName, SlotName, Uuid, ZoneName,
};
use crate::decode::{decode_value, present, rethrow, unique, Wire};

/// Desired-state schemas this crate implements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SchemaVersion {
    #[serde(rename = "panoptikon.routerd/v1")]
    V1,
}

impl SchemaVersion {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::V1 => "panoptikon.routerd/v1",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesiredState {
    pub schema: SchemaVersion,
    /// Capability IDs the document relies on.
    #[serde(deserialize_with = "unique")]
    pub requires: Vec<CapabilityId>,
    pub resources: Resources,
}

impl Wire for DesiredState {
    /// A document of another version is refused for its version, not for the fields
    /// that version added.
    fn precheck(value: &Value) -> Result<(), ProtocolError> {
        match value.get("schema").and_then(Value::as_str) {
            Some(schema) if schema != SchemaVersion::V1.as_str() => Err(ProtocolError::at(
                ErrorCode::SchemaUnsupported,
                "/schema",
                format!("supported schema: {}", SchemaVersion::V1.as_str()),
            )),
            _ => Ok(()),
        }
    }

    fn validate(&self) -> Result<(), ProtocolError> {
        if let Some(Section::Managed(routes)) = &self.resources.routes {
            for (i, route) in routes.items.iter().enumerate() {
                if route.via.is_none() && route.interface.is_none() {
                    return Err(ProtocolError::at(
                        ErrorCode::SchemaInvalid,
                        format!("/resources/routes/items/{i}"),
                        "a route needs via, interface or both",
                    ));
                }
            }
        }
        Ok(())
    }
}

/// One resource: described completely, or explicitly left to the platform.
///
/// On the wire both forms are an object with `managed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Section<T> {
    Unmanaged,
    Managed(T),
}

impl<T> Section<T> {
    fn managed(&self) -> Option<&T> {
        match self {
            Self::Unmanaged => None,
            Self::Managed(section) => Some(section),
        }
    }
}

impl<T: Serialize> Serialize for Section<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Tagged<'a, T> {
            managed: bool,
            #[serde(flatten)]
            section: Option<&'a T>,
        }
        Tagged {
            managed: self.managed().is_some(),
            section: self.managed(),
        }
        .serialize(s)
    }
}

impl<'de, T: de::DeserializeOwned> Deserialize<'de> for Section<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_map(SectionVisitor(PhantomData))
    }
}

struct SectionVisitor<T>(PhantomData<T>);

impl<'de, T: de::DeserializeOwned> Visitor<'de> for SectionVisitor<T> {
    type Value = Section<T>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a resource section")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
        let mut managed: Option<bool> = None;
        let mut fields = Map::new();
        while let Some(key) = access.next_key::<String>()? {
            let duplicate = if key == "managed" {
                managed.replace(access.next_value()?).is_some()
            } else {
                fields.insert(key, access.next_value()?).is_some()
            };
            if duplicate {
                return Err(de::Error::custom("duplicate field"));
            }
        }
        match managed {
            None => Err(de::Error::missing_field("managed")),
            Some(true) => decode_value(Value::Object(fields))
                .map(Section::Managed)
                .map_err(rethrow),
            Some(false) => match fields.keys().next() {
                None => Ok(Section::Unmanaged),
                Some(field) => Err(de::Error::unknown_field(field, &["managed"])),
            },
        }
    }
}

/// One optional section per resource. The device decides which ones are needed, see
/// [`CapabilityReport::check_desired_state`].
///
/// [`CapabilityReport::check_desired_state`]:
///     crate::capabilities::CapabilityReport::check_desired_state
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resources {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub interfaces: Option<Section<Interfaces>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub routes: Option<Section<Routes>>,
    #[serde(
        rename = "wan.pppoe",
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub wan_pppoe: Option<Section<Pppoe>>,
    #[serde(
        rename = "firewall.filter",
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub firewall_filter: Option<Section<Filter>>,
    #[serde(
        rename = "firewall.nat",
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub firewall_nat: Option<Section<Nat>>,
    #[serde(
        rename = "dhcp.v4",
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub dhcp_v4: Option<Section<DhcpV4>>,
    #[serde(
        rename = "dns.resolver",
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub dns_resolver: Option<Section<DnsResolver>>,
}

/// What a managed section needs from the device.
pub(crate) struct Usage {
    pub kind: ResourceKind,
    pub features: Vec<&'static str>,
    pub counts: Vec<(&'static str, usize)>,
}

impl Resources {
    /// Whether the document has a section for this resource, managed or not.
    pub fn contains(&self, id: &str) -> bool {
        ResourceKind::ALL
            .into_iter()
            .find(|kind| kind.as_str() == id)
            .is_some_and(|kind| match kind {
                ResourceKind::Interfaces => self.interfaces.is_some(),
                ResourceKind::Routes => self.routes.is_some(),
                ResourceKind::WanPppoe => self.wan_pppoe.is_some(),
                ResourceKind::FirewallFilter => self.firewall_filter.is_some(),
                ResourceKind::FirewallNat => self.firewall_nat.is_some(),
                ResourceKind::DhcpV4 => self.dhcp_v4.is_some(),
                ResourceKind::DnsResolver => self.dns_resolver.is_some(),
            })
    }

    /// Features and sizes of the managed sections. An optional behaviour that a
    /// document uses must be listed here, or a device without it would accept the
    /// document and leave that part out.
    pub(crate) fn usage(&self) -> Vec<Usage> {
        fn section<T>(section: &Option<Section<T>>) -> Option<&T> {
            section.as_ref().and_then(Section::managed)
        }
        fn features<const N: usize>(used: [(&'static str, bool); N]) -> Vec<&'static str> {
            used.into_iter()
                .filter_map(|(name, used)| used.then_some(name))
                .collect()
        }

        let mut usage = Vec::new();
        let mut add = |kind, features, counts| {
            usage.push(Usage {
                kind,
                features,
                counts,
            })
        };
        if let Some(s) = section(&self.interfaces) {
            let vlans = s.items.iter().filter(|i| i.vlan.is_some()).count();
            add(
                ResourceKind::Interfaces,
                features([("vlan", vlans > 0)]),
                vec![("max_vlans", vlans)],
            );
        }
        if section(&self.routes).is_some() {
            add(ResourceKind::Routes, vec![], vec![]);
        }
        if section(&self.wan_pppoe).is_some() {
            add(ResourceKind::WanPppoe, vec![], vec![]);
        }
        if let Some(s) = section(&self.firewall_filter) {
            let zones = s
                .rules
                .iter()
                .any(|r| r.matches.from_zone.is_some() || r.matches.to_zone.is_some());
            add(
                ResourceKind::FirewallFilter,
                features([("zones", zones)]),
                vec![("max_rules", s.rules.len())],
            );
        }
        if section(&self.firewall_nat).is_some() {
            add(ResourceKind::FirewallNat, vec![], vec![]);
        }
        if section(&self.dhcp_v4).is_some() {
            add(ResourceKind::DhcpV4, vec![], vec![]);
        }
        if let Some(s) = section(&self.dns_resolver) {
            add(
                ResourceKind::DnsResolver,
                features([
                    ("host_overrides", !s.host_overrides.is_empty()),
                    ("domain_overrides", !s.domain_overrides.is_empty()),
                    ("dnssec", s.dnssec == Some(true)),
                    (
                        "dns_over_tls",
                        s.upstreams.iter().any(|u| u.tls_name.is_some()),
                    ),
                ]),
                vec![],
            );
        }
        usage
    }
}

/// Name of a secret on the device. The value never travels in a document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretRef {
    pub secret_ref: SlotName,
}

bounded_int!(
    /// 802.1Q VLAN ID.
    VlanId, u16, 1, 4094
);
bounded_int!(
    /// Interface MTU.
    Mtu, u16, 576, 9216
);
bounded_int!(
    /// MTU of a PPPoE session.
    PppoeMtu, u16, 576, 1500
);
bounded_int!(
    /// DHCP lease time.
    LeaseSeconds, u32, 120, u32::MAX
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Interfaces {
    pub items: Vec<Interface>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Interface {
    pub name: IfName,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub parent: Option<IfName>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub vlan: Option<VlanId>,
    pub zone: ZoneName,
    pub addresses: Vec<Prefix>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub mtu: Option<Mtu>,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Routes {
    pub items: Vec<Route>,
}

/// Needs `via`, `interface` or both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub destination: Prefix,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub via: Option<Ip>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub interface: Option<IfName>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub metric: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pppoe {
    pub parent: IfName,
    pub interface: IfName,
    pub username: SecretRef,
    pub password: SecretRef,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub service_name: Option<ServiceName>,
    pub mtu: PppoeMtu,
}

/// The only default verdict v1 has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefaultVerdict {
    Drop,
}

/// Rules apply in list order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    pub default_forward: DefaultVerdict,
    pub default_input: DefaultVerdict,
    pub rules: Vec<FilterRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilterRule {
    pub id: Uuid,
    #[serde(rename = "match")]
    pub matches: Match,
    pub action: RuleAction,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub log: Option<bool>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<Label>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleAction {
    Accept,
    Drop,
    Reject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IpProtocol {
    Tcp,
    Udp,
    Icmp,
    Icmpv6,
}

/// An absent field matches everything. A list never may be empty, because that could
/// be read as "nothing" or "everything".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Match {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub from_zone: Option<ZoneName>,
    /// `self` is traffic to the device.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub to_zone: Option<ZoneName>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub protocol: Option<IpProtocol>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub source: Option<NonEmpty<Prefix>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub destination: Option<NonEmpty<Prefix>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub destination_ports: Option<NonEmpty<Port>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nat {
    pub masquerade_zones: Vec<ZoneName>,
    pub port_forwards: Vec<PortForward>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForwardProtocol {
    Tcp,
    Udp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortForward {
    pub id: Uuid,
    pub from_zone: ZoneName,
    pub protocol: ForwardProtocol,
    pub port: Port,
    pub target: Ip,
    pub target_port: Port,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<Label>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DhcpV4 {
    pub scopes: Vec<DhcpScope>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DhcpScope {
    pub interface: IfName,
    pub range_start: Ip,
    pub range_end: Ip,
    pub lease_seconds: LeaseSeconds,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub gateway: Option<Ip>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub dns_servers: Option<Vec<Ip>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub domain: Option<DnsName>,
    pub reservations: Vec<DhcpReservation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DhcpReservation {
    pub mac: MacAddr,
    pub ip: Ip,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub hostname: Option<HostName>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DnsResolver {
    pub listen: Vec<IfName>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub dnssec: Option<bool>,
    pub upstreams: Vec<DnsUpstream>,
    pub host_overrides: Vec<HostOverride>,
    pub domain_overrides: Vec<DomainOverride>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DnsUpstream {
    pub address: Ip,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub port: Option<Port>,
    /// Name to verify. Its presence selects DNS over TLS.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub tls_name: Option<DnsName>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostOverride {
    pub name: DnsName,
    pub addresses: NonEmpty<Ip>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainOverride {
    pub domain: DnsName,
    pub server: Ip,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub port: Option<Port>,
}
