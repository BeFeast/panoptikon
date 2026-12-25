//! Parsers for `ubus`, `df` and the files. They never panic.

use std::collections::BTreeMap;
use std::net::IpAddr;

use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::state::{
    Address, Board, Device, LogicalInterface, Memory, Overlay, Release, Route, ServiceHealth,
    SystemInfo,
};
use crate::system::{ProbeError, SystemFile};

const UBUS: &str = "ubus";
const DF: &str = "df";

fn json<T: DeserializeOwned>(text: &str, what: &'static str) -> Result<T, ProbeError> {
    serde_json::from_str(text).map_err(|_| ProbeError::Malformed(UBUS, what))
}

#[derive(Deserialize)]
struct RawBoard {
    kernel: String,
    model: Option<String>,
    board_name: Option<String>,
    rootfs_type: Option<String>,
}

/// `system board`. The host name is not kept.
pub(crate) fn board(text: &str) -> Result<Board, ProbeError> {
    let raw: RawBoard = json(text, "no board")?;
    Ok(Board {
        kernel: raw.kernel,
        model: raw.model,
        name: raw.board_name,
        rootfs_type: raw.rootfs_type,
    })
}

#[derive(Deserialize)]
struct RawInfo {
    uptime: u64,
    memory: RawMemory,
}

#[derive(Deserialize)]
struct RawMemory {
    total: u64,
    available: u64,
}

pub(crate) fn info(text: &str) -> Result<SystemInfo, ProbeError> {
    let raw: RawInfo = json(text, "no system information")?;
    Ok(SystemInfo {
        uptime_seconds: raw.uptime,
        memory: Memory {
            total_bytes: raw.memory.total,
            available_bytes: raw.memory.available,
        },
    })
}

#[derive(Deserialize)]
struct RawDump {
    interface: Vec<RawInterface>,
}

#[derive(Deserialize)]
struct RawInterface {
    interface: String,
    up: bool,
    proto: Option<String>,
    device: Option<String>,
    l3_device: Option<String>,
    #[serde(default)]
    metric: u32,
    #[serde(default, rename = "ipv4-address")]
    ipv4: Vec<RawAddress>,
    #[serde(default, rename = "ipv6-address")]
    ipv6: Vec<RawAddress>,
    #[serde(default, rename = "ipv6-prefix-assignment")]
    assigned: Vec<RawAssignment>,
    #[serde(default)]
    route: Vec<RawRoute>,
}

#[derive(Deserialize)]
struct RawAddress {
    address: IpAddr,
    mask: u8,
}

#[derive(Deserialize)]
struct RawAssignment {
    #[serde(rename = "local-address")]
    local: Option<RawLocal>,
}

/// An empty object while the address is not on the device.
#[derive(Deserialize)]
struct RawLocal {
    address: Option<IpAddr>,
    mask: Option<u8>,
}

#[derive(Deserialize)]
struct RawRoute {
    target: IpAddr,
    mask: u8,
    nexthop: IpAddr,
    metric: Option<u32>,
    table: Option<u32>,
    #[serde(rename = "type")]
    kind: Option<u32>,
    source: Option<String>,
}

fn address(ip: IpAddr, mask: u8) -> Result<Address, ProbeError> {
    if mask > if ip.is_ipv4() { 32 } else { 128 } {
        return Err(ProbeError::Malformed(UBUS, "a prefix that is too long"));
    }
    Ok(Address {
        ip,
        prefix_length: mask,
    })
}

/// `network.interface dump`
pub(crate) fn interfaces(text: &str) -> Result<Vec<LogicalInterface>, ProbeError> {
    let raw: RawDump = json(text, "no list of interfaces")?;
    if raw.interface.is_empty() {
        // Not even loopback: `netifd` has not read its configuration.
        return Err(ProbeError::Malformed(UBUS, "no interfaces"));
    }
    raw.interface.into_iter().map(interface).collect()
}

