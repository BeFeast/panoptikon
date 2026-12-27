//! Unbound and dnsmasq configuration of a document.
//!
//! The text depends on the document only, so the same document always has the same files. The
//! contract has checked every value already. It is checked once more here, where it becomes a
//! part of a line: nothing but letters, digits and `. _ : -` gets into a file, so no value can
//! end a line, a string or an argument.

use std::fmt::Write;
use std::net::{IpAddr, Ipv4Addr};

use routerd_protocol::common::Ip;
use routerd_protocol::desired_state::{DhcpScope, DhcpV4, DnsResolver, DnsUpstream};
use routerd_protocol::{ErrorCode, ProtocolError};

const HEADER: &str = "# Written by panoptikon-routerd. Changes here are lost.\n";
/// The package puts the root key here at its first start, and Unbound follows its rollovers.
pub(super) const TRUST_ANCHOR: &str = "/var/lib/unbound/root.key";
const CA_BUNDLE: &str = "/etc/ssl/certs/ca-certificates.crt";
/// The file of the package, so that leases survive a change of the configuration.
const LEASES: &str = "/var/lib/misc/dnsmasq.leases";
/// dnsmasq gives out no more leases than this by itself.
const DEFAULT_LEASES: u32 = 1000;
const MAX_LEASES: u32 = 1_000_000;

const DNS_PORT: u16 = 53;
const DNS_OVER_TLS_PORT: u16 = 853;

fn internal(message: &str) -> ProtocolError {
    ProtocolError::new(ErrorCode::Internal, message)
}

/// A value as a part of a line.
fn word(value: &str) -> Result<&str, ProtocolError> {
    let safe = |b: u8| b.is_ascii_alphanumeric() || b"._:-".contains(&b);
    if !value.is_empty() && value.bytes().all(safe) {
        Ok(value)
    } else {
        Err(internal(
            "a value cannot be written to a configuration file",
        ))
    }
}

/// An address in its one usual form.
fn address(ip: &Ip) -> Result<IpAddr, ProtocolError> {
    let ip = ip.as_str().parse();
    ip.map_err(|_| internal("an address of the document is not one"))
}

/// An address for Unbound in its native family, whether it is queried or returned.
fn dns_address(ip: &Ip) -> Result<IpAddr, ProtocolError> {
    match address(ip)? {
        IpAddr::V6(ip) if ip.to_ipv4_mapped().is_some() => {
            Err(internal("an IPv4 address is written as an IPv6 one"))
        }
        ip => Ok(ip),
    }
}

/// An address for dnsmasq, which serves only IPv4 here.
fn v4(ip: &Ip) -> Result<Ipv4Addr, ProtocolError> {
    match address(ip)? {
        IpAddr::V4(ip) => Ok(ip),
        IpAddr::V6(_) => Err(internal("an address for DHCP is not IPv4")),
    }
}

macro_rules! line {
    ($out:expr, $($arg:tt)*) => {
        writeln!($out, $($arg)*).expect("a string takes everything")
    };
}

/// Port of an upstream server.
pub(super) fn upstream_port(upstream: &DnsUpstream) -> u16 {
    let default = match upstream.tls_name {
        Some(_) => DNS_OVER_TLS_PORT,
        None => DNS_PORT,
    };
    upstream.port.map_or(default, |port| port.get())
}

