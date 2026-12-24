use anyhow::{Context, Result};
use ipnetwork::IpNetwork;
use std::net::Ipv4Addr;
use std::sync::Once;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

use super::DiscoveredDevice;

/// Maximum number of concurrent probes.
const PING_CONCURRENCY: usize = 64;

/// Destination port of the UDP probe (discard). The datagram does not have to
/// be answered: the kernel resolves the neighbour before it can send it.
const UDP_PROBE_PORT: u16 = 9;

/// How long a UDP probe keeps its concurrency slot. Matches `ping -W 1`, so
/// unresolved entries do not overflow the kernel neighbour table.
const UDP_PROBE_HOLD: Duration = Duration::from_secs(1);

/// The kernel neighbour table; world-readable, needs no capability.
const PROC_NET_ARP: &str = "/proc/net/arp";

/// How a sweep makes the kernel resolve its neighbours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SweepProbe {
    /// `ping` child processes.
    Ping,
    /// One UDP datagram per host from an ordinary socket.
    Udp,
}

impl SweepProbe {
    /// Use `ping_program` if it can open its ICMP socket, UDP otherwise.
    ///
    /// Whether ping works without `CAP_NET_RAW` depends on
    /// `net.ipv4.ping_group_range` and on how the binary is installed, so one
    /// loopback ping is a better test than the capability mask.
    async fn select(ping_program: &str) -> Self {
        let status = tokio::time::timeout(
            Duration::from_secs(3),
            tokio::process::Command::new(ping_program)
                .args(["-c", "1", "-W", "1", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .status(),
        )
        .await;

        match status {
            Ok(Ok(s)) if s.success() => Self::Ping,
            _ => {
                static LOGGED: Once = Once::new();
                LOGGED.call_once(|| {
                    warn!(
                        fallback = "udp",
                        "ping is not usable (not installed, or no CAP_NET_RAW and no ICMP \
                         datagram sockets); neighbour sweeps use unprivileged UDP probes"
                    );
                });
                Self::Udp
            }
        }
    }
}

/// Probe every host IP in a CIDR subnet with ICMP echo or, where `ping` is
/// not usable, with an unprivileged UDP datagram.
///
/// The purpose is **not** to confirm reachability — it is purely to populate
/// the kernel ARP table so that the subsequent `read_arp_table()` call
/// discovers all active devices on the subnet.
///
/// Each ping is launched as a child process (`ping -c 1 -W 1 <ip>`).
/// Per-host failures are intentionally ignored.
pub async fn ping_sweep(subnet: &str) {
    let network: IpNetwork = match subnet.parse() {
        Ok(n) => n,
        Err(e) => {
            warn!(subnet = %subnet, error = %e, "Failed to parse subnet CIDR for ping sweep");
            return;
        }
    };

    let v4net = match network {
        IpNetwork::V4(v4) => v4,
        IpNetwork::V6(_) => {
            debug!(subnet = %subnet, "Skipping ping sweep for IPv6 subnet");
            return;
        }
    };

    // Iterate host IPs without collecting into a Vec — avoids allocating
    // potentially tens of thousands of strings for large CIDRs (/16, etc.).
    //
    // RFC 3021: /31 subnets have no network/broadcast — both addresses are
    // valid hosts. /32 is a single-host route. For prefix >= 31, include all
    // addresses; otherwise exclude network (first) and broadcast (last).
    let prefix_len = v4net.prefix();
    let net_addr = v4net.network();
    let bcast_addr = v4net.broadcast();
    let host_iter = v4net.iter().filter(move |ip| {
        if prefix_len >= 31 {
            true
        } else {
            *ip != net_addr && *ip != bcast_addr
        }
    });

    // Count hosts for logging.
    let host_count = if prefix_len >= 31 {
        v4net.size()
    } else {
        v4net.size().saturating_sub(2)
    };

    let probe = SweepProbe::select("ping").await;

    info!(
        subnet = %subnet,
        host_count = host_count,
        probe = ?probe,
        "Starting ping sweep"
    );

    let mut join_set: JoinSet<()> = JoinSet::new();

    for ip in host_iter {
        // Limit concurrency: wait for one to finish before spawning another.
        if join_set.len() >= PING_CONCURRENCY {
            let _ = join_set.join_next().await;
        }

        if probe == SweepProbe::Udp {
            join_set.spawn(async move {
                match udp_probe(ip, UDP_PROBE_PORT).await {
                    Ok(()) => tokio::time::sleep(UDP_PROBE_HOLD).await,
                    Err(e) => debug!(ip = %ip, error = %e, "UDP probe failed"),
                }
            });
            continue;
        }

        let ip_str = ip.to_string();
        join_set.spawn(async move {
            match tokio::process::Command::new("ping")
                .args(["-c", "1", "-W", "1", &ip_str])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output()
                .await
            {
                Ok(_) => {} // exit code ignored intentionally — any response populates ARP
                Err(e) => debug!(ip = %ip_str, error = %e, "ping process failed to spawn"),
            }
        });
    }

    // Wait for all remaining pings to complete.
    while join_set.join_next().await.is_some() {}

    info!(subnet = %subnet, "Ping sweep complete");
}

/// Send one empty UDP datagram to `ip`, which makes the kernel resolve its MAC.
async fn udp_probe(ip: Ipv4Addr, port: u16) -> std::io::Result<()> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    socket.send_to(&[], (ip, port)).await?;
    Ok(())
}

/// Read the system neighbour table: `/proc/net/arp`, else the `arp` command.
///
/// Neither needs a capability. If both are unavailable this is an error, not
/// an empty table: an empty result would mark every known device offline.
pub async fn read_arp_table() -> Result<Vec<DiscoveredDevice>> {
    read_neighbours(PROC_NET_ARP, "arp").await
}

async fn read_neighbours(proc_path: &str, arp_program: &str) -> Result<Vec<DiscoveredDevice>> {
    match tokio::fs::read_to_string(proc_path).await {
        Ok(content) => Ok(parse_proc_net_arp(&content)),
        Err(e) => {
            debug!(path = proc_path, error = %e, "Neighbour table not readable, falling back to arp command");
            read_arp_command(arp_program).await
        }
    }
}

/// Parse the text of `/proc/net/arp`.
///
/// Format:
/// ```text
/// IP address       HW type     Flags       HW address            Mask     Device
/// 10.10.0.1        0x1         0x2         aa:bb:cc:dd:ee:ff     *        eth0
/// ```
fn parse_proc_net_arp(content: &str) -> Vec<DiscoveredDevice> {
    let mut devices = Vec::new();

    for line in content.lines().skip(1) {
        // skip header
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 4 {
            let ip = parts[0].to_string();
            let flags = parts[2];
            let mac = parts[3].to_string();

            // Skip incomplete entries (flags 0x0) and broadcast.
            if flags == "0x0" || mac == "00:00:00:00:00:00" {
                continue;
            }

            devices.push(DiscoveredDevice { ip, mac });
        }
    }

    devices
}

/// Fallback: parse output of `arp -a` command.
async fn read_arp_command(program: &str) -> Result<Vec<DiscoveredDevice>> {
    let output = tokio::process::Command::new(program)
        .arg("-a")
        .output()
        .await
        .context("no readable neighbour table and the arp command did not start")?;
    anyhow::ensure!(
        output.status.success(),
        "no readable neighbour table and the arp command failed ({})",
        output.status
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_arp_output(&stdout))
}

/// Parse the text output of `arp -a` into a list of discovered devices.
///
/// Expected format (common Linux/macOS):
/// ```text
/// ? (10.10.0.1) at bc:24:11:d6:6b:62 [ether] on eth0
/// ? (10.10.0.25) at <incomplete> on eth0
/// ```
/// Entries with `<incomplete>` MAC addresses are skipped.
pub(crate) fn parse_arp_output(output: &str) -> Vec<DiscoveredDevice> {
    let mut devices = Vec::new();

    for line in output.lines() {
        // Format varies by OS, common: hostname (IP) at MAC [ether] on iface
        if let (Some(ip_start), Some(ip_end)) = (line.find('('), line.find(')')) {
            let ip = line[ip_start + 1..ip_end].to_string();
            if let Some(at_pos) = line.find(" at ") {
                let rest = &line[at_pos + 4..];
                let mac_raw = rest.split_whitespace().next().unwrap_or("");
                if !mac_raw.is_empty() && mac_raw != "<incomplete>" {
                    let mac = normalize_mac(mac_raw);
                    devices.push(DiscoveredDevice { ip, mac });
                }
            }
        }
    }

    devices
}

/// Normalize a MAC address to lowercase colon-separated format.
///
/// Accepts colon-separated (`AA:BB:CC:DD:EE:FF`) or
/// hyphen-separated (`aa-bb-cc-dd-ee-ff`) input.
pub(crate) fn normalize_mac(mac: &str) -> String {
    mac.to_lowercase().replace('-', ":")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROC_FIXTURE: &str = "\
IP address       HW type     Flags       HW address            Mask     Device
192.0.2.1        0x1         0x2         bc:24:11:d6:6b:62     *        eth0
192.0.2.7        0x1         0x0         00:00:00:00:00:00     *        eth0
192.0.2.8        0x1         0x0         60:be:b4:28:ec:64     *        eth0
192.0.2.9        0x1         0x6         60:be:b4:28:ec:65     *        eth0
truncated line
";

    #[test]
    fn proc_net_arp_skips_header_and_unresolved_entries() {
        let devices = parse_proc_net_arp(PROC_FIXTURE);
        let ips: Vec<&str> = devices.iter().map(|d| d.ip.as_str()).collect();
        assert_eq!(ips, ["192.0.2.1", "192.0.2.9"]);
        assert_eq!(devices[0].mac, "bc:24:11:d6:6b:62");
        assert!(parse_proc_net_arp("").is_empty());
    }

    #[tokio::test]
    async fn neighbours_come_from_the_file_without_any_command() {
        let dir = tempfile::tempdir().unwrap();
        let table = dir.path().join("arp");
        std::fs::write(&table, PROC_FIXTURE).unwrap();
        let devices = read_neighbours(table.to_str().unwrap(), "/nonexistent/arp")
            .await
            .unwrap();
        assert_eq!(devices.len(), 2);
    }

    /// An empty list here would take every known device offline.
    #[tokio::test]
    async fn no_neighbour_source_is_an_error_not_an_empty_table() {
        for program in ["/nonexistent/arp", "false"] {
            assert!(read_neighbours("/nonexistent/table", program)
                .await
                .is_err());
        }
    }

    /// `false` stands for a ping that is refused its raw socket.
    #[tokio::test]
    async fn sweep_falls_back_to_udp_when_ping_is_unusable() {
        assert_eq!(
            SweepProbe::select("/nonexistent/ping").await,
            SweepProbe::Udp
        );
        assert_eq!(SweepProbe::select("false").await, SweepProbe::Udp);
        assert_eq!(SweepProbe::select("true").await, SweepProbe::Ping);
    }

    #[tokio::test]
    async fn udp_probe_sends_from_an_ordinary_socket() {
        let receiver = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = receiver.local_addr().unwrap().port();
        udp_probe(Ipv4Addr::LOCALHOST, port).await.unwrap();
        let mut buf = [0u8; 8];
        let (len, _) = tokio::time::timeout(Duration::from_secs(5), receiver.recv_from(&mut buf))
            .await
            .expect("probe did not arrive")
            .unwrap();
        assert_eq!(len, 0);
    }

    #[test]
    fn test_parse_arp_output_basic() {
        let sample = "? (10.10.0.1) at bc:24:11:d6:6b:62 [ether] on eth0\n\
                      ? (10.10.0.10) at 60:be:b4:28:ec:64 [ether] on eth0\n\
                      ? (10.10.0.25) at <incomplete> on eth0";

        let entries = parse_arp_output(sample);
        assert_eq!(entries.len(), 2, "Incomplete entries should be skipped");
        assert_eq!(entries[0].ip, "10.10.0.1");
        assert_eq!(entries[0].mac, "bc:24:11:d6:6b:62");
        assert_eq!(entries[1].ip, "10.10.0.10");
        assert_eq!(entries[1].mac, "60:be:b4:28:ec:64");
    }

    #[test]
    fn test_parse_arp_output_all_incomplete() {
        let sample = "? (10.10.0.1) at <incomplete> on eth0\n\
                      ? (10.10.0.2) at <incomplete> on eth0";

        let entries = parse_arp_output(sample);
        assert!(
            entries.is_empty(),
            "All incomplete entries should yield empty result"
        );
    }

    #[test]
    fn test_parse_arp_output_empty() {
        let entries = parse_arp_output("");
        assert!(entries.is_empty());
    }

    #[test]
    fn test_parse_arp_output_mac_normalized() {
        // parse_arp_output normalizes MACs via normalize_mac (lowercase, colons).
        let sample = "? (192.168.1.1) at BC:24:11:D6:6B:62 [ether] on eth0";
        let entries = parse_arp_output(sample);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].mac, "bc:24:11:d6:6b:62");
    }

    #[test]
    fn test_normalize_mac_uppercase_colons() {
        assert_eq!(normalize_mac("BC:24:11:D6:6B:62"), "bc:24:11:d6:6b:62");
    }

    #[test]
    fn test_normalize_mac_lowercase_colons() {
        assert_eq!(normalize_mac("bc:24:11:d6:6b:62"), "bc:24:11:d6:6b:62");
    }

    #[test]
    fn test_normalize_mac_hyphens() {
        assert_eq!(normalize_mac("bc-24-11-d6-6b-62"), "bc:24:11:d6:6b:62");
    }

    #[test]
    fn test_normalize_mac_uppercase_hyphens() {
        assert_eq!(normalize_mac("BC-24-11-D6-6B-62"), "bc:24:11:d6:6b:62");
    }
}
