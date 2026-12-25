//! The adapter on the host that runs the tests, compared with the kernel. It needs no
//! privilege and changes nothing.

use std::collections::BTreeSet;
use std::fs;
use std::net::{IpAddr, Ipv4Addr};

use routerd_engine::Adapter;
use routerd_linux::{HostProbe, LinuxReadOnlyAdapter, SystemProbe, Tool};
use routerd_protocol::capabilities::Access;
use routerd_protocol::desired_state::{Interface, Section};
use routerd_protocol::results::ObservedState;
use serde_json::json;

use crate::support::{ask, engine};

/// `ip` is on every host that can be a router, but not in every CI image.
fn has_ip() -> bool {
    if HostProbe::default().installed(Tool::Ip) {
        return true;
    }
    let adapter = LinuxReadOnlyAdapter::host();
    assert_eq!(
        adapter.observe().unwrap().interfaces,
        Some(Section::Unmanaged)
    );
    eprintln!("ip is not installed, so there is nothing to compare");
    false
}

fn sys(name: &str, file: &str) -> String {
    let text = fs::read_to_string(format!("/sys/class/net/{name}/{file}")).unwrap();
    text.trim().to_owned()
}

/// Links in `/sys/class/net`, which also has plain files.
fn links() -> BTreeSet<String> {
    fs::read_dir("/sys/class/net")
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().into_string().unwrap())
        .collect()
}

#[test]
fn loopback_is_what_the_kernel_says() {
    if !has_ip() {
        return;
    }
    let adapter = LinuxReadOnlyAdapter::host();
    let flags = u32::from_str_radix(sys("lo", "flags").trim_start_matches("0x"), 16).unwrap();
    let up = flags & 1 == 1;

    let state = adapter.snapshot();
    let links = state.links.as_ref().unwrap();
    let link = links.iter().find(|link| link.name == "lo").unwrap();
    assert_eq!(link.mtu.to_string(), sys("lo", "mtu"));
    assert_eq!(link.enabled, up);

    let Some(Section::Managed(interfaces)) = adapter.observe().unwrap().interfaces else {
        panic!("the interfaces are not described");
    };
    let is_loopback = |item: &&Interface| item.name.as_str() == "lo";
    let loopback = interfaces.items.iter().find(is_loopback).unwrap();
    assert_eq!(loopback.enabled, up);
    if up {
        let addresses: Vec<&str> = loopback.addresses.iter().map(|a| a.as_str()).collect();
        assert!(addresses.contains(&"127.0.0.1/8"), "{addresses:?}");
    }
}

#[test]
fn every_link_and_route_of_the_kernel_is_found() {
    if !has_ip() {
        return;
    }
    // Containers come and go on a build host. Only what is there before and after counts.
    let (links_before, routes_before) = (links(), kernel_routes());
    let state = LinuxReadOnlyAdapter::host().snapshot();
    let (links_after, routes_after) = (links(), kernel_routes());

    let found: BTreeSet<String> = state.links.unwrap().into_iter().map(|l| l.name).collect();
    for name in links_before.intersection(&links_after) {
        assert!(found.contains(name), "{name}");
    }
    let found: BTreeSet<_> = state
        .routes
        .unwrap()
        .into_iter()
        .flat_map(|route| {
            let destination = route.destination;
            let hops = route.next_hops.into_iter();
            hops.filter_map(move |hop| Some((destination, hop.interface?)))
        })
        .collect();
    for route in routes_before.intersection(&routes_after) {
        assert!(found.contains(route), "{route:?}");
    }
}

/// `/proc/net/route` has the IPv4 main table with addresses in the byte order of the CPU.
fn kernel_routes() -> BTreeSet<((IpAddr, u8), String)> {
    let hex = |text: &str| u32::from_str_radix(text, 16).unwrap();
    fs::read_to_string("/proc/net/route")
        .unwrap()
        .lines()
        .skip(1)
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        // `*` stands for a route without an interface, such as `unreachable`.
        .filter(|fields| fields[0] != "*")
        .map(|fields| {
            let address = Ipv4Addr::from(hex(fields[1]).to_ne_bytes());
            let length = u8::try_from(hex(fields[7]).count_ones()).unwrap();
            ((address.into(), length), fields[0].to_owned())
        })
        .collect()
}

#[test]
fn the_engine_reads_this_host_without_a_privilege() {
    let mut engine = engine(LinuxReadOnlyAdapter::host());
    let report = engine.capabilities().unwrap();
    assert!(report.resources.iter().all(|r| r.access != Access::Write));
    assert_eq!(
        report.backend.kernel,
        fs::read_to_string("/proc/sys/kernel/osrelease")
            .unwrap()
            .trim()
    );
    // A plan is only valid for the report it was made with.
    assert_eq!(report.digest, engine.capabilities().unwrap().digest);
    if !has_net_admin() {
        let filter = report.resource("firewall.filter").unwrap();
        assert_eq!(filter.access, Access::None);
    }
    ask(&mut engine, "state.observe", json!({}))
        .into_result::<ObservedState>()
        .unwrap();
}

fn has_net_admin() -> bool {
    const CAP_NET_ADMIN: u32 = 12;
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|l| l.strip_prefix("CapEff:"));
    let effective = u64::from_str_radix(line.unwrap().trim(), 16).unwrap();
    effective >> CAP_NET_ADMIN & 1 == 1
}