/// A complete `unbound.conf`. The one of the platform is not read.
pub(super) fn unbound(dns: &DnsResolver) -> Result<String, ProtocolError> {
    let mut out = String::from(HEADER);
    out.push_str("server:\n");
    out.push_str("\tusername: \"unbound\"\n\tchroot: \"\"\n\tdirectory: \"\"\n\tpidfile: \"\"\n");
    out.push_str("\thide-identity: yes\n\thide-version: yes\n");
    for name in &dns.listen {
        line!(out, "\tinterface: {}", word(name.as_str())?);
    }
    // An IPv6 address cannot be used in the first seconds of an interface, and Unbound would not
    // start then, as after a boot.
    out.push_str("\tip-freebind: yes\n");
    // Without this Unbound answers nobody but the device itself.
    for name in &dns.listen {
        line!(out, "\tinterface-action: {} allow", word(name.as_str())?);
    }
    let dnssec = dns.dnssec == Some(true);
    if dnssec {
        out.push_str("\tmodule-config: \"validator iterator\"\n");
        line!(out, "\tauto-trust-anchor-file: \"{TRUST_ANCHOR}\"");
    } else {
        out.push_str("\tmodule-config: \"iterator\"\n");
    }
    let servers = dns.upstreams.iter().map(|upstream| &upstream.address);
    let servers = servers.chain(dns.domain_overrides.iter().map(|domain| &domain.server));
    for ip in servers {
        if dns_address(ip)?.is_loopback() {
            // A forwarder on this device, which Unbound does not ask otherwise.
            out.push_str("\tdo-not-query-localhost: no\n");
            break;
        }
    }
    let encrypted = dns.upstreams.iter().any(|u| u.tls_name.is_some());
    if encrypted {
        line!(out, "\ttls-cert-bundle: \"{CA_BUNDLE}\"");
    }
    for domain in &dns.domain_overrides {
        let name = word(domain.domain.as_str())?;
        // Unbound answers for some private zones itself, such as `home.arpa`, and would not ask.
        line!(out, "\tlocal-zone: \"{name}.\" transparent");
        if dnssec {
            // The private server cannot have a signature that the public parent knows.
            line!(out, "\tdomain-insecure: \"{name}.\"");
        }
    }
    for host in &dns.host_overrides {
        let name = word(host.name.as_str())?;
        for ip in host.addresses.iter() {
            let ip = dns_address(ip)?;
            let kind = if ip.is_ipv4() { "A" } else { "AAAA" };
            line!(out, "\tlocal-data: \"{name}. IN {kind} {ip}\"");
        }
    }
    out.push_str("remote-control:\n\tcontrol-enable: no\n");
    for domain in &dns.domain_overrides {
        let name = word(domain.domain.as_str())?;
        let port = domain.port.map_or(DNS_PORT, |port| port.get());
        line!(out, "forward-zone:\n\tname: \"{name}.\"");
        line!(
            out,
            "\tforward-addr: {}@{port}",
            dns_address(&domain.server)?
        );
    }
    if !dns.upstreams.is_empty() {
        out.push_str("forward-zone:\n\tname: \".\"\n");
        if encrypted {
            out.push_str("\tforward-tls-upstream: yes\n");
        }
        for upstream in &dns.upstreams {
            let (ip, port) = (dns_address(&upstream.address)?, upstream_port(upstream));
            match &upstream.tls_name {
                Some(name) => line!(out, "\tforward-addr: {ip}@{port}#{}", word(name.as_str())?),
                // For the whole zone it is all or nothing, and a query must not leave
                // unencrypted, or fail, because of another server in the list.
                None if encrypted => {
                    return Err(internal(
                        "encrypted and unencrypted upstream servers cannot be mixed",
                    ))
                }
                None => line!(out, "\tforward-addr: {ip}@{port}"),
            }
        }
    }
    Ok(out)
}

/// Addresses that a scope can give out.
fn size(scope: &DhcpScope) -> Result<u32, ProtocolError> {
    let (first, last) = (v4(&scope.range_start)?, v4(&scope.range_end)?);
    let range = u32::from(last).saturating_sub(first.into());
    let reserved = u32::try_from(scope.reservations.len()).unwrap_or(u32::MAX);
    Ok(range.saturating_add(1).saturating_add(reserved))
}

