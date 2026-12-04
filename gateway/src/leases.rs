//! pfSense REST API `status/dhcp_server/leases` dump -> dnsmasq lease file,
//! so active dynamic clients keep their addresses across the cutover.
//!
//! dnsmasq lease line: `<expiry epoch> <mac> <ip> <hostname|*> <client-id|*>`.

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::Path;

use serde_json::Value;

use crate::api_check::{load_data, s};
use crate::check::{is_dns_label, normalize_mac, Issues};
use crate::model::DesiredState;

#[derive(Debug, Default)]
pub struct LeaseReport {
    pub converted: usize,
    pub skipped_static: usize,
    pub skipped_expired: usize,
    pub skipped_reserved: usize,
    /// Active dynamic leases of MACs that now have a reservation elsewhere.
    pub moved_to_reservation: usize,
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parse a lease end time. Accepts an epoch number, `YYYY/MM/DD HH:MM:SS`
/// and `YYYY-MM-DD[T ]HH:MM:SS[Z]`; text forms are taken as UTC (dhcpd
/// writes lease times in UTC). `Ok(None)` = no end (static/infinite).
pub fn parse_end(v: &Value) -> Result<Option<i64>, String> {
    if let Some(n) = v.as_i64() {
        return Ok(Some(n));
    }
    let Some(t) = v.as_str().map(str::trim) else {
        return Ok(None);
    };
    if t.is_empty() || t.eq_ignore_ascii_case("n/a") || t.eq_ignore_ascii_case("never") {
        return Ok(None);
    }
    if let Ok(n) = t.parse::<i64>() {
        return Ok(Some(n));
    }
    let t = t.trim_end_matches('Z').trim_end_matches(" UTC");
    let (date, time) = t
        .split_once(['T', ' '])
        .ok_or_else(|| format!("unrecognized time {t:?}"))?;
    let dp: Vec<&str> = date.split(['/', '-']).collect();
    let tp: Vec<&str> = time.split(':').collect();
    if dp.len() != 3 || tp.len() != 3 {
        return Err(format!("unrecognized time {t:?}"));
    }
    let num = |x: &str| {
        x.parse::<i64>()
            .map_err(|_| format!("unrecognized time {t:?}"))
    };
    let (y, mo, d) = (num(dp[0])?, num(dp[1])?, num(dp[2])?);
    let (h, mi, se) = (num(tp[0])?, num(tp[1])?, num(tp[2])?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return Err(format!("time out of range {t:?}"));
    }
    Ok(Some(
        days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se,
    ))
}

/// Convert leases. `now` is the epoch used to drop expired leases.
pub fn convert(
    api_leases: &Path,
    state: &DesiredState,
    now: i64,
) -> Result<(String, LeaseReport, Issues), Issues> {
    let mut issues = Issues::default();
    let Some(dhcp) = &state.dhcp else {
        issues.error("desired state has no DHCP scope");
        return Err(issues);
    };
    let data = match load_data(api_leases) {
        Ok(d) => d,
        Err(e) => {
            issues.error(e);
            return Err(issues);
        }
    };
    let reserved: BTreeMap<&str, Ipv4Addr> = dhcp
        .reservations
        .iter()
        .map(|r| (r.mac.as_str(), r.ip))
        .collect();
    let mut report = LeaseReport::default();
    let mut by_ip: BTreeMap<u32, String> = BTreeMap::new();
    let mut macs: BTreeMap<String, Ipv4Addr> = BTreeMap::new();

    // Every lease is checked so the report lists all problems at once; any
    // error (unlike the counted skips) fails the whole conversion below.
    for (idx, l) in data.iter().enumerate() {
        let raw_ip = s(l, "ip");
        let who = format!("lease[{idx}] ({raw_ip})");
        let iface = s(l, "if");
        if !iface.is_empty() && iface != "lan" {
            issues.warn(format!("{who}: interface {iface:?} is not LAN; skipped"));
            continue;
        }
        let status = s(l, "active_status").to_ascii_lowercase();
        let kind = s(l, "type").to_ascii_lowercase();
        let mac = match normalize_mac(&s(l, "mac")) {
            Some(m) => m,
            None => {
                issues.error(format!("{who}: MAC {:?} is not valid", s(l, "mac")));
                continue;
            }
        };
        if status == "static" || kind == "static" {
            report.skipped_static += 1;
            continue;
        }
        if let Some(res_ip) = reserved.get(mac.as_str()) {
            // A new reservation for a MAC that still holds a dynamic lease:
            // dnsmasq gives it the reserved address on its next request,
            // while the old address may stay in use until then.
            if raw_ip.parse::<Ipv4Addr>().ok() != Some(*res_ip)
                && !matches!(
                    status.as_str(),
                    "expired" | "free" | "backup" | "abandoned" | "released"
                )
            {
                issues.warn(format!(
                    "{who}: MAC {mac} now has a reservation at {res_ip}; its active lease is not migrated, and the old address may stay in use until the client renews (cutover: reconnect it)"
                ));
                report.moved_to_reservation += 1;
            } else {
                report.skipped_static += 1;
            }
            continue;
        }
        if matches!(
            status.as_str(),
            "expired" | "free" | "backup" | "abandoned" | "released"
        ) {
            report.skipped_expired += 1;
            continue;
        }
        let end = match parse_end(l.get("ends").unwrap_or(&Value::Null)) {
            Ok(Some(e)) => e,
            Ok(None) => {
                issues.error(format!(
                    "{who}: dynamic lease without an end time (status {status:?})"
                ));
                continue;
            }
            Err(e) => {
                issues.error(format!("{who}: {e}"));
                continue;
            }
        };
        if end <= now {
            report.skipped_expired += 1;
            continue;
        }
        let ip: Ipv4Addr = match raw_ip.parse() {
            Ok(ip) => ip,
            Err(_) => {
                issues.error(format!("{who}: not an IPv4 address"));
                continue;
            }
        };
        if !dhcp.in_range(ip) {
            issues.error(format!(
                "{who}: outside the dynamic range {}..{}",
                dhcp.range_start, dhcp.range_end
            ));
            continue;
        }
        if reserved.values().any(|r| *r == ip) {
            // The address now belongs to a reservation of another MAC: that
            // client must get a new address, so its old lease is dropped.
            issues.warn(format!(
                "{who}: IP is now reserved for another MAC; skipped"
            ));
            report.skipped_reserved += 1;
            continue;
        }
        if let Some(prev) = macs.insert(mac.clone(), ip) {
            issues.error(format!("{who}: MAC {mac} also holds {prev}"));
            continue;
        }
        let host = s(l, "hostname").to_ascii_lowercase();
        let host = if is_dns_label(&host) {
            host
        } else {
            "*".into()
        };
        if by_ip.contains_key(&u32::from(ip)) {
            issues.error(format!("{who}: two active leases for the same IP"));
            continue;
        }
        by_ip.insert(u32::from(ip), format!("{end} {mac} {ip} {host} *\n"));
        report.converted += 1;
    }
    if issues.has_errors() {
        return Err(issues);
    }
    Ok((by_ip.into_values().collect(), report, issues))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn time_formats() {
        assert_eq!(parse_end(&json!("1970/01/01 00:00:00")), Ok(Some(0)));
        assert_eq!(
            parse_end(&json!("2026/12/03 12:00:00")),
            Ok(Some(1_796_299_200))
        );
        assert_eq!(
            parse_end(&json!("2026-12-03T12:00:00Z")),
            Ok(Some(1_796_299_200))
        );
        assert_eq!(parse_end(&json!(1_796_299_200i64)), Ok(Some(1_796_299_200)));
        assert_eq!(parse_end(&json!("1796299200")), Ok(Some(1_796_299_200)));
        assert_eq!(parse_end(&json!("n/a")), Ok(None));
        assert_eq!(parse_end(&json!("")), Ok(None));
        assert!(parse_end(&json!("yesterday")).is_err());
        assert!(parse_end(&json!("2026/13/01 00:00:00")).is_err());
    }
}
