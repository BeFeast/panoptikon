//! Fine-grained edits of a desired state (the `/dns`, `/dhcp`, `/nat`
//! convenience endpoints). Pure functions: the handler applies one to a
//! copy of the current state and sends the result through the normal
//! apply path.

use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};

use crate::check::normalize_mac;
use crate::model::*;
use crate::store::StoreError;

pub type EResult = Result<(), StoreError>;

fn exists(what: &str, key: &str) -> StoreError {
    StoreError::new(
        409,
        "already_exists",
        format!("{what} {key} already exists"),
    )
}

fn missing(what: &str, key: &str) -> StoreError {
    StoreError::not_found(format!("{what} {key} does not exist"))
}

fn norm(s: &str) -> String {
    s.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// A replace must not rename: the key in the body equals the key in the path.
fn same_key(what: &str, path: &str, body: &str) -> EResult {
    if path == body {
        Ok(())
    } else {
        Err(StoreError::new(
            422,
            "key_mismatch",
            format!("{what} {body} in the body does not match {path} in the path; delete and create to rename"),
        ))
    }
}

// ---------------------------------------------------------------- dns hosts

pub fn host_create(s: &mut DesiredState, h: HostOverride) -> EResult {
    let key = fqdn(&norm(&h.host), &norm(&h.domain));
    if s.dns.host_overrides.iter().any(|x| x.fqdn() == key) {
        return Err(exists("host override", &key));
    }
    s.dns.host_overrides.push(h);
    Ok(())
}

pub fn host_replace(s: &mut DesiredState, key: &str, h: HostOverride) -> EResult {
    let key = norm(key);
    same_key(
        "host override",
        &key,
        &fqdn(&norm(&h.host), &norm(&h.domain)),
    )?;
    let i = s
        .dns
        .host_overrides
        .iter()
        .position(|x| x.fqdn() == key)
        .ok_or_else(|| missing("host override", &key))?;
    s.dns.host_overrides[i] = h;
    Ok(())
}

pub fn host_delete(s: &mut DesiredState, key: &str) -> EResult {
    let key = norm(key);
    let before = s.dns.host_overrides.len();
    s.dns.host_overrides.retain(|x| x.fqdn() != key);
    if s.dns.host_overrides.len() == before {
        return Err(missing("host override", &key));
    }
    Ok(())
}

// ---------------------------------------------------------------- dns zones

pub fn zone_create(s: &mut DesiredState, z: DnsZone) -> EResult {
    let key = norm(&z.name);
    if s.dns.zones.iter().any(|x| norm(&x.name) == key) {
        return Err(exists("zone", &key));
    }
    s.dns.zones.push(z);
    Ok(())
}

pub fn zone_replace(s: &mut DesiredState, key: &str, z: DnsZone) -> EResult {
    let key = norm(key);
    same_key("zone", &key, &norm(&z.name))?;
    let i = s
        .dns
        .zones
        .iter()
        .position(|x| norm(&x.name) == key)
        .ok_or_else(|| missing("zone", &key))?;
    s.dns.zones[i] = z;
    Ok(())
}

pub fn zone_delete(s: &mut DesiredState, key: &str) -> EResult {
    let key = norm(key);
    let before = s.dns.zones.len();
    s.dns.zones.retain(|x| norm(&x.name) != key);
    if s.dns.zones.len() == before {
        return Err(missing("zone", &key));
    }
    Ok(())
}

// ---------------------------------------------------------------- domain overrides

pub fn domain_create(s: &mut DesiredState, d: DomainOverride) -> EResult {
    let key = norm(&d.domain);
    if s.dns
        .domain_overrides
        .iter()
        .any(|x| norm(&x.domain) == key)
    {
        return Err(exists("domain override", &key));
    }
    s.dns.domain_overrides.push(d);
    Ok(())
}

pub fn domain_replace(s: &mut DesiredState, key: &str, d: DomainOverride) -> EResult {
    let key = norm(key);
    same_key("domain override", &key, &norm(&d.domain))?;
    let i = s
        .dns
        .domain_overrides
        .iter()
        .position(|x| norm(&x.domain) == key)
        .ok_or_else(|| missing("domain override", &key))?;
    s.dns.domain_overrides[i] = d;
    Ok(())
}

pub fn domain_delete(s: &mut DesiredState, key: &str) -> EResult {
    let key = norm(key);
    let before = s.dns.domain_overrides.len();
    s.dns.domain_overrides.retain(|x| norm(&x.domain) != key);
    if s.dns.domain_overrides.len() == before {
        return Err(missing("domain override", &key));
    }
    Ok(())
}

// ---------------------------------------------------------------- dns settings

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DnsSettings {
    pub dnssec: bool,
    pub hide_identity: bool,
    pub hide_version: bool,
    pub harden_dnssec_stripped: bool,
    pub forwarding: bool,
    pub forward_tls_upstream: bool,
    pub register_dhcp: bool,
    pub register_dhcp_static: bool,
    pub register_system_host: bool,
    pub rebind_protection: bool,
    pub system_domain_local_zone_type: String,
    pub upstream_servers: Vec<Ipv4Addr>,
}

pub fn dns_settings(d: &Dns) -> DnsSettings {
    DnsSettings {
        dnssec: d.dnssec,
        hide_identity: d.hide_identity,
        hide_version: d.hide_version,
        harden_dnssec_stripped: d.harden_dnssec_stripped,
        forwarding: d.forwarding,
        forward_tls_upstream: d.forward_tls_upstream,
        register_dhcp: d.register_dhcp,
        register_dhcp_static: d.register_dhcp_static,
        register_system_host: d.register_system_host,
        rebind_protection: d.rebind_protection,
        system_domain_local_zone_type: d.system_domain_local_zone_type.clone(),
        upstream_servers: d.upstream_servers.clone(),
    }
}

pub fn set_dns_settings(s: &mut DesiredState, n: DnsSettings) -> EResult {
    let d = &mut s.dns;
    d.dnssec = n.dnssec;
    d.hide_identity = n.hide_identity;
    d.hide_version = n.hide_version;
    d.harden_dnssec_stripped = n.harden_dnssec_stripped;
    d.forwarding = n.forwarding;
    d.forward_tls_upstream = n.forward_tls_upstream;
    d.register_dhcp = n.register_dhcp;
    d.register_dhcp_static = n.register_dhcp_static;
    d.register_system_host = n.register_system_host;
    d.rebind_protection = n.rebind_protection;
    d.system_domain_local_zone_type = n.system_domain_local_zone_type;
    d.upstream_servers = n.upstream_servers;
    Ok(())
}

// ---------------------------------------------------------------- dhcp

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DhcpScope {
    pub range_start: Ipv4Addr,
    pub range_end: Ipv4Addr,
    pub default_lease_secs: u32,
    #[serde(default)]
    pub max_lease_secs: Option<u32>,
    pub gateway: Ipv4Addr,
    pub dns_servers: Vec<Ipv4Addr>,
    pub domain: String,
}

pub fn dhcp_scope(d: &Dhcp) -> DhcpScope {
    DhcpScope {
        range_start: d.range_start,
        range_end: d.range_end,
        default_lease_secs: d.default_lease_secs,
        max_lease_secs: d.max_lease_secs,
        gateway: d.gateway,
        dns_servers: d.dns_servers.clone(),
        domain: d.domain.clone(),
    }
}

fn dhcp_mut(s: &mut DesiredState) -> Result<&mut Dhcp, StoreError> {
    s.dhcp
        .as_mut()
        .ok_or_else(|| StoreError::not_found("DHCP is not enabled on this gateway"))
}

pub fn set_dhcp_scope(s: &mut DesiredState, n: DhcpScope) -> EResult {
    let d = dhcp_mut(s)?;
    d.range_start = n.range_start;
    d.range_end = n.range_end;
    d.default_lease_secs = n.default_lease_secs;
    d.max_lease_secs = n.max_lease_secs;
    d.gateway = n.gateway;
    d.dns_servers = n.dns_servers;
    d.domain = n.domain;
    Ok(())
}

fn mac_key(mac: &str) -> Result<String, StoreError> {
    normalize_mac(mac)
        .ok_or_else(|| StoreError::bad_request(format!("{mac:?} is not a MAC address")))
}

pub fn reservation_create(s: &mut DesiredState, r: Reservation) -> EResult {
    let key = mac_key(&r.mac)?;
    let d = dhcp_mut(s)?;
    if d.reservations.iter().any(|x| x.mac == key) {
        return Err(exists("reservation", &key));
    }
    d.reservations.push(r);
    Ok(())
}

pub fn reservation_replace(s: &mut DesiredState, mac: &str, r: Reservation) -> EResult {
    let key = mac_key(mac)?;
    same_key("reservation", &key, &mac_key(&r.mac)?)?;
    let d = dhcp_mut(s)?;
    let i = d
        .reservations
        .iter()
        .position(|x| x.mac == key)
        .ok_or_else(|| missing("reservation", &key))?;
    d.reservations[i] = r;
    Ok(())
}

pub fn reservation_delete(s: &mut DesiredState, mac: &str) -> EResult {
    let key = mac_key(mac)?;
    let d = dhcp_mut(s)?;
    let before = d.reservations.len();
    d.reservations.retain(|x| x.mac != key);
    if d.reservations.len() == before {
        return Err(missing("reservation", &key));
    }
    Ok(())
}

// ---------------------------------------------------------------- nat

/// `tcp-443`, `udp-53`, `tcpudp-500`.
pub fn forward_id(p: &PortForward) -> String {
    let proto = match p.protocol {
        Protocol::Tcp => "tcp",
        Protocol::Udp => "udp",
        Protocol::TcpUdp => "tcpudp",
    };
    format!("{proto}-{}", p.external_port)
}

pub fn forward_create(s: &mut DesiredState, p: PortForward) -> EResult {
    let key = forward_id(&p);
    if s.nat.port_forwards.iter().any(|x| forward_id(x) == key) {
        return Err(exists("port forward", &key));
    }
    s.nat.port_forwards.push(p);
    Ok(())
}

pub fn forward_replace(s: &mut DesiredState, id: &str, p: PortForward) -> EResult {
    same_key("port forward", id, &forward_id(&p))?;
    let i = s
        .nat
        .port_forwards
        .iter()
        .position(|x| forward_id(x) == id)
        .ok_or_else(|| missing("port forward", id))?;
    s.nat.port_forwards[i] = p;
    Ok(())
}

pub fn forward_delete(s: &mut DesiredState, id: &str) -> EResult {
    let before = s.nat.port_forwards.len();
    s.nat.port_forwards.retain(|x| forward_id(x) != id);
    if s.nat.port_forwards.len() == before {
        return Err(missing("port forward", id));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutboundNat {
    pub outbound_mode: String,
    pub mappings: Vec<OutboundMapping>,
}

pub fn outbound(n: &Nat) -> OutboundNat {
    OutboundNat {
        outbound_mode: n.outbound_mode.clone(),
        mappings: n.outbound_mappings.clone(),
    }
}

pub fn set_outbound(s: &mut DesiredState, o: OutboundNat) -> EResult {
    s.nat.outbound_mode = o.outbound_mode;
    s.nat.outbound_mappings = o.mappings;
    Ok(())
}

pub fn outbound_append(s: &mut DesiredState, m: OutboundMapping) -> EResult {
    s.nat.outbound_mappings.push(m);
    Ok(())
}

pub fn outbound_replace(s: &mut DesiredState, i: usize, m: OutboundMapping) -> EResult {
    let slot = s
        .nat
        .outbound_mappings
        .get_mut(i)
        .ok_or_else(|| missing("outbound mapping", &i.to_string()))?;
    *slot = m;
    Ok(())
}

pub fn outbound_delete(s: &mut DesiredState, i: usize) -> EResult {
    if i >= s.nat.outbound_mappings.len() {
        return Err(missing("outbound mapping", &i.to_string()));
    }
    s.nat.outbound_mappings.remove(i);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> DesiredState {
        let mut s: DesiredState =
            serde_json::from_str(include_str!("../../tests/golden/desired-state.json")).unwrap();
        s.dns.zones.push(DnsZone {
            name: "apps.example.test".into(),
            kind: ZoneKind::Redirect,
            ips: vec!["10.99.0.40".parse().unwrap()],
            description: None,
        });
        s
    }

    #[test]
    fn replace_never_renames() {
        let mut s = state();
        let h = s.dns.host_overrides[0].clone();
        let mut renamed = h.clone();
        renamed.host = "other-name".into();
        let e = host_replace(&mut s, &h.fqdn(), renamed).unwrap_err();
        assert_eq!((e.status, e.error.as_str()), (422, "key_mismatch"));
        host_replace(&mut s, &h.fqdn().to_uppercase(), h.clone()).unwrap();

        let mut z = s.dns.zones[0].clone();
        z.name = "elsewhere.example.test".into();
        assert_eq!(
            zone_replace(&mut s, "apps.example.test", z)
                .unwrap_err()
                .error,
            "key_mismatch"
        );

        let r = s.dhcp.as_ref().unwrap().reservations[0].clone();
        let mut r2 = r.clone();
        r2.mac = "aa:bb:cc:99:99:99".into();
        assert_eq!(
            reservation_replace(&mut s, &r.mac.to_uppercase(), r2)
                .unwrap_err()
                .error,
            "key_mismatch"
        );
        reservation_replace(&mut s, &r.mac.replace(':', "-"), r).unwrap();

        let f = s.nat.port_forwards[0].clone();
        let id = forward_id(&f);
        let mut f2 = f.clone();
        f2.external_port = f.external_port.wrapping_add(1).max(1);
        assert_eq!(
            forward_replace(&mut s, &id, f2).unwrap_err().error,
            "key_mismatch"
        );
        if let Some(o) = s.dns.domain_overrides.first().cloned() {
            let mut o2 = o.clone();
            o2.domain = "renamed.example.test".into();
            assert_eq!(
                domain_replace(&mut s, &o.domain, o2).unwrap_err().error,
                "key_mismatch"
            );
        }
    }
}
