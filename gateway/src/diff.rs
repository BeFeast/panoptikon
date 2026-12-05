//! Human-readable diff of two desired states. Lists are matched by identity
//! (MAC, FQDN, port, ...) rather than position, so a reorder is not a change;
//! outbound mappings and lists of scalars, whose order matters, are compared
//! by position.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::model::DesiredState;
use crate::render::canonical_json;

/// Identity of a list element, by the list it lives in.
fn identity(list: &str, v: &Value) -> Option<String> {
    let s = |k: &str| v.get(k).map(scalar).unwrap_or_default();
    let fq = |h: String, d: String| if h.is_empty() { d } else { format!("{h}.{d}") };
    match list {
        "reservations" => Some(s("mac")),
        "host_overrides" | "aliases" => Some(fq(s("host"), s("domain"))),
        "port_forwards" => Some(format!("{} {}", s("protocol"), s("external_port"))),
        // Outbound mappings are evaluated in order (first match wins) and
        // may repeat: they are compared by position.
        "outbound_mappings" => None,
        "ddns" => Some(fq(s("host"), s("domain"))),
        "local_zones" => Some(s("name")),
        _ => None,
    }
}

fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}

fn flatten(v: &Value, path: &str, list_name: &str, out: &mut BTreeMap<String, String>) {
    match v {
        Value::Object(o) => {
            for (k, x) in o {
                let p = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                flatten(x, &p, k, out);
            }
        }
        Value::Array(a) => {
            if a.is_empty() {
                out.insert(path.to_string(), "[]".into());
            }
            for (i, x) in a.iter().enumerate() {
                match x {
                    Value::Object(_) => {
                        let id = identity(list_name, x).unwrap_or_else(|| i.to_string());
                        flatten(x, &format!("{path}[{id}]"), "", out);
                    }
                    // Lists of scalars are ordered (upstream and DHCP DNS
                    // servers are tried in order): compared by position.
                    _ => {
                        out.insert(format!("{path}[{i}]"), scalar(x));
                    }
                }
            }
        }
        Value::String(s) if s.contains('\n') => {
            for (n, line) in s.lines().enumerate() {
                out.insert(format!("{path} line {:>4}", n + 1), line.to_string());
            }
        }
        other => {
            out.insert(path.to_string(), scalar(other));
        }
    }
}

/// Returns the diff text; empty when the states are equivalent.
pub fn diff(a: &DesiredState, b: &DesiredState) -> String {
    let va: Value = serde_json::from_str(&canonical_json(a)).expect("json");
    let vb: Value = serde_json::from_str(&canonical_json(b)).expect("json");
    let mut fa = BTreeMap::new();
    let mut fb = BTreeMap::new();
    flatten(&va, "", "", &mut fa);
    flatten(&vb, "", "", &mut fb);
    let mut out = String::new();
    let mut keys: Vec<&String> = fa.keys().chain(fb.keys()).collect();
    keys.sort();
    keys.dedup();
    for k in keys {
        match (fa.get(k), fb.get(k)) {
            (Some(x), Some(y)) if x == y => {}
            (Some(x), Some(y)) => out.push_str(&format!("~ {k}: {x} -> {y}\n")),
            (Some(x), None) => out.push_str(&format!("- {k}: {x}\n")),
            (None, Some(y)) => out.push_str(&format!("+ {k}: {y}\n")),
            (None, None) => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{OutboundMapping, Protocol};

    fn golden() -> DesiredState {
        serde_json::from_str(include_str!("../tests/golden/desired-state.json")).unwrap()
    }

    /// Re-review #4 of #961: removing one of two identical outbound
    /// mappings, or reordering them, is a change (first match wins).
    #[test]
    fn outbound_mappings_are_compared_by_position() {
        let a = OutboundMapping {
            source: "10.99.0.44/32".into(),
            protocol: Some(Protocol::Udp),
            source_port: Some(51820),
            static_port: true,
            description: Some("dup".into()),
        };
        let b = OutboundMapping {
            source: "10.99.0.32/27".into(),
            protocol: None,
            source_port: None,
            static_port: false,
            description: Some("broad".into()),
        };
        let mut before = golden();
        before
            .nat
            .outbound_mappings
            .extend([a.clone(), b.clone(), a.clone()]);
        let mut removed = before.clone();
        removed.nat.outbound_mappings.pop();
        assert!(!diff(&before, &removed).is_empty());
        let mut reordered = before.clone();
        let n = reordered.nat.outbound_mappings.len();
        reordered.nat.outbound_mappings.swap(n - 3, n - 2);
        assert!(!diff(&before, &reordered).is_empty());
        assert!(diff(&before, &before.clone()).is_empty());
    }

    /// Final review of #961: reordering an ordered list of scalars (DNS
    /// servers) is a change, so the UI does not report "No changes".
    #[test]
    fn scalar_lists_are_compared_by_position() {
        let before = golden();
        let mut after = before.clone();
        after.dns.upstream_servers.reverse();
        let d = diff(&before, &after);
        assert!(
            d.contains("~ dns.upstream_servers[0]: 1.1.1.1 -> 1.0.0.1"),
            "{d}"
        );
        let mut dhcp = before.clone();
        let scope = dhcp.dhcp.as_mut().unwrap();
        scope.dns_servers.push("10.99.0.2".parse().unwrap());
        scope.dns_servers.reverse();
        assert!(!diff(&before, &dhcp).is_empty());
    }
}
