//! What an OpenWrt router runs.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use crate::system::{ProbeError, Tool};
use crate::uci::UciPackage;

const MIB: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Address {
    pub ip: IpAddr,
    pub prefix_length: u8,
}

/// A route that `netifd` made. The kernel can have others, for example from a routing
/// daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub destination: Address,
    pub via: Option<IpAddr>,
    pub metric: Option<u32>,
    /// `None` for the main table.
    pub table: Option<u32>,
    /// Number of the route type in the kernel, `None` for a normal route.
    pub kind: Option<u32>,
    /// An IPv6 route for some source addresses only.
    pub source_limited: bool,
}

/// An interface of `netifd`, such as `lan` or `wan6`. Several can use one device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicalInterface {
    pub name: String,
    pub up: bool,
    /// `static`, `dhcp`, `pppoe` and so on.
    pub proto: Option<String>,
    /// The device below. For PPPoE it is the Ethernet device.
    pub device: Option<String>,
    /// The device with the addresses. Only known while the interface is up.
    pub l3_device: Option<String>,
    pub addresses: Vec<Address>,
    pub routes: Vec<Route>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// `bridge`, `8021q`, `VLAN`, `Network device` and so on.
    pub kind: Option<String>,
    pub parent: Option<String>,
    pub vlan_id: Option<u16>,
    pub mtu: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceHealth {
    Running,
    /// `procd` knows a process, and it does not run.
    Stopped,
    /// It has no process of its own, as the firewall.
    NoProcess,
}

/// From `/etc/openwrt_release`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub distribution: String,
    pub version: String,
    /// Target and subtarget, such as `ramips/mt7621`.
    pub target: String,
    /// Package architecture, such as `mipsel_24kc`.
    pub arch: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Board {
    pub kernel: String,
    pub model: Option<String>,
    /// Such as `tplink,er605-v1`.
    pub name: Option<String>,
    pub rootfs_type: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    /// What the kernel manages, which is a few MiB less than the chip has.
    pub total_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemInfo {
    pub uptime_seconds: u64,
    pub memory: Memory,
}

/// The writable part of the flash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overlay {
    pub filesystem: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

/// Size of a target, after the hardware matrix of the Edge ADR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceProfile {
    /// Less than 128 MiB of RAM. Edge does not support it.
    BelowMinimum,
    /// 16 MiB of flash and 128 MiB of RAM, and everything whose size is unknown.
    Minimum,
    /// 512 MiB of RAM and 64 MiB for the package and the overlay.
    Recommended,
}

/// The device itself: what it is and how much room it has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub release: Result<Release, ProbeError>,
    pub board: Result<Board, ProbeError>,
    pub uptime_seconds: Result<u64, ProbeError>,
    pub memory: Result<Memory, ProbeError>,
    pub overlay: Result<Overlay, ProbeError>,
}

impl Target {
    pub fn profile(&self) -> ResourceProfile {
        // The kernel keeps up to an eighth of the RAM for itself.
        let ram = |mib: u64| mib * MIB / 8 * 7;
        let Ok(memory) = &self.memory else {
            return ResourceProfile::Minimum;
        };
        if memory.total_bytes < ram(128) {
            return ResourceProfile::BelowMinimum;
        }
        // The total and not the free size, because a profile must not change by itself.
        let has_flash = self
            .overlay
            .as_ref()
            .is_ok_and(|overlay| overlay.total_bytes >= 64 * MIB);
        if has_flash && memory.total_bytes >= ram(512) {
            ResourceProfile::Recommended
        } else {
            ResourceProfile::Minimum
        }
    }
}

/// One look at the router. Each part has its own error, so that one broken tool does not
/// hide the rest.
///
/// UCI values that could be a secret are not in it, see [`UciSection`](crate::UciSection).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenWrtState {
    pub installed: BTreeSet<Tool>,
    pub target: Target,
    pub interfaces: Result<Vec<LogicalInterface>, ProbeError>,
    pub devices: Result<BTreeMap<String, Device>, ProbeError>,
    pub services: Result<BTreeMap<String, ServiceHealth>, ProbeError>,
    pub network: Result<UciPackage, ProbeError>,
    pub firewall: Result<UciPackage, ProbeError>,
    pub dhcp: Result<UciPackage, ProbeError>,
    /// Name servers from the WAN.
    pub resolvers: Result<Vec<String>, ProbeError>,
}
