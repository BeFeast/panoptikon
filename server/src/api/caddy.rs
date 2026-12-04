use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use tracing::error;

use super::{AppError, AppState};

// ─── DTOs ──────────────────────────────────────────────────

/// A Caddy proxy host as returned to the frontend.
#[derive(Debug, Serialize)]
pub struct CaddyProxyHost {
    pub id: String,
    pub domain: String,
    pub forward_host: String,
    pub forward_port: u16,
    pub forward_scheme: String,
    pub enabled: bool,
    pub tls_enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// Request body for creating / updating a proxy host.
#[derive(Debug, Deserialize)]
pub struct CaddyProxyHostRequest {
    pub domain: String,
    pub forward_host: String,
    pub forward_port: u16,
    #[serde(default = "default_scheme")]
    pub forward_scheme: String,
    #[serde(default)]
    pub tls_enabled: bool,
}

fn default_scheme() -> String {
    "http".to_string()
}

// ─── Helpers ────────────────────────────────────────────────

pub use super::caddy_admin::{start_caddy_sync_task, sync_to_caddy, SyncOptions};

/// Validate a create/update body: hostname, upstream, scheme, and — for TLS
/// hosts on public names — that the DNS token's zones cover the domain.
async fn validate(state: &AppState, body: &CaddyProxyHostRequest) -> Result<(), AppError> {
    let domain = body.domain.trim().to_ascii_lowercase();
    if domain.is_empty() {
        return Err(AppError::Validation("domain is required".into()));
    }
    if !crate::caddy::config::valid_hostname(&domain) {
        return Err(AppError::Validation(format!(
            "domain {domain} is not a valid hostname"
        )));
    }
    if body.forward_host.trim().is_empty() || body.forward_host.contains(['/', ' ']) {
        return Err(AppError::Validation(
            "forward_host must be a bare host name or IP".into(),
        ));
    }
    if body.forward_port == 0 {
        return Err(AppError::Validation("forward_port must be 1-65535".into()));
    }
    if body.forward_scheme != "http" && body.forward_scheme != "https" {
        return Err(AppError::Validation(
            "forward_scheme must be http or https".into(),
        ));
    }
    if body.tls_enabled && !crate::caddy::config::is_private_tld(&domain) {
        let zones = super::caddy_admin::get_setting(state, "caddy_acme_zones")
            .await
            .unwrap_or_default();
        let zones: Vec<String> = zones
            .split([',', ' ', '\n'])
            .map(|z| z.trim().to_string())
            .filter(|z| !z.is_empty())
            .collect();
        if let Err(e) = crate::caddy::tls_subjects(std::slice::from_ref(&domain), &zones) {
            return Err(AppError::Validation(e.to_string()));
        }
    }
    Ok(())
}

/// Is another row already using this domain?
async fn domain_taken(
    state: &AppState,
    domain: &str,
    except_id: Option<&str>,
) -> Result<bool, AppError> {
    let n: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM caddy_proxy_hosts WHERE lower(domain) = lower(?) AND id != ?",
    )
    .bind(domain.trim())
    .bind(except_id.unwrap_or(""))
    .fetch_one(&state.db)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(n > 0)
}

async fn row_enabled(state: &AppState, id: &str) -> Result<Option<bool>, AppError> {
    let v: Option<i64> = sqlx::query_scalar("SELECT enabled FROM caddy_proxy_hosts WHERE id = ?")
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(v.map(|e| e != 0))
}

/// Push after a mutation. SQLite stays the source of truth: the HTTP result
/// of the mutation does not depend on the push; its outcome is visible in
/// `GET /caddy/status`.
async fn push_after_mutation(state: &AppState) {
    let _ = sync_to_caddy(state, SyncOptions::mutation()).await;
}

// ─── Handlers ──────────────────────────────────────────────

/// GET /api/v1/caddy/proxy-hosts — list all proxy hosts from SQLite.
pub async fn list(State(state): State<AppState>) -> Result<Json<Vec<CaddyProxyHost>>, AppError> {
    let rows = sqlx::query(
        "SELECT id, domain, forward_host, forward_port, forward_scheme, \
         enabled, tls_enabled, created_at, updated_at \
         FROM caddy_proxy_hosts ORDER BY domain",
    )
    .fetch_all(&state.db)
    .await
    .map_err(|e| {
        error!("Failed to list caddy proxy hosts: {e}");
        AppError::Internal(e.to_string())
    })?;

    let hosts: Vec<CaddyProxyHost> = rows
        .into_iter()
        .map(|r| CaddyProxyHost {
            id: r.get("id"),
            domain: r.get("domain"),
            forward_host: r.get("forward_host"),
            forward_port: r.get::<i32, _>("forward_port") as u16,
            forward_scheme: r.get("forward_scheme"),
            enabled: r.get::<i32, _>("enabled") != 0,
            tls_enabled: r.get::<i32, _>("tls_enabled") != 0,
            created_at: r.get("created_at"),
            updated_at: r.get("updated_at"),
        })
        .collect();

    Ok(Json(hosts))
}

