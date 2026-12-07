//! Read-only live data the API server collects itself (unprivileged):
//! status, DHCP leases, ARP, DDNS, journal lines, diagnostics.
//!
//! Every file is read below `root` (`/` on the gateway), so tests can use
//! a scratch tree. Commands only run on the live root.

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cmd::{self, CommandResult};
use crate::model::DesiredState;
use crate::render;
use crate::store::StoreError;

fn live(root: &Path) -> bool {
    root == Path::new("/")
}

fn read(root: &Path, rel: &str) -> Option<String> {
    std::fs::read_to_string(root.join(rel)).ok()
}

// ---------------------------------------------------------------- ARP

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArpEntry {
    pub ip: String,
    pub mac: String,
    pub device: String,
    pub complete: bool,
}

/// `/proc/net/arp`.
pub fn parse_arp(text: &str) -> Vec<ArpEntry> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 6 {
                return None;
            }
            let flags = u32::from_str_radix(f[2].trim_start_matches("0x"), 16).unwrap_or(0);
            Some(ArpEntry {
                ip: f[0].to_string(),
                mac: f[3].to_ascii_lowercase(),
                device: f[5].to_string(),
                complete: flags & 0x2 != 0 && f[3] != "00:00:00:00:00:00",
            })
        })
        .collect()
}

pub fn arp(root: &Path) -> Vec<ArpEntry> {
    parse_arp(&read(root, "proc/net/arp").unwrap_or_default())
}

// ---------------------------------------------------------------- leases

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    pub ip: String,
    pub mac: String,
    pub hostname: Option<String>,
    pub client_id: Option<String>,
    pub expires: u64,
    pub online: bool,
    pub reserved: bool,
}

/// dnsmasq lease file: `expiry mac ip hostname client-id` (`*` = none).
pub fn parse_leases(
    text: &str,
    arp: &[ArpEntry],
    lan_nic: &str,
    reserved: &BTreeSet<String>,
) -> Vec<Lease> {
    let online: BTreeSet<(String, String)> = arp
        .iter()
        .filter(|a| a.complete && a.device == lan_nic)
        .map(|a| (a.ip.clone(), a.mac.clone()))
        .collect();
    let mut v: Vec<Lease> = text
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 4 || f[0] == "duid" {
                return None;
            }
            let opt = |s: Option<&&str>| s.filter(|x| **x != "*").map(|x| x.to_string());
            let mac = f[1].to_ascii_lowercase();
            Some(Lease {
                ip: f[2].to_string(),
                online: online.contains(&(f[2].to_string(), mac.clone())),
                reserved: reserved.contains(&mac),
                mac,
                hostname: opt(f.get(3)),
                client_id: opt(f.get(4)),
                expires: f[0].parse().unwrap_or(0),
            })
        })
        .collect();
    v.sort_by_key(|l| l.ip.parse::<Ipv4Addr>().map(u32::from).unwrap_or(u32::MAX));
    v
}

/// The current leases. A missing lease file means no leases yet; any other
/// read error is returned, so callers never mistake it for "no leases".
pub fn leases(root: &Path, state: Option<&DesiredState>) -> Result<Vec<Lease>, String> {
    let lan_nic = state
        .map(|s| s.interfaces().lan_nic)
        .unwrap_or_else(|| crate::model::DEFAULT_LAN_NIC.into());
    let reserved: BTreeSet<String> = state
        .and_then(|s| s.dhcp.as_ref())
        .map(|d| d.reservations.iter().map(|r| r.mac.clone()).collect())
        .unwrap_or_default();
    let path = root.join(render::DNSMASQ_LEASES.trim_start_matches('/'));
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", render::DNSMASQ_LEASES)),
    };
    Ok(parse_leases(&text, &arp(root), &lan_nic, &reserved))
}

