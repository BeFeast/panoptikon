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
    // First match wins in the srcnat chain (rendered in list order, as pf
    // evaluates outbound rules): a mapping whose traffic an earlier one
    // fully covers never applies.
    for (b_idx, b) in n.outbound_mappings.iter().enumerate() {
        let Some(a) = n.outbound_mappings[..b_idx]
            .iter()
            .find(|a| outbound_covers(a, b))
        else {
            continue;
        };
        if a.static_port != b.static_port {
            i.error(format!(
                "outbound mapping {}: the earlier mapping {} matches all of its traffic first, so its static-port setting never applies; remove it or narrow the earlier mapping",
                outbound_label(b),
                outbound_label(a)
            ));
        } else {
            i.warn(format!(
                "outbound mapping {}: the earlier mapping {} matches all of its traffic first; it has no effect",
                outbound_label(b),
                outbound_label(a)
            ));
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

/// Every packet `b` matches is matched by `a` (source network, protocol,
/// source port). Unparseable sources are reported elsewhere.
pub fn outbound_covers(a: &OutboundMapping, b: &OutboundMapping) -> bool {
    let (Some((a_ip, a_prefix)), Some((b_ip, b_prefix))) =
        (parse_cidr(&a.source), parse_cidr(&b.source))
    else {
        return false;
    };
    let mask = u32::from(prefix_mask(a_prefix));
    let source = a_prefix <= b_prefix && u32::from(b_ip) & mask == u32::from(a_ip) & mask;
    let protocol = match (a.protocol, b.protocol) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(pa), Some(pb)) => pa == pb || pa == Protocol::TcpUdp,
    };
    let port = a.source_port.is_none() || a.source_port == b.source_port;
    source && protocol && port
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

/// Reservations that are new or move to another address in `next` and take
/// an address with an active lease of another client: dnsmasq would hand the
/// same address to two clients until that lease ends.
pub fn reservation_lease_conflicts(
    current: Option<&DesiredState>,
    next: &DesiredState,
    leases: &[LeaseLine],
    now: u64,
) -> Vec<String> {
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
    let mut out = Vec::new();
    for r in &d.reservations {
        if existing.contains(&(r.mac.clone(), r.ip)) {
            continue;
        }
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

    /// Review of #961, finding 2: a static-port mapping appended after a
    /// broader masquerade mapping never matches (first rule wins).
    #[test]
    fn shadowed_static_port_mapping_is_refused() {
        let mut s = golden();
        assert!(
            !validate_state(&s).has_errors(),
            "{}",
            validate_state(&s).report()
        );
        s.nat
            .outbound_mappings
            .push(mapping("10.99.0.32/27", None, None, false));
        s.nat.outbound_mappings.push(mapping(
            "10.99.0.44/32",
            Some(Protocol::Udp),
            Some(51820),
            true,
        ));
        let i = validate_state(&s);
        assert!(
            i.errors
                .iter()
                .any(|e| e.contains("outbound mapping 10.99.0.44/32 udp:51820")
                    && e.contains("earlier mapping 10.99.0.32/27")),
            "{}",
            i.report()
        );

        // More specific first: both apply, nothing to report.
        let n = s.nat.outbound_mappings.len();
        s.nat.outbound_mappings.swap(n - 2, n - 1);
        let i = validate_state(&s);
        assert!(
            !i.errors.iter().any(|e| e.contains("outbound mapping")),
            "{}",
            i.report()
        );

        // Same static-port setting: redundant, only a warning.
        let mut s = golden();
        s.nat.outbound_mappings.push(mapping(
            "10.99.0.150/32",
            Some(Protocol::Udp),
            Some(3074),
            true,
        ));
        let i = validate_state(&s);
        assert!(!i.has_errors(), "{}", i.report());
        assert!(i
            .warnings
            .iter()
            .any(|w| w.contains("10.99.0.150/32 udp:3074") && w.contains("no effect")));
    }

    #[test]
    fn outbound_cover_rules() {
        let any = mapping("10.99.0.0/24", None, None, false);
        let tcp = mapping("10.99.0.0/24", Some(Protocol::Tcp), None, false);
        let both = mapping("10.99.0.0/24", Some(Protocol::TcpUdp), None, false);
        let udp_port = mapping("10.99.0.44/32", Some(Protocol::Udp), Some(500), true);
        let host_any = mapping("10.99.0.44/32", None, None, true);
        assert!(outbound_covers(&any, &udp_port));
        assert!(outbound_covers(&both, &udp_port));
        assert!(!outbound_covers(&tcp, &udp_port));
        assert!(!outbound_covers(&tcp, &host_any));
        assert!(!outbound_covers(&udp_port, &host_any));
        assert!(outbound_covers(&host_any, &udp_port));
        assert!(!outbound_covers(
            &mapping("10.99.0.0/28", None, None, false),
            &udp_port
        ));
        assert!(outbound_covers(
            &mapping("0.0.0.0/0", None, None, false),
            &udp_port
        ));
    }

    /// Review of #961, finding 3: a reservation must not take an address
    /// another client holds an active lease for.
    #[test]
    fn reservation_on_an_active_lease_of_another_client_is_refused() {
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
        // Active lease of another MAC: refused.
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
        // Infinite lease: refused.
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
