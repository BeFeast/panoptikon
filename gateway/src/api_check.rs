//! Optional cross-check of the imported state against pfSense REST API v2
//! JSON dumps. config.xml stays the only source; the dumps only prove that
//! the snapshot is consistent (same port forwards, host overrides, static
//! mappings). Dump files are named after the endpoint path, e.g.
//! `/api/v2/firewall/nat/port_forwards` -> `firewall_nat_port_forwards.json`.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::Value;

use crate::check::{normalize_mac, Issues};
use crate::model::{fqdn, DesiredState};

pub const PORT_FORWARDS: &str = "firewall_nat_port_forwards.json";
pub const HOST_OVERRIDES: &str = "services_dns_resolver_host_overrides.json";
pub const DHCP_SERVERS: &str = "services_dhcp_servers.json";
pub const DNS_RESOLVER_SETTINGS: &str = "services_dns_resolver_settings.json";
pub const OUTBOUND_MODE: &str = "firewall_nat_outbound_mode.json";
/// Input of `import-leases`; recognized here so it is not reported as unused.
pub const LEASES: &str = "status_dhcp_server_leases.json";

/// Read the `data` object of a single-object endpoint (settings, modes).
pub fn load_object(path: &Path) -> Result<Value, String> {
    let raw = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let v: Value =
        serde_json::from_slice(&raw).map_err(|e| format!("{}: not JSON: {e}", path.display()))?;
    match v.get("data") {
        Some(o @ Value::Object(_)) => Ok(o.clone()),
        _ => Err(format!("{}: no \"data\" object", path.display())),
    }
}

/// Read `{"data": [...]}` (REST API envelope) or a bare array.
pub fn load_data(path: &Path) -> Result<Vec<Value>, String> {
    let raw = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let v: Value =
        serde_json::from_slice(&raw).map_err(|e| format!("{}: not JSON: {e}", path.display()))?;
    let arr = match v {
        Value::Array(a) => a,
        Value::Object(mut o) => match o.remove("data") {
            Some(Value::Array(a)) => a,
            _ => return Err(format!("{}: no \"data\" array", path.display())),
        },
        _ => return Err(format!("{}: unexpected JSON shape", path.display())),
    };
    Ok(arr)
}

/// String form of a scalar JSON value ("" for null/missing).
pub fn s(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(x)) => x.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn truthy(v: &Value, key: &str) -> bool {
    match v.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(x)) => !x.is_empty() && x != "false" && x != "0",
        Some(Value::Number(n)) => n.as_i64() != Some(0),
        _ => false,
    }
}

fn compare(
    what: &str,
    from_xml: BTreeSet<String>,
    from_api: BTreeSet<String>,
    issues: &mut Issues,
) {
    for x in from_xml.difference(&from_api) {
        issues.error(format!(
            "API cross-check ({what}): {x} is in config.xml but not in the API dump"
        ));
    }
    for x in from_api.difference(&from_xml) {
        issues.error(format!(
            "API cross-check ({what}): {x} is in the API dump but not in config.xml"
        ));
    }
}