// ---------------------------------------------------------------- status

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Wan {
    pub ifname: String,
    pub unit_state: String,
    pub link_up: bool,
    pub ipv4: Option<String>,
    pub peer: Option<String>,
    /// MTU of the PPP interface (`/sys/class/net/<if>/mtu`).
    pub mtu: Option<u64>,
    /// Epoch seconds the current PPP session came up; `None` while down.
    pub connected_since: Option<u64>,
    pub rx_bytes: Option<u64>,
    pub tx_bytes: Option<u64>,
    pub monitor: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Service {
    pub name: String,
    pub active_state: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct System {
    pub load: Vec<f64>,
    pub cpu_count: u64,
    pub cpu_percent: Option<f64>,
    pub mem_total_bytes: u64,
    pub mem_available_bytes: u64,
    pub disk_total_bytes: u64,
    pub disk_available_bytes: u64,
}

pub const STATUS_UNITS: &[&str] = &[
    "nftables.service",
    "ppp@wan.service",
    "unbound.service",
    "dnsmasq.service",
    "chrony.service",
    "systemd-resolved.service",
    "panoptikon-gw-wan-monitor.timer",
    "panoptikon-gw-ddns.timer",
    "panoptikon-gw-api.service",
    "panoptikon-gw-priv.socket",
];

/// `systemctl is-active` of each unit (one line per unit).
pub fn unit_states(root: &Path, units: &[&str]) -> Vec<Service> {
    let lines: Vec<String> = if live(root) {
        let mut a = cmd::argv(&["systemctl", "is-active", "--"]);
        a.extend(units.iter().map(|u| u.to_string()));
        cmd::run(&a, Duration::from_secs(10))
            .output
            .lines()
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    };
    units
        .iter()
        .enumerate()
        .map(|(i, u)| Service {
            name: u.to_string(),
            active_state: lines.get(i).cloned().unwrap_or_else(|| "unknown".into()),
        })
        .collect()
}

/// IPv4 address and peer of `ifname` (`ip -j -4 addr show dev IF`).
pub fn if_addr(root: &Path, ifname: &str) -> (Option<String>, Option<String>) {
    if !live(root) {
        return (None, None);
    }
    let r = cmd::run(
        &cmd::argv(&["ip", "-j", "-4", "addr", "show", "dev", ifname]),
        Duration::from_secs(5),
    );
    let v: Value = serde_json::from_str(&r.output).unwrap_or(Value::Null);
    let a = &v[0]["addr_info"][0];
    (
        a["local"].as_str().map(str::to_string),
        a["address"].as_str().map(str::to_string),
    )
}

fn cpu_sample(root: &Path) -> Option<(u64, u64)> {
    let stat = read(root, "proc/stat")?;
    let f: Vec<u64> = stat
        .lines()
        .next()?
        .split_whitespace()
        .skip(1)
        .filter_map(|x| x.parse().ok())
        .collect();
    let total: u64 = f.iter().sum();
    let idle = f.get(3).copied().unwrap_or(0) + f.get(4).copied().unwrap_or(0);
    Some((total, idle))
}

fn meminfo(text: &str, key: &str) -> u64 {
    text.lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
        .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
        .unwrap_or(0)
        * 1024
}

#[cfg(unix)]
fn disk(root: &Path) -> (u64, u64) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(root.as_os_str().as_bytes()) else {
        return (0, 0);
    };
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid NUL-terminated path and `st` a writable statvfs.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return (0, 0);
    }
    let bs = st.f_frsize as u64;
    (st.f_blocks as u64 * bs, st.f_bavail as u64 * bs)
}

#[cfg(not(unix))]
fn disk(_root: &Path) -> (u64, u64) {
    (0, 0)
}

pub fn system(root: &Path) -> System {
    let a = cpu_sample(root);
    std::thread::sleep(Duration::from_millis(200));
    let b = cpu_sample(root);
    let cpu_percent = match (a, b) {
        (Some((t1, i1)), Some((t2, i2))) if t2 > t1 => {
            let busy = (t2 - t1).saturating_sub(i2.saturating_sub(i1));
            Some(((busy as f64 / (t2 - t1) as f64) * 1000.0).round() / 10.0)
        }
        _ => None,
    };
    let load = read(root, "proc/loadavg")
        .map(|l| {
            l.split_whitespace()
                .take(3)
                .filter_map(|x| x.parse().ok())
                .collect()
        })
        .unwrap_or_default();
    let mem = read(root, "proc/meminfo").unwrap_or_default();
    let cpu_count = read(root, "proc/cpuinfo")
        .map(|c| c.lines().filter(|l| l.starts_with("processor")).count() as u64)
        .unwrap_or(0);
    let (disk_total_bytes, disk_available_bytes) = disk(root);
    System {
        load,
        cpu_count,
        cpu_percent,
        mem_total_bytes: meminfo(&mem, "MemTotal"),
        mem_available_bytes: meminfo(&mem, "MemAvailable"),
        disk_total_bytes,
        disk_available_bytes,
    }
}

