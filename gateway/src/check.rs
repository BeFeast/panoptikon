//! Semantic validation of a [`DesiredState`]. Runs at the end of import and
//! again before every render, so a hand-edited state file gets the same checks.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr};

use crate::custom_options;
use crate::model::*;

/// Collected import/validation findings. Errors are fatal; warnings are reported.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Issues {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl Issues {
    pub fn error(&mut self, msg: impl Into<String>) {
        self.errors.push(msg.into());
    }
    pub fn warn(&mut self, msg: impl Into<String>) {
        self.warnings.push(msg.into());
    }
    pub fn extend(&mut self, other: Issues) {
        self.errors.extend(other.errors);
        self.warnings.extend(other.warnings);
    }
    pub fn has_errors(&self) -> bool {
        !self.errors.is_empty()
    }
    /// Human-readable report, errors first.
    pub fn report(&self) -> String {
        let mut s = String::new();
        if !self.errors.is_empty() {
            s.push_str(&format!("{} error(s):\n", self.errors.len()));
            for e in &self.errors {
                s.push_str(&format!("  ERROR   {e}\n"));
            }
        }
        if !self.warnings.is_empty() {
            s.push_str(&format!("{} warning(s):\n", self.warnings.len()));
            for w in &self.warnings {
                s.push_str(&format!("  WARNING {w}\n"));
            }
        }
        s
    }
}

/// One DNS label: lowercase letters, digits, inner hyphens, 1..=63 chars.
pub fn is_dns_label(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 63
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        && b[0] != b'-'
        && b[b.len() - 1] != b'-'
}

/// A DNS name made of [`is_dns_label`] labels (no trailing dot), max 253 chars.
pub fn is_dns_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 253 && s.split('.').all(is_dns_label)
}

/// `infisical://` reference made of safe characters only, so it can be
/// interpolated into rendered comments and placeholders verbatim.
pub fn is_secret_ref(s: &str) -> bool {
    s.strip_prefix("infisical://").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "/-_.".contains(c))
    })
}

/// Lowercase colon-separated MAC.
pub fn is_normalized_mac(s: &str) -> bool {
    let parts: Vec<&str> = s.split(':').collect();
    parts.len() == 6
        && parts.iter().all(|p| {
            p.len() == 2
                && p.chars()
                    .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
        })
}

/// Normalize a MAC from `AA:bb-CC...` forms; `None` if invalid.
pub fn normalize_mac(s: &str) -> Option<String> {
    let m = s.trim().to_ascii_lowercase().replace('-', ":");
    is_normalized_mac(&m).then_some(m)
}

/// TLS authentication name for well-known DNS-over-TLS upstreams.
pub fn dot_auth_name(ip: Ipv4Addr) -> Option<&'static str> {
    match ip.octets() {
        [1, 1, 1, 1] | [1, 0, 0, 1] => Some("cloudflare-dns.com"),
        [8, 8, 8, 8] | [8, 8, 4, 4] => Some("dns.google"),
        _ => None,
    }
}

pub fn validate_state(s: &DesiredState) -> Issues {
    let mut i = Issues::default();
    if s.schema_version != SCHEMA_VERSION {
        i.error(format!(
            "schema_version {} is not supported (expected {SCHEMA_VERSION})",
            s.schema_version
        ));
        return i;
    }
    if !is_dns_label(&s.system.hostname) {
        i.error(format!(
            "system.hostname {:?} is not a DNS label",
            s.system.hostname
        ));
    }
    if !is_dns_name(&s.system.domain) {
        i.error(format!(
            "system.domain {:?} is not a DNS name",
            s.system.domain
        ));
    }
    validate_interfaces(s, &mut i);
    validate_wan(s, &mut i);
    validate_lan_monitor(s, &mut i);
    validate_lan(s, &mut i);
    if let Some(d) = &s.dhcp {
        validate_dhcp(s, d, &mut i);
    }
    validate_dns(s, &mut i);
    validate_zones(s, &mut i);
    validate_nat(s, &mut i);
    validate_management(s, &mut i);
    for (n, d) in s.ddns.iter().enumerate() {
        if d.provider != "cloudflare" {
            i.error(format!(
                "ddns[{n}]: provider {:?} is not supported",
                d.provider
            ));
        }
        if !(d.host.is_empty() || d.host == "@" || is_dns_name(&d.host)) {
            i.error(format!("ddns[{n}]: host {:?} is not a DNS name", d.host));
        }
        if !is_dns_name(&d.domain) {
            i.error(format!(
                "ddns[{n}]: domain {:?} is not a DNS name",
                d.domain
            ));
        }
        if !is_secret_ref(&d.token_ref) {
            i.error(format!(
                "ddns[{n}]: token_ref must be an infisical:// reference"
            ));
        }
        if !(d.ttl == 1 || (30..=86400).contains(&d.ttl)) {
            i.error(format!(
                "ddns[{n}]: ttl {} out of range (1 or 30..86400)",
                d.ttl
            ));
        }
    }
    let mut names = BTreeSet::new();
    for d in &s.ddns {
        if !names.insert(d.record_name()) {
            i.error(format!("ddns: record {} is listed twice", d.record_name()));
        }
    }
    // The rendered updater reads one token file for every record.
    if let Some(first) = s.ddns.first() {
        if s.ddns.iter().any(|d| d.token_ref != first.token_ref) {
            i.error("ddns: all records must use the same token_ref (one token file is rendered)");
        }
    }
    i
}

/// Interface identifier: letters, digits, `-`, `_`, `.` (VLAN suffix), at
/// most 15 bytes (IFNAMSIZ - 1); no whitespace, quotes or line breaks.
pub fn is_nic_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 15
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

