//! Desired radio/topology state of a Xiaomi mesh and drift detection.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::xiaomi::types::WifiRadioIface;

/// Interface names the BE3600 firmware uses in `wifi_detail_all`.
pub const IFACE_5G: &str = "wl0";
pub const IFACE_24G: &str = "wl1";

/// `wifiIndex` values of `set_wifi`.
pub const WIFI_INDEX_24G: u8 = 1;
pub const WIFI_INDEX_5G: u8 = 2;

const VALID_BANDWIDTHS: &[&str] = &["0", "20", "40", "80", "160", "320"];
const VALID_TXPWR: &[&str] = &["min", "mid", "max"];

/// Radio settings every node should have unless an exception says otherwise.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RadioTarget {
    pub band5_on: bool,
    pub band5_bandwidth: String,
    pub band5_channel: String,
    pub band5_txpwr: String,
    pub band24_on: bool,
}

impl Default for RadioTarget {
    /// One shared 5 GHz channel at 160 MHz and full power on every node,
    /// 2.4 GHz on: the layout the mesh was verified with.
    fn default() -> Self {
        Self {
            band5_on: true,
            band5_bandwidth: "160".to_string(),
            band5_channel: "40".to_string(),
            band5_txpwr: "max".to_string(),
            band24_on: true,
        }
    }
}

/// Per-node deviation from the mesh-wide target. `None` keeps the default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeException {
    /// Skip drift checks and fixes for this node entirely.
    pub ignore: bool,
    pub band5_on: Option<bool>,
    pub band5_bandwidth: Option<String>,
    pub band5_channel: Option<String>,
    pub band5_txpwr: Option<String>,
    pub band24_on: Option<bool>,
}

/// Desired state of one mesh.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesiredState {
    /// Satellites expected in the topology (besides the primary).
    pub expected_satellites: u32,
    /// Every satellite must use a wired backhaul.
    pub require_wired_backhaul: bool,
    /// MLO must stay off on the primary node.
    pub mlo_off_on_primary: bool,
    pub radio: RadioTarget,
    /// Exceptions keyed by node IP.
    pub exceptions: BTreeMap<String, NodeException>,
}

impl Default for DesiredState {
    fn default() -> Self {
        Self {
            expected_satellites: 3,
            require_wired_backhaul: true,
            mlo_off_on_primary: true,
            radio: RadioTarget::default(),
            exceptions: BTreeMap::new(),
        }
    }
}

impl DesiredState {
    /// Target radio state for one node, exceptions applied.
    pub fn radio_for(&self, node_ip: &str) -> RadioTarget {
        let mut t = self.radio.clone();
        if let Some(ex) = self.exceptions.get(node_ip) {
            if let Some(v) = ex.band5_on {
                t.band5_on = v;
            }
            if let Some(v) = &ex.band5_bandwidth {
                t.band5_bandwidth = v.clone();
            }
            if let Some(v) = &ex.band5_channel {
                t.band5_channel = v.clone();
            }
            if let Some(v) = &ex.band5_txpwr {
                t.band5_txpwr = v.clone();
            }
            if let Some(v) = ex.band24_on {
                t.band24_on = v;
            }
        }
        t
    }

    pub fn is_ignored(&self, node_ip: &str) -> bool {
        self.exceptions.get(node_ip).is_some_and(|e| e.ignore)
    }

    /// Reject values the router would not accept.
    pub fn validate(&self) -> Result<(), String> {
        fn check_radio(
            bw: Option<&str>,
            ch: Option<&str>,
            tx: Option<&str>,
            ctx: &str,
        ) -> Result<(), String> {
            if let Some(bw) = bw {
                if !VALID_BANDWIDTHS.contains(&bw) {
                    return Err(format!("{ctx}: invalid 5 GHz bandwidth '{bw}'"));
                }
            }
            if let Some(ch) = ch {
                match ch.parse::<u16>() {
                    Ok(n) if n <= 196 => {}
                    _ => return Err(format!("{ctx}: invalid 5 GHz channel '{ch}'")),
                }
            }
            if let Some(tx) = tx {
                if !VALID_TXPWR.contains(&tx) {
                    return Err(format!("{ctx}: invalid tx power '{tx}' (min, mid, max)"));
                }
            }
            Ok(())
        }

        if self.expected_satellites > 16 {
            return Err("expected_satellites must be between 0 and 16".to_string());
        }
        check_radio(
            Some(&self.radio.band5_bandwidth),
            Some(&self.radio.band5_channel),
            Some(&self.radio.band5_txpwr),
            "radio",
        )?;
        for (ip, ex) in &self.exceptions {
            if ip.parse::<std::net::IpAddr>().is_err() {
                return Err(format!("exception key '{ip}' is not an IP address"));
            }
            check_radio(
                ex.band5_bandwidth.as_deref(),
                ex.band5_channel.as_deref(),
                ex.band5_txpwr.as_deref(),
                &format!("exception {ip}"),
            )?;
        }
        Ok(())
    }
}