pub fn wan(root: &Path, state: Option<&DesiredState>) -> Wan {
    let ifname = state
        .map(|s| s.wan.ppp_ifname.clone())
        .unwrap_or_else(|| crate::model::PPP_IFNAME.into());
    let net = format!("sys/class/net/{ifname}");
    let exists = root.join(&net).exists();
    let oper = read(root, &format!("{net}/operstate")).unwrap_or_default();
    let stat =
        |n: &str| read(root, &format!("{net}/statistics/{n}")).and_then(|s| s.trim().parse().ok());
    let (ipv4, peer) = if exists {
        if_addr(root, &ifname)
    } else {
        (None, None)
    };
    let unit_state = unit_states(root, &["ppp@wan.service"])
        .pop()
        .map(|s| s.active_state)
        .unwrap_or_default();
    // PPP links report operstate "unknown" while up.
    let link_up = exists && oper.trim() != "down";
    let connected_since = if link_up {
        read(root, render::WAN_UP_STAMP.trim_start_matches('/'))
            .and_then(|s| s.trim().parse().ok())
            .or_else(|| unit_active_since(root, "ppp@wan.service"))
    } else {
        None
    };
    Wan {
        link_up,
        mtu: read(root, &format!("{net}/mtu")).and_then(|s| s.trim().parse().ok()),
        connected_since,
        unit_state,
        ipv4,
        peer,
        rx_bytes: stat("rx_bytes"),
        tx_bytes: stat("tx_bytes"),
        monitor: read(root, render::WAN_MONITOR_STATE.trim_start_matches('/'))
            .and_then(|t| serde_json::from_str(&t).ok()),
        ifname,
    }
}

/// `ActiveEnterTimestamp` of a unit in epoch seconds (live root only):
/// the fallback for a session that came up before the ip-up hook existed.
fn unit_active_since(root: &Path, unit: &str) -> Option<u64> {
    if !live(root) {
        return None;
    }
    let r = cmd::run(
        &cmd::argv(&[
            "systemctl",
            "show",
            "--timestamp=unix",
            "-p",
            "ActiveEnterTimestamp",
            "--value",
            "--",
            unit,
        ]),
        Duration::from_secs(5),
    );
    parse_unix_timestamp(&r.output)
}

/// `@1733300000` (systemctl `--timestamp=unix`) -> 1733300000.
pub fn parse_unix_timestamp(s: &str) -> Option<u64> {
    s.trim().strip_prefix('@')?.parse().ok().filter(|n| *n > 0)
}

pub fn hostname(root: &Path) -> String {
    read(root, "etc/hostname")
        .and_then(|s| parse_hostname(&s))
        .or_else(|| read(root, "proc/sys/kernel/hostname").and_then(|s| parse_hostname(&s)))
        .unwrap_or_default()
}

/// First non-empty line that is not a `#` comment, as `hostname -F` reads
/// `/etc/hostname` (the rendered file starts with a generator header).
pub fn parse_hostname(s: &str) -> Option<String> {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
}

