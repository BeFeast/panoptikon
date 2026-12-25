//! Parsers for the output of the commands and files. They never panic.

use std::net::IpAddr;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;

use crate::state::{
    Address, Conntrack, Firewall, Link, NextHop, RouteEntry, ServiceHealth, Table, VlanTag,
};
use crate::system::{ProbeError, Service};

const IP: &str = "ip";
const NFT: &str = "nft";
const SYSTEMCTL: &str = "systemctl";
const CONNTRACK: &str = "conntrack";

/// The array that `ip -j` prints. No output at all is an empty one, and an empty object
/// stands for an entry that `ip` left out.
fn entries<T: DeserializeOwned>(text: &str) -> Result<Vec<T>, ProbeError> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let values: Vec<Value> =
        serde_json::from_str(text).map_err(|_| ProbeError::Malformed(IP, "not a JSON array"))?;
    values
        .into_iter()
        .filter(|value| !value.as_object().is_some_and(serde_json::Map::is_empty))
        .map(|value| {
            serde_json::from_value(value)
                .map_err(|_| ProbeError::Malformed(IP, "an entry with missing or wrong fields"))
        })
        .collect()
}

#[derive(Deserialize)]
struct RawLink {
    ifname: String,
    /// The lower device of a VLAN, but the other end of a veth pair.
    link: Option<String>,
    master: Option<String>,
    flags: Vec<String>,
    link_type: Option<String>,
    address: Option<String>,
    /// Only there if it differs from `address`, which can be changed.
    permaddr: Option<String>,
    mtu: u32,
    linkinfo: Option<RawLinkInfo>,
    #[serde(default)]
    addr_info: Vec<RawAddress>,
}

#[derive(Deserialize)]
struct RawLinkInfo {
    info_kind: Option<String>,
    info_data: Option<Value>,
}

#[derive(Deserialize)]
struct RawVlan {
    protocol: String,
    id: u16,
}

#[derive(Deserialize)]
struct RawAddress {
    local: IpAddr,
    prefixlen: u8,
    protocol: Option<String>,
}

pub(crate) fn links(text: &str) -> Result<Vec<Link>, ProbeError> {
    let raw: Vec<RawLink> = entries(text)?;
    if raw.is_empty() {
        // Every network namespace has a loopback interface.
        return Err(ProbeError::Malformed(IP, "no interfaces"));
    }
    raw.into_iter().map(link).collect()
}

fn link(raw: RawLink) -> Result<Link, ProbeError> {
    let (kind, data) = raw
        .linkinfo
        .map_or((None, None), |info| (info.info_kind, info.info_data));
    let vlan = if kind.as_deref() == Some("vlan") {
        let vlan: RawVlan = data
            .and_then(|data| serde_json::from_value(data).ok())
            .ok_or(ProbeError::Malformed(IP, "a VLAN without its ID"))?;
        Some(VlanTag {
            protocol: vlan.protocol,
            id: vlan.id,
            parent: raw.link,
        })
    } else {
        None
    };
    let addresses = raw
        .addr_info
        .into_iter()
        .map(|address| {
            let max = if address.local.is_ipv4() { 32 } else { 128 };
            if address.prefixlen > max {
                return Err(ProbeError::Malformed(IP, "a prefix that is too long"));
            }
            Ok(Address {
                ip: address.local,
                prefix_length: address.prefixlen,
                automatic: address.protocol.as_deref() == Some("kernel_ll"),
            })
        })
        .collect::<Result<_, _>>()?;
    // The kernel names a kind for everything that is not a driver of real hardware.
    let is_port = kind.is_none() && raw.link_type.as_deref() == Some("ether");
    Ok(Link {
        name: raw.ifname,
        hardware: raw.permaddr.or(raw.address).filter(|_| is_port),
        kind,
        master: raw.master,
        vlan,
        mtu: raw.mtu,
        enabled: raw.flags.iter().any(|flag| flag == "UP"),
        addresses,
    })
}

#[derive(Deserialize)]
struct RawRoute {
    #[serde(rename = "type")]
    kind: Option<String>,
    dst: String,
    #[serde(flatten)]
    hop: RawHop,
    metric: Option<u32>,
    protocol: Option<String>,
    #[serde(default)]
    nexthops: Vec<RawHop>,
}

#[derive(Deserialize)]
struct RawHop {
    gateway: Option<IpAddr>,
    /// A gateway of the other address family.
    via: Option<RawVia>,
    dev: Option<String>,
}

#[derive(Deserialize)]
struct RawVia {
    host: IpAddr,
}