fn validate_interfaces(s: &DesiredState, i: &mut Issues) {
    let ifs = s.interfaces();
    for (name, nic) in [
        ("host.interfaces.wan_nic", &ifs.wan_nic),
        ("host.interfaces.lan_nic", &ifs.lan_nic),
    ] {
        if !is_nic_name(nic) {
            i.error(format!("{name} {nic:?} is not a valid interface name"));
        } else if nic.contains('.') {
            i.error(format!(
                "{name} {nic:?} looks like a VLAN interface; only untagged NICs are supported"
            ));
        }
    }
    // The physical WAN NIC, the LAN NIC and the PPP interface must all be
    // different: the firewall classifies traffic by interface name.
    let names = [
        ("host.interfaces.wan_nic", ifs.wan_nic.as_str()),
        ("host.interfaces.lan_nic", ifs.lan_nic.as_str()),
        ("wan.ppp_ifname", s.wan.ppp_ifname.as_str()),
    ];
    for (a, (an, av)) in names.iter().enumerate() {
        for (bn, bv) in &names[a + 1..] {
            if av == bv {
                i.error(format!("{an} and {bn} are the same interface ({av})"));
            }
        }
        if *av == "lo" {
            i.error(format!("{an} must not be the loopback interface"));
        }
    }
    if let Some(cmd) = s
        .host
        .as_ref()
        .and_then(|h| h.wan_monitor.alert_command.as_ref())
    {
        if cmd.trim().is_empty() || cmd.len() > 512 || cmd.contains(['\'', '\n', '\r', '\0']) {
            i.error("host.wan_monitor.alert_command must be one line, at most 512 characters, without single quotes");
        }
    }
    if let Some(m) = s.host.as_ref().map(|h| &h.wan_monitor) {
        if let Some(n) = m.consecutive {
            if !(1..=10).contains(&n) {
                i.error(format!(
                    "host.wan_monitor.consecutive {n} out of range (1..10)"
                ));
            }
        }
        if let Some(ip) = m.secondary_ip {
            if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() || s.lan.contains(ip) {
                i.error(format!(
                    "host.wan_monitor.secondary_ip {ip} must be an address beyond the WAN"
                ));
            }
        }
    }
}

fn validate_lan_monitor(s: &DesiredState, i: &mut Issues) {
    let Some(m) = s.host.as_ref().map(|h| &h.lan_monitor) else {
        return;
    };
    if m.targets.len() > LAN_MONITOR_MAX_TARGETS {
        i.error(format!(
            "host.lan_monitor.targets: at most {LAN_MONITOR_MAX_TARGETS} targets ({} given)",
            m.targets.len()
        ));
    }
    let mut seen = BTreeSet::new();
    for ip in &m.targets {
        if !s.lan.contains(*ip)
            || *ip == s.lan.network()
            || *ip == s.lan.broadcast()
            || *ip == s.lan.address
        {
            i.error(format!(
                "host.lan_monitor.targets: {ip} must be a LAN host other than the gateway ({}/{})",
                s.lan.address, s.lan.prefix
            ));
        }
        if !seen.insert(*ip) {
            i.error(format!("host.lan_monitor.targets: {ip} is listed twice"));
        }
    }
    if let Some(n) = m.consecutive {
        if !(1..=10).contains(&n) {
            i.error(format!(
                "host.lan_monitor.consecutive {n} out of range (1..10)"
            ));
        }
    }
}

fn validate_wan(s: &DesiredState, i: &mut Issues) {
    let w = &s.wan;
    if !is_nic_name(&w.pfsense_nic) {
        i.error(format!(
            "wan.pfsense_nic {:?} is not an interface identifier",
            w.pfsense_nic
        ));
    }
    if w.ppp_ifname != PPP_IFNAME {
        i.error(format!("wan.ppp_ifname must be {PPP_IFNAME}"));
    }
    if w.mtu != PPPOE_MTU {
        i.error(format!(
            "wan.mtu {} is not supported (only {PPPOE_MTU})",
            w.mtu
        ));
    }
    for (name, r) in [
        ("wan.pppoe.username_ref", &w.pppoe.username_ref),
        ("wan.pppoe.password_ref", &w.pppoe.password_ref),
    ] {
        if !is_secret_ref(r) {
            i.error(format!("{name} must be an infisical:// reference"));
        }
    }
    if let Some(sn) = &w.pppoe.service_name {
        if sn.is_empty()
            || !sn
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        {
            i.error(format!(
                "wan.pppoe.service_name {sn:?} has unsupported characters"
            ));
        }
    }
}

fn validate_lan(s: &DesiredState, i: &mut Issues) {
    let l = &s.lan;
    if !is_nic_name(&l.pfsense_nic) {
        i.error(format!(
            "lan.pfsense_nic {:?} is not an interface identifier",
            l.pfsense_nic
        ));
    }
    if !(8..=30).contains(&l.prefix) {
        i.error(format!("lan.prefix /{} is not supported (8..30)", l.prefix));
        return;
    }
    if l.address == l.network() || l.address == l.broadcast() {
        i.error(format!(
            "lan.address {} is the network or broadcast address of {}",
            l.address,
            l.cidr()
        ));
    }
}

fn validate_dhcp(s: &DesiredState, d: &Dhcp, i: &mut Issues) {
    let lan = &s.lan;
    for (name, ip) in [
        ("range_start", d.range_start),
        ("range_end", d.range_end),
        ("gateway", d.gateway),
    ] {
        if !lan.contains(ip) {
            i.error(format!("dhcp.{name} {ip} is outside LAN {}", lan.cidr()));
        }
    }
    if u32::from(d.range_start) > u32::from(d.range_end) {
        i.error(format!(
            "dhcp range {}..{} is reversed",
            d.range_start, d.range_end
        ));
    }
    if d.in_range(lan.address) {
        i.error(format!(
            "dhcp range {}..{} contains the LAN address {}",
            d.range_start, d.range_end, lan.address
        ));
    }
    if d.default_lease_secs < 120 {
        i.error("dhcp.default_lease_secs must be >= 120 (dnsmasq minimum)");
    }
    if d.dns_servers.is_empty() {
        i.error("dhcp.dns_servers is empty");
    }
    if !is_dns_name(&d.domain) {
        i.error(format!("dhcp.domain {:?} is not a DNS name", d.domain));
    }
    let mut macs = BTreeMap::new();
    let mut ips = BTreeMap::new();
    let mut hosts = BTreeMap::new();
    for r in &d.reservations {
        let who = format!("dhcp reservation {} ({})", r.mac, r.ip);
        if !is_normalized_mac(&r.mac) {
            i.error(format!(
                "{who}: MAC is not normalized lowercase aa:bb:cc:dd:ee:ff"
            ));
        }
        if let Some(prev) = macs.insert(r.mac.clone(), r.ip) {
            i.error(format!("{who}: MAC already reserved for {prev}"));
        }
        if let Some(prev) = ips.insert(r.ip, r.mac.clone()) {
            i.error(format!("{who}: IP already reserved for {prev}"));
        }
        if !lan.contains(r.ip) || r.ip == lan.network() || r.ip == lan.broadcast() {
            i.error(format!("{who}: IP is outside LAN {}", lan.cidr()));
        }
        if r.ip == lan.address {
            i.error(format!("{who}: IP is the gateway's own LAN address"));
        }
        if d.in_range(r.ip) {
            i.warn(format!(
                "{who}: IP is inside the dynamic range {}..{} (allowed; dnsmasq never leases it to another client)",
                d.range_start, d.range_end
            ));
        }
        if let Some(h) = &r.hostname {
            if !is_dns_label(h) {
                i.error(format!("{who}: hostname {h:?} is not a DNS label"));
            } else if let Some(prev) = hosts.insert(h.clone(), r.mac.clone()) {
                i.error(format!("{who}: hostname {h} already used by {prev}"));
            }
        }
        if let Some(t) = r.default_lease_secs {
            if t < 120 {
                i.error(format!("{who}: lease time {t}s < 120s"));
            }
        }
    }
}