pub fn uptime(root: &Path) -> u64 {
    read(root, "proc/uptime")
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .map(|f| f as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------- DDNS

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DdnsRecord {
    pub name: String,
    pub provider: String,
    pub proxied: bool,
    pub ttl: u32,
    pub resolved: Option<String>,
    pub in_sync: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UnitRun {
    pub unit: String,
    pub active_state: Option<String>,
    pub result: Option<String>,
    pub exit_status: Option<i64>,
    pub last_start: Option<String>,
    pub last_exit: Option<String>,
}

pub fn parse_show(unit: &str, text: &str) -> UnitRun {
    let kv: BTreeMap<&str, &str> = text
        .lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(_, v)| !v.is_empty())
        .collect();
    let s = |k: &str| kv.get(k).map(|v| v.to_string());
    UnitRun {
        unit: unit.into(),
        active_state: s("ActiveState"),
        result: s("Result"),
        exit_status: kv.get("ExecMainStatus").and_then(|v| v.parse().ok()),
        last_start: s("ExecMainStartTimestamp"),
        last_exit: s("ExecMainExitTimestamp"),
    }
}

pub fn unit_run(root: &Path, unit: &str) -> UnitRun {
    if !live(root) {
        return UnitRun {
            unit: unit.into(),
            ..Default::default()
        };
    }
    let r = cmd::run(
        &cmd::argv(&[
            "systemctl",
            "show",
            "-p",
            "ActiveState,Result,ExecMainStatus,ExecMainStartTimestamp,ExecMainExitTimestamp",
            "--",
            unit,
        ]),
        Duration::from_secs(5),
    );
    parse_show(unit, &r.output)
}

pub fn ddns(root: &Path, state: Option<&DesiredState>) -> Value {
    let wan = wan(root, state);
    let records: Vec<DdnsRecord> = state
        .map(|s| s.ddns.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|d| {
            let name = d.record_name();
            let resolved = if live(root) && !d.proxied {
                crate::dnsq::query(
                    Ipv4Addr::new(1, 1, 1, 1),
                    &name,
                    "A",
                    Duration::from_secs(3),
                )
                .ok()
                .and_then(|a| a.answers.into_iter().find(|r| r.rtype == "A"))
                .map(|r| r.data)
            } else {
                None
            };
            let in_sync = match (&resolved, &wan.ipv4) {
                (Some(r), Some(w)) => Some(r == w),
                _ => None,
            };
            DdnsRecord {
                name,
                provider: d.provider.clone(),
                proxied: d.proxied,
                ttl: d.ttl,
                resolved,
                in_sync,
            }
        })
        .collect();
    let runs = vec![
        unit_run(root, "panoptikon-gw-ddns.service"),
        unit_run(root, "panoptikon-gw-ddns-force.service"),
    ];
    serde_json::json!({ "wan_ipv4": wan.ipv4, "records": records, "runs": runs })
}

// ---------------------------------------------------------------- logs

pub const LOG_UNITS: &[&str] = &[
    "ppp@wan",
    "dnsmasq",
    "unbound",
    "nftables",
    "chrony",
    "systemd-resolved",
    "panoptikon-gw-api",
    "panoptikon-gw-wan-monitor",
    "panoptikon-gw-ddns",
    "panoptikon-gw-ddns-force",
    "panoptikon-gw-apply",
    "firewall",
];

/// `since`: `<n>(s|m|min|h|d)` relative, or `@<epoch>`. Returns the
/// journalctl `--since` argument.
pub fn since_arg(s: &str) -> Option<String> {
    if let Some(e) = s.strip_prefix('@') {
        return (!e.is_empty() && e.len() <= 12 && e.chars().all(|c| c.is_ascii_digit()))
            .then(|| format!("@{e}"));
    }
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    let unit = &s[digits.len()..];
    if digits.is_empty() || digits.len() > 6 || !["s", "m", "min", "h", "d"].contains(&unit) {
        return None;
    }
    let unit = if unit == "m" { "min" } else { unit };
    Some(format!("-{digits}{unit}"))
}

/// journalctl argv for a validated request.
pub fn journal_argv(
    unit: &str,
    since: Option<&str>,
    lines: u32,
) -> Result<Vec<String>, StoreError> {
    if !LOG_UNITS.contains(&unit) {
        return Err(StoreError::bad_request(format!(
            "unit {unit:?} is not allowed (allowed: {})",
            LOG_UNITS.join(", ")
        )));
    }
    if !(1..=2000).contains(&lines) {
        return Err(StoreError::bad_request("lines must be 1..2000"));
    }
    let mut a = cmd::argv(&["journalctl", "--no-pager", "-o", "json", "-n"]);
    a.push(lines.to_string());
    match unit {
        "firewall" => {
            a.extend(cmd::argv(&["-k", "-g"]));
            a.push(render::LOG_DROP_PREFIX.trim().to_string());
        }
        "panoptikon-gw-apply" => a.extend(cmd::argv(&["-u", "panoptikon-gw-apply-*"])),
        u => {
            a.push("-u".into());
            a.push(format!("{u}.service"));
        }
    }
    if let Some(s) = since {
        let arg = since_arg(s).ok_or_else(|| {
            StoreError::bad_request("since must be <n>s|m|min|h|d or @<epoch seconds>")
        })?;
        a.push(format!("--since={arg}"));
    }
    Ok(a)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogLine {
    pub time_us: u64,
    pub unit: Option<String>,
    pub priority: Option<u8>,
    pub message: String,
}

pub fn parse_journal(text: &str) -> Vec<LogLine> {
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .map(|v| {
            let s = |k: &str| v[k].as_str().map(str::to_string);
            let message = match &v["MESSAGE"] {
                Value::String(s) => s.clone(),
                // Non-UTF-8 messages come as byte arrays.
                Value::Array(b) => String::from_utf8_lossy(
                    &b.iter()
                        .filter_map(|x| x.as_u64().map(|n| n as u8))
                        .collect::<Vec<_>>(),
                )
                .to_string(),
                _ => String::new(),
            };
            LogLine {
                time_us: s("__REALTIME_TIMESTAMP")
                    .and_then(|t| t.parse().ok())
                    .unwrap_or(0),
                unit: s("_SYSTEMD_UNIT").or_else(|| s("SYSLOG_IDENTIFIER")),
                priority: s("PRIORITY").and_then(|p| p.parse().ok()),
                message,
            }
        })
        .collect()
}

// ---------------------------------------------------------------- diagnostics

/// IPv4 address or DNS name, never starting with `-`.
pub fn valid_host(h: &str) -> bool {
    h.parse::<Ipv4Addr>().is_ok() || (!h.starts_with('-') && crate::dnsq::valid_name(h))
}

pub fn ping_argv(host: &str, count: u32) -> Result<Vec<String>, StoreError> {
    if !valid_host(host) {
        return Err(StoreError::bad_request(
            "host must be an IPv4 address or DNS name",
        ));
    }
    if !(1..=10).contains(&count) {
        return Err(StoreError::bad_request("count must be 1..10"));
    }
    let mut a = cmd::argv(&["ping", "-n", "-c"]);
    a.push(count.to_string());
    a.extend(cmd::argv(&["-W", "2", "--"]));
    a.push(host.into());
    Ok(a)
}

pub fn traceroute_argv(host: &str, max_hops: u32) -> Result<Vec<String>, StoreError> {
    if !valid_host(host) {
        return Err(StoreError::bad_request(
            "host must be an IPv4 address or DNS name",
        ));
    }
    if !(1..=30).contains(&max_hops) {
        return Err(StoreError::bad_request("max_hops must be 1..30"));
    }
    let mut a = cmd::argv(&["traceroute", "-n", "-q", "1", "-w", "2", "-m"]);
    a.push(max_hops.to_string());
    a.push("--".into());
    a.push(host.into());
    Ok(a)
}

pub fn run_diag(argv: Vec<String>, timeout: Duration) -> CommandResult {
    cmd::run(&argv, timeout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostname_skips_generator_header_and_blank_lines() {
        assert_eq!(
            parse_hostname("# generated by panoptikon-gw, do not edit\ngw-lab\n").as_deref(),
            Some("gw-lab")
        );
        assert_eq!(
            parse_hostname("\n  # c\n\n  edge-1  \n").as_deref(),
            Some("edge-1")
        );
        assert_eq!(parse_hostname("plain\n").as_deref(), Some("plain"));
        assert_eq!(parse_hostname("# only a comment\n\n"), None);
    }

    #[test]
    fn hostname_reads_rendered_file_without_header() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("etc")).unwrap();
        std::fs::write(
            dir.path().join("etc/hostname"),
            "# generated by panoptikon-gw, do not edit\ngw-lab\n",
        )
        .unwrap();
        assert_eq!(hostname(dir.path()), "gw-lab");
    }

    const ARP: &str =
        "IP address       HW type     Flags       HW address            Mask     Device\n\
10.99.0.20       0x1         0x2         aa:bb:cc:00:00:20     *        ens19\n\
10.99.0.21       0x1         0x0         00:00:00:00:00:00     *        ens19\n";

    #[test]
    fn arp_and_leases() {
        let a = parse_arp(ARP);
        assert_eq!(a.len(), 2);
        assert!(a[0].complete && !a[1].complete);
        let leases = "1733300000 AA:BB:CC:00:00:20 10.99.0.20 laptop 01:aa:bb:cc:00:00:20\n\
0 aa:bb:cc:00:00:21 10.99.0.21 * *\n\
duid 00:01:00:01\n";
        let reserved: BTreeSet<String> = ["aa:bb:cc:00:00:21".to_string()].into();
        let l = parse_leases(leases, &a, "ens19", &reserved);
        assert_eq!(l.len(), 2);
        assert!(l[0].online && !l[0].reserved);
        assert_eq!(l[0].hostname.as_deref(), Some("laptop"));
        assert!(!l[1].online && l[1].reserved);
        assert_eq!(l[1].hostname, None);
    }

    #[test]
    fn unreadable_lease_file_is_an_error_and_missing_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(leases(tmp.path(), None).unwrap(), Vec::new());
        let path = tmp
            .path()
            .join(render::DNSMASQ_LEASES.trim_start_matches('/'));
        std::fs::create_dir_all(&path).unwrap(); // a directory cannot be read as the file
        let e = leases(tmp.path(), None).unwrap_err();
        assert!(e.contains("dnsmasq.leases"), "{e}");
    }

    #[test]
    fn journal_arguments_are_strict() {
        assert!(journal_argv("sshd", None, 10).is_err());
        assert!(journal_argv("unbound", Some("1h; rm"), 10).is_err());
        assert!(journal_argv("unbound", None, 0).is_err());
        let a = journal_argv("unbound", Some("2h"), 50).unwrap();
        assert!(a.contains(&"unbound.service".to_string()));
        assert!(a.contains(&"--since=-2h".to_string()));
        let f = journal_argv("firewall", Some("@1733300000"), 10).unwrap();
        assert!(f.contains(&"-k".to_string()) && f.contains(&"pgw-drop".to_string()));
        assert_eq!(since_arg("30m").as_deref(), Some("-30min"));
        assert_eq!(since_arg("-1h"), None);
    }

    #[test]
    fn diag_arguments_are_strict() {
        assert!(ping_argv("-f", 4).is_err());
        assert!(ping_argv("192.0.2.1; id", 4).is_err());
        assert!(ping_argv("192.0.2.1", 11).is_err());
        let a = ping_argv("example.test", 3).unwrap();
        assert_eq!(a.last().unwrap(), "example.test");
        assert!(a.contains(&"--".to_string()));
        assert!(traceroute_argv("$(id)", 5).is_err());
        assert!(traceroute_argv("192.0.2.1", 31).is_err());
    }

    #[test]
    fn journal_json_lines() {
        let t = r#"{"__REALTIME_TIMESTAMP":"1733300000000000","_SYSTEMD_UNIT":"unbound.service","PRIORITY":"6","MESSAGE":"started"}
{"__REALTIME_TIMESTAMP":"1733300000000001","SYSLOG_IDENTIFIER":"kernel","MESSAGE":[112,103,119]}"#;
        let l = parse_journal(t);
        assert_eq!(l[0].message, "started");
        assert_eq!(l[0].priority, Some(6));
        assert_eq!(l[1].message, "pgw");
        assert_eq!(l[1].unit.as_deref(), Some("kernel"));
    }

    #[test]
    fn unix_timestamps() {
        assert_eq!(parse_unix_timestamp("@1733300000\n"), Some(1733300000));
        assert_eq!(parse_unix_timestamp(""), None);
        assert_eq!(parse_unix_timestamp("n/a"), None);
        assert_eq!(parse_unix_timestamp("@0"), None);
    }

    #[test]
    fn systemctl_show() {
        let r = parse_show(
            "x.service",
            "ActiveState=inactive\nResult=success\nExecMainStatus=0\nExecMainStartTimestamp=Thu 2026-12-03 10:00:00 UTC\nExecMainExitTimestamp=\n",
        );
        assert_eq!(r.result.as_deref(), Some("success"));
        assert_eq!(r.exit_status, Some(0));
        assert_eq!(r.last_exit, None);
    }
}