impl From<RawHop> for NextHop {
    fn from(raw: RawHop) -> Self {
        Self {
            via: raw.gateway.or(raw.via.map(|via| via.host)),
            interface: raw.dev,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Family {
    V4,
    V6,
}

/// `ip` writes `default`, and leaves the length out for a single address.
fn destination(text: &str, family: Family) -> Option<(IpAddr, u8)> {
    let (any, max) = match family {
        Family::V4 => ("0.0.0.0", 32),
        Family::V6 => ("::", 128),
    };
    let (address, length) = match text.split_once('/') {
        _ if text == "default" => (any, 0),
        Some((address, length)) => (address, length.parse().ok()?),
        None => (text, max),
    };
    let address: IpAddr = address.parse().ok()?;
    (address.is_ipv4() == (family == Family::V4) && length <= max).then_some((address, length))
}

pub(crate) fn routes(text: &str, family: Family) -> Result<Vec<RouteEntry>, ProbeError> {
    entries(text)?
        .into_iter()
        .map(|raw: RawRoute| {
            let destination = destination(&raw.dst, family)
                .ok_or(ProbeError::Malformed(IP, "a route destination"))?;
            let next_hops = if raw.nexthops.is_empty() {
                vec![raw.hop.into()]
            } else {
                raw.nexthops.into_iter().map(NextHop::from).collect()
            };
            Ok(RouteEntry {
                destination,
                kind: raw.kind.unwrap_or_else(|| "unicast".to_owned()),
                next_hops,
                metric: raw.metric,
                protocol: raw.protocol,
            })
        })
        .collect()
}

#[derive(Deserialize)]
struct RawRuleset {
    nftables: Vec<serde_json::Map<String, Value>>,
}

#[derive(Deserialize)]
struct RawTable {
    family: String,
    name: String,
}

pub(crate) fn ruleset(text: &str) -> Result<Firewall, ProbeError> {
    let raw: RawRuleset =
        serde_json::from_str(text).map_err(|_| ProbeError::Malformed(NFT, "not a ruleset"))?;
    let mut firewall = Firewall::default();
    for object in raw.nftables {
        for (kind, value) in object {
            match kind.as_str() {
                "table" => {
                    let table: RawTable = serde_json::from_value(value)
                        .map_err(|_| ProbeError::Malformed(NFT, "a table without a name"))?;
                    firewall.tables.push(Table {
                        family: table.family,
                        name: table.name,
                    });
                }
                // Only a base chain has a type. The others do nothing by themselves.
                "chain" => match value.get("type").and_then(Value::as_str) {
                    Some("nat") => firewall.nat_chains += 1,
                    Some(_) => firewall.filter_chains += 1,
                    None => {}
                },
                "rule" => firewall.rules += 1,
                _ => {}
            }
        }
    }
    Ok(firewall)
}

pub(crate) fn conntrack(count: &str, max: &str) -> Result<Conntrack, ProbeError> {
    let number = |text: &str| {
        text.trim()
            .parse()
            .map_err(|_| ProbeError::Malformed(CONNTRACK, "not a number"))
    };
    Ok(Conntrack {
        count: number(count)?,
        max: number(max)?,
    })
}

/// One word per unit, in the order of the arguments.
pub(crate) fn services(text: &str) -> Result<Vec<(Service, ServiceHealth)>, ProbeError> {
    let words: Vec<&str> = text.lines().map(str::trim).collect();
    if words.len() != Service::ALL.len() {
        // Without systemd as the init there is no output at all.
        return Err(ProbeError::Malformed(SYSTEMCTL, "not one line per unit"));
    }
    Ok(Service::ALL
        .into_iter()
        .zip(words.into_iter().map(|word| match word {
            "active" | "reloading" | "refreshing" => ServiceHealth::Active,
            "inactive" => ServiceHealth::Inactive,
            "activating" | "deactivating" => ServiceHealth::Changing,
            "failed" => ServiceHealth::Failed,
            _ => ServiceHealth::Unknown,
        }))
        .collect())
}

/// `PRETTY_NAME` of an `os-release` file.
pub(crate) fn os_name(text: &str) -> Option<String> {
    let value = text
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))?
        .trim();
    let name = value.trim_matches(|c| c == '"' || c == '\'');
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destinations_have_a_length_and_the_right_family() {
        let show = |text, family| destination(text, family).map(|(ip, len)| format!("{ip}/{len}"));
        for (text, family, expected) in [
            ("default", Family::V4, Some("0.0.0.0/0")),
            ("default", Family::V6, Some("::/0")),
            ("192.0.2.7", Family::V4, Some("192.0.2.7/32")),
            ("2001:db8::7", Family::V6, Some("2001:db8::7/128")),
            ("10.0.0.0/8", Family::V4, Some("10.0.0.0/8")),
            ("10.0.0.0/33", Family::V4, None),
            ("10.0.0.0/-1", Family::V4, None),
            ("2001:db8::/32", Family::V4, None),
            ("", Family::V4, None),
        ] {
            assert_eq!(show(text, family).as_deref(), expected, "{text}");
        }
    }

    #[test]
    fn damaged_output_is_an_error() {
        let whole = include_str!("../tests/fixtures/addr.json");
        for text in [
            "{",
            "null",
            "{}",
            "[1]",
            "[{\"ifname\":\"eth0\"}]",
            "",
            "[]",
        ] {
            assert!(links(text).is_err(), "{text}");
        }
        for text in ["{", "null", "[1]", "[{\"dev\":\"eth0\"}]"] {
            assert!(routes(text, Family::V4).is_err(), "{text}");
        }
        for text in ["", "[]", "{}", r#"{"nftables":[{"table":{}}]}"#] {
            assert!(ruleset(text).is_err(), "{text}");
        }
        // Cut off, as after a crash of the tool.
        let end = whole.trim_end().len();
        for cut in (0..end).step_by(7) {
            assert!(links(&whole[..cut]).is_err(), "{cut}");
        }
    }

    #[test]
    fn no_routes_and_left_out_entries_are_fine() {
        for text in ["", "[]", "[ ]\n", "[{},{}]"] {
            assert_eq!(routes(text, Family::V6), Ok(Vec::new()), "{text:?}");
        }
    }

    #[test]
    fn a_vlan_needs_its_id_and_a_prefix_its_bounds() {
        let link = |rest: &str| {
            links(&format!(
                r#"[{{"ifname":"x","flags":[],"mtu":1500,{rest}}}]"#
            ))
        };
        assert!(link(r#""linkinfo":{"info_kind":"vlan"}"#).is_err());
        assert!(link(r#""linkinfo":{"info_kind":"bridge"}"#).is_ok());
        assert!(link(r#""addr_info":[{"local":"192.0.2.1","prefixlen":33}]"#).is_err());
        assert!(link(r#""addr_info":[{"local":"eth0; id","prefixlen":3}]"#).is_err());
    }

    /// P-15: a port is known by its permanent address, and nothing that software made is one.
    #[test]
    fn only_a_physical_port_has_a_hardware_address() {
        let hardware = |rest: &str| {
            let text = format!(
                r#"[{{"ifname":"x","flags":[],"mtu":1500,"address":"02:00:00:00:00:01",{rest}}}]"#
            );
            links(&text).unwrap().remove(0).hardware
        };
        let port = r#""link_type":"ether""#;
        assert_eq!(hardware(port).as_deref(), Some("02:00:00:00:00:01"));
        let changed = format!(r#"{port},"permaddr":"02:00:00:00:00:09""#);
        assert_eq!(hardware(&changed).as_deref(), Some("02:00:00:00:00:09"));
        for made in [
            r#""link_type":"loopback""#,
            r#""link_type":"ether","linkinfo":{"info_kind":"bridge"}"#,
            r#""link_type":"ether","linkinfo":{"info_kind":"dummy"}"#,
        ] {
            assert_eq!(hardware(made), None, "{made}");
        }
    }

    #[test]
    fn services_need_one_line_each() {
        let health: Vec<_> = services("active\ninactive\nfailed\nactivating\nnew-word\n")
            .unwrap()
            .into_iter()
            .map(|(_, health)| health)
            .collect();
        use ServiceHealth::*;
        assert_eq!(health, [Active, Inactive, Failed, Changing, Unknown]);
        assert!(services("").is_err());
        assert!(services("active\n").is_err());
    }

    #[test]
    fn small_files() {
        assert_eq!(
            conntrack("12\n", "262144\n"),
            Ok(Conntrack {
                count: 12,
                max: 262_144
            })
        );
        assert!(conntrack("", "1").is_err());
        assert_eq!(
            os_name("ID=x\nPRETTY_NAME=\"Example Linux 1\"\n").as_deref(),
            Some("Example Linux 1")
        );
        assert_eq!(os_name("PRETTY_NAME=\n"), None);
        assert_eq!(os_name("ID=x"), None);
    }
}
