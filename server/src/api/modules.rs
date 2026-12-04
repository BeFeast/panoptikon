use axum::{extract::State, Json};
use serde::Serialize;
use serde_json::Value;

use super::{settings, AppError, AppState};

#[derive(Serialize)]
pub(super) struct ModuleConfiguration {
    pub ui_lab_enabled: bool,
    pub capabilities: Vec<&'static str>,
}

pub(super) async fn get_modules(
    State(state): State<AppState>,
) -> Result<Json<ModuleConfiguration>, AppError> {
    let ui_lab_enabled = settings::ui_lab_enabled(&state).await?;
    let caps = match state.gateway_clients.get(&state.db).await {
        Ok(client) => client.capabilities().await.ok(),
        Err(_) => None,
    };
    Ok(Json(ModuleConfiguration {
        ui_lab_enabled,
        capabilities: module_capabilities(caps.as_ref()),
    }))
}

fn module_capabilities(caps: Option<&Value>) -> Vec<&'static str> {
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
    let supports = |required: &[&str]| {
        required
            .iter()
            .all(|op| operations.iter().any(|value| value == *op))
    };
    for (id, required) in [
        ("gateway:dns", &["listDnsHosts", "listDnsZones"][..]),
        (
            "gateway:dhcp",
            &["getDhcpScope", "listDhcpReservations", "listDhcpLeases"],
        ),
        ("gateway:port-forwards", &["listPortForwards"]),
        ("gateway:changes", &["listChanges", "getChange"]),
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
    ] {
        if supports(required) {
            result.push(id);
        }
    }
    result
}
