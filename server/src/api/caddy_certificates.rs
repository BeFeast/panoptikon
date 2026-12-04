//! `GET /caddy/certificates`, `POST /caddy/certificates/probe`.

use std::sync::atomic::Ordering;

use axum::{extract::State, http::StatusCode, Json};
use chrono::{DateTime, Utc};
use serde::Serialize;

use super::{AppError, AppState};
use crate::caddy_probe::{
    cert_status, effective_interval, effective_threshold, probe_endpoint, setting,
};

#[derive(Debug, Serialize)]
pub struct CaddyCertificate {
    pub domain: String,
    /// `caddy` (probed on the Caddy host) or `dns` (where the name resolves).
    pub via: String,
    pub endpoint: Option<String>,
    pub proxy_host_id: Option<String>,
    pub issuer: Option<String>,
    pub subject: Option<String>,
    pub sans: Vec<String>,
    pub not_before: Option<String>,
    pub not_after: Option<String>,
    pub serial: Option<String>,
    pub fingerprint_sha256: Option<String>,
    pub chain_valid: Option<bool>,
    pub days_remaining: Option<i64>,
    pub status: &'static str,
    pub error: Option<String>,
    pub probed_at: String,
}

#[derive(Debug, Serialize)]
pub struct CaddyCertificatesResponse {
    pub probe_running: bool,
    pub last_probe_at: Option<String>,
    pub interval_secs: u64,
    pub probe_host: String,
    pub probe_port: u16,
    pub threshold_days: i64,
    pub certificates: Vec<CaddyCertificate>,
}

type CertRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<String>,
    String,
);

fn severity(status: &str) -> u8 {
    match status {
        "error" => 0,
        "expired" => 1,
        "expiring" => 2,
        _ => 3,
    }
}

/// GET /api/v1/caddy/certificates
pub async fn list(
    State(state): State<AppState>,
) -> Result<Json<CaddyCertificatesResponse>, AppError> {
    let threshold = effective_threshold(
        setting(&state, "caddy_cert_expiry_threshold_days")
            .await
            .as_deref(),
    );
    let interval = effective_interval(
        setting(&state, "caddy_cert_probe_interval_secs")
            .await
            .as_deref(),
    )
    .map(|d| d.as_secs())
    .unwrap_or(0);
    let (probe_host, probe_port) = probe_endpoint(&state).await;
    let rows: Vec<CertRow> = sqlx::query_as(
        "SELECT domain, via, endpoint, proxy_host_id, issuer, subject, sans, not_before, not_after, \
         serial, fingerprint_sha256, chain_valid, error, probed_at FROM caddy_certificates",
    )
    .fetch_all(&state.db)
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let now = Utc::now();
    let mut certificates: Vec<CaddyCertificate> = rows
        .into_iter()
        .map(
            |(
                domain,
                via,
                endpoint,
                proxy_host_id,
                issuer,
                subject,
                sans,
                not_before,
                not_after,
                serial,
                fp,
                chain,
                error,
                probed_at,
            )| {
                let days_remaining = not_after
                    .as_deref()
                    .and_then(|na| DateTime::parse_from_rfc3339(na).ok())
                    .map(|na| (na.with_timezone(&Utc) - now).num_days());
                CaddyCertificate {
                    status: cert_status(days_remaining, error.as_deref(), threshold),
                    domain,
                    via,
                    endpoint,
                    proxy_host_id,
                    issuer,
                    subject,
                    sans: sans
                        .and_then(|s| serde_json::from_str(&s).ok())
                        .unwrap_or_default(),
                    not_before,
                    not_after,
                    serial,
                    fingerprint_sha256: fp,
                    chain_valid: chain.map(|c| c != 0),
                    days_remaining,
                    error,
                    probed_at,
                }
            },
        )
        .collect();
    certificates.sort_by(|a, b| {
        severity(a.status)
            .cmp(&severity(b.status))
            .then_with(|| a.domain.cmp(&b.domain))
            .then_with(|| a.via.cmp(&b.via))
    });
    Ok(Json(CaddyCertificatesResponse {
        probe_running: state.caddy_probe.running.load(Ordering::SeqCst),
        last_probe_at: setting(&state, "caddy_cert_last_probe_at").await,
        interval_secs: interval,
        probe_host,
        probe_port,
        threshold_days: threshold,
        certificates,
    }))
}

/// POST /api/v1/caddy/certificates/probe — 202 and a background cycle, or
/// 409 while one is running.
pub async fn probe_now(
    State(state): State<AppState>,
) -> Result<(StatusCode, Json<serde_json::Value>), AppError> {
    if state.caddy_probe.running.load(Ordering::SeqCst) {
        return Err(AppError::Conflict("probe already running".into()));
    }
    let st = state.clone();
    tokio::spawn(async move {
        crate::caddy_probe::run_probe_cycle(&st).await;
    });
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "started": true })),
    ))
}
