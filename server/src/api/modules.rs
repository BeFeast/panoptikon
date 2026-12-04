use axum::{extract::State, Json};
use serde::Serialize;

use super::{settings, AppError, AppState};

#[derive(Serialize)]
pub(super) struct ModuleConfiguration {
    pub ui_lab_enabled: bool,
    pub capabilities: Vec<&'static str>,
}

/// Publish the UI feature flags without probing external integrations.
/// Add Gateway capabilities here once the Controller has a Gateway adapter.
pub(super) async fn get_modules(
    State(state): State<AppState>,
) -> Result<Json<ModuleConfiguration>, AppError> {
    Ok(Json(ModuleConfiguration {
        ui_lab_enabled: settings::ui_lab_enabled(&state).await?,
        capabilities: vec!["controller"],
    }))
}