fn interface(raw: RawInterface) -> Result<LogicalInterface, ProbeError> {
    if raw.up && raw.l3_device.is_none() {
        return Err(ProbeError::Malformed(UBUS, "an interface without a device"));
    }
    let local = raw.assigned.into_iter().filter_map(|assignment| {
        let local = assignment.local?;
        Some((local.address?, local.mask?))
    });
    let addresses = raw
        .ipv4
        .into_iter()
        .chain(raw.ipv6)
        .map(|raw| (raw.address, raw.mask))
        .chain(local)
        .map(|(ip, mask)| address(ip, mask))
        .collect::<Result<_, _>>()?;
    let routes = raw
        .route
        .into_iter()
        .map(|route| {
            if route.nexthop.is_ipv4() != route.target.is_ipv4() {
                return Err(ProbeError::Malformed(UBUS, "a route of two families"));
            }
            // An IPv4 source only selects the own address. An IPv6 one limits the route.
            let limited = route.source.is_some_and(|source| {
                route.target.is_ipv6() && source.rsplit('/').next() != Some("0")
            });
            Ok(Route {
                destination: address(route.target, route.mask)?,
                via: (!route.nexthop.is_unspecified()).then_some(route.nexthop),
                // `netifd` gives a route the metric of its interface.
                metric: route.metric.or((raw.metric != 0).then_some(raw.metric)),
                table: route.table,
                kind: route.kind,
                source_limited: limited,
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(LogicalInterface {
        name: raw.interface,
        up: raw.up,
        proto: raw.proto,
        device: raw.device,
        l3_device: raw.l3_device,
        addresses,
        routes,
    })
}

#[derive(Deserialize)]
struct RawDevice {
    #[serde(rename = "type")]
    kind: Option<String>,
    parent: Option<String>,
    vid: Option<u16>,
    mtu: Option<u32>,
}

/// `network.device status`
pub(crate) fn devices(text: &str) -> Result<BTreeMap<String, Device>, ProbeError> {
    let raw: BTreeMap<String, RawDevice> = json(text, "no list of devices")?;
    if raw.is_empty() {
        return Err(ProbeError::Malformed(UBUS, "no devices"));
    }
    Ok(raw
        .into_iter()
        .map(|(name, raw)| {
            let device = Device {
                kind: raw.kind,
                parent: raw.parent,
                vlan_id: raw.vid,
                mtu: raw.mtu,
            };
            (name, device)
        })
        .collect())
}

/// Services whose state matters here. The names of others are not kept.
const SERVICES: [&str; 6] = [
    "dnsmasq", "firewall", "network", "odhcpd", "rpcd", "sysntpd",
];

#[derive(Deserialize)]
struct RawService {
    #[serde(default)]
    instances: BTreeMap<String, RawInstance>,
}

/// The command and environment of a service can have secrets, so they are not read.
#[derive(Deserialize)]
struct RawInstance {
    running: bool,
}

/// `service list`
pub(crate) fn services(text: &str) -> Result<BTreeMap<String, ServiceHealth>, ProbeError> {
    let raw: BTreeMap<String, RawService> = json(text, "no list of services")?;
    Ok(raw
        .into_iter()
        .filter(|(name, _)| SERVICES.contains(&name.as_str()))
        .map(|(name, service)| {
            let health = if service.instances.is_empty() {
                ServiceHealth::NoProcess
            } else if service.instances.values().all(|instance| instance.running) {
                ServiceHealth::Running
            } else {
                ServiceHealth::Stopped
            };
            (name, health)
        })
        .collect())
}

/// `/etc/openwrt_release`, which is a shell script with assignments. It is not executed.
pub(crate) fn release(text: &str) -> Result<Release, ProbeError> {
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.trim().strip_prefix(name)?.strip_prefix('='))
            .map(|value| value.trim_matches(|c| c == '"' || c == '\''))
            .filter(|value| !value.is_empty() && !value.contains(['\'', '"', '$', '`']))
            .map(str::to_owned)
            .ok_or(ProbeError::Malformed(
                SystemFile::Release.path(),
                "a field is missing",
            ))
    };
    Ok(Release {
        distribution: field("DISTRIB_ID")?,
        version: field("DISTRIB_RELEASE")?,
        target: field("DISTRIB_TARGET")?,
        arch: field("DISTRIB_ARCH")?,
    })
}

pub(crate) fn meminfo(text: &str) -> Result<Memory, ProbeError> {
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|value| value.trim().strip_suffix(" kB"))
            .and_then(|value| value.trim().parse::<u64>().ok())
            .and_then(|kib| kib.checked_mul(1024))
            .ok_or(ProbeError::Malformed(
                SystemFile::MemInfo.path(),
                "a field is missing",
            ))
    };
    Ok(Memory {
        total_bytes: field("MemTotal")?,
        available_bytes: field("MemAvailable")?,
    })
}

