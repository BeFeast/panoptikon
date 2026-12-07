//! Overlay: local additions merged on top of an imported desired state.
//!
//! First use: DHCP reservations pfSense cannot hold because their IPs are
//! inside the dynamic range (ISC dhcpd refuses that; dnsmasq pins the address
//! with `dhcp-host` and never leases it to another client).

use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;

use crate::check::{self, normalize_mac, Issues};
use crate::model::{DesiredState, Host, Management, Reservation, SCHEMA_VERSION};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overlay {
    pub schema_version: u32,
    /// Gateway host render parameters (Linux NIC names); defaults apply when absent.
    #[serde(default)]
    pub host: Option<Host>,
    #[serde(default)]
    pub dhcp: Option<OverlayDhcp>,
    /// Management plane (gateway API listener, Controller IPs, client CNs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub management: Option<Management>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayDhcp {
    #[serde(default)]
    pub extra_reservations: Vec<OverlayReservation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayReservation {
    pub mac: String,
    pub ip: Ipv4Addr,
    #[serde(default)]
    pub hostname: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// Canonical JSON of an overlay (hashed into MANIFEST.json).
pub fn canonical_json(o: &Overlay) -> String {
    let mut s = serde_json::to_string_pretty(o).expect("overlay serializes");
    s.push('\n');
    s
}

/// Merge `overlay` into `base`. Clashes with imported entries are errors;
/// the merged state is validated as a whole.
pub fn apply(base: &DesiredState, overlay: &Overlay) -> Result<(DesiredState, Issues), Issues> {
    let mut issues = Issues::default();
    if overlay.schema_version != SCHEMA_VERSION {
        issues.error(format!(
            "overlay schema_version {} is not supported (expected {SCHEMA_VERSION})",
            overlay.schema_version
        ));
        return Err(issues);
    }
    let mut state = base.clone();
    if let Some(h) = &overlay.host {
        state.host = Some(h.clone());
        if let Some(name) = &h.hostname {
            state.system.hostname = name.to_ascii_lowercase();
        }
    }
    if let Some(m) = &overlay.management {
        state.management = Some(m.clone());
    }
    let extras = overlay
        .dhcp
        .as_ref()
        .map(|d| d.extra_reservations.as_slice())
        .unwrap_or_default();
    if !extras.is_empty() {
        let Some(dhcp) = state.dhcp.as_mut() else {
            issues.error("overlay adds DHCP reservations but the state has no DHCP scope");
            return Err(issues);
        };
        let imported = dhcp.reservations.clone();
        for (idx, x) in extras.iter().enumerate() {
            let who = format!(
                "overlay dhcp.extra_reservations[{idx}] ({} {})",
                x.mac, x.ip
            );
            let Some(mac) = normalize_mac(&x.mac) else {
                issues.error(format!("{who}: MAC is not valid"));
                continue;
            };
            for r in &imported {
                if r.mac == mac {
                    issues.error(format!(
                        "{who}: MAC clashes with imported reservation {} ({})",
                        r.mac, r.ip
                    ));
                }
                if r.ip == x.ip {
                    issues.error(format!(
                        "{who}: IP clashes with imported reservation {} ({})",
                        r.ip, r.mac
                    ));
                }
            }
            if !base.lan.contains(x.ip) {
                issues.error(format!("{who}: IP is outside LAN {}", base.lan.cidr()));
            }
            dhcp.reservations.push(Reservation {
                mac,
                ip: x.ip,
                hostname: x.hostname.as_ref().map(|h| h.to_ascii_lowercase()),
                description: x.description.clone().filter(|d| !d.is_empty()),
                default_lease_secs: None,
                max_lease_secs: None,
                from_overlay: true,
            });
        }
        dhcp.reservations.sort_by_key(|r| u32::from(r.ip));
    }
    if issues.has_errors() {
        return Err(issues);
    }
    issues.extend(check::validate_state(&state));
    if issues.has_errors() {
        return Err(issues);
    }
    Ok((state, issues))
}