fn validate_dns(s: &DesiredState, i: &mut Issues) {
    let d = &s.dns;
    let mut seen_domains = BTreeSet::new();
    for o in &d.domain_overrides {
        if !is_dns_name(&o.domain) {
            i.error(format!(
                "dns domain override {:?}: not a DNS name",
                o.domain
            ));
        }
        if o.domain.ends_with(".arpa") {
            i.error(format!(
                "dns domain override {}: reverse zones are not supported",
                o.domain
            ));
        }
        if o.servers.is_empty() {
            i.error(format!("dns domain override {}: no server", o.domain));
        }
        if o.servers.iter().any(|f| f.port == Some(0)) {
            i.error(format!("dns domain override {}: port 0", o.domain));
        }
        if !seen_domains.insert(o.domain.clone()) {
            i.error(format!("dns domain override {} is listed twice", o.domain));
        }
    }
    if !custom_options::LOCAL_ZONE_TYPES.contains(&d.system_domain_local_zone_type.as_str()) {
        i.error(format!(
            "dns.system_domain_local_zone_type {:?} is not an unbound local-zone type",
            d.system_domain_local_zone_type
        ));
    }
    if d.forwarding && d.upstream_servers.is_empty() {
        i.error("dns.forwarding is on but no upstream servers are configured");
    }
    if d.forwarding && d.forward_tls_upstream {
        for ip in &d.upstream_servers {
            if dot_auth_name(*ip).is_none() {
                i.error(format!(
                    "dns upstream {ip}: no known DNS-over-TLS name (known: 1.1.1.1, 1.0.0.1, 8.8.8.8, 8.8.4.4)"
                ));
            }
        }
    }
    let mut seen: BTreeMap<String, Vec<IpAddr>> = BTreeMap::new();
    for h in &d.host_overrides {
        let fq = h.fqdn();
        if !(h.host.is_empty() || is_dns_name(&h.host)) || !is_dns_name(&h.domain) {
            i.error(format!("dns host override {fq:?}: not a valid DNS name"));
        }
        if h.ips.is_empty() {
            i.error(format!("dns host override {fq}: no IP address"));
        }
        if seen.insert(fq.clone(), h.ips.clone()).is_some() {
            i.error(format!("dns host override {fq} is defined twice"));
        }
        for a in &h.aliases {
            let afq = a.fqdn();
            if !(a.host.is_empty() || is_dns_name(&a.host)) || !is_dns_name(&a.domain) {
                i.error(format!(
                    "dns host override alias {afq:?}: not a valid DNS name"
                ));
            }
            if seen.insert(afq.clone(), h.ips.clone()).is_some() {
                i.error(format!("dns name {afq} (alias of {fq}) is defined twice"));
            }
        }
    }
    if d.register_dhcp_static {
        if let Some(dhcp) = &s.dhcp {
            for r in &dhcp.reservations {
                let Some(h) = &r.hostname else { continue };
                let fq = fqdn(h, &dhcp.domain);
                if let Some(ips) = seen.get(&fq) {
                    if !ips.contains(&IpAddr::V4(r.ip)) {
                        i.warn(format!(
                            "dns name {fq}: host override and DHCP reservation ({}) disagree; both records are served",
                            r.ip
                        ));
                    }
                }
            }
        }
    }
    if let Some(c) = &d.custom_options {
        let out = custom_options::parse(&c.verbatim);
        i.errors.extend(out.errors);
        i.warnings.extend(out.warnings);
        if out.view != c.parsed {
            i.error("dns.custom_options.parsed does not match dns.custom_options.verbatim (edited by hand?)");
        }
        let sys_zone = custom_options::normalize_name(&s.system.domain);
        if c.parsed.local_zones.iter().any(|z| z.name == sys_zone) {
            i.error(format!(
                "unbound custom_options redefines local-zone {sys_zone}, which is generated from the system domain"
            ));
        }
    }
}

/// Warning code for host-override addresses that are not host addresses.
pub const DNS_OVERRIDE_UNUSUAL_ADDRESS: &str = "dns_override_unusual_address";

/// Host-override records whose address is not a host address, as warnings.
///
/// Never an error (project decision, as for lease conflicts): imported
/// pfSense states hold blackhole overrides (`0.0.0.0`, `127.0.0.1`) and the
/// Gateway must keep applying and restoring them. Each (name, address)
/// record the renderer emits, aliases included, is compared with the
/// applied generation (`baseline`) only to say whether it is new. The
/// Controller UI refuses non-host addresses an operator types.
pub fn dns_override_addresses(s: &DesiredState, baseline: Option<&DesiredState>) -> Issues {
    let mut i = Issues::default();
    let old: Option<BTreeSet<(String, IpAddr)>> =
        baseline.map(|b| dns_records(b).into_iter().collect());
    for (name, ip) in dns_records(s) {
        let Some(why) = non_host_address(ip, &s.lan) else {
            continue;
        };
        let new = old
            .as_ref()
            .is_some_and(|o| !o.contains(&(name.clone(), ip)));
        i.warn(format!(
            "{DNS_OVERRIDE_UNUSUAL_ADDRESS}: dns host override {name}: {ip} is {why}{}",
            if new { " (new record)" } else { "" }
        ));
    }
    i
}

