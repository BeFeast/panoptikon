//! Versioned, normalized desired state of a Gateway v0 host.
//!
//! The JSON form of [`DesiredState`] is the contract between `import-pfsense`
//! and `render`. Every list is sorted at import time so that the same input
//! always produces byte-identical JSON. Secrets are never stored here: only
//! Infisical references (`infisical://...`) that a deploy step resolves.

use std::net::{IpAddr, Ipv4Addr};

use serde::{Deserialize, Serialize};

/// Current schema version. Bump on any incompatible change of the JSON shape.
pub const SCHEMA_VERSION: u32 = 1;

/// Infisical reference of the PPPoE user name.
pub const PPPOE_USER_REF: &str = "infisical://infrastructure/prod/pfsense/pppoe-user";
/// Infisical reference of the PPPoE password.
pub const PPPOE_PASSWORD_REF: &str = "infisical://infrastructure/prod/pfsense/pppoe-password";
/// Infisical reference of the Cloudflare API token used for DDNS.
pub const CLOUDFLARE_DDNS_TOKEN_REF: &str =
    "infisical://external/prod/cloudflare/api-token-ddns-oklabs-me";

/// Linux interface name pppd is told to create (`ifname`).
pub const PPP_IFNAME: &str = "ppp0";
/// MTU/MRU of the PPPoE link.
pub const PPPOE_MTU: u16 = 1492;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesiredState {
    pub schema_version: u32,
    /// Host-specific render parameters. Never imported; set by an overlay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<Host>,
    pub source: Source,
    pub system: System,
    pub wan: Wan,
    pub lan: Lan,
    pub firewall: Firewall,
    pub dhcp: Option<Dhcp>,
    pub dns: Dns,
    pub nat: Nat,
    pub ddns: Vec<Ddns>,
    /// Gateway management plane (API listener). Never imported; set by an
    /// overlay or the CLI, never by the API itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub management: Option<Management>,
}

/// Default TCP port of the gateway management API.
pub const DEFAULT_API_PORT: u16 = 8443;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Management {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<ManagementApi>,
}

/// `panoptikon-gw serve`: mTLS API on one LAN address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagementApi {
    /// Listen address; `None` = the LAN address (the only one allowed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen: Option<Ipv4Addr>,
    #[serde(default = "default_api_port")]
    pub port: u16,
    /// Only these LAN hosts may reach the API port (nftables).
    pub controller_ips: Vec<Ipv4Addr>,
    /// Subject CNs of client certificates that may use the API.
    pub allowed_client_cns: Vec<String>,
}

fn default_api_port() -> u16 {
    DEFAULT_API_PORT
}

impl ManagementApi {
    pub fn listen_addr(&self, lan: &Lan) -> Ipv4Addr {
        self.listen.unwrap_or(lan.address)
    }
}

impl DesiredState {
    /// Management API settings, if the API is enabled.
    pub fn api(&self) -> Option<&ManagementApi> {
        self.management.as_ref().and_then(|m| m.api.as_ref())
    }

    /// Linux NIC names on the gateway VM: overlay values or the defaults.
    pub fn interfaces(&self) -> HostInterfaces {
        self.host
            .as_ref()
            .map(|h| h.interfaces.clone())
            .unwrap_or_default()
    }
}

/// Render parameters of the gateway host itself (not part of pfSense).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// Gateway host name; replaces `system.hostname` (also its DNS name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(default)]
    pub interfaces: HostInterfaces,
    #[serde(default)]
    pub wan_monitor: WanMonitorSettings,
    #[serde(default, skip_serializing_if = "LanMonitorSettings::is_empty")]
    pub lan_monitor: LanMonitorSettings,
}

/// LAN-side probe: wired LAN hosts pinged through the LAN NIC, to tell a
/// sick gateway from a sick LAN segment. Rendered only when targets are set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LanMonitorSettings {
    /// LAN addresses to ping (at most 8), e.g. always-on hosts behind the
    /// core switch.
    #[serde(default)]
    pub targets: Vec<std::net::Ipv4Addr>,
    /// Consecutive rounds that must disagree with the current state before it
    /// changes (and alerts). Default 3; 1 disables the hysteresis.
    #[serde(default)]
    pub consecutive: Option<u8>,
}

