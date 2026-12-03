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
/// Input of `import-leases`; recognized here so it is not reported as unused.
pub const LEASES: &str = "status_dhcp_server_leases.json";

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
    for name in names {
        let path = dir.join(&name);
        let data = match name.as_str() {
            PORT_FORWARDS | HOST_OVERRIDES | DHCP_SERVERS => match load_data(&path) {
                Ok(d) => d,
                Err(e) => {
                    issues.error(format!("API cross-check: {e}"));
                    continue;
                }
            },
            LEASES => continue,
            other => {
                issues.warn(format!(
                    "API cross-check: {other} is not used (known: {PORT_FORWARDS}, {HOST_OVERRIDES}, {DHCP_SERVERS})"
                ));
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
    (checked, issues)
}