/// Every (name, address) record the renderer emits for the host overrides:
/// the primary name and each alias, for each address.
fn dns_records(s: &DesiredState) -> Vec<(String, IpAddr)> {
    let mut v = Vec::new();
    for h in &s.dns.host_overrides {
        let names = std::iter::once(h.fqdn()).chain(h.aliases.iter().map(|a| a.fqdn()));
        for name in names {
            v.extend(h.ips.iter().map(|ip| (name.clone(), *ip)));
        }
    }
    v
}

/// Why `ip` cannot be the address of a host a DNS name points at, or None.
/// The LAN network and broadcast addresses count only for a supported prefix
/// (`validate_lan` reports the others).
pub fn non_host_address(ip: IpAddr, lan: &crate::model::Lan) -> Option<&'static str> {
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_unspecified() {
                Some("the unspecified address")
            } else if v4.is_loopback() {
                Some("a loopback address")
            } else if v4.is_multicast() {
                Some("a multicast address")
            } else if v4.is_broadcast() {
                Some("the broadcast address")
            } else if (8..=30).contains(&lan.prefix) && v4 == lan.network() {
                Some("the LAN network address")
            } else if (8..=30).contains(&lan.prefix) && v4 == lan.broadcast() {
                Some("the LAN broadcast address")
            } else {
                None
            }
        }
        IpAddr::V6(v6) => {
            // `::ffff:a.b.c.d` would bypass the IPv4 rules and render as AAAA.
            if v6.to_ipv4_mapped().is_some() {
                Some("an IPv4-mapped IPv6 address (use the IPv4 address)")
            } else if v6.is_unspecified() {
                Some("the unspecified address")
            } else if v6.is_loopback() {
                Some("a loopback address")
            } else if v6.is_multicast() {
                Some("a multicast address")
            } else {
                None
            }
        }
    }
}

/// A client certificate CN as accepted in `management.api.allowed_client_cns`
/// (it ends up in a systemd ExecStart line).
pub fn is_client_cn(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-_@".contains(c))
}

fn validate_management(s: &DesiredState, i: &mut Issues) {
    let Some(api) = s.api() else { return };
    if let Some(l) = api.listen {
        if l != s.lan.address {
            i.error(format!(
                "management.api.listen {l}: the API listens on the LAN address {} only",
                s.lan.address
            ));
        }
    }
    if api.port == 0 || [22, 53, 67, 123].contains(&api.port) {
        i.error(format!(
            "management.api.port {}: not usable (0 or a LAN service port)",
            api.port
        ));
    }
    if api.controller_ips.is_empty() {
        i.error("management.api.controller_ips: at least one Controller address is required");
    }
    let mut seen = BTreeSet::new();
    for ip in &api.controller_ips {
        if !s.lan.contains(*ip)
            || *ip == s.lan.address
            || *ip == s.lan.network()
            || *ip == s.lan.broadcast()
        {
            i.error(format!(
                "management.api.controller_ips {ip}: must be a host inside the LAN {} other than the gateway",
                s.lan.cidr()
            ));
        }
        if !seen.insert(*ip) {
            i.error(format!("management.api.controller_ips {ip}: listed twice"));
        }
    }
    if api.allowed_client_cns.is_empty() {
        i.error("management.api.allowed_client_cns: at least one client CN is required");
    }
    for cn in &api.allowed_client_cns {
        if !is_client_cn(cn) {
            i.error(format!(
                "management.api.allowed_client_cns {cn:?}: 1..64 of letters, digits, . - _ @"
            ));
        }
    }
}

fn validate_zones(s: &DesiredState, i: &mut Issues) {
    let d = &s.dns;
    let sys_zone = custom_options::normalize_name(&s.system.domain);
    let custom: BTreeMap<String, String> = d
        .custom_options
        .as_ref()
        .map(|c| {
            c.parsed
                .local_zones
                .iter()
                .map(|z| (z.name.clone(), z.zone_type.clone()))
                .collect()
        })
        .unwrap_or_default();
    let mut redirects: BTreeSet<String> = custom
        .iter()
        .filter(|(_, t)| t.as_str() == "redirect")
        .map(|(n, _)| n.clone())
        .collect();
    for z in &d.zones {
        if z.kind == ZoneKind::Redirect {
            redirects.insert(custom_options::normalize_name(&z.name));
        }
    }
    let mut seen = BTreeSet::new();
    for z in &d.zones {
        let who = format!("dns zone {:?}", z.name);
        if !is_dns_name(&z.name) {
            i.error(format!(
                "{who}: not a lowercase DNS name without trailing dot"
            ));
            continue;
        }
        let n = custom_options::normalize_name(&z.name);
        if !seen.insert(n.clone()) {
            i.error(format!("{who}: listed twice"));
        }
        if n == sys_zone {
            i.error(format!("{who}: the system domain zone is generated"));
        }
        if custom.contains_key(&n) {
            i.error(format!(
                "{who}: also defined in the unbound custom options; remove one"
            ));
        }
        match z.kind {
            ZoneKind::Redirect | ZoneKind::SingleName if z.ips.is_empty() => {
                i.error(format!("{who}: needs at least one IP address"));
            }
            ZoneKind::CarveOut => {
                let below = redirects
                    .iter()
                    .any(|r| n.len() > r.len() && n.ends_with(&format!(".{r}")));
                if !below {
                    i.error(format!("{who}: a carve-out must be below a redirect zone"));
                }
            }
            _ => {}
        }
        let mut ips = BTreeSet::new();
        for ip in &z.ips {
            if !ips.insert(*ip) {
                i.error(format!("{who}: IP {ip} listed twice"));
            }
        }
    }
}