/// A complete `dnsmasq.conf` for DHCP alone. The one of the platform is not read.
///
/// The reservations are in it and not in a file of their own, because `dnsmasq --test` does not
/// read that one.
pub(super) fn dnsmasq(dhcp: &DhcpV4) -> Result<String, ProtocolError> {
    let mut out = String::from(HEADER);
    out.push_str("port=0\nuser=dnsmasq\nbind-interfaces\ndhcp-authoritative\n");
    // Waiting for a ping blocks the answers to all other clients.
    out.push_str("no-ping\n");
    line!(out, "dhcp-leasefile={LEASES}");
    let mut leases = 0u32;
    for scope in &dhcp.scopes {
        leases = leases.saturating_add(size(scope)?);
    }
    let leases = leases.clamp(DEFAULT_LEASES, MAX_LEASES);
    line!(out, "dhcp-lease-max={leases}");
    for (i, scope) in dhcp.scopes.iter().enumerate() {
        let tag = format!("scope{i}");
        line!(out, "interface={}", word(scope.interface.as_str())?);
        let (start, end) = (v4(&scope.range_start)?, v4(&scope.range_end)?);
        let lease = scope.lease_seconds.get();
        line!(out, "dhcp-range=set:{tag},{start},{end},{lease}");
        // Without a value the option is not sent. By itself dnsmasq would name this device,
        // which the document does not say.
        let mut option = |name: &str, values: Vec<String>| {
            let values: String = values.into_iter().map(|v| format!(",{v}")).collect();
            line!(out, "dhcp-option=tag:{tag},option:{name}{values}");
        };
        let gateway = scope.gateway.iter().map(|ip| Ok(v4(ip)?.to_string()));
        option("router", gateway.collect::<Result<_, ProtocolError>>()?);
        let servers = scope.dns_servers.iter().flatten();
        let servers = servers.map(|ip| Ok(v4(ip)?.to_string()));
        option("dns-server", servers.collect::<Result<_, ProtocolError>>()?);
        if let Some(domain) = &scope.domain {
            option("domain-name", vec![word(domain.as_str())?.to_owned()]);
        }
        for reservation in &scope.reservations {
            let (mac, ip) = (word(reservation.mac.as_str())?, v4(&reservation.ip)?);
            match &reservation.hostname {
                Some(name) => line!(out, "dhcp-host={mac},{ip},{}", word(name.as_str())?),
                None => line!(out, "dhcp-host={mac},{ip}"),
            }
        }
    }
    Ok(out)
}

/// Whether dnsmasq reads this field of a `dhcp-host` as something other than a name: a lease
/// time, or an instruction to give this client no address.
pub(super) fn is_dnsmasq_keyword(name: &str) -> bool {
    let digits = name.strip_suffix(['w', 'd', 'h', 'm', 's']).unwrap_or(name);
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    matches!(name, "infinite" | "ignore") || is_number(digits) || is_number(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_harmless_characters_become_part_of_a_line() {
        for good in ["eth1.20", "02:00:00:00:00:01", "_srv.example.test", "a-b"] {
            assert_eq!(word(good), Ok(good));
        }
        for bad in [
            "",
            " ",
            "a b",
            "a\nb",
            "a\rb",
            "a\0b",
            "a\tb",
            "a\"b",
            "a'b",
            "a\\b",
            "a,b",
            "a#b",
            "a;b",
            "a$b",
            "a`b",
            "a{b",
            "a=b",
            "a@b",
            "a*",
            "a/b",
            "\u{e9}",
            "a\u{2028}b",
        ] {
            assert!(word(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_name_that_dnsmasq_reads_as_something_else_is_known() {
        for word in [
            "infinite", "ignore", "3600", "1", "45m", "1h", "7d", "2w", "30s",
        ] {
            assert!(is_dnsmasq_keyword(word), "{word}");
        }
        for name in [
            "web", "h", "m", "1x", "a1h", "1h2", "ignored", "3-4", "nas1",
        ] {
            assert!(!is_dnsmasq_keyword(name), "{name}");
        }
    }
}
