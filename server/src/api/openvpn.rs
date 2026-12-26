//! OpenVPN management API endpoints.
//!
//! Provides endpoints for configuring OpenVPN servers on MikroTik,
//! exporting client configurations, and listing certificates.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};

use super::mikrotik::{update_command, write_error};
use super::{audit, AppError, AppState};
use crate::mikrotik::client::MikrotikClient;
use crate::mikrotik::types::{OvpnServer, OvpnServerWriteRequest, OvpnServers};

// ── Helpers ─────────────────────────────────────────────────

async fn get_setting(state: &AppState, key: &str) -> Option<String> {
    sqlx::query_scalar::<_, String>("SELECT value FROM settings WHERE key = ?")
        .bind(key)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten()
        .filter(|v| !v.is_empty())
}

async fn mikrotik_client(state: &AppState) -> Option<MikrotikClient> {
    let enabled = get_setting(state, "mikrotik_enabled")
        .await
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);
    if !enabled {
        return None;
    }

    let url = get_setting(state, "mikrotik_url").await?;
    let user = get_setting(state, "mikrotik_user")
        .await
        .unwrap_or_else(|| "admin".to_string());
    let password = get_setting(state, "mikrotik_password")
        .await
        .unwrap_or_default();

    Some(MikrotikClient::with_http(
        &url,
        &user,
        &password,
        state.mikrotik_http.clone(),
    ))
}