/// POST /api/v1/caddy/proxy-hosts — create a new proxy host.
pub async fn create(
    State(state): State<AppState>,
    Json(body): Json<CaddyProxyHostRequest>,
) -> Result<(StatusCode, Json<CaddyProxyHost>), AppError> {
    validate(&state, &body).await?;
    if domain_taken(&state, &body.domain, None).await? {
        return Err(AppError::Conflict(format!(
            "a proxy host for {} already exists",
            body.domain.trim()
        )));
    }
    let id = uuid::Uuid::new_v4().to_string();

    sqlx::query(
        "INSERT INTO caddy_proxy_hosts (id, domain, forward_host, forward_port, forward_scheme, tls_enabled) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(body.domain.trim().to_ascii_lowercase())
    .bind(body.forward_host.trim())
    .bind(body.forward_port as i32)
    .bind(&body.forward_scheme)
    .bind(body.tls_enabled as i32)
    .execute(&state.db)
    .await
    .map_err(|e| {
        error!("Failed to create caddy proxy host: {e}");
        AppError::Internal(e.to_string())
    })?;

    // New rows are enabled (migration 020 default), so the served set changed.
    push_after_mutation(&state).await;

    let host = fetch_host_by_id(&state, &id).await?;
    Ok((StatusCode::CREATED, Json(host)))
}

/// PUT /api/v1/caddy/proxy-hosts/:id — update a proxy host.
pub async fn update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<CaddyProxyHostRequest>,
) -> Result<Json<CaddyProxyHost>, AppError> {
    validate(&state, &body).await?;
    let was_enabled = row_enabled(&state, &id).await?.ok_or(AppError::NotFound)?;
    if domain_taken(&state, &body.domain, Some(&id)).await? {
        return Err(AppError::Conflict(format!(
            "a proxy host for {} already exists",
            body.domain.trim()
        )));
    }
    let affected = sqlx::query(
        "UPDATE caddy_proxy_hosts \
         SET domain = ?, forward_host = ?, forward_port = ?, forward_scheme = ?, \
             tls_enabled = ?, updated_at = datetime('now') \
         WHERE id = ?",
    )
    .bind(body.domain.trim().to_ascii_lowercase())
    .bind(body.forward_host.trim())
    .bind(body.forward_port as i32)
    .bind(&body.forward_scheme)
    .bind(body.tls_enabled as i32)
    .bind(&id)
    .execute(&state.db)
    .await
    .map_err(|e| {
        error!("Failed to update caddy proxy host: {e}");
        AppError::Internal(e.to_string())
    })?
    .rows_affected();

    if affected == 0 {
        return Err(AppError::NotFound);
    }

    // Editing a disabled row changes nothing Caddy serves: no push.
    if was_enabled {
        push_after_mutation(&state).await;
    }

    let host = fetch_host_by_id(&state, &id).await?;
    Ok(Json(host))
}

/// DELETE /api/v1/caddy/proxy-hosts/:id — delete a proxy host.
pub async fn delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, AppError> {
    let was_enabled = row_enabled(&state, &id).await?.ok_or(AppError::NotFound)?;
    let affected = sqlx::query("DELETE FROM caddy_proxy_hosts WHERE id = ?")
        .bind(&id)
        .execute(&state.db)
        .await
        .map_err(|e| {
            error!("Failed to delete caddy proxy host: {e}");
            AppError::Internal(e.to_string())
        })?
        .rows_affected();

    if affected == 0 {
        return Err(AppError::NotFound);
    }

    if was_enabled {
        push_after_mutation(&state).await;
    }

    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/v1/caddy/proxy-hosts/:id/toggle — enable/disable a proxy host.
pub async fn toggle(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<ToggleRequest>,
) -> Result<Json<CaddyProxyHost>, AppError> {
    let affected = sqlx::query(
        "UPDATE caddy_proxy_hosts SET enabled = ?, updated_at = datetime('now') WHERE id = ?",
    )
    .bind(body.enabled as i32)
    .bind(&id)
    .execute(&state.db)
    .await
    .map_err(|e| {
        error!("Failed to toggle caddy proxy host: {e}");
        AppError::Internal(e.to_string())
    })?
    .rows_affected();

    if affected == 0 {
        return Err(AppError::NotFound);
    }

    push_after_mutation(&state).await;

    let host = fetch_host_by_id(&state, &id).await?;
    Ok(Json(host))
}

#[derive(Debug, Deserialize)]
pub struct ToggleRequest {
    pub enabled: bool,
}

/// Helper: fetch a single proxy host by ID.
async fn fetch_host_by_id(state: &AppState, id: &str) -> Result<CaddyProxyHost, AppError> {
    let row = sqlx::query(
        "SELECT id, domain, forward_host, forward_port, forward_scheme, \
         enabled, tls_enabled, created_at, updated_at \
         FROM caddy_proxy_hosts WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| {
        error!("Failed to fetch caddy proxy host: {e}");
        AppError::Internal(e.to_string())
    })?
    .ok_or(AppError::NotFound)?;

    Ok(CaddyProxyHost {
        id: row.get("id"),
        domain: row.get("domain"),
        forward_host: row.get("forward_host"),
        forward_port: row.get::<i32, _>("forward_port") as u16,
        forward_scheme: row.get("forward_scheme"),
        enabled: row.get::<i32, _>("enabled") != 0,
        tls_enabled: row.get::<i32, _>("tls_enabled") != 0,
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    })
}