fn validate_nat(s: &DesiredState, i: &mut Issues) {
    let n = &s.nat;
    if n.outbound_mode != "automatic" && n.outbound_mode != "hybrid" {
        i.error(format!(
            "nat.outbound_mode {:?} is not supported (automatic, hybrid)",
            n.outbound_mode
        ));
    }
    if n.outbound_mode == "automatic" && !n.outbound_mappings.is_empty() {
        i.error("nat.outbound_mappings are only used in hybrid mode");
    }
    if n.reflection {
        i.error("nat.reflection is not supported");
    }
    for m in &n.outbound_mappings {
        if m.source_port.is_some() && m.protocol.is_none() {
            i.error(format!(
                "outbound mapping {}: a source port needs a protocol",
                m.source
            ));
        }
        if m.source_port == Some(0) {
            i.error(format!("outbound mapping {}: source port 0", m.source));
        }
        match parse_cidr(&m.source) {
            Some((ip, prefix)) => {
                let net_ok = prefix >= s.lan.prefix && s.lan.contains(ip);
                if !net_ok {
                    i.error(format!(
                        "outbound mapping {}: source is not inside LAN {}",
                        m.source,
                        s.lan.cidr()
                    ));
                }
                if u32::from(ip) & u32::from(prefix_mask(prefix)) != u32::from(ip) {
                    i.error(format!("outbound mapping {}: host bits set", m.source));
                }
            }
            None => i.error(format!("outbound mapping {:?}: not a CIDR", m.source)),
        }
    }
    for (a_idx, a) in n.port_forwards.iter().enumerate() {
        let who = format!("port forward {} {}", a.protocol.as_str(), a.external_port);
        if a.external_port == 0 || a.target_port == 0 {
            i.error(format!("{who}: port 0"));
        }
        if !s.lan.contains(a.target) || a.target == s.lan.address {
            i.error(format!(
                "{who}: target {} is not a LAN host in {}",
                a.target,
                s.lan.cidr()
            ));
        }
        for b in &n.port_forwards[a_idx + 1..] {
            if a.external_port == b.external_port && a.protocol.overlaps(b.protocol) {
                i.error(format!(
                    "{who}: overlaps port forward {} {}",
                    b.protocol.as_str(),
                    b.external_port
                ));
            }
        }
    }
}

fn outbound_label(m: &OutboundMapping) -> String {
    let mut out = m.source.clone();
    if let Some(p) = m.protocol {
        out.push(' ');
        out.push_str(p.as_str());
    }
    if let Some(port) = m.source_port {
        out.push_str(&format!(":{port}"));
    }
    out
}

const P_TCP: u8 = 1;
const P_UDP: u8 = 2;
const P_OTHER: u8 = 4;

/// Protocols a mapping matches: TCP, UDP, everything else.
fn proto_set(p: Option<Protocol>) -> u8 {
    match p {
        None => P_TCP | P_UDP | P_OTHER,
        Some(Protocol::Tcp) => P_TCP,
        Some(Protocol::Udp) => P_UDP,
        Some(Protocol::TcpUdp) => P_TCP | P_UDP,
    }
}

/// Source network as (aligned network, prefix).
fn net_of(source: &str) -> Option<(u32, u8)> {
    let (ip, prefix) = parse_cidr(source)?;
    Some((u32::from(ip) & u32::from(prefix_mask(prefix)), prefix))
}

fn net_contains(a: (u32, u8), b: (u32, u8)) -> bool {
    a.1 <= b.1 && b.0 & u32::from(prefix_mask(a.1)) == a.0
}

/// The union of `nets` contains `target`.
fn nets_cover(nets: &[(u32, u8)], target: (u32, u8)) -> bool {
    if nets.iter().any(|n| net_contains(*n, target)) {
        return true;
    }
    if target.1 >= 32 || !nets.iter().any(|n| net_contains(target, *n)) {
        return false;
    }
    let p = target.1 + 1;
    let half = 1u32 << (32 - u32::from(p));
    nets_cover(nets, (target.0, p)) && nets_cover(nets, (target.0 | half, p))
}

/// The earlier mappings that are the first match for some of the traffic of
/// mapping `idx` (source network, protocol, source port; rules are evaluated
/// in list order), or `None` when some of its traffic reaches it.
pub fn outbound_shadowers(list: &[OutboundMapping], idx: usize) -> Option<Vec<usize>> {
    let b = &list[idx];
    let target = net_of(&b.source)?;
    let mut first = BTreeSet::new();
    for bit in [P_TCP, P_UDP, P_OTHER] {
        if proto_set(b.protocol) & bit == 0 {
            continue;
        }
        let earlier: Vec<_> = list[..idx]
            .iter()
            .enumerate()
            .filter(|(_, a)| proto_set(a.protocol) & bit != 0)
            .filter_map(|(i, a)| {
                let n = net_of(&a.source)?;
                let part = if net_contains(n, target) {
                    target
                } else if net_contains(target, n) {
                    n
                } else {
                    return None;
                };
                Some((i, a.source_port, part))
            })
            .collect();
        // For an any-port mapping, check the unlisted ports together (None),
        // then check each explicitly matched port for its own first matches.
        let mut ports = BTreeSet::from([b.source_port]);
        if b.source_port.is_none() {
            ports.extend(earlier.iter().map(|&(_, port, _)| port));
        }
        for port in ports {
            let mut seen = Vec::new();
            for &(i, rule_port, part) in &earlier {
                if rule_port.is_some() && rule_port != port {
                    continue;
                }
                if !nets_cover(&seen, part) {
                    first.insert(i);
                }
                seen.push(part);
            }
            if !nets_cover(&seen, target) {
                return None;
            }
        }
    }
    Some(first.into_iter().collect())
}

/// Unreachable static-port mappings with at least one non-static first match.
/// Returns (index, the non-static first matches).
pub fn shadowed_static(list: &[OutboundMapping]) -> Vec<(usize, Vec<usize>)> {
    (0..list.len())
        .filter(|&i| list[i].static_port)
        .filter_map(|i| {
            let random: Vec<usize> = outbound_shadowers(list, i)?
                .into_iter()
                .filter(|&k| !list[k].static_port)
                .collect();
            (!random.is_empty()).then_some((i, random))
        })
        .collect()
}

/// Mappings of `after` that are shadowed (see `shadowed_static`) while no
/// mapping with the same match (source, protocol, source port) is shadowed
/// in `before`. Compared by content, so deleting or reordering an unrelated
/// mapping, or duplicates, never report anything new.
pub fn new_shadowed_static(
    before: &[OutboundMapping],
    after: &[OutboundMapping],
) -> Vec<(usize, Vec<usize>)> {
    type Key<'a> = (&'a str, Option<Protocol>, Option<u16>);
    fn key(m: &OutboundMapping) -> Key<'_> {
        (m.source.as_str(), m.protocol, m.source_port)
    }
    let known: BTreeSet<Key> = shadowed_static(before)
        .into_iter()
        .map(|(i, _)| key(&before[i]))
        .collect();
    shadowed_static(after)
        .into_iter()
        .filter(|(i, _)| !known.contains(&key(&after[*i])))
        .collect()
}