impl LanMonitorSettings {
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty() && self.consecutive.is_none()
    }
}

/// Most LAN monitor targets (probed in parallel each round).
pub const LAN_MONITOR_MAX_TARGETS: usize = 8;

/// WAN monitor (dpinger replacement) settings that pfSense does not hold.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WanMonitorSettings {
    /// Shell command run on every state change with arguments
    /// `<old-state> <new-state> <loss-percent> <avg-rtt-ms> <failed-targets>`.
    #[serde(default)]
    pub alert_command: Option<String>,
    /// Second target beyond the ISP's PPPoE endpoint (e.g. a public IP), to
    /// catch outages in the ISP core while the PPPoE session stays up.
    #[serde(default)]
    pub secondary_ip: Option<std::net::Ipv4Addr>,
    /// Consecutive rounds that must disagree with the current state before it
    /// changes (and alerts). Default 3; 1 disables the hysteresis.
    #[serde(default)]
    pub consecutive: Option<u8>,
}

/// Default Linux NIC names of the Debian 13 gateway VM (predictable names).
pub const DEFAULT_WAN_NIC: &str = "ens18";
pub const DEFAULT_LAN_NIC: &str = "ens19";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostInterfaces {
    /// NIC carrying PPPoE (untagged).
    #[serde(default = "default_wan_nic")]
    pub wan_nic: String,
    #[serde(default = "default_lan_nic")]
    pub lan_nic: String,
}

fn default_wan_nic() -> String {
    DEFAULT_WAN_NIC.into()
}
fn default_lan_nic() -> String {
    DEFAULT_LAN_NIC.into()
}

impl Default for HostInterfaces {
    fn default() -> Self {
        HostInterfaces {
            wan_nic: default_wan_nic(),
            lan_nic: default_lan_nic(),
        }
    }
}

/// Where the state came from. Deterministic: no timestamps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    /// Always `pfsense-config-xml` for now.
    pub kind: String,
    /// `<version>` of the pfSense config schema.
    pub pfsense_config_version: String,
    /// sha256 of the imported `config.xml` bytes.
    pub config_sha256: String,
    /// REST API dump files that were cross-checked against config.xml.
    pub api_cross_checked: Vec<String>,
    /// Import warnings (dead or harmless items that were not carried over).
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct System {
    pub hostname: String,
    pub domain: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wan {
    /// NIC carrying PPPoE on the pfSense host. The Linux name is a render
    /// parameter (`host.interfaces.wan_nic`).
    pub pfsense_nic: String,
    /// Linux interface created by pppd.
    pub ppp_ifname: String,
    pub pppoe: Pppoe,
    pub mtu: u16,
    /// Clamp TCP MSS to the route MTU for traffic leaving through the PPPoE link.
    pub mss_clamp: bool,
    /// Drop forwarded traffic from WAN with RFC 1918 / loopback sources.
    pub block_private: bool,
    /// Drop forwarded traffic from WAN with reserved (bogon) sources.
    pub block_bogons: bool,
    pub monitor: Monitor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pppoe {
    pub username_ref: String,
    pub password_ref: String,
    /// PPPoE service name (pfSense `provider`), if the ISP needs one.
    pub service_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Monitor {
    /// Explicit monitor IP; `None` = default (the PPPoE peer address).
    pub ip: Option<Ipv4Addr>,
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lan {
    /// LAN NIC on the pfSense host; Linux name is `host.interfaces.lan_nic`.
    pub pfsense_nic: String,
    pub address: Ipv4Addr,
    pub prefix: u8,
}

impl Lan {
    pub fn netmask(&self) -> Ipv4Addr {
        prefix_mask(self.prefix)
    }
    pub fn network(&self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.address) & u32::from(self.netmask()))
    }
    pub fn broadcast(&self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.network()) | !u32::from(self.netmask()))
    }
    pub fn cidr(&self) -> String {
        format!("{}/{}", self.network(), self.prefix)
    }
    pub fn contains(&self, ip: Ipv4Addr) -> bool {
        u32::from(ip) & u32::from(self.netmask()) == u32::from(self.network())
    }
}

