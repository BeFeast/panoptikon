use axum::{extract::State, Json};
use serde::Serialize;
use serde_json::Value;

use super::{settings, AppError, AppState};

#[derive(Serialize)]
pub(super) struct ModuleConfiguration {
    pub ui_lab_enabled: bool,
    pub capabilities: Vec<&'static str>,
}

/// Publish the UI feature flags. Gateway modules appear only when the
/// configured Gateway answers discovery with a compatible contract and
/// advertises the operations the module reads (`GET /capabilities`, cached
/// briefly and time-boxed so a slow Gateway never stalls the shell).
pub(super) async fn get_modules(
    State(state): State<AppState>,
) -> Result<Json<ModuleConfiguration>, AppError> {
    let ui_lab_enabled = settings::ui_lab_enabled(&state).await?;
    let caps = match state.gateway_clients.get(&state.db).await {
        Ok(client) => client.capabilities_for_menu().await,
        Err(_) => None,
    };
    Ok(Json(ModuleConfiguration {
        ui_lab_enabled,
        capabilities: module_capabilities(caps.as_ref()),
    }))
}

/// Capability → operations that must all be advertised. A module whose page
/// is not shipped yet must not be listed here (its menu entry would 404).
const GATEWAY_MODULES: &[(&str, &[&str])] = &[
    ("gateway", &["getStatus"]),
    ("gateway:firewall", &["getRuleset"]),
    ("gateway:ddns", &["getDdns"]),
    ("gateway:logs", &["getLogs"]),
    ("gateway:history", &["listGenerations", "getGeneration"]),
    ("gateway:changes", &["listChanges", "getChange"]),
    // Every tab of a page reads its own operation: list them all, so a
    // Gateway that lacks one never shows a page with a broken tab.
    (
        "gateway:dns",
        &[
            "listDnsHosts",
            "listDnsZones",
            "listDomainOverrides",
            "getDnsSettings",
        ],
    ),
    (
        "gateway:dhcp",
        &["getDhcpScope", "listDhcpReservations", "listDhcpLeases"],
    ),
    (
        "gateway:port-forwards",
        &["listPortForwards", "getOutboundNat"],
    ),
    (
        "gateway:write",
        &[
            "getDesiredState",
            "dryRun",
            "submitChange",
            "apply_desired_state",
            "listChanges",
            "getChange",
            "confirmChange",
            "rollbackChange",
        ],
    ),
];

/// Diagnostics is one page with a tab per probe; any one probe is enough.
const DIAGNOSTIC_OPERATIONS: &[&str] = &[
    "diagPing",
    "diagTraceroute",
    "diagDns",
    "getArp",
    "getConntrack",
];