/// Radio state read from a node (no secrets).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RadioActual {
    pub band5_on: Option<bool>,
    pub band5_bandwidth: Option<String>,
    pub band5_channel: Option<String>,
    pub band5_txpwr: Option<String>,
    pub band24_on: Option<bool>,
}

fn status_on(status: Option<&str>) -> Option<bool> {
    status.map(|s| s.trim() == "1")
}

impl RadioActual {
    /// Whether this reading has a value for a drift field name.
    pub fn reports(&self, field: &str) -> bool {
        match field {
            "band5_on" => self.band5_on.is_some(),
            "band5_bandwidth" => self.band5_bandwidth.is_some(),
            "band5_channel" => self.band5_channel.is_some(),
            "band5_txpwr" => self.band5_txpwr.is_some(),
            "band24_on" => self.band24_on.is_some(),
            // Not a radio field (backhaul, MLO): nothing to read back here.
            _ => true,
        }
    }

    pub fn from_ifaces(ifaces: &[WifiRadioIface]) -> Self {
        let find = |name: &str| ifaces.iter().find(|i| i.ifname.as_deref() == Some(name));
        let w5 = find(IFACE_5G);
        let w2 = find(IFACE_24G);
        Self {
            band5_on: w5.and_then(|w| status_on(w.status.as_deref())),
            band5_bandwidth: w5.and_then(|w| w.bandwidth.clone()),
            band5_channel: w5.and_then(|w| w.active_channel()),
            band5_txpwr: w5.and_then(|w| w.txpwr.clone()),
            band24_on: w2.and_then(|w| status_on(w.status.as_deref())),
        }
    }
}

/// One difference between desired and actual state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriftItem {
    pub field: String,
    pub want: String,
    pub got: String,
    /// Whether "Fix" can re-apply it through `set_wifi`.
    pub fixable: bool,
}

fn on_off(v: bool) -> String {
    if v { "on" } else { "off" }.to_string()
}

fn item(field: &str, want: String, got: String, fixable: bool) -> DriftItem {
    DriftItem {
        field: field.to_string(),
        want,
        got,
        fixable,
    }
}

/// The node reported every value that [`radio_drift`] compares.
pub fn radio_known(target: &RadioTarget, actual: &RadioActual) -> bool {
    let band5_values = !target.band5_on
        || (actual.band5_bandwidth.is_some()
            && actual.band5_channel.is_some()
            && actual.band5_txpwr.is_some());
    actual.band5_on.is_some() && actual.band24_on.is_some() && band5_values
}

/// Radio drift of one node. Unknown actual values are not reported as drift.
pub fn radio_drift(target: &RadioTarget, actual: &RadioActual) -> Vec<DriftItem> {
    let mut out = Vec::new();
    if let Some(on) = actual.band5_on {
        if on != target.band5_on {
            out.push(item("band5_on", on_off(target.band5_on), on_off(on), true));
        }
    }
    // Width, channel and power only matter while 5 GHz should be on.
    if target.band5_on && actual.band5_on != Some(false) {
        let pairs = [
            (
                "band5_bandwidth",
                &target.band5_bandwidth,
                &actual.band5_bandwidth,
            ),
            (
                "band5_channel",
                &target.band5_channel,
                &actual.band5_channel,
            ),
            ("band5_txpwr", &target.band5_txpwr, &actual.band5_txpwr),
        ];
        for (field, want, got) in pairs {
            if let Some(got) = got {
                if got.trim() != want.trim() {
                    out.push(item(field, want.clone(), got.clone(), true));
                }
            }
        }
    }
    if let Some(on) = actual.band24_on {
        if on != target.band24_on {
            out.push(item(
                "band24_on",
                on_off(target.band24_on),
                on_off(on),
                true,
            ));
        }
    }
    out
}

/// Backhaul drift of a satellite (`None` when fine or unknown).
pub fn backhaul_drift(required_wired: bool, backhaul: Option<&str>) -> Option<DriftItem> {
    let got = backhaul?;
    if required_wired && got != "wired" {
        return Some(item("backhaul", "wired".into(), got.to_string(), false));
    }
    None
}

/// MLO drift of the primary (`None` when fine or unknown).
pub fn mlo_drift(off_required: bool, mlo: Option<&str>) -> Option<DriftItem> {
    let got = mlo?.trim();
    if off_required && !got.is_empty() && got != "0" {
        return Some(item("mlo", "0".into(), got.to_string(), false));
    }
    None
}