pub fn prefix_mask(prefix: u8) -> Ipv4Addr {
    if prefix == 0 {
        Ipv4Addr::new(0, 0, 0, 0)
    } else {
        Ipv4Addr::from(u32::MAX << (32 - u32::from(prefix.min(32))))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Firewall {
    /// pfSense "Default allow LAN to any rule" (IPv4) is present and enabled.
    pub lan_to_wan_allowed: bool,
    /// Rate-limited `log prefix "pgw-drop "` before the WAN input and
    /// forward drops (journal: `journalctl -k -g pgw-drop`).
    #[serde(default = "default_true")]
    pub log_drops: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dhcp {
    pub range_start: Ipv4Addr,
    pub range_end: Ipv4Addr,
    pub default_lease_secs: u32,
    /// pfSense max lease time. dnsmasq has no equivalent; kept for the record.
    pub max_lease_secs: Option<u32>,
    pub gateway: Ipv4Addr,
    pub dns_servers: Vec<Ipv4Addr>,
    pub domain: String,
    /// Sorted by IP.
    pub reservations: Vec<Reservation>,
}

impl Dhcp {
    pub fn in_range(&self, ip: Ipv4Addr) -> bool {
        u32::from(ip) >= u32::from(self.range_start) && u32::from(ip) <= u32::from(self.range_end)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reservation {
    /// Lowercase, colon separated.
    pub mac: String,
    pub ip: Ipv4Addr,
    pub hostname: Option<String>,
    pub description: Option<String>,
    pub default_lease_secs: Option<u32>,
    pub max_lease_secs: Option<u32>,
    /// Added by an overlay file, not imported from pfSense.
    #[serde(default, skip_serializing_if = "is_false")]
    pub from_overlay: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dns {
    pub dnssec: bool,
    pub hide_identity: bool,
    pub hide_version: bool,
    pub harden_dnssec_stripped: bool,
    pub forwarding: bool,
    pub forward_tls_upstream: bool,
    pub register_dhcp: bool,
    pub register_dhcp_static: bool,
    /// pfSense adds `<hostname>.<domain>` for the firewall itself unless disabled.
    pub register_system_host: bool,
    /// DNS rebinding protection: strip private addresses from upstream
    /// answers (pfSense default unless `system/webgui/nodnsrebindcheck`).
    pub rebind_protection: bool,
    pub system_domain_local_zone_type: String,
    pub upstream_servers: Vec<Ipv4Addr>,
    /// Sorted by FQDN.
    pub host_overrides: Vec<HostOverride>,
    /// pfSense domain overrides: queries below `domain` go to these servers.
    /// Sorted by domain. The only zones exempted from rebinding protection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub domain_overrides: Vec<DomainOverride>,
    /// Structured local zones (managed by the API). Sorted by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub zones: Vec<DnsZone>,
    pub custom_options: Option<CustomOptions>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneKind {
    /// `local-zone redirect`: the name and everything below answer with `ips`.
    Redirect,
    /// `local-zone transparent` below a redirect zone: resolves on its own.
    CarveOut,
    /// `local-zone typetransparent`: only this name answers with `ips`.
    SingleName,
}

impl ZoneKind {
    pub fn unbound_type(self) -> &'static str {
        match self {
            ZoneKind::Redirect => "redirect",
            ZoneKind::CarveOut => "transparent",
            ZoneKind::SingleName => "typetransparent",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DnsZone {
    /// Without the trailing dot, lowercase.
    pub name: String,
    pub kind: ZoneKind,
    #[serde(default)]
    pub ips: Vec<Ipv4Addr>,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainOverride {
    pub domain: String,
    /// In pfSense order.
    pub servers: Vec<ForwardServer>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForwardServer {
    pub ip: Ipv4Addr,
    /// `None` = 53.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostOverride {
    /// Empty = the domain apex.
    pub host: String,
    pub domain: String,
    pub ips: Vec<IpAddr>,
    pub description: Option<String>,
    #[serde(default)]
    pub aliases: Vec<HostAlias>,
}

impl HostOverride {
    pub fn fqdn(&self) -> String {
        fqdn(&self.host, &self.domain)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostAlias {
    pub host: String,
    pub domain: String,
    pub description: Option<String>,
}

impl HostAlias {
    pub fn fqdn(&self) -> String {
        fqdn(&self.host, &self.domain)
    }
}

pub fn fqdn(host: &str, domain: &str) -> String {
    if host.is_empty() {
        domain.to_string()
    } else {
        format!("{host}.{domain}")
    }
}

/// Unbound custom options. `verbatim` is what pfSense stored (base64-decoded);
/// it is rendered as is. `parsed` is a derived view for validation and reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomOptions {
    pub verbatim: String,
    pub parsed: CustomOptionsView,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomOptionsView {
    /// Clause headers in order of appearance (`server`, `forward-zone`, ...).
    pub clauses: Vec<String>,
    pub local_zones: Vec<LocalZone>,
    pub local_data: Vec<String>,
    /// Other directive names, for the report.
    pub other_directives: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalZone {
    pub name: String,
    #[serde(rename = "type")]
    pub zone_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nat {
    /// `automatic` or `hybrid`.
    pub outbound_mode: String,
    pub outbound_mappings: Vec<OutboundMapping>,
    /// Sorted by (external port, protocol).
    pub port_forwards: Vec<PortForward>,
    /// NAT reflection. Only `false` is supported.
    pub reflection: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Protocol {
    #[serde(rename = "tcp")]
    Tcp,
    #[serde(rename = "udp")]
    Udp,
    #[serde(rename = "tcp/udp")]
    TcpUdp,
}

impl Protocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Protocol::Tcp => "tcp",
            Protocol::Udp => "udp",
            Protocol::TcpUdp => "tcp/udp",
        }
    }
    pub fn overlaps(self, other: Protocol) -> bool {
        self == other || self == Protocol::TcpUdp || other == Protocol::TcpUdp
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutboundMapping {
    /// Source network in CIDR form, inside the LAN.
    pub source: String,
    /// `None` = any protocol.
    pub protocol: Option<Protocol>,
    /// Match only this source port (needs a protocol).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_port: Option<u16>,
    pub static_port: bool,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortForward {
    pub protocol: Protocol,
    pub external_port: u16,
    pub target: Ipv4Addr,
    pub target_port: u16,
    pub description: Option<String>,
    /// How pfSense lets the redirected traffic through.
    pub filter: ForwardFilter,
}

/// pfSense port-forward filter rule association. Only these two pass
/// traffic in pfSense without a separate, unsupported filter rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ForwardFilter {
    /// `associated-rule-id` = `pass`: the redirect itself passes (pf `rdr pass`).
    #[serde(rename = "pass")]
    Pass,
    /// An enabled WAN pass rule associated with the redirect, matching its
    /// protocol, target and port.
    #[serde(rename = "associated_rule")]
    AssociatedRule,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ddns {
    pub provider: String,
    /// `@` or empty = zone apex.
    pub host: String,
    /// Zone name.
    pub domain: String,
    /// Cloudflare TTL; 1 = automatic.
    pub ttl: u32,
    pub proxied: bool,
    pub token_ref: String,
}

impl Ddns {
    pub fn record_name(&self) -> String {
        if self.host.is_empty() || self.host == "@" {
            self.domain.clone()
        } else {
            format!("{}.{}", self.host, self.domain)
        }
    }
}

/// Parse `a.b.c.d/nn`.
pub fn parse_cidr(s: &str) -> Option<(Ipv4Addr, u8)> {
    let (ip, prefix) = s.split_once('/')?;
    let ip: Ipv4Addr = ip.parse().ok()?;
    let prefix: u8 = prefix.parse().ok()?;
    (prefix <= 32).then_some((ip, prefix))
}