/// Returns the list of dump files that were checked, plus findings.
pub fn cross_check(state: &DesiredState, dir: &Path) -> (Vec<String>, Issues) {
    let mut issues = Issues::default();
    let mut checked = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            issues.error(format!("--api-dir {}: {e}", dir.display()));
            return (checked, issues);
        }
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let mut unused = Vec::new();
    for name in names {
        let path = dir.join(&name);
        if name == DNS_RESOLVER_SETTINGS || name == OUTBOUND_MODE {
            match load_object(&path) {
                Ok(obj) => {
                    if name == DNS_RESOLVER_SETTINGS {
                        check_resolver_settings(state, &obj, &mut issues);
                    } else {
                        let mode = s(&obj, "mode");
                        if mode != state.nat.outbound_mode {
                            issues.error(format!(
                                "API cross-check (outbound NAT mode): API says {mode:?}, config.xml {:?}",
                                state.nat.outbound_mode
                            ));
                        }
                    }
                    checked.push(name);
                }
                Err(e) => issues.error(format!("API cross-check: {e}")),
            }
            continue;
        }
        let data = match name.as_str() {
            PORT_FORWARDS | HOST_OVERRIDES | DHCP_SERVERS => match load_data(&path) {
                Ok(d) => d,
                Err(e) => {
                    issues.error(format!("API cross-check: {e}"));
                    continue;
                }
            },
            LEASES => continue,
            _ => {
                unused.push(name);
                continue;
            }
        };
        match name.as_str() {
            PORT_FORWARDS => {
                let xml = state
                    .nat
                    .port_forwards
                    .iter()
                    .map(|p| {
                        format!(
                            "{} {} -> {}:{}",
                            p.protocol.as_str(),
                            p.external_port,
                            p.target,
                            p.target_port
                        )
                    })
                    .collect();
                let api = data
                    .iter()
                    .filter(|r| !truthy(r, "disabled"))
                    .map(|r| {
                        format!(
                            "{} {} -> {}:{}",
                            s(r, "protocol"),
                            s(r, "destination_port"),
                            s(r, "target"),
                            s(r, "local_port")
                        )
                    })
                    .collect();
                compare("port forwards", xml, api, &mut issues);
            }
            HOST_OVERRIDES => {
                let xml = state
                    .dns
                    .host_overrides
                    .iter()
                    .map(|h| {
                        let mut ips: Vec<String> = h.ips.iter().map(|i| i.to_string()).collect();
                        ips.sort();
                        format!("{} = {}", h.fqdn(), ips.join(","))
                    })
                    .collect();
                let api = data
                    .iter()
                    .map(|r| {
                        let mut ips: Vec<String> = match r.get("ip") {
                            Some(Value::Array(a)) => a
                                .iter()
                                .filter_map(|x| x.as_str().map(|v| v.trim().to_string()))
                                .collect(),
                            _ => s(r, "ip")
                                .split(',')
                                .map(|x| x.trim().to_string())
                                .collect(),
                        };
                        ips.retain(|x| !x.is_empty());
                        ips.sort();
                        format!(
                            "{} = {}",
                            fqdn(
                                &s(r, "host").to_ascii_lowercase(),
                                &s(r, "domain").to_ascii_lowercase()
                            ),
                            ips.join(",")
                        )
                    })
                    .collect();
                compare("host overrides", xml, api, &mut issues);
            }
            DHCP_SERVERS => {
                let xml = state
                    .dhcp
                    .iter()
                    .flat_map(|d| d.reservations.iter())
                    .map(|r| format!("{} = {}", r.mac, r.ip))
                    .collect();
                let mut api = BTreeSet::new();
                for srv in &data {
                    let iface = match s(srv, "interface") {
                        i if !i.is_empty() => i,
                        _ => s(srv, "id"),
                    };
                    if iface != "lan" {
                        continue;
                    }
                    if let Some(Value::Array(maps)) = srv.get("staticmap") {
                        for m in maps {
                            let mac = normalize_mac(&s(m, "mac")).unwrap_or_else(|| s(m, "mac"));
                            api.insert(format!("{} = {}", mac, s(m, "ipaddr")));
                        }
                    }
                }
                compare("DHCP static mappings", xml, api, &mut issues);
            }
            _ => unreachable!(),
        }
        checked.push(name);
    }
    if !unused.is_empty() {
        issues.warn(format!(
            "API cross-check: {} dump file(s) not compared (only {PORT_FORWARDS}, {HOST_OVERRIDES}, {DHCP_SERVERS}, {DNS_RESOLVER_SETTINGS}, {OUTBOUND_MODE} are): {}",
            unused.len(),
            unused.join(", ")
        ));
    }
    (checked, issues)
}

/// The resolver settings endpoint returns custom options as decoded text
/// (base64 is accepted too) plus the boolean flags.
fn check_resolver_settings(state: &DesiredState, obj: &Value, issues: &mut Issues) {
    use base64::Engine;
    let xml = state
        .dns
        .custom_options
        .as_ref()
        .map(|c| c.verbatim.as_str())
        .unwrap_or("");
    let api = obj
        .get("custom_options")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(
            api.chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>(),
        )
        .ok()
        .and_then(|b| String::from_utf8(b).ok());
    if api != xml && decoded.as_deref() != Some(xml) {
        issues.error(format!(
            "API cross-check (resolver custom_options): API text ({} bytes) differs from config.xml ({} bytes)",
            api.len(),
            xml.len()
        ));
    }
    let d = &state.dns;
    for (key, val) in [
        ("dnssec", d.dnssec),
        ("forwarding", d.forwarding),
        ("regdhcp", d.register_dhcp),
        ("regdhcpstatic", d.register_dhcp_static),
    ] {
        if let Some(Value::Bool(b)) = obj.get(key) {
            if *b != val {
                issues.error(format!(
                    "API cross-check (resolver settings): {key} is {b} in the API, {val} in config.xml"
                ));
            }
        }
    }
    let zt = s(obj, "system_domain_local_zone_type");
    if !zt.is_empty() && zt != d.system_domain_local_zone_type {
        issues.error(format!(
            "API cross-check (resolver settings): system_domain_local_zone_type {zt:?} vs {:?}",
            d.system_domain_local_zone_type
        ));
    }
}