/// Whether the module is loaded.
pub(crate) fn has_module(modules: &str, name: &str) -> bool {
    modules
        .lines()
        .any(|line| line.split_whitespace().next() == Some(name))
}

/// Free space that survives a reboot. Before the overlay is ready it is a RAM disk, and
/// its size says nothing about the flash.
pub(crate) fn overlay(df: &str, mounts: &str) -> Result<Overlay, ProbeError> {
    let malformed = |what| ProbeError::Malformed(DF, what);
    // A long device name has its own line, so only the last fields are at a known place.
    let (_, table) = df
        .split_once("Mounted on")
        .ok_or(malformed("no table header"))?;
    let fields: Vec<&str> = table.split_whitespace().collect();
    let [_, .., total, _used, free, _percent, mount] = fields[..] else {
        return Err(malformed("not one file system"));
    };
    let bytes = |kib: &str| {
        kib.parse::<u64>()
            .ok()
            .and_then(|kib| kib.checked_mul(1024))
            .ok_or(malformed("a size that is no number"))
    };
    let filesystem = mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace().skip(1);
            (fields.next()? == mount).then(|| fields.next())?
        })
        // The last mount covers the others.
        .next_back()
        .ok_or(malformed("a file system that is not mounted"))?;
    if !["ext4", "f2fs", "jffs2", "ubifs"].contains(&filesystem) {
        return Err(malformed("an overlay that is not on flash"));
    }
    Ok(Overlay {
        filesystem: filesystem.to_owned(),
        total_bytes: bytes(total)?,
        free_bytes: bytes(free)?,
    })
}