/// True when the 5 GHz band needs a `set_wifi` call.
pub fn needs_5g_fix(drift: &[DriftItem]) -> bool {
    drift
        .iter()
        .any(|d| d.fixable && d.field.starts_with("band5_"))
}

/// True when the 2.4 GHz band needs a `set_wifi` call.
pub fn needs_24g_fix(drift: &[DriftItem]) -> bool {
    drift.iter().any(|d| d.fixable && d.field == "band24_on")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn healthy() -> RadioActual {
        RadioActual {
            band5_on: Some(true),
            band5_bandwidth: Some("160".into()),
            band5_channel: Some("40".into()),
            band5_txpwr: Some("max".into()),
            band24_on: Some(true),
        }
    }

    #[test]
    fn default_desired_state_matches_verified_layout() {
        let d = DesiredState::default();
        assert_eq!(d.expected_satellites, 3);
        assert!(d.require_wired_backhaul);
        assert!(d.mlo_off_on_primary);
        assert_eq!(d.radio.band5_bandwidth, "160");
        assert_eq!(d.radio.band5_channel, "40");
        assert_eq!(d.radio.band5_txpwr, "max");
        assert!(d.radio.band24_on);
        d.validate().expect("default is valid");
    }

    #[test]
    fn healthy_node_has_no_drift() {
        assert!(radio_drift(&RadioTarget::default(), &healthy()).is_empty());
    }

    #[test]
    fn detects_width_channel_power_and_24g() {
        let actual = RadioActual {
            band5_bandwidth: Some("80".into()),
            band5_channel: Some("149".into()),
            band5_txpwr: Some("mid".into()),
            band24_on: Some(false),
            ..healthy()
        };
        let drift = radio_drift(&RadioTarget::default(), &actual);
        let fields: Vec<_> = drift.iter().map(|d| d.field.as_str()).collect();
        assert_eq!(
            fields,
            [
                "band5_bandwidth",
                "band5_channel",
                "band5_txpwr",
                "band24_on"
            ]
        );
        assert!(needs_5g_fix(&drift));
        assert!(needs_24g_fix(&drift));
    }

    #[test]
    fn unknown_values_are_not_drift() {
        let actual = RadioActual {
            band5_txpwr: None,
            ..healthy()
        };
        assert!(radio_drift(&RadioTarget::default(), &actual).is_empty());
    }

    #[test]
    fn exception_overrides_target_per_node() {
        let mut d = DesiredState::default();
        d.exceptions.insert(
            "192.0.2.4".into(),
            NodeException {
                band24_on: Some(false),
                ..Default::default()
            },
        );
        let off = RadioActual {
            band24_on: Some(false),
            ..healthy()
        };
        assert!(radio_drift(&d.radio_for("192.0.2.4"), &off).is_empty());
        assert_eq!(radio_drift(&d.radio_for("192.0.2.3"), &off).len(), 1);
    }

    #[test]
    fn backhaul_and_mlo_are_not_fixable() {
        let b = backhaul_drift(true, Some("wireless")).unwrap();
        assert!(!b.fixable);
        assert!(backhaul_drift(true, Some("wired")).is_none());
        assert!(backhaul_drift(true, None).is_none());
        let m = mlo_drift(true, Some("1")).unwrap();
        assert!(!m.fixable);
        assert!(mlo_drift(true, Some("0")).is_none());
        assert!(mlo_drift(false, Some("1")).is_none());
    }

    #[test]
    fn validate_rejects_bad_values() {
        let mut d = DesiredState::default();
        d.radio.band5_bandwidth = "100".into();
        assert!(d.validate().is_err());
        let mut d = DesiredState::default();
        d.exceptions
            .insert("not-an-ip".into(), NodeException::default());
        assert!(d.validate().is_err());
        let mut d = DesiredState::default();
        d.radio.band5_txpwr = "turbo".into();
        assert!(d.validate().is_err());
    }

    #[test]
    fn parses_radio_ifaces() {
        let ifaces: Vec<WifiRadioIface> = serde_json::from_value(serde_json::json!([
            {"ifname": "wl0", "status": "1", "bandwidth": "160", "channel": "0",
             "channelInfo": {"channel": 40}, "txpwr": "max", "password": "x"},
            {"ifname": "wl1", "status": 0}
        ]))
        .unwrap();
        let a = RadioActual::from_ifaces(&ifaces);
        assert_eq!(a.band5_channel.as_deref(), Some("40"));
        assert_eq!(a.band5_on, Some(true));
        assert_eq!(a.band24_on, Some(false));
        // No secret in the serialized form.
        let json = serde_json::to_string(&a).unwrap();
        assert!(!json.contains("password"));
    }
}
