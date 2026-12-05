//! Read views of a desired state for the fine-grained `/dns`, `/dhcp` and
//! `/nat` GET endpoints.
//!
//! These endpoints are read-only. Every configuration write goes through
//! the change protocol (`POST /changes` with `apply_desired_state`): the
//! client edits a copy of `GET /desired-state` and submits the whole
//! document under If-Match. Per-resource create/replace/delete mutators
//! were removed in #960 because no route used them.

use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};

use crate::model::*;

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

// ---------------------------------------------------------------- nat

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