pub(super) fn module_capabilities(caps: Option<&Value>) -> Vec<&'static str> {
    let mut result = vec!["controller"];
    let Some(caps) = caps.filter(|caps| {
        caps["contract_version"]
            .as_str()
            .and_then(|version| version.split('.').next())
            == Some("1")
    }) else {
        return result;
    };
    let Some(operations) = caps["modules"]
        .as_array()
        .and_then(|modules| modules.iter().find(|module| module["id"] == "gateway"))
        .and_then(|module| module["operations"].as_array())
    else {
        return result;
    };
    let has = |op: &str| operations.iter().any(|value| value == op);
    // Every Gateway page hangs below the Overview: without status nothing shows.
    if !has("getStatus") {
        return result;
    }
    for (id, required) in GATEWAY_MODULES {
        if required.iter().all(|op| has(op)) {
            result.push(id);
        }
    }
    if DIAGNOSTIC_OPERATIONS.iter().any(|op| has(op)) {
        result.push("gateway:diagnostics");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn caps(version: &str, ops: &[&str]) -> Value {
        json!({"contract_version": version, "modules": [{"id": "gateway", "operations": ops, "limits": {}}]})
    }

    const ALL: &[&str] = &[
        "getCapabilities",
        "getStatus",
        "getDesiredState",
        "dryRun",
        "submitChange",
        "getChange",
        "listChanges",
        "confirmChange",
        "rollbackChange",
        "listGenerations",
        "getGeneration",
        "getRuleset",
        "getConntrack",
        "getArp",
        "getDdns",
        "getLogs",
        "diagPing",
        "diagTraceroute",
        "diagDns",
        "apply_desired_state",
        "restore_generation",
        "restart_service",
        "update_ddns",
    ];

    #[test]
    fn no_gateway_means_controller_only() {
        assert_eq!(module_capabilities(None), vec!["controller"]);
    }

    #[test]
    fn full_v1_contract_lists_every_shipped_module() {
        let c = module_capabilities(Some(&caps("1.1.0", ALL)));
        for id in [
            "controller",
            "gateway",
            "gateway:firewall",
            "gateway:ddns",
            "gateway:logs",
            "gateway:history",
            "gateway:changes",
            "gateway:write",
            "gateway:diagnostics",
        ] {
            assert!(c.contains(&id), "{id} missing from {c:?}");
        }
        // DNS, DHCP and port forwards need their list operations.
        for id in ["gateway:dns", "gateway:dhcp", "gateway:port-forwards"] {
            assert!(!c.contains(&id), "{id} listed without its operations");
        }
        let mut ops = ALL.to_vec();
        ops.extend(PAGE_OPS);
        let c = module_capabilities(Some(&caps("1.1.0", &ops)));
        for id in ["gateway:dns", "gateway:dhcp", "gateway:port-forwards"] {
            assert!(c.contains(&id), "{id} missing from {c:?}");
        }
    }

    const PAGE_OPS: [&str; 9] = [
        "listDnsHosts",
        "listDnsZones",
        "listDomainOverrides",
        "getDnsSettings",
        "getDhcpScope",
        "listDhcpReservations",
        "listDhcpLeases",
        "listPortForwards",
        "getOutboundNat",
    ];

    /// Review of #961, finding 4: a page appears only when every tab's
    /// operation is advertised.
    #[test]
    fn page_needs_the_operation_of_every_tab() {
        for (missing, hidden) in [
            ("listDomainOverrides", "gateway:dns"),
            ("getDnsSettings", "gateway:dns"),
            ("getOutboundNat", "gateway:port-forwards"),
        ] {
            let mut ops = ALL.to_vec();
            ops.extend(PAGE_OPS.iter().filter(|op| **op != missing));
            let c = module_capabilities(Some(&caps("1.1.0", &ops)));
            assert!(
                !c.contains(&hidden),
                "{hidden} listed without {missing}: {c:?}"
            );
            assert!(c.contains(&"gateway:dhcp"), "{c:?}");
        }
    }

    #[test]
    fn incompatible_major_hides_gateway() {
        assert_eq!(
            module_capabilities(Some(&caps("2.0.0", ALL))),
            vec!["controller"]
        );
        assert_eq!(
            module_capabilities(Some(&json!({"modules": []}))),
            vec!["controller"]
        );
    }

    #[test]
    fn modules_follow_advertised_operations() {
        let c = module_capabilities(Some(&caps("1.1.0", &["getStatus", "getLogs", "getArp"])));
        assert_eq!(
            c,
            vec![
                "controller",
                "gateway",
                "gateway:logs",
                "gateway:diagnostics"
            ]
        );
        // Without status no Gateway page is reachable.
        let c = module_capabilities(Some(&caps("1.1.0", &["getLogs", "getRuleset"])));
        assert_eq!(c, vec!["controller"]);
        // A read-only Gateway (no change protocol) shows pages without writes.
        let c = module_capabilities(Some(&caps(
            "1.1.0",
            &["getStatus", "listGenerations", "getGeneration"],
        )));
        assert!(c.contains(&"gateway:history") && !c.contains(&"gateway:write"));
    }
}