/// Extract the host from a URL string without depending on the `url` crate.
fn extract_host(raw: &str) -> Option<String> {
    let after_scheme = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .unwrap_or(raw);
    let host = after_scheme.split('/').next().unwrap_or(after_scheme);
    let host = host.split(':').next().unwrap_or(host);
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

/// RouterOS cipher names and their OpenVPN names, strongest first.
/// RouterOS 6 has the names without a mode.
const CIPHERS: [(&str, &str); 11] = [
    ("aes256-gcm", "AES-256-GCM"),
    ("aes192-gcm", "AES-192-GCM"),
    ("aes128-gcm", "AES-128-GCM"),
    ("aes256-cbc", "AES-256-CBC"),
    ("aes256", "AES-256-CBC"),
    ("aes192-cbc", "AES-192-CBC"),
    ("aes192", "AES-192-CBC"),
    ("aes128-cbc", "AES-128-CBC"),
    ("aes128", "AES-128-CBC"),
    ("blowfish128", "BF-CBC"),
    ("null", "none"),
];

/// RouterOS digest names and their OpenVPN names, strongest first.
const DIGESTS: [(&str, &str); 6] = [
    ("sha512", "SHA512"),
    ("sha384", "SHA384"),
    ("sha256", "SHA256"),
    ("sha1", "SHA1"),
    ("md5", "MD5"),
    ("null", "none"),
];

/// Translate a RouterOS list such as `sha1,md5` to OpenVPN names, strongest first.
fn openvpn_names(
    field: &str,
    routeros: &str,
    known: &[(&str, &'static str)],
) -> Result<Vec<&'static str>, AppError> {
    let mut found = Vec::new();
    for value in routeros.split(',').map(str::trim) {
        let position = known.iter().position(|(name, _)| *name == value);
        found.push(position.ok_or_else(|| {
            AppError::UnprocessableEntity(format!(
                "The OpenVPN server has the {field} value \"{value}\", which Panoptikon does not \
                 know. No client configuration was made."
            ))
        })?);
    }
    found.sort_unstable();
    let mut names: Vec<_> = found.into_iter().map(|i| known[i].1).collect();
    names.dedup();
    Ok(names)
}

/// The cipher and auth options of a client. RouterOS does not negotiate the
/// cipher, so `data-ciphers-fallback` names the one the client uses.
fn crypto_options(cipher: &str, auth: &str) -> Result<String, AppError> {
    let mut ciphers = openvpn_names("cipher", cipher, &CIPHERS)?;
    // OpenVPN refuses the whole file when its TLS library lacks one listed
    // cipher, as OpenSSL 3 lacks Blowfish by default. A client needs only one,
    // so Blowfish and no encryption stay out when the server allows AES.
    let aes = ciphers.iter().filter(|c| c.starts_with("AES-")).count();
    ciphers.truncate(aes.max(1));
    let auth = openvpn_names("auth", auth, &DIGESTS)?[0];
    Ok(format!(
        "data-ciphers {}\ndata-ciphers-fallback {}\nauth {auth}",
        ciphers.join(":"),
        ciphers[0]
    ))
}

// ── Response types ──────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct OvpnServerResponse {
    /// RouterOS `.id`. A server without one cannot be changed.
    pub id: Option<String>,
    pub name: Option<String>,
    pub enabled: bool,
    pub port: Option<u16>,
    pub mode: Option<String>,
    pub protocol: Option<String>,
    pub certificate: Option<String>,
    pub auth: Option<String>,
    pub cipher: Option<String>,
    pub default_profile: Option<String>,
}

impl From<OvpnServer> for OvpnServerResponse {
    fn from(server: OvpnServer) -> Self {
        Self {
            enabled: server.is_enabled(),
            id: server.id,
            name: server.name,
            port: server.port.as_deref().and_then(|p| p.parse().ok()),
            mode: server.mode,
            protocol: server.protocol,
            certificate: server.certificate,
            auth: server.auth,
            cipher: server.cipher,
            default_profile: server.default_profile,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct OvpnServersResponse {
    /// False when MikroTik is not configured.
    pub available: bool,
    /// False when the router has one settings object instead of records.
    pub editable: bool,
    pub servers: Vec<OvpnServerResponse>,
}

#[derive(Debug, Serialize)]
pub struct OvpnConnectedClient {
    pub name: String,
    pub client_address: Option<String>,
    pub uptime: Option<String>,
    pub encoding: Option<String>,
    pub caller_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct OvpnClientsResponse {
    pub available: bool,
    pub clients: Vec<OvpnConnectedClient>,
}

#[derive(Debug, Serialize)]
pub struct OvpnCertificate {
    pub name: Option<String>,
    pub common_name: Option<String>,
    pub fingerprint: Option<String>,
    pub key_type: Option<String>,
    pub expires_after: Option<String>,
    pub trusted: bool,
    pub has_private_key: bool,
    pub ca: bool,
}

#[derive(Debug, Serialize)]
pub struct OvpnCertificatesResponse {
    pub available: bool,
    pub certificates: Vec<OvpnCertificate>,
}

#[derive(Debug, Serialize)]
pub struct OvpnClientConfigResponse {
    pub config: String,
}

#[derive(Debug, Deserialize)]
pub struct OvpnClientConfigQuery {
    /// RouterOS `.id` of the server; needed when the router has several.
    pub server: Option<String>,
    pub remote_host: Option<String>,
}

// ── Request types ───────────────────────────────────────────

/// An update keeps every field that is left out.
#[derive(Debug, Deserialize)]
pub struct UpdateOvpnServerRequest {
    pub enabled: Option<bool>,
    pub port: Option<u16>,
    pub mode: Option<String>,
    pub protocol: Option<String>,
    pub certificate: Option<String>,
    pub auth: Option<String>,
    pub cipher: Option<String>,
    pub default_profile: Option<String>,
}

// ── Handlers ────────────────────────────────────────────────

/// GET /api/v1/openvpn/servers
pub async fn list_servers(
    State(state): State<AppState>,
) -> Result<Json<OvpnServersResponse>, AppError> {
    let Some(client) = mikrotik_client(&state).await else {
        return Ok(Json(OvpnServersResponse {
            available: false,
            editable: false,
            servers: vec![],
        }));
    };
    let servers = client
        .ovpn_servers()
        .await
        .map_err(|e| AppError::BadGateway(e.to_string()))?;
    Ok(Json(OvpnServersResponse {
        available: true,
        editable: matches!(servers, OvpnServers::Records(_)),
        servers: servers.into_vec().into_iter().map(Into::into).collect(),
    }))
}

/// PATCH /api/v1/openvpn/servers/:id
pub async fn update_server(
    Path(id): Path<String>,
    State(state): State<AppState>,
    Json(req): Json<UpdateOvpnServerRequest>,
) -> Result<StatusCode, AppError> {
    if req.port == Some(0) {
        return Err(AppError::Validation(
            "Port must be between 1 and 65535".into(),
        ));
    }
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::ServiceUnavailable(
            "MikroTik not configured".into(),
        ))?;
    let write = OvpnServerWriteRequest {
        disabled: req
            .enabled
            .map(|on| if on { "false" } else { "true" }.to_string()),
        port: req.port.map(|p| p.to_string()),
        mode: req.mode,
        protocol: req.protocol,
        certificate: req.certificate,
        auth: req.auth,
        cipher: req.cipher,
        default_profile: req.default_profile,
    };
    let command = update_command("/interface/ovpn-server/server", &id, &write)?;

    // Read first: the audit entry names the server, and a router without
    // records gets no write that nobody could test.
    let servers = client
        .ovpn_servers()
        .await
        .map_err(|e| AppError::BadGateway(e.to_string()))?;
    let OvpnServers::Records(servers) = servers else {
        return Err(AppError::Conflict(
            "This RouterOS version has a single OpenVPN server without an ID. \
             Changing it is not supported."
                .into(),
        ));
    };
    let server = servers
        .iter()
        .find(|s| s.id.as_deref() == Some(id.as_str()))
        .ok_or(AppError::NotFound)?;

    let action = "mikrotik_ovpn_server_update";
    let desc = format!(
        "Update MikroTik OpenVPN server {}",
        server.name.as_deref().unwrap_or(&id)
    );
    match client.update_ovpn_server(&id, &write).await {
        Ok(()) => {
            audit::log_success(&state.db, action, &desc, &[command]).await;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            audit::log_failure(&state.db, action, &desc, &[command], &e.to_string()).await;
            tracing::error!("MikroTik OpenVPN server update error: {e}");
            Err(write_error(e))
        }
    }
}

/// GET /api/v1/openvpn/clients
pub async fn list_clients(
    State(state): State<AppState>,
) -> Result<Json<OvpnClientsResponse>, AppError> {
    let client = mikrotik_client(&state).await;

    let Some(client) = client else {
        return Ok(Json(OvpnClientsResponse {
            available: false,
            clients: vec![],
        }));
    };

    // Fetch active PPP connections (includes OpenVPN)
    let active = client.ppp_active().await.unwrap_or_default();

    let clients: Vec<OvpnConnectedClient> = active
        .into_iter()
        .filter(|c| c.service.as_deref() == Some("ovpn"))
        .map(|c| OvpnConnectedClient {
            name: c.name.unwrap_or_default(),
            client_address: c.address,
            uptime: c.uptime,
            encoding: c.encoding,
            caller_id: c.caller_id,
        })
        .collect();

    Ok(Json(OvpnClientsResponse {
        available: true,
        clients,
    }))
}

/// GET /api/v1/openvpn/certificates
pub async fn list_certificates(
    State(state): State<AppState>,
) -> Result<Json<OvpnCertificatesResponse>, AppError> {
    let client = mikrotik_client(&state).await;

    let Some(client) = client else {
        return Ok(Json(OvpnCertificatesResponse {
            available: false,
            certificates: vec![],
        }));
    };

    match client.certificates().await {
        Ok(certs) => {
            let certificates: Vec<OvpnCertificate> = certs
                .into_iter()
                .map(|c| OvpnCertificate {
                    name: c.name,
                    common_name: c.common_name,
                    fingerprint: c.fingerprint,
                    key_type: c.key_type,
                    expires_after: c.expires_after,
                    trusted: c
                        .trusted
                        .as_deref()
                        .map(|v| v == "true" || v == "yes")
                        .unwrap_or(false),
                    has_private_key: c
                        .private_key
                        .as_deref()
                        .map(|v| v == "true" || v == "yes")
                        .unwrap_or(false),
                    ca: c
                        .ca
                        .as_deref()
                        .map(|v| v == "true" || v == "yes")
                        .unwrap_or(false),
                })
                .collect();

            Ok(Json(OvpnCertificatesResponse {
                available: true,
                certificates,
            }))
        }
        Err(_) => Ok(Json(OvpnCertificatesResponse {
            available: false,
            certificates: vec![],
        })),
    }
}

/// GET /api/v1/openvpn/export-config
pub async fn export_client_config(
    State(state): State<AppState>,
    axum::extract::Query(query): axum::extract::Query<OvpnClientConfigQuery>,
) -> Result<Json<OvpnClientConfigResponse>, AppError> {
    let client = mikrotik_client(&state)
        .await
        .ok_or(AppError::Validation("MikroTik not configured".to_string()))?;

    let mut servers = client
        .ovpn_servers()
        .await
        .map_err(|e| AppError::BadGateway(e.to_string()))?
        .into_vec();
    if let Some(id) = &query.server {
        servers.retain(|s| s.id.as_ref() == Some(id));
    }
    if servers.len() > 1 {
        return Err(AppError::Validation(
            "The router has several OpenVPN servers; name one with `server`".into(),
        ));
    }
    let server = servers.pop().ok_or(AppError::NotFound)?;

    let port = server.port.as_deref().unwrap_or("1194");
    let protocol = server
        .protocol
        .as_deref()
        .unwrap_or("tcp")
        .to_lowercase()
        .replace("tcp", "tcp-client");
    let dev = match server.mode.as_deref() {
        Some("ethernet") => "tap",
        _ => "tun",
    };
    let crypto = crypto_options(
        server.cipher.as_deref().unwrap_or("aes256"),
        server.auth.as_deref().unwrap_or("sha1"),
    )?;

    // Use the MikroTik URL's host as the default remote host
    let mikrotik_url = get_setting(&state, "mikrotik_url")
        .await
        .unwrap_or_default();
    let default_host = extract_host(&mikrotik_url).unwrap_or("YOUR_SERVER_IP".to_string());
    let remote_host = query.remote_host.unwrap_or(default_host);

    let config = format!(
        r#"client
dev {dev}
proto {protocol}
remote {remote_host} {port}
resolv-retry infinite
nobind
persist-key
persist-tun
{crypto}
# RouterOS asks every client for a name and a password.
auth-user-pass
verb 3

# Paste your CA certificate between the tags below
<ca>
# CA certificate goes here
# Export from MikroTik: /certificate export-certificate <ca-name>
</ca>

# Paste your client certificate between the tags below
<cert>
# Client certificate goes here
</cert>

# Paste your client private key between the tags below
<key>
# Client private key goes here
</key>
"#
    );

    Ok(Json(OvpnClientConfigResponse { config }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crypto_options_use_openvpn_names() {
        for (cipher, auth, ciphers, first, digest) in [
            // The values RouterOS 7.25.3 returns.
            (
                "blowfish128,aes128-cbc",
                "sha1,md5,sha256,sha512",
                "AES-128-CBC",
                "AES-128-CBC",
                "SHA512",
            ),
            (
                "aes256-cbc",
                "sha256",
                "AES-256-CBC",
                "AES-256-CBC",
                "SHA256",
            ),
            // Strongest first, whatever the order of the router.
            (
                "aes128-cbc,aes192-cbc,aes256-cbc,aes128-gcm,aes192-gcm,aes256-gcm",
                "md5,sha384,sha1",
                "AES-256-GCM:AES-192-GCM:AES-128-GCM:AES-256-CBC:AES-192-CBC:AES-128-CBC",
                "AES-256-GCM",
                "SHA384",
            ),
            (
                "aes128, aes256",
                "sha1",
                "AES-256-CBC:AES-128-CBC",
                "AES-256-CBC",
                "SHA1",
            ),
            ("blowfish128", "md5", "BF-CBC", "BF-CBC", "MD5"),
            ("null,blowfish128", "null,md5", "BF-CBC", "BF-CBC", "MD5"),
            ("null", "null", "none", "none", "none"),
        ] {
            assert_eq!(
                crypto_options(cipher, auth).unwrap(),
                format!("data-ciphers {ciphers}\ndata-ciphers-fallback {first}\nauth {digest}"),
                "{cipher} {auth}"
            );
        }
    }

    #[test]
    fn crypto_options_refuse_unknown_values() {
        for (cipher, auth, field, value) in [
            ("aes256-cbc,chacha20", "sha1", "cipher", "chacha20"),
            ("aes256-cbc", "sha1,sha3", "auth", "sha3"),
            ("", "sha1", "cipher", ""),
        ] {
            let Err(AppError::UnprocessableEntity(message)) = crypto_options(cipher, auth) else {
                panic!("{cipher} {auth}: no error");
            };
            assert!(
                message.contains(&format!("{field} value \"{value}\"")),
                "{message}"
            );
        }
    }
}