/// Name servers in a `resolv.conf`.
pub(crate) fn resolvers(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("nameserver"))
        .map(|value| value.trim().to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damaged_json_is_an_error() {
        for text in ["", "{", "[]", "null", "{\"interface\":[]}"] {
            assert!(interfaces(text).is_err(), "{text}");
            assert!(board(text).is_err(), "{text}");
            assert!(info(text).is_err(), "{text}");
        }
        for text in ["", "{", "[]", "{}", r#"{"lan1":7}"#] {
            assert!(devices(text).is_err(), "{text}");
        }
        for text in ["", "{", r#"{"dnsmasq":{"instances":{"a":{}}}}"#] {
            assert!(services(text).is_err(), "{text}");
        }
        // Cut off, as after a crash of the tool.
        let whole = include_str!("../tests/fixtures/arm64/interfaces.json").trim_end();
        for cut in (0..whole.len()).step_by(11) {
            assert!(interfaces(&whole[..cut]).is_err(), "{cut}");
        }
    }

    #[test]
    fn wrong_addresses_are_an_error() {
        let up = |rest: &str| {
            interfaces(&format!(
                r#"{{"interface":[{{"interface":"x","up":true,"l3_device":"x",{rest}}}]}}"#
            ))
        };
        assert!(up(r#""ipv4-address":[{"address":"192.0.2.1","mask":24}]"#).is_ok());
        assert!(up(r#""ipv4-address":[{"address":"192.0.2.1","mask":33}]"#).is_err());
        assert!(up(r#""ipv4-address":[{"address":"$(id)","mask":3}]"#).is_err());
        assert!(up(r#""route":[{"target":"192.0.2.0","mask":24,"nexthop":"::"}]"#).is_err());
        let no_device = r#"{"interface":[{"interface":"x","up":true}]}"#;
        assert!(interfaces(no_device).is_err());
    }

    #[test]
    fn services_without_a_process_and_other_services() {
        let text = r#"{"firewall":{},"dnsmasq":{"instances":{"a":{"running":true},
            "b":{"running":false}}},"network":{"instances":{"a":{"running":true}}},
            "secret-service":{"instances":{"a":{"running":true}}}}"#;
        let found: Vec<_> = services(text).unwrap().into_iter().collect();
        assert_eq!(
            found,
            [
                ("dnsmasq".to_owned(), ServiceHealth::Stopped),
                ("firewall".to_owned(), ServiceHealth::NoProcess),
                ("network".to_owned(), ServiceHealth::Running),
            ]
        );
    }

    #[test]
    fn a_release_file_is_not_a_script() {
        let good = include_str!("../tests/fixtures/er605-v1/openwrt_release");
        assert_eq!(release(good).unwrap().target, "ramips/mt7621");
        for text in [
            String::new(),
            good.replace("DISTRIB_TARGET", "X"),
            good.replace("ramips/mt7621", "$(reboot)"),
            good.replace("ramips/mt7621", ""),
        ] {
            assert!(release(&text).is_err(), "{text}");
        }
    }

    #[test]
    fn memory_has_a_unit() {
        assert_eq!(
            meminfo("MemTotal:  1000 kB\nMemFree: 1 kB\nMemAvailable:  500 kB\n"),
            Ok(Memory {
                total_bytes: 1_024_000,
                available_bytes: 512_000
            })
        );
        assert!(meminfo("MemTotal: 1000\nMemAvailable: 500 kB\n").is_err());
        assert!(meminfo("").is_err());
    }

    #[test]
    fn only_flash_counts_as_an_overlay() {
        const HEAD: &str = "Filesystem           1K-blocks      Used Available Use% Mounted on\n";
        // BusyBox breaks the line after a long device name.
        let long =
            format!("{HEAD}/dev/a/very/long/device/name\n   7424   300   7124   4% /overlay\n");
        let found = overlay(&long, "x /overlay tmpfs rw 0 0\nx /overlay jffs2 rw 0 0\n").unwrap();
        assert_eq!(found.free_bytes, 7124 * 1024);
        assert_eq!(found.total_bytes, 7424 * 1024);
        assert_eq!(found.filesystem, "jffs2");
        for mounts in [
            "",
            "x / jffs2 rw 0 0\n",
            "x /overlay tmpfs rw 0 0\n",
            "x /overlay jffs2 rw 0 0\nx /overlay tmpfs rw 0 0\n",
        ] {
            assert!(overlay(&long, mounts).is_err(), "{mounts}");
        }
        let mounts = "x /overlay jffs2 rw 0 0\n";
        for df in [
            String::new(),
            HEAD.to_owned(),
            format!("{HEAD}x a 1 b 4% /overlay\n"),
            format!("{HEAD}x 18446744073709551615 1 1 4% /overlay\n"),
        ] {
            assert!(overlay(&df, mounts).is_err(), "{df}");
        }
    }

    #[test]
    fn small_things() {
        assert_eq!(
            resolvers("# Interface wan\nnameserver 203.0.113.5\nsearch x\n"),
            ["203.0.113.5"]
        );
        assert!(has_module("wireguard 98304 0 - Live 0x0\n", "wireguard"));
        assert!(!has_module("x 1 1 wireguard, Live 0x0\n", "wireguard"));
    }
}