/// Dry-run warnings for static-port mappings this change makes lose their
/// static port (`new_shadowed_static` of the running and the new list).
pub fn outbound_shadowing(current: Option<&DesiredState>, next: &DesiredState) -> Vec<String> {
    let list = &next.nat.outbound_mappings;
    let before: &[OutboundMapping] = current.map_or(&[], |c| &c.nat.outbound_mappings);
    new_shadowed_static(before, list)
        .into_iter()
        .map(|(i, by)| {
            format!(
                "outbound mapping {}: earlier mappings without static port ({}) match some or all of its traffic first",
                outbound_label(&list[i]),
                by.iter()
                    .map(|&k| outbound_label(&list[k]))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
        .collect()
}

/// One line of the dnsmasq lease file (`expiry mac ip hostname client-id`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseLine {
    pub ip: Ipv4Addr,
    pub mac: String,
    /// Unix time the lease ends; 0 = never.
    pub expires: u64,
}

pub fn parse_lease_file(text: &str) -> Vec<LeaseLine> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 3 || f[0] == "duid" {
                return None;
            }
            Some(LeaseLine {
                expires: f[0].parse().ok()?,
                mac: normalize_mac(f[1])?,
                ip: f[2].parse().ok()?,
            })
        })
        .collect()
}

/// Reservations of `next` that are new or moved (MAC or address differs
/// from every reservation of `current`).
pub fn new_or_moved_reservations<'a>(
    current: Option<&DesiredState>,
    next: &'a DesiredState,
) -> Vec<&'a Reservation> {
    let Some(d) = &next.dhcp else {
        return Vec::new();
    };
    let existing: BTreeSet<(String, Ipv4Addr)> = current
        .and_then(|c| c.dhcp.as_ref())
        .map(|c| {
            c.reservations
                .iter()
                .map(|r| (r.mac.clone(), r.ip))
                .collect()
        })
        .unwrap_or_default();
    d.reservations
        .iter()
        .filter(|r| !existing.contains(&(r.mac.clone(), r.ip)))
        .collect()
}

/// Reservations that are new or move to another address in `next` and take
/// an address with an active lease of another client: dnsmasq would hand the
/// same address to two clients until that lease ends.
pub fn reservation_lease_conflicts(
    current: Option<&DesiredState>,
    next: &DesiredState,
    leases: &[LeaseLine],
    now: u64,
) -> Vec<String> {
    let mut out = Vec::new();
    for r in new_or_moved_reservations(current, next) {
        let mac = normalize_mac(&r.mac).unwrap_or_else(|| r.mac.clone());
        if let Some(l) = leases
            .iter()
            .find(|l| l.ip == r.ip && l.mac != mac && (l.expires == 0 || l.expires > now))
        {
            out.push(format!(
                "dhcp reservation {} ({}): {} is leased to another client ({}); pick a free address or let that lease end first",
                r.mac, r.ip, r.ip, l.mac
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dns_label_rules() {
        assert!(is_dns_label("nas-01"));
        assert!(!is_dns_label("-nas"));
        assert!(!is_dns_label("nas-"));
        assert!(!is_dns_label("NAS"));
        assert!(!is_dns_label("a b"));
        assert!(!is_dns_label("a;rm"));
        assert!(!is_dns_label(""));
        assert!(!is_dns_label(&"a".repeat(64)));
        assert!(is_dns_name("home.example.test"));
        assert!(!is_dns_name("home..test"));
    }

    #[test]
    fn mac_normalization() {
        assert_eq!(
            normalize_mac("AA-bb-CC-dd-EE-0f").as_deref(),
            Some("aa:bb:cc:dd:ee:0f")
        );
        assert_eq!(normalize_mac("aa:bb:cc:dd:ee"), None);
        assert_eq!(normalize_mac("aa:bb:cc:dd:ee:zz"), None);
    }

    #[test]
    fn secret_refs() {
        assert!(is_secret_ref(PPPOE_PASSWORD_REF));
        assert!(is_secret_ref(CLOUDFLARE_DDNS_TOKEN_REF));
        assert!(!is_secret_ref("infisical://a\nb"));
        assert!(!is_secret_ref("infisical://a\"b"));
        assert!(!is_secret_ref("infisical://"));
        assert!(!is_secret_ref("vault://x"));
    }

    #[test]
    fn dns_override_addresses_only_warn() {
        let golden = || -> DesiredState {
            serde_json::from_str(include_str!("../tests/golden/desired-state.json")).unwrap()
        };
        let base = golden();
        assert_eq!(
            dns_override_addresses(&base, Some(&base)),
            Issues::default()
        );
        // The golden LAN is 10.99.0.1/24.
        for (ip, why) in [
            ("0.0.0.0", "unspecified"),
            ("127.0.0.1", "loopback"),
            ("224.0.0.251", "multicast"),
            ("255.255.255.255", "the broadcast address"),
            ("10.99.0.0", "LAN network"),
            ("10.99.0.255", "LAN broadcast"),
            ("::", "unspecified"),
            ("::1", "loopback"),
            ("ff02::1", "multicast"),
            ("::ffff:127.0.0.1", "IPv4-mapped"),
            ("::ffff:10.99.0.255", "IPv4-mapped"),
        ] {
            let mut s = golden();
            s.dns.host_overrides[0].ips = vec![ip.parse().unwrap()];
            for (baseline, new) in [(Some(&base), true), (Some(&s), false), (None, false)] {
                let issues = dns_override_addresses(&s, baseline);
                assert!(issues.errors.is_empty(), "{ip}: {:?}", issues.errors);
                assert_eq!(issues.warnings.len(), 1, "{ip}: {:?}", issues.warnings);
                let w = &issues.warnings[0];
                assert!(
                    w.starts_with(DNS_OVERRIDE_UNUSUAL_ADDRESS)
                        && w.contains(ip)
                        && w.contains(why),
                    "{w}"
                );
                assert_eq!(w.ends_with("(new record)"), new, "{w}");
            }
        }
        let mut s = golden();
        s.dns.host_overrides[0].ips = vec![
            "10.99.0.254".parse().unwrap(),
            "198.51.100.7".parse().unwrap(),
        ];
        assert_eq!(dns_override_addresses(&s, Some(&base)), Issues::default());
    }

    /// Each alias is its own record: a new alias on an existing loopback
    /// override is a new record and is named in the warning.
    #[test]
    fn dns_override_aliases_are_warned_as_records() {
        let golden = || -> DesiredState {
            serde_json::from_str(include_str!("../tests/golden/desired-state.json")).unwrap()
        };
        let alias = |host: &str| HostAlias {
            host: host.into(),
            domain: "example.test".into(),
            description: None,
        };
        let mut base = golden();
        base.dns.host_overrides[0].ips = vec!["127.0.0.1".parse().unwrap()];
        base.dns.host_overrides[0].aliases = vec![alias("old")];

        let issues = dns_override_addresses(&base, Some(&base));
        assert!(issues.errors.is_empty());
        assert_eq!(issues.warnings.len(), 2, "{:?}", issues.warnings);
        assert!(issues.warnings.iter().all(|w| !w.ends_with("(new record)")));

        let mut s = base.clone();
        s.dns.host_overrides[0].aliases.push(alias("new"));
        let issues = dns_override_addresses(&s, Some(&base));
        assert!(issues.errors.is_empty());
        let new: Vec<_> = issues
            .warnings
            .iter()
            .filter(|w| w.ends_with("(new record)"))
            .collect();
        assert_eq!(new.len(), 1, "{:?}", issues.warnings);
        assert!(new[0].contains("new.example.test") && new[0].contains("127.0.0.1"));
    }

    #[test]
    fn dot_names() {
        assert_eq!(
            dot_auth_name(Ipv4Addr::new(1, 0, 0, 1)),
            Some("cloudflare-dns.com")
        );
        assert_eq!(dot_auth_name(Ipv4Addr::new(8, 8, 4, 4)), Some("dns.google"));
        assert_eq!(dot_auth_name(Ipv4Addr::new(9, 9, 9, 9)), None);
    }

    fn golden() -> DesiredState {
        serde_json::from_str(include_str!("../tests/golden/desired-state.json")).unwrap()
    }

    #[test]
    fn structured_dns_addresses_reject_ipv6_zone_ids() {
        use serde_json::json;

        let scoped = json!("fe80::1%eth0");
        let base = serde_json::to_value(golden()).unwrap();
        for (field, value) in [
            (
                "host_overrides",
                json!([{"host": "test", "domain": "example.test", "ips": [scoped]}]),
            ),
            (
                "zones",
                json!([{"kind": "redirect", "name": "example.test", "ips": [scoped]}]),
            ),
            (
                "domain_overrides",
                json!([{"domain": "example.test", "servers": [{"ip": scoped}]}]),
            ),
            ("upstream_servers", json!([scoped])),
        ] {
            let mut state = base.clone();
            state["dns"][field] = value;
            let text = state.to_string();
            let ip = if field == "host_overrides" {
                "fe80::1"
            } else {
                "192.0.2.1"
            };
            let unscoped = text.replace("fe80::1%eth0", ip);
            assert!(serde_json::from_str::<DesiredState>(&unscoped).is_ok());
            assert!(
                serde_json::from_str::<DesiredState>(&text).is_err(),
                "{field}"
            );
        }
    }

    fn mapping(
        source: &str,
        protocol: Option<Protocol>,
        port: Option<u16>,
        static_port: bool,
    ) -> OutboundMapping {
        OutboundMapping {
            source: source.into(),
            protocol,
            source_port: port,
            static_port,
            description: None,
        }
    }

    fn with(mut s: DesiredState, extra: &[OutboundMapping]) -> DesiredState {
        s.nat.outbound_mappings.extend(extra.iter().cloned());
        s
    }

    fn warns(w: &[String], needle: &str) -> bool {
        w.iter().any(|m| m.contains(needle))
    }

    /// A static-port mapping appended after a broader masquerade mapping
    /// keeps no static port (first rule wins): a warning, never an error.
    #[test]
    fn new_shadowed_static_port_mapping_warns() {
        let base = golden();
        assert!(outbound_shadowing(Some(&base), &base).is_empty());
        let broad = mapping("10.99.0.32/27", None, None, false);
        let narrow = mapping("10.99.0.44/32", Some(Protocol::Udp), Some(51820), true);
        let next = with(base.clone(), &[broad.clone(), narrow.clone()]);
        let w = outbound_shadowing(Some(&base), &next);
        assert!(
            warns(&w, "outbound mapping 10.99.0.44/32 udp:51820: earlier mappings without static port (10.99.0.32/27)"),
            "{w:?}"
        );
        assert!(!validate_state(&next).has_errors());
        // More specific first: both apply, nothing to report.
        assert!(outbound_shadowing(Some(&base), &with(base.clone(), &[narrow, broad])).is_empty());
        // Covered only by static-port mappings: still static, nothing to report.
        let next = with(
            base.clone(),
            &[mapping(
                "10.99.0.150/32",
                Some(Protocol::Udp),
                Some(3074),
                true,
            )],
        );
        assert!(outbound_shadowing(Some(&base), &next).is_empty());
    }

    /// Re-review #3 of #961: the running order, duplicates included, never
    /// warns on an unrelated change; occurrences are compared by position.
    #[test]
    fn unchanged_occurrences_never_warn() {
        let a = mapping("10.99.0.44/32", Some(Protocol::Udp), Some(51820), true);
        let b = mapping("10.99.0.32/27", None, None, false);
        // [A static, B random, A copy]: the copy is shadowed by A (static)
        // and B; it is installed as is.
        let live = with(golden(), &[a.clone(), b.clone(), a.clone()]);
        let mut next = live.clone();
        next.dns.dnssec = !next.dns.dnssec;
        assert!(outbound_shadowing(Some(&live), &next).is_empty());
        assert!(!validate_state(&next).has_errors());
        // A pre-existing shadowed pair, restored as is: no warning either.
        let shadowed = with(golden(), &[b.clone(), a.clone()]);
        let mut removed = shadowed.clone();
        removed.nat.outbound_mappings.pop();
        assert!(outbound_shadowing(Some(&shadowed), &shadowed).is_empty());
        // Restoring it after the removal re-adds the occurrence: a warning.
        assert!(warns(
            &outbound_shadowing(Some(&removed), &shadowed),
            "10.99.0.44/32 udp:51820"
        ));
        // Moving a random rule in front of an installed static mapping warns.
        let reachable = with(golden(), std::slice::from_ref(&a));
        let mut next = reachable.clone();
        next.nat
            .outbound_mappings
            .insert(0, mapping("10.99.0.0/24", None, None, false));
        assert!(warns(
            &outbound_shadowing(Some(&reachable), &next),
            "10.99.0.44/32 udp:51820"
        ));
    }

    /// Re-review of #961, finding 3: earlier TCP and UDP rules together
    /// shadow a TCP+UDP mapping; coverage is the union of earlier rules.
    #[test]
    fn coverage_is_the_union_of_earlier_mappings() {
        let list = |v: &[OutboundMapping]| v.to_vec();
        let tcp = mapping("10.99.0.0/24", Some(Protocol::Tcp), None, false);
        let udp = mapping("10.99.0.0/24", Some(Protocol::Udp), None, false);
        let both = mapping("10.99.0.44/32", Some(Protocol::TcpUdp), None, true);
        assert_eq!(
            outbound_shadowers(&list(&[tcp.clone(), udp.clone(), both.clone()]), 2),
            Some(vec![0, 1])
        );
        assert_eq!(
            outbound_shadowers(&list(&[tcp.clone(), both.clone()]), 1),
            None
        );
        // Any protocol needs rules for every protocol, not only TCP and UDP.
        let any = mapping("10.99.0.44/32", None, None, true);
        assert_eq!(
            outbound_shadowers(&list(&[tcp.clone(), udp.clone(), any]), 2),
            None
        );
        // Two halves of a network cover it.
        let lo = mapping("10.99.0.0/25", None, None, false);
        let hi = mapping("10.99.0.128/25", None, None, false);
        let net = mapping("10.99.0.0/24", Some(Protocol::Udp), Some(500), true);
        assert!(outbound_shadowers(&list(&[lo.clone(), hi, net.clone()]), 2).is_some());
        assert!(outbound_shadowers(&list(&[lo, net.clone()]), 1).is_none());
        // A port-specific rule covers only that port.
        let port = mapping("10.99.0.0/24", Some(Protocol::Udp), Some(500), false);
        assert!(outbound_shadowers(&list(&[port.clone(), net.clone()]), 1).is_some());
        let all_ports = mapping("10.99.0.44/32", Some(Protocol::Udp), None, true);
        assert!(outbound_shadowers(&list(&[port, all_ports]), 1).is_none());
        // A split pair takes the static port away: a warning.
        let base = golden();
        let next = with(base.clone(), &[tcp, udp, both]);
        let w = outbound_shadowing(Some(&base), &next);
        assert!(
            warns(&w, "outbound mapping 10.99.0.44/32 tcp/udp: earlier mappings without static port (10.99.0.0/24 tcp, 10.99.0.0/24 udp)"),
            "{w:?}"
        );
    }

    /// Shared with the UI (`outboundShadowWarnings`): the same vectors run
    /// in web/tests/unit/gateway-outbound.test.ts.
    #[test]
    fn outbound_shadowing_vectors() {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/outbound-shadowing.json"))
                .unwrap();
        let m = |name: &serde_json::Value| -> OutboundMapping {
            serde_json::from_value(v["mappings"][name.as_str().unwrap()].clone()).unwrap()
        };
        let list = |c: &serde_json::Value| -> Vec<OutboundMapping> {
            c.as_array().unwrap().iter().map(m).collect()
        };
        for case in v["cases"].as_array().unwrap() {
            let got = new_shadowed_static(&list(&case["before"]), &list(&case["after"]));
            let want: Vec<(usize, Vec<usize>)> =
                serde_json::from_value(case["warn"].clone()).unwrap();
            assert_eq!(got, want, "{}", case["name"]);
        }
    }

    /// A new reservation on an address another client holds an active lease
    /// for is reported (a dry-run warning).
    #[test]
    fn reservation_on_an_active_lease_of_another_client_is_reported() {
        let current = golden();
        let leases = parse_lease_file(
            "2000 02:00:00:00:00:55 10.99.0.44 phone *\n\
             500 02:00:00:00:00:66 10.99.0.45 old *\n\
             0 02:00:00:00:00:77 10.99.0.46 forever *\n\
             duid 00:01:00:01\n",
        );
        assert_eq!(leases.len(), 3);
        let add = |ip: &str, mac: &str| {
            let mut s = current.clone();
            s.dhcp.as_mut().unwrap().reservations.push(Reservation {
                mac: mac.into(),
                ip: ip.parse().unwrap(),
                hostname: None,
                description: None,
                default_lease_secs: None,
                max_lease_secs: None,
                from_overlay: false,
            });
            s
        };
        let now = 1000;
        // Active lease of another MAC: reported.
        let e = reservation_lease_conflicts(
            Some(&current),
            &add("10.99.0.44", "aa:bb:cc:00:09:01"),
            &leases,
            now,
        );
        assert_eq!(e.len(), 1, "{e:?}");
        assert!(
            e[0].contains("10.99.0.44 is leased to another client (02:00:00:00:00:55)"),
            "{e:?}"
        );
        // Infinite lease: reported.
        assert_eq!(
            reservation_lease_conflicts(
                Some(&current),
                &add("10.99.0.46", "aa:bb:cc:00:09:01"),
                &leases,
                now
            )
            .len(),
            1
        );
        // Expired lease, or the leaseholder itself: allowed.
        assert!(reservation_lease_conflicts(
            Some(&current),
            &add("10.99.0.45", "aa:bb:cc:00:09:01"),
            &leases,
            now
        )
        .is_empty());
        assert!(reservation_lease_conflicts(
            Some(&current),
            &add("10.99.0.44", "02:00:00:00:00:55"),
            &leases,
            now
        )
        .is_empty());
        // Unchanged reservations are not re-checked.
        let next = add("10.99.0.44", "aa:bb:cc:00:09:01");
        assert!(reservation_lease_conflicts(Some(&next), &next, &leases, now).is_empty());
    }
}
