//! HTTP integration tests for the Panoptikon server.
//!
//! Each test spins up the REAL axum server on a random port with an in-memory
//! SQLite database and makes actual HTTP requests via `reqwest`.
//!
//! These tests catch bugs that unit tests cannot — notably the ConnectInfo
//! misconfiguration that caused a production outage (see `test_connect_info_configured`).

use std::net::SocketAddr;

use panoptikon_server::{api, config, db};
use reqwest::StatusCode;
use serde_json::Value;

/// Spawn a real axum server on a random port with an in-memory SQLite database.
///
/// Returns `(base_url, pool)` — the base URL includes the scheme and address,
/// e.g. `"http://127.0.0.1:54321"`.
async fn spawn_test_server() -> (String, sqlx::SqlitePool) {
    spawn_test_server_with_config(config::AppConfig::default()).await
}

/// Spawn a real axum server with an explicit config.
async fn spawn_test_server_with_config(
    app_config: config::AppConfig,
) -> (String, sqlx::SqlitePool) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("failed to bind random port");
    let addr = listener.local_addr().expect("failed to get local address");
    let base_url = format!("http://{addr}");

    let pool = db::init(":memory:")
        .await
        .expect("in-memory DB init failed");

    let state = api::AppState::new(pool.clone(), app_config);
    let app = api::router(state);

    // CRITICAL: must use `into_make_service_with_connect_info` so that
    // handlers extracting `ConnectInfo<SocketAddr>` don't panic.
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .expect("server error");
    });

    (base_url, pool)
}

// Serve the real Controller API and embedded UI without launching discovery
// tasks. The Playwright runner supplies a fresh Gateway fixture separately.
#[tokio::test]
#[ignore = "loopback Controller fixture for Playwright"]
async fn playwright_controller() {
    let directory = std::path::PathBuf::from(std::env::var_os("GATEWAY_E2E_DIR").unwrap());
    let (base_url, _pool) = spawn_test_server().await;
    std::fs::write(directory.join("controller-ready"), base_url).unwrap();
    std::future::pending::<()>().await;
}

/// Build a reqwest client with cookie store enabled (for session tracking).
fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .expect("failed to build reqwest client")
}

/// Helper: run setup on a fresh DB and return the client (with session cookie)
/// and base URL.
async fn setup_fresh(password: &str) -> (reqwest::Client, String) {
    setup_fresh_with_config(password, config::AppConfig::default()).await
}

/// Same as `setup_fresh` but allows passing an explicit config.
async fn setup_fresh_with_config(
    password: &str,
    app_config: config::AppConfig,
) -> (reqwest::Client, String) {
    let (base_url, _pool) = spawn_test_server_with_config(app_config).await;
    let client = http_client();

    let resp = client
        .post(format!("{base_url}/api/v1/setup"))
        .json(&serde_json::json!({"password": password}))
        .send()
        .await
        .expect("setup request failed");

    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "setup should succeed on fresh DB"
    );

    (client, base_url)
}

// ── Test 1: Login success ───────────────────────────────────────────

#[tokio::test]
async fn unknown_api_routes_return_json_404() {
    let (base_url, _) = spawn_test_server().await;
    let client = http_client();

    for method in [reqwest::Method::GET, reqwest::Method::POST] {
        let response = client
            .request(method, format!("{base_url}/api/v1/does-not-exist"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(response.headers()["content-type"], "application/json");
        assert_eq!(response.json::<Value>().await.unwrap()["code"], "not_found");
    }

    let response = client
        .get(format!("{base_url}/dashboard"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/html"));
}

#[tokio::test]
async fn test_login_success() {
    let (base_url, _pool) = spawn_test_server().await;
    let client = http_client();

    // Run setup first.
    let password = "correcthorsebatterystaple";
    let resp = client
        .post(format!("{base_url}/api/v1/setup"))
        .json(&serde_json::json!({"password": password}))
        .send()
        .await
        .expect("setup request failed");
    assert_eq!(resp.status(), StatusCode::OK);

    // Now log in with the same password (normal login) using a new client.
    let client2 = http_client();
    let resp = client2
        .post(format!("{base_url}/api/v1/auth/login"))
        .json(&serde_json::json!({"password": password}))
        .send()
        .await
        .expect("login request failed");

    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "login with correct password should return 200"
    );

    // Verify Set-Cookie header is present.
    let set_cookie = resp.headers().get("set-cookie");
    assert!(
        set_cookie.is_some(),
        "Set-Cookie header must be present on successful login"
    );
    let cookie_value = set_cookie.unwrap().to_str().unwrap();
    assert!(
        cookie_value.contains("panoptikon_session="),
        "Set-Cookie must contain panoptikon_session"
    );
}

// ── Test 2: Login wrong password ────────────────────────────────────

#[tokio::test]
async fn test_login_wrong_password() {
    let (base_url, _pool) = spawn_test_server().await;
    let client = http_client();

    // Run setup first.
    let resp = client
        .post(format!("{base_url}/api/v1/setup"))
        .json(&serde_json::json!({"password": "my_secure_password"}))
        .send()
        .await
        .expect("setup request failed");
    assert_eq!(resp.status(), StatusCode::OK);

    // Try wrong password with a NEW client (no session cookie).
    let client2 = http_client();
    let resp = client2
        .post(format!("{base_url}/api/v1/auth/login"))
        .json(&serde_json::json!({"password": "wrong_password_here"}))
        .send()
        .await
        .expect("login request failed");

    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "wrong password should return 401"
    );
}

// ── Test 3: Setup creates password and auto-logs in ─────────────────

#[tokio::test]
async fn test_setup_creates_password() {
    let (base_url, _pool) = spawn_test_server().await;
    let client = http_client();

    // On a fresh DB, POST /api/v1/setup with valid password should succeed.
    let resp = client
        .post(format!("{base_url}/api/v1/setup"))
        .json(&serde_json::json!({"password": "new_admin_password"}))
        .send()
        .await
        .expect("setup request failed");

    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "setup with valid password should return 200"
    );

    // Verify the session cookie was set (auto-login).
    let set_cookie = resp.headers().get("set-cookie");
    assert!(
        set_cookie.is_some(),
        "Set-Cookie header must be present after setup"
    );
}

// ── Test 4: Setup short password rejected ───────────────────────────

#[tokio::test]
async fn test_setup_short_password_rejected() {
    let (base_url, _pool) = spawn_test_server().await;
    let client = http_client();

    // A password shorter than 8 characters should be rejected.
    let resp = client
        .post(format!("{base_url}/api/v1/setup"))
        .json(&serde_json::json!({"password": "short"}))
        .send()
        .await
        .expect("setup request failed");

    assert_eq!(
        resp.status(),
        StatusCode::UNPROCESSABLE_ENTITY,
        "password < 8 chars should return 422"
    );
}

// ── Test 5: Setup cannot be called twice ────────────────────────────

#[tokio::test]
async fn test_setup_only_works_once() {
    let (base_url, _pool) = spawn_test_server().await;
    let client = http_client();

    // First setup should succeed.
    let resp = client
        .post(format!("{base_url}/api/v1/setup"))
        .json(&serde_json::json!({"password": "first_password_ok"}))
        .send()
        .await
        .expect("setup request failed");
    assert_eq!(resp.status(), StatusCode::OK);

    // Second setup should return 409 Conflict.
    let resp = client
        .post(format!("{base_url}/api/v1/setup"))
        .json(&serde_json::json!({"password": "second_attempt"}))
        .send()
        .await
        .expect("setup request failed");
    assert_eq!(
        resp.status(),
        StatusCode::CONFLICT,
        "second setup call should return 409 Conflict"
    );
}

// ── Test 6: Setup stores settings ────────────────────────────────────

#[tokio::test]
async fn test_setup_stores_settings() {
    let (base_url, pool) = spawn_test_server().await;
    let client = http_client();

    let resp = client
        .post(format!("{base_url}/api/v1/setup"))
        .json(&serde_json::json!({
            "password": "my_admin_password"
        }))
        .send()
        .await
        .expect("setup request failed");
    assert_eq!(resp.status(), StatusCode::OK);

    // Verify setup_complete was set.
    let setup_complete: Option<String> =
        sqlx::query_scalar("SELECT value FROM settings WHERE key = 'setup_complete'")
            .fetch_optional(&pool)
            .await
            .expect("query failed");
    assert_eq!(setup_complete.as_deref(), Some("true"));
}

// ── Test 7: Login before setup returns 428 ──────────────────────────

#[tokio::test]
async fn test_login_before_setup_returns_precondition() {
    let (base_url, _pool) = spawn_test_server().await;
    let client = http_client();

    // Without running setup, login should return 428 Precondition Required.
    let resp = client
        .post(format!("{base_url}/api/v1/auth/login"))
        .json(&serde_json::json!({"password": "any_password"}))
        .send()
        .await
        .expect("login request failed");

    assert_eq!(
        resp.status(),
        StatusCode::PRECONDITION_REQUIRED,
        "login before setup should return 428"
    );
}

// ── Test 8: Agents requires auth ────────────────────────────────────

#[tokio::test]
async fn test_agents_requires_auth() {
    let (base_url, _pool) = spawn_test_server().await;
    let client = http_client();

    // GET /api/v1/agents without a session cookie should return 401.
    let resp = client
        .get(format!("{base_url}/api/v1/agents"))
        .send()
        .await
        .expect("agents request failed");

    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "accessing /api/v1/agents without auth should return 401"
    );
}

// ── Test 9: Agents with valid session ───────────────────────────────

#[tokio::test]
async fn test_agents_with_valid_session() {
    let (client, base_url) = setup_fresh("integration_test_pw").await;

    // Now GET /api/v1/agents with the session cookie from setup.
    let resp = client
        .get(format!("{base_url}/api/v1/agents"))
        .send()
        .await
        .expect("agents request failed");

    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "authenticated request to /api/v1/agents should return 200"
    );

    // The response should be a JSON array (empty for fresh DB).
    let body: Value = resp.json().await.expect("failed to parse JSON");
    assert!(body.is_array(), "response body should be a JSON array");
}

// ── Test 10: Auth status needs setup ────────────────────────────────

#[tokio::test]
async fn test_auth_status_needs_setup() {
    let (base_url, _pool) = spawn_test_server().await;
    let client = http_client();

    // On a fresh DB, /api/v1/auth/status should indicate needs_setup=true.
    let resp = client
        .get(format!("{base_url}/api/v1/auth/status"))
        .send()
        .await
        .expect("auth status request failed");

    assert_eq!(resp.status(), StatusCode::OK);

    let body: Value = resp.json().await.expect("failed to parse JSON");
    assert_eq!(
        body["authenticated"], false,
        "should not be authenticated on fresh DB"
    );
    assert_eq!(
        body["needs_setup"], true,
        "should need setup on fresh DB (no password set)"
    );
    assert_eq!(
        body["sso_enabled"], false,
        "SSO should be disabled by default (no config)"
    );
    assert!(
        body["sso_login_url"].is_null(),
        "SSO login URL must be absent when SSO is disabled"
    );
}

// ── Auth status reports configured SSO ──────────────────────────────

#[tokio::test]
async fn test_auth_status_reports_configured_sso() {
    let mut app_config = config::AppConfig::default();
    app_config.auth.sso_enabled = true;
    app_config.auth.sso_login_url = Some("/api/v1/auth/sso".to_string());

    let (base_url, _pool) = spawn_test_server_with_config(app_config).await;
    let client = http_client();

    let resp = client
        .get(format!("{base_url}/api/v1/auth/status"))
        .send()
        .await
        .expect("auth status request failed");

    assert_eq!(resp.status(), StatusCode::OK);

    let body: Value = resp.json().await.expect("failed to parse JSON");
    assert_eq!(
        body["sso_enabled"], true,
        "SSO must be enabled when configured"
    );
    assert_eq!(
        body["sso_login_url"], "/api/v1/auth/sso",
        "SSO login URL must reflect configured value"
    );
}

// ── Auth status hides SSO when enabled but no URL set ──────────────

#[tokio::test]
async fn test_auth_status_hides_sso_without_url() {
    // sso_enabled=true but sso_login_url=None must still report disabled
    // — never surface a button that has nowhere to send the user.
    let mut app_config = config::AppConfig::default();
    app_config.auth.sso_enabled = true;
    app_config.auth.sso_login_url = None;

    let (base_url, _pool) = spawn_test_server_with_config(app_config).await;
    let client = http_client();

    let resp = client
        .get(format!("{base_url}/api/v1/auth/status"))
        .send()
        .await
        .expect("auth status request failed");

    assert_eq!(resp.status(), StatusCode::OK);

    let body: Value = resp.json().await.expect("failed to parse JSON");
    assert_eq!(
        body["sso_enabled"], false,
        "SSO must be reported disabled when no login URL is set"
    );
    assert!(
        body["sso_login_url"].is_null(),
        "SSO login URL must be absent when disabled"
    );
}

// ── Test 11: Auth status after setup ────────────────────────────────

#[tokio::test]
async fn test_auth_status_after_setup() {
    let (base_url, _pool) = spawn_test_server().await;
    let client = http_client();

    // Run setup.
    let resp = client
        .post(format!("{base_url}/api/v1/setup"))
        .json(&serde_json::json!({"password": "my_password_123"}))
        .send()
        .await
        .expect("setup request failed");
    assert_eq!(resp.status(), StatusCode::OK);

    // Auth status should now show setup is complete and user is authenticated.
    let resp = client
        .get(format!("{base_url}/api/v1/auth/status"))
        .send()
        .await
        .expect("auth status request failed");

    assert_eq!(resp.status(), StatusCode::OK);

    let body: Value = resp.json().await.expect("failed to parse JSON");
    assert_eq!(
        body["needs_setup"], false,
        "needs_setup should be false after setup"
    );
    assert_eq!(
        body["authenticated"], true,
        "should be authenticated after setup (auto-login)"
    );
    assert_eq!(
        body["sso_enabled"], false,
        "SSO should remain disabled without explicit config"
    );
}

// ── Test 12: Caddy proxy host CRUD ───────────────────────────────────

#[tokio::test]
async fn test_caddy_proxy_host_crud() {
    let (client, base_url) = setup_fresh("caddy_test_password").await;

    // 1. List — should be empty initially.
    let resp = client
        .get(format!("{base_url}/api/v1/caddy/proxy-hosts"))
        .send()
        .await
        .expect("list request failed");
    assert_eq!(resp.status(), StatusCode::OK);
    let hosts: Vec<Value> = resp.json().await.expect("json parse failed");
    assert!(hosts.is_empty(), "should start with no proxy hosts");

    // 2. Create a proxy host.
    let resp = client
        .post(format!("{base_url}/api/v1/caddy/proxy-hosts"))
        .json(&serde_json::json!({
            "domain": "app.example.com",
            "forward_host": "10.0.0.5",
            "forward_port": 8080,
            "forward_scheme": "http",
            "tls_enabled": false
        }))
        .send()
        .await
        .expect("create request failed");
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created: Value = resp.json().await.expect("json parse failed");
    assert_eq!(created["domain"], "app.example.com");
    assert_eq!(created["forward_host"], "10.0.0.5");
    assert_eq!(created["forward_port"], 8080);
    assert_eq!(created["forward_scheme"], "http");
    assert_eq!(created["enabled"], true);
    assert_eq!(created["tls_enabled"], false);
    let host_id = created["id"].as_str().expect("id should be a string");

    // 3. List — should now contain one host.
    let resp = client
        .get(format!("{base_url}/api/v1/caddy/proxy-hosts"))
        .send()
        .await
        .expect("list request failed");
    assert_eq!(resp.status(), StatusCode::OK);
    let hosts: Vec<Value> = resp.json().await.expect("json parse failed");
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0]["domain"], "app.example.com");

    // 4. Update the proxy host.
    let resp = client
        .put(format!("{base_url}/api/v1/caddy/proxy-hosts/{host_id}"))
        .json(&serde_json::json!({
            "domain": "api.example.com",
            "forward_host": "10.0.0.10",
            "forward_port": 9090,
            "forward_scheme": "https",
            "tls_enabled": true
        }))
        .send()
        .await
        .expect("update request failed");
    assert_eq!(resp.status(), StatusCode::OK);
    let updated: Value = resp.json().await.expect("json parse failed");
    assert_eq!(updated["domain"], "api.example.com");
    assert_eq!(updated["forward_host"], "10.0.0.10");
    assert_eq!(updated["forward_port"], 9090);
    assert_eq!(updated["forward_scheme"], "https");
    assert_eq!(updated["tls_enabled"], true);

    // 5. Verify update persisted via list.
    let resp = client
        .get(format!("{base_url}/api/v1/caddy/proxy-hosts"))
        .send()
        .await
        .expect("list request failed");
    let hosts: Vec<Value> = resp.json().await.expect("json parse failed");
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0]["domain"], "api.example.com");

    // 6. Delete the proxy host.
    let resp = client
        .delete(format!("{base_url}/api/v1/caddy/proxy-hosts/{host_id}"))
        .send()
        .await
        .expect("delete request failed");
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    // 7. Verify deletion via list.
    let resp = client
        .get(format!("{base_url}/api/v1/caddy/proxy-hosts"))
        .send()
        .await
        .expect("list request failed");
    let hosts: Vec<Value> = resp.json().await.expect("json parse failed");
    assert!(hosts.is_empty(), "should be empty after delete");
}

// ── Test 13: Caddy proxy host toggle ─────────────────────────────────

#[tokio::test]
async fn test_caddy_proxy_host_toggle() {
    let (client, base_url) = setup_fresh("caddy_toggle_pw").await;

    // Create a host (enabled by default).
    let resp = client
        .post(format!("{base_url}/api/v1/caddy/proxy-hosts"))
        .json(&serde_json::json!({
            "domain": "toggle.example.com",
            "forward_host": "10.0.0.1",
            "forward_port": 80,
            "forward_scheme": "http"
        }))
        .send()
        .await
        .expect("create failed");
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created: Value = resp.json().await.expect("json parse failed");
    let host_id = created["id"].as_str().unwrap();
    assert_eq!(created["enabled"], true);

    // Disable the host.
    let resp = client
        .post(format!(
            "{base_url}/api/v1/caddy/proxy-hosts/{host_id}/toggle"
        ))
        .json(&serde_json::json!({"enabled": false}))
        .send()
        .await
        .expect("toggle failed");
    assert_eq!(resp.status(), StatusCode::OK);
    let toggled: Value = resp.json().await.expect("json parse failed");
    assert_eq!(toggled["enabled"], false);

    // Re-enable the host.
    let resp = client
        .post(format!(
            "{base_url}/api/v1/caddy/proxy-hosts/{host_id}/toggle"
        ))
        .json(&serde_json::json!({"enabled": true}))
        .send()
        .await
        .expect("toggle failed");
    assert_eq!(resp.status(), StatusCode::OK);
    let toggled: Value = resp.json().await.expect("json parse failed");
    assert_eq!(toggled["enabled"], true);
}

// ── Test 14: Caddy status and test-connection ────────────────────────

#[tokio::test]
async fn test_caddy_status_and_test_connection() {
    let (client, base_url) = setup_fresh("caddy_status_pw").await;

    // Status endpoint should work (Caddy won't be reachable in test env).
    let resp = client
        .get(format!("{base_url}/api/v1/caddy/status"))
        .send()
        .await
        .expect("status request failed");
    assert_eq!(resp.status(), StatusCode::OK);
    let status: Value = resp.json().await.expect("json parse failed");
    assert_eq!(status["configured"], true);
    // reachable may be true or false depending on whether Caddy is running.

    // Test connection endpoint should return structured response.
    let resp = client
        .post(format!("{base_url}/api/v1/caddy/test-connection"))
        .send()
        .await
        .expect("test-connection request failed");
    assert_eq!(resp.status(), StatusCode::OK);
    let result: Value = resp.json().await.expect("json parse failed");
    assert!(
        result["success"].is_boolean(),
        "success should be a boolean"
    );
    assert!(result["message"].is_string(), "message should be a string");
}

// ── Test 15: Caddy sync endpoint ─────────────────────────────────────

#[tokio::test]
async fn test_caddy_sync_endpoint() {
    let (client, base_url) = setup_fresh("caddy_sync_pw").await;

    // Create a host first so there's something to sync.
    let resp = client
        .post(format!("{base_url}/api/v1/caddy/proxy-hosts"))
        .json(&serde_json::json!({
            "domain": "sync.example.com",
            "forward_host": "10.0.0.1",
            "forward_port": 80,
            "forward_scheme": "http"
        }))
        .send()
        .await
        .expect("create failed");
    assert_eq!(resp.status(), StatusCode::CREATED);

    // Force sync — unmanaged by default, so it is a reported no-op.
    let resp = client
        .post(format!("{base_url}/api/v1/caddy/sync"))
        .send()
        .await
        .expect("sync request failed");
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.expect("json");
    assert_eq!(body["skipped"], true, "unmanaged sync must skip: {body}");
    assert_eq!(body["ok"], true);
}

// ── Test 16: Caddy delete/update non-existent host returns 404 ───────

#[tokio::test]
async fn test_caddy_not_found() {
    let (client, base_url) = setup_fresh("caddy_404_pw").await;

    let fake_id = "00000000-0000-0000-0000-000000000000";

    // Update non-existent host.
    let resp = client
        .put(format!("{base_url}/api/v1/caddy/proxy-hosts/{fake_id}"))
        .json(&serde_json::json!({
            "domain": "nope.example.com",
            "forward_host": "10.0.0.1",
            "forward_port": 80,
            "forward_scheme": "http"
        }))
        .send()
        .await
        .expect("update request failed");
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // Delete non-existent host.
    let resp = client
        .delete(format!("{base_url}/api/v1/caddy/proxy-hosts/{fake_id}"))
        .send()
        .await
        .expect("delete request failed");
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // Toggle non-existent host.
    let resp = client
        .post(format!(
            "{base_url}/api/v1/caddy/proxy-hosts/{fake_id}/toggle"
        ))
        .json(&serde_json::json!({"enabled": false}))
        .send()
        .await
        .expect("toggle request failed");
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

// ── Test 17: Caddy requires authentication ───────────────────────────

#[tokio::test]
async fn test_caddy_requires_auth() {
    let (base_url, _pool) = spawn_test_server().await;
    let client = http_client();

    // All Caddy endpoints should require auth.
    let resp = client
        .get(format!("{base_url}/api/v1/caddy/proxy-hosts"))
        .send()
        .await
        .expect("list request failed");
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "caddy proxy-hosts should require auth"
    );

    let resp = client
        .get(format!("{base_url}/api/v1/caddy/status"))
        .send()
        .await
        .expect("status request failed");
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "caddy status should require auth"
    );

    for path in ["settings", "config", "plan"] {
        let resp = client
            .get(format!("{base_url}/api/v1/caddy/{path}"))
            .send()
            .await
            .expect("request failed");
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "caddy {path} should require auth"
        );
    }
    let resp = client
        .post(format!("{base_url}/api/v1/caddy/import-from-npm"))
        .send()
        .await
        .expect("request failed");
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "import should require auth"
    );
    let resp = client
        .post(format!("{base_url}/api/v1/caddy/adopt-live"))
        .send()
        .await
        .expect("request failed");
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "adopt-live should require auth"
    );

    let resp = client
        .post(format!("{base_url}/api/v1/caddy/test-connection"))
        .send()
        .await
        .expect("test-connection request failed");
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "caddy test-connection should require auth"
    );
}

// ── Test 18: ConnectInfo regression test ─────────────────────────────

#[tokio::test]
async fn test_connect_info_configured() {
    // REGRESSION TEST: If `into_make_service_with_connect_info::<SocketAddr>()`
    // is missing from the server setup, handlers that extract `ConnectInfo<SocketAddr>`
    // (like the login handler) will panic, killing the connection.
    //
    // This test verifies that calling POST /login returns an actual HTTP response
    // (any status code is fine) rather than a connection error / panic.
    let (base_url, _pool) = spawn_test_server().await;
    let client = http_client();

    let result = client
        .post(format!("{base_url}/api/v1/auth/login"))
        .json(&serde_json::json!({"password": "testpassword123"}))
        .send()
        .await;

    match result {
        Ok(resp) => {
            // Any HTTP response means ConnectInfo is properly configured.
            // The server didn't panic — that's what we're testing.
            assert!(
                resp.status().is_success() || resp.status().is_client_error(),
                "Expected a valid HTTP response (got {}), which confirms ConnectInfo is configured",
                resp.status()
            );
        }
        Err(e) => {
            panic!(
                "ConnectInfo regression: POST /login failed with connection error: {e}. \
                 This likely means `into_make_service_with_connect_info::<SocketAddr>()` \
                 is missing from the server setup."
            );
        }
    }
}

// ── NPM → Caddy import (#915) ────────────────────────────────────────

/// Minimal NPM API: token, proxy hosts, redirection hosts, access lists,
/// streams, 404 hosts. Returns the base URL.
async fn spawn_mock_npm(hosts: Value) -> String {
    use axum::routing::{get, post};
    let hosts = std::sync::Arc::new(hosts);
    let app = axum::Router::new()
        .route(
            "/api/tokens",
            post(|| async {
                axum::Json(serde_json::json!({"token": "t", "expires": "2099-01-01T00:00:00Z"}))
            }),
        )
        .route(
            "/api/nginx/proxy-hosts",
            get(move || {
                let h = hosts.clone();
                async move { axum::Json((*h).clone()) }
            }),
        )
        .route(
            "/api/nginx/redirection-hosts",
            get(|| async {
                axum::Json(serde_json::json!([{
                    "id": 3, "domain_names": ["go.example.com"], "forward_http_code": 301,
                    "forward_scheme": "https", "forward_domain_name": "target.example.org",
                    "preserve_path": true, "certificate_id": 20, "ssl_forced": true,
                    "block_exploits": false, "enabled": true, "meta": {}
                }]))
            }),
        )
        .route(
            "/api/nginx/access-lists",
            get(|| async {
                axum::Json(serde_json::json!([{
                    "id": 2, "name": "lan", "satisfy_any": false, "pass_auth": true, "items": [],
                    "clients": [{"id": 1, "address": "192.0.2.0/24", "directive": "allow"}],
                    "created_on": null, "modified_on": null, "meta": {}
                }]))
            }),
        )
        .route(
            "/api/nginx/streams",
            get(|| async { axum::Json(serde_json::json!([])) }),
        )
        .route(
            "/api/nginx/dead-hosts",
            get(|| async { axum::Json(serde_json::json!([])) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

fn npm_fixture() -> Value {
    let host = |id: i64, names: Value, extra: Value| {
        let mut h = serde_json::json!({
            "id": id, "domain_names": names, "forward_host": "10.0.0.1", "forward_port": 8080,
            "forward_scheme": "http", "enabled": true, "ssl_forced": true, "certificate_id": 20,
            "access_list_id": 0, "hsts_enabled": false, "http2_support": true,
            "block_exploits": false, "allow_websocket_upgrade": true, "advanced_config": "", "meta": {}
        });
        for (k, v) in extra.as_object().unwrap() {
            h[k] = v.clone();
        }
        h
    };
    serde_json::json!([
        host(
            1,
            serde_json::json!(["a.example.com", "b.example.com"]),
            serde_json::json!({})
        ),
        host(
            2,
            serde_json::json!(["secure.example.com"]),
            serde_json::json!({"forward_scheme": "https", "hsts_enabled": true})
        ),
        host(
            3,
            serde_json::json!(["adv.example.com"]),
            serde_json::json!({"advanced_config": "client_max_body_size 100M;\nlocation ~ ^/x { return 403; }", "block_exploits": true, "caching_enabled": true})
        ),
        host(
            4,
            serde_json::json!(["lan.example.com"]),
            serde_json::json!({"access_list_id": 2, "enabled": false})
        ),
        host(
            5,
            serde_json::json!(["plex.ok"]),
            serde_json::json!({"certificate_id": 0})
        ),
        host(
            6,
            serde_json::json!(["manual.example.com"]),
            serde_json::json!({})
        )
    ])
}

async fn setup_import() -> (reqwest::Client, String, sqlx::SqlitePool) {
    let (base_url, pool) = spawn_test_server().await;
    let npm = spawn_mock_npm(npm_fixture()).await;
    for (k, v) in [
        ("npm_url", npm.as_str()),
        ("npm_email", "e@example.com"),
        ("npm_password", "pw"),
    ] {
        sqlx::query("INSERT INTO settings (key, value) VALUES (?, ?)")
            .bind(k)
            .bind(v)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO caddy_proxy_hosts (id, domain, forward_host, forward_port, forward_scheme, enabled) \
         VALUES ('manual-1', 'manual.example.com', '10.9.9.9', 81, 'http', 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let client = http_client();
    let resp = client
        .post(format!("{base_url}/api/v1/setup"))
        .json(&serde_json::json!({"password": "import_pw"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    (client, base_url, pool)
}

async fn import(client: &reqwest::Client, base: &str, dry_run: bool) -> Value {
    let resp = client
        .post(format!("{base}/api/v1/caddy/import-from-npm"))
        .json(&serde_json::json!({"dry_run": dry_run}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    resp.json().await.unwrap()
}

async fn count_hosts(pool: &sqlx::SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM caddy_proxy_hosts")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn npm_import_dry_run_then_idempotent_import() {
    let (client, base, pool) = setup_import().await;

    let dry = import(&client, &base, true).await;
    // 5 proxy hosts + 1 redirect importable; manual.example.com collides.
    assert_eq!(dry["created"], 6, "{dry}");
    assert_eq!(dry["skipped"].as_array().unwrap().len(), 1);
    assert_eq!(dry["skipped"][0]["existing_forward"], "http://10.9.9.9:81");
    assert!(dry["skipped"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("(manual)"));
    assert_eq!(count_hosts(&pool).await, 1, "dry run writes nothing");
    let seen: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM caddy_npm_import_seen")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(seen, 0);
    assert!(dry["coverage"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["feature"] == "caching_enabled" && c["hosts"] == 1 && c["status"] == "dropped"));

    let first = import(&client, &base, false).await;
    assert_eq!(
        (first["created"].as_i64(), first["updated"].as_i64()),
        (Some(6), Some(0))
    );
    assert_eq!(count_hosts(&pool).await, 7);
    let enabled: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM caddy_proxy_hosts WHERE source = 'npm-import' AND enabled = 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(enabled, 0, "imported rows are disabled");

    let second = import(&client, &base, false).await;
    assert_eq!(
        (second["created"].as_i64(), second["updated"].as_i64()),
        (Some(0), Some(6))
    );
    assert_eq!(second["skipped"].as_array().unwrap().len(), 1);
    assert_eq!(count_hosts(&pool).await, 7);

    // Mapped fields.
    let hosts: Vec<Value> = client
        .get(format!("{base}/api/v1/caddy/proxy-hosts"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let find = |d: &str| hosts.iter().find(|h| h["domain"] == d).unwrap().clone();
    assert_eq!(
        find("a.example.com")["aliases"],
        serde_json::json!(["b.example.com"])
    );
    let secure = find("secure.example.com");
    assert_eq!(secure["upstream_tls_insecure"], true);
    assert_eq!(secure["hsts"], true);
    let adv = find("adv.example.com");
    assert_eq!(adv["max_body_bytes"], 100 * 1024 * 1024);
    assert_eq!(adv["block_exploits"], true);
    assert_eq!(adv["needs_review"], true);
    assert!(find("lan.example.com")["access_list_id"].is_string());
    assert!(find("lan.example.com")["tags"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t == "npm-disabled"));
    assert_eq!(find("plex.ok")["tls_enabled"], false);
    let go = find("go.example.com");
    assert_eq!(go["kind"], "redirect");
    assert_eq!(go["redirect_to"], "https://target.example.org");
    // The manual row is untouched.
    assert_eq!(find("manual.example.com")["forward_port"], 81);
    assert_eq!(find("manual.example.com")["source"], "manual");

    // Access lists were imported once.
    let acls: Vec<Value> = client
        .get(format!("{base}/api/v1/caddy/access-lists"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(acls.len(), 1);
    assert_eq!(acls[0]["allow_cidrs"], serde_json::json!(["192.0.2.0/24"]));
}

#[tokio::test]
async fn npm_import_rerun_keeps_operator_fields_and_recreates_deleted() {
    let (client, base, pool) = setup_import().await;
    import(&client, &base, false).await;
    let hosts: Vec<Value> = client
        .get(format!("{base}/api/v1/caddy/proxy-hosts"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let a = hosts
        .iter()
        .find(|h| h["domain"] == "a.example.com")
        .unwrap()
        .clone();
    let id = a["id"].as_str().unwrap().to_string();
    // Operator edits notes/tags and clears needs_review via PUT.
    let mut body = a.clone();
    body["notes"] = Value::String("operator note".into());
    body["tags"] = serde_json::json!(["prod"]);
    body["needs_review"] = Value::Bool(false);
    let resp = client
        .put(format!("{base}/api/v1/caddy/proxy-hosts/{id}"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "{}",
        resp.text().await.unwrap()
    );
    import(&client, &base, false).await;
    let after: Value = client
        .get(format!("{base}/api/v1/caddy/proxy-hosts/{id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after["notes"], "operator note");
    assert_eq!(after["tags"], serde_json::json!(["prod"]));
    assert_eq!(after["needs_review"], false);

    // Operator deletes the row; a re-run brings it back, disabled.
    let resp = client
        .delete(format!("{base}/api/v1/caddy/proxy-hosts/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let rerun = import(&client, &base, false).await;
    assert_eq!(rerun["recreated"][0]["domain"], "a.example.com", "{rerun}");
    assert_eq!(count_hosts(&pool).await, 7);
}

#[tokio::test]
async fn npm_imported_hosts_cannot_be_enabled_unmanaged() {
    let (client, base, pool) = setup_import().await;
    import(&client, &base, false).await;
    let id: String =
        sqlx::query_scalar("SELECT id FROM caddy_proxy_hosts WHERE domain = 'a.example.com'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let resp = client
        .post(format!("{base}/api/v1/caddy/proxy-hosts/{id}/toggle"))
        .json(&serde_json::json!({"enabled": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["code"], "conflict");
    // Managed: enabling works (the push itself fails fast: no Caddy here).
    for (k, v) in [
        ("caddy_managed", "true"),
        ("caddy_admin_url", "http://127.0.0.1:1"),
    ] {
        sqlx::query("INSERT INTO settings (key, value) VALUES (?, ?)")
            .bind(k)
            .bind(v)
            .execute(&pool)
            .await
            .unwrap();
    }
    let resp = client
        .post(format!("{base}/api/v1/caddy/proxy-hosts/{id}/toggle"))
        .json(&serde_json::json!({"enabled": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn npm_import_requires_npm_settings() {
    let (client, base) = setup_fresh("import_503_pw").await;
    let resp = client
        .post(format!("{base}/api/v1/caddy/import-from-npm"))
        .json(&serde_json::json!({"dry_run": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn caddy_host_history_and_undo() {
    let (client, base) = setup_fresh("history_pw").await;
    let created: Value = client
        .post(format!("{base}/api/v1/caddy/proxy-hosts"))
        .json(&serde_json::json!({"domain": "undo.example.com", "forward_host": "10.0.0.1", "forward_port": 80}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["id"].as_str().unwrap();
    let mut body = created.clone();
    body["forward_port"] = serde_json::json!(9090);
    let resp = client
        .put(format!("{base}/api/v1/caddy/proxy-hosts/{id}"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let history: Vec<Value> = client
        .get(format!("{base}/api/v1/caddy/proxy-hosts/{id}/history"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(history[0]["action"], "update");
    assert!(history[0]["diff"].as_str().unwrap().contains("9090"));
    let rev = history[0]["id"].as_i64().unwrap();
    let restored: Value = client
        .post(format!(
            "{base}/api/v1/caddy/proxy-hosts/{id}/history/{rev}/restore"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(restored["forward_port"], 80);
}

#[tokio::test]
async fn caddy_duplicate_hostnames_are_rejected() {
    let (client, base) = setup_fresh("duplicate_pw").await;
    let ok = client
        .post(format!("{base}/api/v1/caddy/proxy-hosts"))
        .json(&serde_json::json!({"domain": "one.example.com", "aliases": ["two.example.com"], "forward_host": "10.0.0.1", "forward_port": 80}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::CREATED);
    let dup = client
        .post(format!("{base}/api/v1/caddy/proxy-hosts"))
        .json(&serde_json::json!({"domain": "two.example.com", "forward_host": "10.0.0.2", "forward_port": 80}))
        .send()
        .await
        .unwrap();
    assert_eq!(dup.status(), StatusCode::CONFLICT);
    let bad = client
        .post(format!("{base}/api/v1/caddy/proxy-hosts"))
        .json(&serde_json::json!({"domain": "three.example.com", "forward_host": "10.0.0.2", "forward_port": 80,
            "path_routes": [{"path": "api", "upstream": "http://x:80"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
}

// ── Mesh management RBAC (#941, review r1) ───────────────────

/// Insert a user with `role` and a session for it; returns the cookie value.
async fn session_for_role(pool: &sqlx::SqlitePool, role: &str) -> String {
    let user_id = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO users (id, username, password_hash, role) VALUES (?, ?, 'x', ?)")
        .bind(&user_id)
        .bind(format!("user-{role}-{user_id}"))
        .bind(role)
        .execute(pool)
        .await
        .expect("insert user");
    let token = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO sessions (token, expires_at, user_id) VALUES (?, datetime('now', '+1 hour'), ?)",
    )
    .bind(&token)
    .bind(&user_id)
    .execute(pool)
    .await
    .expect("insert session");
    format!("panoptikon_session={token}")
}

#[tokio::test]
async fn test_mesh_management_writes_require_role() {
    let (base_url, pool) = spawn_test_server().await;
    let client = reqwest::Client::new();
    let read_only = session_for_role(&pool, "read-only").await;
    let operator = session_for_role(&pool, "operator").await;
    let admin = session_for_role(&pool, "admin").await;

    let put_config = |cookie: String| {
        client
            .put(format!("{base_url}/api/v1/mesh/manage/config"))
            .header("Cookie", cookie)
            .json(&serde_json::json!({"manage_enabled": true}))
            .send()
    };
    let post = |path: &str, cookie: String| {
        client
            .post(format!("{base_url}/api/v1/mesh/manage/{path}"))
            .header("Cookie", cookie)
            .json(&serde_json::json!({
                "node": "192.0.2.10", "confirmed": true, "observed_at":"2026-01-01T00:00:00Z",
                "expected_target": {"band5_on": true, "band5_bandwidth": "160", "band5_channel": "40",
                                    "band5_txpwr": "max", "band24_on": true},
                "expected_writes": []
            }))
            .send()
    };

    // read-only: every mutating endpoint is refused.
    assert_eq!(
        put_config(read_only.clone()).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post("fix", read_only.clone()).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post("nodes/192.0.2.10/reboot", read_only.clone())
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    // The switch stayed off.
    let cfg: Value = client
        .get(format!("{base_url}/api/v1/mesh/manage/config"))
        .header("Cookie", read_only.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg["manage_enabled"], false);

    // operator: may run actions (refused here only by the guards), not
    // change the configuration.
    assert_eq!(
        put_config(operator.clone()).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    // ... and, without PANOPTIKON_MESH_WRITES_EXPERIMENTAL, the build's
    // write gate refuses Fix and Reboot with 403 before any guard or login.
    for path in ["fix", "nodes/192.0.2.10/reboot"] {
        let resp = post(path, operator.clone()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{path}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["code"], "mesh_writes_disabled", "{path}: {body}");
    }

    for path in ["fix", "nodes/192.0.2.10/reboot"] {
        let request = || client.post(format!("{base_url}/api/v1/mesh/manage/{path}"));
        let unconfirmed = request()
            .header("Cookie", &operator)
            .json(&serde_json::json!({"node": "192.0.2.10", "confirmed": false, "observed_at":"2026-01-01T00:00:00Z"}))
            .send()
            .await
            .unwrap();
        assert_eq!(unconfirmed.status(), StatusCode::BAD_REQUEST);
        let from_sibling = request()
            .header("Cookie", &operator)
            .header("Sec-Fetch-Site", "same-site")
            .json(&serde_json::json!({"node": "192.0.2.10", "confirmed": true, "observed_at":"2026-01-01T00:00:00Z"}))
            .send()
            .await
            .unwrap();
        assert_eq!(from_sibling.status(), StatusCode::UNAUTHORIZED);
    }
    // The existing Xiaomi settings form stays open to operators, as on
    // main (gate review #3); only the mesh-management config is admin-only.
    let settings = client
        .patch(format!("{base_url}/api/v1/settings"))
        .header("Cookie", &operator)
        .json(&serde_json::json!({"xiaomi_mesh_ip": "192.0.2.10"}))
        .send()
        .await
        .unwrap();
    assert_eq!(settings.status(), StatusCode::OK);
    let saved: Value = client
        .get(format!("{base_url}/api/v1/settings"))
        .header("Cookie", &operator)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved["xiaomi_mesh_ip"], "192.0.2.10");

    // admin: configuration allowed.
    assert_eq!(put_config(admin).await.unwrap().status(), StatusCode::OK);
}

/// PR #954 review r4 #3: a read-only session cannot Confirm or Roll back a
/// mesh change (403 from the read-only guard in `auth_middleware`, #962) and
/// the change stays pending; an operator can.
#[tokio::test]
async fn test_change_confirm_and_rollback_require_write_role() {
    let (base_url, pool) = spawn_test_server().await;
    let client = reqwest::Client::new();
    let read_only = session_for_role(&pool, "read-only").await;
    let operator = session_for_role(&pool, "operator").await;
    sqlx::query(
        "INSERT INTO changes (id, module, target, op, title, status, before, created_at, deadline) \
         VALUES ('chg-ro', 'mesh', '192.0.2.10', 'fix', 'Fix radio drift on 192.0.2.10', 'pending', \
                 '{}', strftime('%Y-%m-%dT%H:%M:%fZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%fZ','now','+300 seconds'))",
    )
    .execute(&pool)
    .await
    .expect("insert change");
    let post = |action: &str, cookie: &str| {
        client
            .post(format!("{base_url}/api/v1/changes/chg-ro/{action}"))
            .header("Cookie", cookie.to_string())
            .send()
    };
    for action in ["confirm", "rollback"] {
        assert_eq!(
            post(action, &read_only).await.unwrap().status(),
            StatusCode::FORBIDDEN,
            "read-only {action}"
        );
        let anonymous = client
            .post(format!("{base_url}/api/v1/changes/chg-ro/{action}"))
            .send()
            .await
            .unwrap();
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED, "{action}");
    }
    let status: String = sqlx::query_scalar("SELECT status FROM changes WHERE id = 'chg-ro'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "pending");

    let confirmed = post("confirm", &operator).await.unwrap();
    assert_eq!(confirmed.status(), StatusCode::OK);
    let body: Value = confirmed.json().await.unwrap();
    assert_eq!(body["status"], "confirmed", "{body}");
}

// ── Review r2 (write path), written before the fixes ─────────

/// Like `session_for_role`, also returning the user id.
async fn user_session(pool: &sqlx::SqlitePool, role: &str) -> (String, String) {
    let user_id = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO users (id, username, password_hash, role) VALUES (?, ?, 'x', ?)")
        .bind(&user_id)
        .bind(format!("u-{role}-{user_id}"))
        .bind(role)
        .execute(pool)
        .await
        .expect("insert user");
    let token = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO sessions (token, expires_at, user_id) VALUES (?, datetime('now', '+1 hour'), ?)",
    )
    .bind(&token)
    .bind(&user_id)
    .execute(pool)
    .await
    .expect("insert session");
    (format!("panoptikon_session={token}"), user_id)
}

/// r2 B5: a read-only or operator account cannot raise its own role (and so
/// cannot reach the mesh write endpoints that way).
#[tokio::test]
async fn test_users_cannot_escalate_their_own_role() {
    let (base_url, pool) = spawn_test_server().await;
    let client = reqwest::Client::new();
    for role in ["read-only", "operator"] {
        let (cookie, id) = user_session(&pool, role).await;
        let resp = client
            .put(format!("{base_url}/api/v1/users/{id}"))
            .header("Cookie", cookie.clone())
            .json(&serde_json::json!({"role": "admin"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{role}");
        let now: String = sqlx::query_scalar("SELECT role FROM users WHERE id = ?")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(now, role);
        // Creating a new admin account is refused too.
        let resp = client
            .post(format!("{base_url}/api/v1/users"))
            .header("Cookie", cookie.clone())
            .json(&serde_json::json!({"username": format!("evil-{id}"), "password": "password123", "role": "admin"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{role} create");
        // And the mesh switch stays off.
        let resp = client
            .put(format!("{base_url}/api/v1/mesh/manage/config"))
            .header("Cookie", cookie)
            .json(&serde_json::json!({"manage_enabled": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{role} mesh");
    }
}

/// r2 new #2: a config save that fails part-way does not leave writes
/// enabled.
#[tokio::test]
async fn test_failed_mesh_config_save_keeps_writes_off() {
    let (base_url, pool) = spawn_test_server().await;
    let client = reqwest::Client::new();
    let (admin, _) = user_session(&pool, "admin").await;
    for timing in ["INSERT", "UPDATE"] {
        sqlx::query(&format!(
            "CREATE TRIGGER fail_desired_{timing} BEFORE {timing} ON settings \
             WHEN NEW.key = 'xiaomi_mesh_desired_state' BEGIN SELECT RAISE(ABORT, 'disk full'); END"
        ))
        .execute(&pool)
        .await
        .unwrap();
    }
    let resp = client
        .put(format!("{base_url}/api/v1/mesh/manage/config"))
        .header("Cookie", admin.clone())
        .json(&serde_json::json!({
            "manage_enabled": true,
            "quiet_window": "03:00-03:20",
            "desired": {"expected_satellites": 2}
        }))
        .send()
        .await
        .unwrap();
    assert!(!resp.status().is_success());
    let cfg: Value = client
        .get(format!("{base_url}/api/v1/mesh/manage/config"))
        .header("Cookie", admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg["manage_enabled"], false, "{cfg}");
    assert_eq!(cfg["quiet_window"], "01:55-02:15", "{cfg}");
}

/// r2 N2: a reboot request for a node that is not in the mesh is recorded.
#[tokio::test]
async fn test_reboot_of_unknown_node_is_audited() {
    let (base_url, pool) = spawn_test_server().await;
    let client = reqwest::Client::new();
    let (admin, _) = user_session(&pool, "admin").await;
    let resp = client
        .post(format!(
            "{base_url}/api/v1/mesh/manage/nodes/192.0.2.250/reboot"
        ))
        .header("Cookie", admin)
        .json(&serde_json::json!({"confirmed":true, "observed_at":"2026-01-01T00:00:00Z"}))
        .send()
        .await
        .unwrap();
    // This build has AP writes off (no PANOPTIKON_MESH_WRITES_EXPERIMENTAL):
    // the request is refused before the node lookup, and still audited.
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = 'mesh_reboot'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(rows, 1);
}

// ── MikroTik writes: removed, kept and new values (#1085) ────────────

/// One request that the mock router received: method, path below `/rest`, body.
type RouterRequest = (String, String, Value);

#[derive(Default)]
struct MockRouterOs {
    entry: serde_json::Map<String, Value>,
    /// Answer `200` to a removal and keep the value. RouterOS 7.25 does not do
    /// this; the server must still notice it.
    ignores_removal: bool,
    /// Answer every `GET` with this instead of the entry.
    get_answer: Option<(u16, Value)>,
    requests: Vec<RouterRequest>,
}

fn router_request(method: &str, path: &str, body: Value) -> RouterRequest {
    (method.to_string(), path.to_string(), body)
}

type SharedRouterOs = std::sync::Arc<std::sync::Mutex<MockRouterOs>>;

/// A RouterOS REST API with one entry, which has the same ID in every menu.
/// It answers as RouterOS 7.25.3 does.
async fn mock_routeros(
    axum::extract::State(router): axum::extract::State<SharedRouterOs>,
    method: axum::http::Method,
    uri: axum::http::Uri,
    body: String,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let answer = |status: u16, body: Value| {
        let status = axum::http::StatusCode::from_u16(status).unwrap();
        (status, axum::Json(body)).into_response()
    };
    let refuse = |status: u16, detail: &str| {
        answer(
            status,
            serde_json::json!({"error": status, "detail": detail}),
        )
    };
    let mut router = router.lock().unwrap();
    let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let path = uri.path().strip_prefix("/rest").unwrap();
    router
        .requests
        .push(router_request(method.as_str(), path, body.clone()));
    let known_id = path.rsplit('/').next() == router.entry.get(".id").and_then(Value::as_str);
    match method.as_str() {
        "GET" => {
            if let Some((status, body)) = router.get_answer.clone() {
                return answer(status, body);
            }
            if !known_id {
                return refuse(404, "Not Found");
            }
        }
        "PUT" if path.contains('*') => return refuse(400, "no such command"),
        "PUT" => return answer(201, body),
        "PATCH" if known_id => {
            // One invalid value and nothing is changed.
            let mut entry = router.entry.clone();
            for (key, value) in body.as_object().unwrap() {
                let Some(value) = value.as_str() else {
                    return refuse(400, "invalid value");
                };
                if let Some(name) = key.strip_prefix('!') {
                    if !router.ignores_removal {
                        entry.remove(name);
                    }
                    continue;
                }
                let matcher = key.ends_with("-address") || key.ends_with("-interface");
                if matcher && value.trim().is_empty() {
                    return refuse(400, "invalid value");
                }
                match (key.as_str(), value) {
                    (_, "") if router.ignores_removal => {}
                    ("comment" | "domain", "") => {
                        entry.remove(key);
                    }
                    _ => {
                        entry.insert(key.clone(), value.into());
                    }
                }
            }
            if entry.contains_key("dst-port") && !entry.contains_key("protocol") {
                return refuse(400, "ports can be specified if proto is tcp or udp");
            }
            router.entry = entry;
        }
        // `POST` runs a command, and no command has the name of a menu.
        _ => return refuse(400, "no such command"),
    }
    answer(200, Value::Object(router.entry.clone()))
}

/// A logged-in client, the base URL of a server that uses a mock router with
/// the given entry, and the mock router.
async fn setup_mikrotik(
    entry: Value,
    ignores_removal: bool,
) -> (reqwest::Client, String, SharedRouterOs) {
    let router = SharedRouterOs::new(std::sync::Mutex::new(MockRouterOs {
        entry: entry.as_object().unwrap().clone(),
        ignores_removal,
        ..Default::default()
    }));
    let app = axum::Router::new()
        .fallback(mock_routeros)
        .with_state(router.clone());
    let (client, base_url) = connect_mikrotik(app).await;
    (client, base_url, router)
}

/// A logged-in client and the base URL of a server that uses `app` as router.
async fn connect_mikrotik(app: axum::Router) -> (reqwest::Client, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let router_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let (base_url, pool) = spawn_test_server().await;
    let client = http_client();
    let resp = client
        .post(format!("{base_url}/api/v1/setup"))
        .json(&serde_json::json!({"password": "correcthorsebatterystaple"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    for (key, value) in [
        ("mikrotik_enabled", "1"),
        ("mikrotik_url", router_url.as_str()),
        ("mikrotik_user", "test"),
        ("mikrotik_password", "test"),
    ] {
        sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES (?, ?)")
            .bind(key)
            .bind(value)
            .execute(&pool)
            .await
            .unwrap();
    }
    (client, base_url)
}

fn filter_entry() -> Value {
    serde_json::json!({
        ".id": "*1", "chain": "forward", "action": "accept", "protocol": "tcp",
        "src-address": "192.0.2.0/24", "dst-port": "443",
        "time": "8h-17h,mon,tue", "comment": "office"
    })
}

async fn send(
    client: &reqwest::Client,
    method: &str,
    url: String,
    body: Value,
) -> (StatusCode, Value) {
    let resp = client
        .request(method.parse().unwrap(), url)
        .json(&body)
        .send()
        .await
        .unwrap();
    (resp.status(), resp.json().await.unwrap_or(Value::Null))
}

fn take_requests(router: &SharedRouterOs) -> Vec<RouterRequest> {
    std::mem::take(&mut router.lock().unwrap().requests)
}

#[tokio::test]
async fn mikrotik_emptied_filter_fields_are_removed_and_checked() {
    let (client, base_url, router) = setup_mikrotik(filter_entry(), false).await;
    let (status, body) = send(
        &client,
        "PATCH",
        format!("{base_url}/api/v1/mikrotik/firewall/filter/*1"),
        serde_json::json!({
            "src_address": "", "time": "", "comment": ""
        }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    let path = "/ip/firewall/filter/*1".to_string();
    assert_eq!(
        take_requests(&router),
        [
            router_request(
                "PATCH",
                &path,
                serde_json::json!({
                    "!src-address": "", "!time": "", "comment": ""
                })
            ),
            router_request("GET", &path, Value::Null),
        ]
    );
    let entry = router.lock().unwrap().entry.clone();
    assert!(!entry.contains_key("src-address") && !entry.contains_key("time"));
    // Not sent, so not touched.
    assert_eq!(entry["dst-port"], "443");
}

#[tokio::test]
async fn mikrotik_omitted_fields_are_kept() {
    let (client, base_url, router) = setup_mikrotik(filter_entry(), false).await;
    for body in [
        serde_json::json!({"chain": "forward", "action": "drop"}),
        serde_json::json!({"chain": "forward", "action": "drop", "src_address": null, "time": null}),
    ] {
        let url = format!("{base_url}/api/v1/mikrotik/firewall/filter/*1");
        let (status, _) = send(&client, "PATCH", url, body).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(
            take_requests(&router),
            [router_request(
                "PATCH",
                "/ip/firewall/filter/*1",
                serde_json::json!({"chain": "forward", "action": "drop"})
            )]
        );
    }
    let entry = router.lock().unwrap().entry.clone();
    assert_eq!(entry["src-address"], "192.0.2.0/24");
    assert_eq!(entry["time"], "8h-17h,mon,tue");
}

#[tokio::test]
async fn mikrotik_value_that_the_router_keeps_is_an_error() {
    let (client, base_url, _router) = setup_mikrotik(filter_entry(), true).await;
    let (status, body) = send(
        &client,
        "PATCH",
        format!("{base_url}/api/v1/mikrotik/firewall/filter/*1"),
        serde_json::json!({
            "chain": "forward", "action": "accept", "src_address": "", "dst_address": "", "time": ""
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let message = body["message"].as_str().unwrap();
    assert!(message.contains("src-address=192.0.2.0/24"), "{message}");
    assert!(message.contains("time=8h-17h,mon,tue"), "{message}");
    assert!(!message.contains("dst-address"), "{message}");
}

/// RouterOS shows an empty matcher when it kept the property, so an empty
/// matcher is not a removed one. An empty comment is.
#[tokio::test]
async fn mikrotik_empty_matcher_is_not_a_removed_matcher() {
    let entry = serde_json::json!({".id": "*1", "src-address": "", "comment": ""});
    let (client, base_url, _router) = setup_mikrotik(entry, true).await;
    let (status, body) = send(
        &client,
        "PATCH",
        format!("{base_url}/api/v1/mikrotik/firewall/filter/*1"),
        serde_json::json!({"chain": "forward", "action": "accept", "src_address": "", "comment": ""}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let message = body["message"].as_str().unwrap();
    assert!(message.contains("src-address"), "{message}");
    assert!(!message.contains("comment"), "{message}");
}

#[tokio::test]
async fn mikrotik_emptied_fields_of_the_other_dialogs_are_removed() {
    let entry = serde_json::json!({
        ".id": "*1", "comment": "old", "to-ports": "8443", "out-interface": "ether1",
        "gateway": "192.0.2.1", "dns-server": "192.0.2.53", "domain": "example.com",
        "ntp-server": "192.0.2.123", "packet-mark": "voip"
    });
    let nat = serde_json::json!({
        "chain": "dstnat", "action": "dst-nat", "to_addresses": "192.0.2.10",
        "to_ports": "", "out_interface": "", "comment": ""
    });
    let nat_sent = serde_json::json!({
        "chain": "dstnat", "action": "dst-nat", "to-addresses": "192.0.2.10",
        "!to-ports": "", "!out-interface": "", "comment": ""
    });
    let cases = [
        (
            "PATCH",
            "mikrotik/firewall/nat",
            "/ip/firewall/nat",
            nat.clone(),
            nat_sent.clone(),
        ),
        (
            "PUT",
            "nat/mikrotik/rules",
            "/ip/firewall/nat",
            nat,
            nat_sent,
        ),
        (
            "PATCH",
            "mikrotik/firewall/address-list",
            "/ip/firewall/address-list",
            serde_json::json!({"list": "blocked", "address": "198.51.100.7", "comment": ""}),
            serde_json::json!({"list": "blocked", "address": "198.51.100.7", "comment": ""}),
        ),
        (
            "PATCH",
            "mikrotik/dhcp/networks",
            "/ip/dhcp-server/network",
            serde_json::json!({
                "address": "192.0.2.0/24", "gateway": "", "dns_server": "", "domain": "",
                "ntp_server": "", "comment": ""
            }),
            serde_json::json!({
                "address": "192.0.2.0/24", "gateway": "", "dns-server": "", "domain": "",
                "ntp-server": "", "comment": ""
            }),
        ),
        (
            "PUT",
            "mikrotik/dhcp/pools",
            "/ip/pool",
            serde_json::json!({"name": "lan", "ranges": "192.0.2.100-192.0.2.200", "comment": ""}),
            serde_json::json!({"name": "lan", "ranges": "192.0.2.100-192.0.2.200", "comment": ""}),
        ),
        (
            "PUT",
            "qos/mikrotik/simple-queues",
            "/queue/simple",
            serde_json::json!({"name": "pc", "target": "192.0.2.5/32", "max_limit": "10M/10M", "comment": ""}),
            serde_json::json!({"name": "pc", "target": "192.0.2.5/32", "max-limit": "10M/10M", "comment": ""}),
        ),
        (
            "PUT",
            "qos/mikrotik/queue-tree",
            "/queue/tree",
            serde_json::json!({"name": "voip", "parent": "global", "packet_mark": "", "comment": ""}),
            serde_json::json!({"name": "voip", "parent": "global", "packet-mark": "", "comment": ""}),
        ),
    ];
    for (method, api, menu, body, sent) in cases {
        let (client, base_url, router) = setup_mikrotik(entry.clone(), false).await;
        let url = format!("{base_url}/api/v1/{api}/*1");
        let (status, answer) = send(&client, method, url.clone(), body.clone()).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{api}: {answer}");
        let path = format!("{menu}/*1");
        assert_eq!(
            take_requests(&router),
            [
                router_request("PATCH", &path, sent),
                router_request("GET", &path, Value::Null)
            ],
            "{api}"
        );

        // The same update on a router that keeps the values.
        let (client, base_url, _router) = setup_mikrotik(entry.clone(), true).await;
        let url = format!("{base_url}/api/v1/{api}/*1");
        let (status, answer) = send(&client, method, url, body).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{api}");
        let message = answer["message"].as_str().unwrap();
        assert!(message.contains("comment=old"), "{api}: {message}");
    }
}

/// An update with only the changed field, as a dialog sends it.
#[tokio::test]
async fn mikrotik_update_accepts_omitted_required_fields() {
    let cases = [
        (
            "PATCH",
            "mikrotik/firewall/filter",
            "/ip/firewall/filter",
            "disabled",
            serde_json::json!(true),
            serde_json::json!("true"),
        ),
        (
            "PATCH",
            "mikrotik/firewall/nat",
            "/ip/firewall/nat",
            "comment",
            serde_json::json!("new"),
            serde_json::json!("new"),
        ),
        (
            "PUT",
            "nat/mikrotik/rules",
            "/ip/firewall/nat",
            "comment",
            serde_json::json!("new"),
            serde_json::json!("new"),
        ),
        (
            "PATCH",
            "mikrotik/firewall/address-list",
            "/ip/firewall/address-list",
            "comment",
            serde_json::json!(" padded "),
            serde_json::json!(" padded "),
        ),
        (
            "PATCH",
            "mikrotik/dhcp/networks",
            "/ip/dhcp-server/network",
            "domain",
            serde_json::json!("example.org"),
            serde_json::json!("example.org"),
        ),
        (
            "PUT",
            "mikrotik/dhcp/pools",
            "/ip/pool",
            "comment",
            serde_json::json!("new"),
            serde_json::json!("new"),
        ),
        (
            "PUT",
            "mikrotik/vlans",
            "/interface/vlan",
            "mtu",
            serde_json::json!(1400),
            serde_json::json!("1400"),
        ),
        (
            "PUT",
            "qos/mikrotik/simple-queues",
            "/queue/simple",
            "priority",
            serde_json::json!("4/4"),
            serde_json::json!("4/4"),
        ),
        (
            "PUT",
            "qos/mikrotik/queue-tree",
            "/queue/tree",
            "priority",
            serde_json::json!("4"),
            serde_json::json!("4"),
        ),
    ];
    for (method, api, menu, field, value, sent) in cases {
        let (client, base_url, router) =
            setup_mikrotik(serde_json::json!({".id": "*1"}), false).await;
        let url = format!("{base_url}/api/v1/{api}/*1");
        let (status, answer) =
            send(&client, method, url, serde_json::json!({ field: value })).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{api}: {answer}");
        assert_eq!(
            take_requests(&router),
            [router_request(
                "PATCH",
                &format!("{menu}/*1"),
                serde_json::json!({ field: sent })
            )],
            "{api}"
        );
    }
}

/// Each case is a method, a path, a body and a part of the message.
async fn assert_refused_before_the_router<const N: usize>(cases: [(&str, &str, Value, &str); N]) {
    let (client, base_url, router) = setup_mikrotik(filter_entry(), false).await;
    for (method, api, body, field) in cases {
        let url = format!("{base_url}/api/v1/{api}");
        let (status, answer) = send(&client, method, url, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {api} {body}");
        let message = answer["message"].as_str().unwrap();
        assert!(message.contains(field), "{api}: {message}");
        assert!(take_requests(&router).is_empty(), "{method} {api} {body}");
    }
}

/// Spaces are not a request to remove a value.
#[tokio::test]
async fn mikrotik_value_of_spaces_is_refused() {
    let new_rule =
        |src: &str| serde_json::json!({"chain": "forward", "action": "accept", "src_address": src});
    assert_refused_before_the_router([
        (
            "PATCH",
            "mikrotik/firewall/filter/*1",
            new_rule(" "),
            "src-address",
        ),
        (
            "POST",
            "mikrotik/firewall/filter",
            new_rule(" "),
            "src-address",
        ),
        ("POST", "nat/mikrotik/rules", new_rule(" "), "src-address"),
        (
            "PATCH",
            "mikrotik/firewall/filter/*1",
            serde_json::json!({"src_address": " "}),
            "src-address",
        ),
        (
            "PATCH",
            "mikrotik/firewall/filter/*1",
            serde_json::json!({"comment": "  "}),
            "comment",
        ),
        (
            "PATCH",
            "mikrotik/firewall/nat/*1",
            serde_json::json!({"action": " "}),
            "action",
        ),
        (
            "PUT",
            "qos/mikrotik/queue-tree/*1",
            serde_json::json!({"packet_mark": " "}),
            "packet-mark",
        ),
        (
            "POST",
            "mikrotik/routing/mangle",
            serde_json::json!({"chain": "forward", "action": "accept", "src_address": " "}),
            "src-address",
        ),
    ])
    .await;
}

/// A required value can be left out of an update, but it cannot be removed.
#[tokio::test]
async fn mikrotik_required_value_cannot_be_removed() {
    assert_refused_before_the_router([
        (
            "PATCH",
            "mikrotik/firewall/filter/*1",
            serde_json::json!({"chain": ""}),
            "chain",
        ),
        (
            "PATCH",
            "mikrotik/firewall/filter/*1",
            serde_json::json!({}),
            "no field",
        ),
        (
            "PUT",
            "nat/mikrotik/rules/*1",
            serde_json::json!({"chain": ""}),
            "chain",
        ),
        (
            "PATCH",
            "mikrotik/firewall/address-list/*1",
            serde_json::json!({"address": ""}),
            "address",
        ),
        (
            "PATCH",
            "mikrotik/dhcp/networks/*1",
            serde_json::json!({"address": ""}),
            "address",
        ),
        (
            "PUT",
            "mikrotik/dhcp/pools/*1",
            serde_json::json!({"ranges": ""}),
            "ranges",
        ),
        (
            "PATCH",
            "mikrotik/dhcp/servers/*1",
            serde_json::json!({"lease_time": ""}),
            "lease-time",
        ),
        (
            "PUT",
            "mikrotik/vlans/*1",
            serde_json::json!({"name": ""}),
            "name",
        ),
        (
            "PUT",
            "qos/mikrotik/simple-queues/*1",
            serde_json::json!({"max_limit": ""}),
            "max-limit",
        ),
        (
            "PUT",
            "qos/mikrotik/simple-queues/*1",
            serde_json::json!({"priority": ""}),
            "priority",
        ),
    ])
    .await;
}

/// The router would use its default, for a queue no limit at all.
#[tokio::test]
async fn mikrotik_new_entry_needs_its_required_values() {
    assert_refused_before_the_router([
        (
            "POST",
            "qos/mikrotik/simple-queues",
            serde_json::json!({"name": "pc", "target": "192.0.2.5/32", "max_limit": ""}),
            "Max limit",
        ),
        (
            "POST",
            "mikrotik/firewall/filter",
            serde_json::json!({"action": "drop"}),
            "Chain",
        ),
        (
            "POST",
            "mikrotik/firewall/address-list",
            serde_json::json!({"list": "a", "address": ""}),
            "Address",
        ),
        (
            "POST",
            "mikrotik/dhcp/networks",
            serde_json::json!({"address": ""}),
            "Network address",
        ),
        (
            "POST",
            "mikrotik/dhcp/pools",
            serde_json::json!({"name": "lan"}),
            "IP ranges",
        ),
        (
            "POST",
            "mikrotik/dhcp-static-mappings",
            serde_json::json!({"address": "192.0.2.20", "mac_address": ""}),
            "MAC address",
        ),
        (
            "POST",
            "mikrotik/routing/mangle",
            serde_json::json!({"chain": "", "action": "accept"}),
            "Chain",
        ),
        (
            "POST",
            "mikrotik/routing/rules",
            serde_json::json!({"action": ""}),
            "Action",
        ),
        (
            "POST",
            "mikrotik/routing/netwatch",
            serde_json::json!({"host": ""}),
            "Host",
        ),
    ])
    .await;
}

/// Only the changed entry itself says that a value is gone.
#[tokio::test]
async fn mikrotik_unclear_read_back_is_an_error() {
    for answer in [
        (200, serde_json::json!({})),
        (200, serde_json::json!({".id": "*2", "chain": "forward"})),
        (200, serde_json::json!([{".id": "*1", "chain": "forward"}])),
        (
            404,
            serde_json::json!({"error": 404, "message": "Not Found"}),
        ),
    ] {
        let (client, base_url, router) = setup_mikrotik(filter_entry(), false).await;
        router.lock().unwrap().get_answer = Some(answer.clone());
        let url = format!("{base_url}/api/v1/mikrotik/firewall/filter/*1");
        let (status, body) = send(
            &client,
            "PATCH",
            url,
            serde_json::json!({"chain": "forward", "action": "accept", "src_address": ""}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{answer:?}");
        let message = body["message"].as_str().unwrap();
        assert!(message.contains("could not be checked"), "{message}");
        assert!(message.contains("src-address"), "{message}");
    }
}

#[tokio::test]
async fn mikrotik_refused_update_changes_nothing() {
    let (client, base_url, router) = setup_mikrotik(filter_entry(), false).await;
    let url = format!("{base_url}/api/v1/mikrotik/firewall/filter/*1");
    // The port is still set, so the router refuses to remove the protocol.
    let body =
        serde_json::json!({"chain": "forward", "action": "accept", "protocol": "", "comment": ""});
    let (status, answer) = send(&client, "PATCH", url, body).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(answer["message"].as_str().unwrap().contains("ports can be"));
    assert_eq!(
        Value::Object(router.lock().unwrap().entry.clone()),
        filter_entry()
    );
}

#[tokio::test]
async fn mikrotik_audit_entry_names_the_removed_fields() {
    for ignores_removal in [false, true] {
        let (client, base_url, _router) = setup_mikrotik(filter_entry(), ignores_removal).await;
        let url = format!("{base_url}/api/v1/mikrotik/firewall/filter/*1");
        let body = serde_json::json!({"chain": "forward", "action": "accept", "src_address": "", "time": ""});
        send(&client, "PATCH", url, body).await;
        let url = format!("{base_url}/api/v1/audit-log?action=mikrotik_firewall_filter_update");
        let (_, log) = send(&client, "GET", url, Value::Null).await;
        let commands = log["items"][0]["commands"].to_string();
        assert!(
            commands.contains("PATCH /ip/firewall/filter/*1 remove=src-address,time"),
            "{commands}"
        );
    }
}

#[tokio::test]
async fn mikrotik_new_entries_are_put_on_the_menu() {
    let (client, base_url, router) = setup_mikrotik(serde_json::json!({}), false).await;
    let cases = [
        (
            "mikrotik/firewall/filter",
            "/ip/firewall/filter",
            serde_json::json!({"chain": "input", "action": "drop", "src_address": "192.0.2.0/24", "time": ""}),
            serde_json::json!({"chain": "input", "action": "drop", "src-address": "192.0.2.0/24"}),
        ),
        (
            "mikrotik/firewall/nat",
            "/ip/firewall/nat",
            serde_json::json!({"chain": "srcnat", "action": "masquerade"}),
            serde_json::json!({"chain": "srcnat", "action": "masquerade"}),
        ),
        (
            "nat/mikrotik/rules",
            "/ip/firewall/nat",
            serde_json::json!({"chain": "srcnat", "action": "masquerade"}),
            serde_json::json!({"chain": "srcnat", "action": "masquerade"}),
        ),
        (
            "mikrotik/firewall/address-list",
            "/ip/firewall/address-list",
            serde_json::json!({"list": "blocked", "address": "198.51.100.7"}),
            serde_json::json!({"list": "blocked", "address": "198.51.100.7"}),
        ),
        (
            "mikrotik/dhcp/networks",
            "/ip/dhcp-server/network",
            serde_json::json!({"address": "192.0.2.0/24", "gateway": "192.0.2.1", "domain": ""}),
            serde_json::json!({"address": "192.0.2.0/24", "gateway": "192.0.2.1"}),
        ),
        (
            "mikrotik/dhcp/pools",
            "/ip/pool",
            serde_json::json!({"name": "lan", "ranges": "192.0.2.100-192.0.2.200"}),
            serde_json::json!({"name": "lan", "ranges": "192.0.2.100-192.0.2.200"}),
        ),
        (
            "mikrotik/dhcp-static-mappings",
            "/ip/dhcp-server/lease",
            serde_json::json!({"address": "192.0.2.20", "mac_address": "00:00:5E:00:53:01"}),
            serde_json::json!({"address": "192.0.2.20", "mac-address": "00:00:5E:00:53:01"}),
        ),
        (
            "mikrotik/vlans",
            "/interface/vlan",
            serde_json::json!({"vlan_id": 20, "name": "guest", "interface": "bridge"}),
            serde_json::json!({"vlan-id": "20", "name": "guest", "interface": "bridge"}),
        ),
        (
            "mikrotik/routing/mangle",
            "/ip/firewall/mangle",
            serde_json::json!({"chain": "prerouting", "action": "mark-routing", "new_routing_mark": "wan2"}),
            serde_json::json!({"chain": "prerouting", "action": "mark-routing", "new-routing-mark": "wan2"}),
        ),
        (
            "mikrotik/routing/rules",
            "/routing/rule",
            serde_json::json!({"action": "lookup", "table": "wan2"}),
            serde_json::json!({"action": "lookup", "table": "wan2"}),
        ),
        (
            "mikrotik/routing/netwatch",
            "/tool/netwatch",
            serde_json::json!({"host": "192.0.2.1", "interval": "10s"}),
            serde_json::json!({"host": "192.0.2.1", "interval": "10s"}),
        ),
        (
            "qos/mikrotik/simple-queues",
            "/queue/simple",
            serde_json::json!({"name": "pc", "target": "192.0.2.5/32", "max_limit": "10M/10M"}),
            serde_json::json!({"name": "pc", "target": "192.0.2.5/32", "max-limit": "10M/10M"}),
        ),
        (
            "qos/mikrotik/queue-tree",
            "/queue/tree",
            serde_json::json!({"name": "voip", "parent": "global"}),
            serde_json::json!({"name": "voip", "parent": "global"}),
        ),
    ];
    for (api, menu, body, sent) in cases {
        let url = format!("{base_url}/api/v1/{api}");
        let (status, answer) = send(&client, "POST", url, body).await;
        assert!(status.is_success(), "{api}: {status} {answer}");
        assert_eq!(
            take_requests(&router),
            [router_request("PUT", menu, sent)],
            "{api}"
        );
    }
}

// ── MikroTik OpenVPN servers (#1089) ─────────────────────────────────

/// Answers `GET` on the menu, and `PATCH` on a record only.
async fn mock_ovpn_router(
    axum::extract::State((answer, requests)): axum::extract::State<(
        Value,
        std::sync::Arc<std::sync::Mutex<Vec<RouterRequest>>>,
    )>,
    method: axum::http::Method,
    uri: axum::http::Uri,
    body: String,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let path = uri.path().strip_prefix("/rest").unwrap();
    let body = serde_json::from_str(&body).unwrap_or(Value::Null);
    requests
        .lock()
        .unwrap()
        .push(router_request(method.as_str(), path, body));
    match (method.as_str(), path) {
        ("GET", "/interface/ovpn-server/server") => axum::Json(answer).into_response(),
        ("GET", "/ppp/active") => axum::Json(serde_json::json!([
            {"name": "phone", "service": "ovpn", "address": "192.0.2.9"}
        ]))
        .into_response(),
        ("GET", "/interface/wireguard" | "/interface/wireguard/peers") => {
            axum::Json(serde_json::json!([])).into_response()
        }
        ("PATCH", p) if p.contains("/*") => axum::Json(serde_json::json!({})).into_response(),
        _ => (
            axum::http::StatusCode::BAD_REQUEST,
            axum::Json(serde_json::json!({
                "error": 400, "detail": "missing or invalid resource identifier"
            })),
        )
            .into_response(),
    }
}

struct OvpnTest {
    client: reqwest::Client,
    api: String,
    requests: std::sync::Arc<std::sync::Mutex<Vec<RouterRequest>>>,
}

impl OvpnTest {
    async fn new(answer: Value) -> Self {
        let requests = std::sync::Arc::<std::sync::Mutex<Vec<RouterRequest>>>::default();
        let app = axum::Router::new()
            .fallback(mock_ovpn_router)
            .with_state((answer, requests.clone()));
        let (client, base_url) = connect_mikrotik(app).await;
        Self {
            client,
            api: format!("{base_url}/api/v1"),
            requests,
        }
    }

    async fn send(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        send(&self.client, method, format!("{}/{path}", self.api), body).await
    }

    fn writes(&self) -> Vec<RouterRequest> {
        let all = std::mem::take(&mut *self.requests.lock().unwrap());
        all.into_iter().filter(|r| r.0 != "GET").collect()
    }
}

/// Two servers, as RouterOS 7.25.3 returns them.
fn ovpn_records() -> Value {
    serde_json::json!([
        {".id": "*1", "name": "office", "disabled": "false", "port": "1194", "mode": "ip",
         "protocol": "udp", "certificate": "vpn-cert", "auth": "sha256", "cipher": "aes256-gcm",
         "default-profile": "default"},
        {".id": "*2", "name": "lab", "disabled": "true", "port": "1195", "mode": "ethernet",
         "protocol": "tcp", "certificate": "none"}
    ])
}

/// The settings object of older versions.
fn ovpn_settings() -> Value {
    serde_json::json!({"enabled": "yes", "port": "1194", "mode": "ip", "protocol": "tcp"})
}

#[tokio::test]
async fn mikrotik_openvpn_lists_every_server() {
    let test = OvpnTest::new(ovpn_records()).await;
    let (status, body) = test.send("GET", "openvpn/servers", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["available"], true);
    assert_eq!(body["editable"], true);
    let servers = body["servers"].as_array().unwrap();
    let seen: Vec<_> = servers
        .iter()
        .map(|s| (&s["id"], &s["name"], &s["enabled"], &s["port"]))
        .map(|(id, name, enabled, port)| serde_json::json!([id, name, enabled, port]))
        .collect();
    assert_eq!(
        serde_json::json!(seen),
        serde_json::json!([["*1", "office", true, 1194], ["*2", "lab", false, 1195]])
    );

    let test = OvpnTest::new(serde_json::json!([])).await;
    let (_, body) = test.send("GET", "openvpn/servers", Value::Null).await;
    assert_eq!(body["editable"], true);
    assert_eq!(body["servers"], serde_json::json!([]));
}

#[tokio::test]
async fn mikrotik_openvpn_change_uses_the_server_id() {
    let test = OvpnTest::new(ovpn_records()).await;
    for (change, sent) in [
        (
            serde_json::json!({"port": 1196}),
            serde_json::json!({"port": "1196"}),
        ),
        (
            serde_json::json!({"enabled": true}),
            serde_json::json!({"disabled": "false"}),
        ),
        (
            serde_json::json!({"enabled": false}),
            serde_json::json!({"disabled": "true"}),
        ),
    ] {
        let (status, body) = test.send("PATCH", "openvpn/servers/*2", change).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(
            test.writes(),
            [router_request(
                "PATCH",
                "/interface/ovpn-server/server/*2",
                sent
            )]
        );
    }
    let (_, log) = test
        .send(
            "GET",
            "audit-log?action=mikrotik_ovpn_server_update",
            Value::Null,
        )
        .await;
    assert_eq!(log["total"], 3);
    let description = log["items"][0]["description"].as_str().unwrap();
    assert!(description.contains("lab"), "{description}");
}

#[tokio::test]
async fn mikrotik_openvpn_invalid_change_writes_nothing() {
    let test = OvpnTest::new(ovpn_records()).await;
    for (id, change, expected) in [
        (
            "*2",
            serde_json::json!({"certificate": ""}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "*2",
            serde_json::json!({"cipher": " "}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "*2",
            serde_json::json!({"port": 0}),
            StatusCode::BAD_REQUEST,
        ),
        ("*2", serde_json::json!({}), StatusCode::BAD_REQUEST),
        (
            "*9",
            serde_json::json!({"port": 1196}),
            StatusCode::NOT_FOUND,
        ),
    ] {
        let path = format!("openvpn/servers/{id}");
        let (status, _) = test.send("PATCH", &path, change.clone()).await;
        assert_eq!(status, expected, "{id} {change}");
        assert!(test.writes().is_empty(), "{id} {change}");
    }
}

#[tokio::test]
async fn mikrotik_openvpn_settings_object_is_read_only() {
    let test = OvpnTest::new(ovpn_settings()).await;
    let (status, body) = test.send("GET", "openvpn/servers", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["editable"], false);
    assert_eq!(body["servers"].as_array().unwrap().len(), 1);
    assert_eq!(body["servers"][0]["id"], Value::Null);
    assert_eq!(body["servers"][0]["enabled"], true);

    let change = serde_json::json!({"port": 1196});
    let (status, body) = test.send("PATCH", "openvpn/servers/*1", change).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["message"].as_str().unwrap().contains("not supported"));
    assert!(test.writes().is_empty());
}

/// The status page and the client configuration read the same menu.
#[tokio::test]
async fn mikrotik_openvpn_other_readers_accept_both_answers() {
    for (answer, name, port) in [
        (ovpn_records(), "office", 1194),
        (ovpn_settings(), "ovpn-server", 1194),
    ] {
        let test = OvpnTest::new(answer).await;
        let (_, body) = test.send("GET", "vpn-status", Value::Null).await;
        assert_eq!(body["openvpn_available"], true);
        assert_eq!(body["interfaces"][0]["name"], name);
        assert_eq!(body["interfaces"][0]["port"], port);
        assert_eq!(body["interfaces"][0]["peers"][0]["name"], "phone");
    }

    let test = OvpnTest::new(ovpn_records()).await;
    let export = "openvpn/export-config?remote_host=vpn.example.com";
    let (status, _) = test.send("GET", export, Value::Null).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // "office" is in mode `ip`, "lab" in mode `ethernet`.
    for (id, dev, port) in [("*1", "tun", 1194), ("*2", "tap", 1195)] {
        let path = format!("{export}&server={id}");
        let (status, body) = test.send("GET", &path, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        let config = body["config"].as_str().unwrap();
        for line in [
            format!("dev {dev}"),
            format!("remote vpn.example.com {port}"),
        ] {
            assert!(config.lines().any(|l| l == line), "{line}: {config}");
        }
    }
}

/// The values are the ones RouterOS 7.25.3 returns, and one it does not have.
#[tokio::test]
async fn mikrotik_openvpn_export_writes_openvpn_names() {
    let mut servers = ovpn_records();
    servers[0]["cipher"] = "blowfish128,aes128-cbc".into();
    servers[0]["auth"] = "sha1,md5,sha256,sha512".into();
    servers[1]["cipher"] = "aes256-cbc".into();
    servers[1]["auth"] = "sha256".into();
    let test = OvpnTest::new(servers.clone()).await;
    let export = "openvpn/export-config?remote_host=vpn.example.com";
    for (id, cipher, auth) in [
        ("*1", "AES-128-CBC", "SHA512"),
        ("*2", "AES-256-CBC", "SHA256"),
    ] {
        let path = format!("{export}&server={id}");
        let (status, body) = test.send("GET", &path, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let config = body["config"].as_str().unwrap();
        let options: Vec<_> = config
            .lines()
            .filter(|l| l.contains("cipher") || l.starts_with("auth"))
            .collect();
        assert_eq!(
            options,
            [
                format!("data-ciphers {cipher}"),
                format!("data-ciphers-fallback {cipher}"),
                format!("auth {auth}"),
                "auth-user-pass".to_string(),
            ]
        );
    }

    servers[0]["cipher"] = "aes128-cbc,future-cipher".into();
    let test = OvpnTest::new(servers).await;
    let path = format!("{export}&server=*1");
    let (status, body) = test.send("GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let message = body["message"].as_str().unwrap();
    assert!(message.contains("future-cipher"), "{message}");
    assert_eq!(body["config"], Value::Null);
}

#[tokio::test]
async fn mikrotik_openvpn_status_without_a_server() {
    let test = OvpnTest::new(serde_json::json!([])).await;
    let (status, body) = test.send("GET", "vpn-status", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["openvpn_available"], false);
    assert_eq!(body["interfaces"], serde_json::json!([]));
}

/// A session does not name its server, so the servers share one entry.
#[tokio::test]
async fn mikrotik_openvpn_status_with_several_enabled_servers() {
    let mut servers = ovpn_records();
    servers[1]["disabled"] = "false".into();
    let test = OvpnTest::new(servers).await;
    let (_, body) = test.send("GET", "vpn-status", Value::Null).await;
    assert_eq!(body["openvpn_available"], true);
    let interfaces = body["interfaces"].as_array().unwrap();
    assert_eq!(interfaces.len(), 1);
    assert_eq!(interfaces[0]["name"], "office, lab");
    assert_eq!(interfaces[0]["port"], Value::Null);
    assert_eq!(interfaces[0]["peers_total"], 1);
}

/// The settings of the MikroTik stay; the Lab switch decides whether the
/// topology asks and shows it.
#[tokio::test]
async fn topology_asks_the_lab_router_only_with_lab_on() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let router = axum::Router::new()
        .route(
            "/rest/system/resource",
            axum::routing::get(move || {
                counter.fetch_add(1, Ordering::SeqCst);
                async {
                    axum::Json(serde_json::json!({"board-name": "lab-router", "version": "7"}))
                }
            }),
        )
        .fallback(|| async { axum::Json(serde_json::json!([])) });
    let (client, base_url) = connect_mikrotik(router).await;
    let get_router = || async {
        let resp = client
            .get(format!("{base_url}/api/v1/topology/graph"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        resp.json::<Value>().await.unwrap()["router"].clone()
    };
    let set = |body: Value| {
        let request = client
            .patch(format!("{base_url}/api/v1/settings"))
            .json(&body);
        async move { assert_eq!(request.send().await.unwrap().status(), StatusCode::OK) }
    };

    // Lab is off by default, and no other source names the router.
    let shown = get_router().await;
    assert_eq!(shown["router_type"], "none");
    assert_eq!(shown["hostname"], Value::Null);
    assert_eq!(calls.load(Ordering::SeqCst), 0, "the Lab router was asked");

    set(serde_json::json!({"ui_lab_enabled": true})).await;
    let shown = get_router().await;
    assert_eq!(shown["router_type"], "mikrotik");
    assert_eq!(shown["hostname"], "lab-router");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    set(serde_json::json!({"ui_lab_enabled": false})).await;
    assert_eq!(get_router().await["router_type"], "none");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// The offline alert of an agent ends when exactly this agent connects, and
/// is a problem again when it leaves within the cooldown of new alerts.
#[tokio::test]
async fn agent_connection_ends_its_offline_alert() {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let (base_url, pool) = spawn_test_server().await;
    for id in ["agent-a", "agent-b"] {
        sqlx::query("INSERT INTO agents (id, name, api_key_hash) VALUES (?1, ?1, ?2)")
            .bind(id)
            .bind(bcrypt::hash(format!("key-{id}"), 4).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO alerts (id, type, agent_id, message, severity, created_at)
             VALUES (?1, 'agent_offline', ?1, 'm', 'WARNING', datetime('now', '-1 minute'))",
        )
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    }
    let wait_for_open = |want: &'static [&'static str]| {
        let pool = pool.clone();
        async move {
            let mut open: Vec<String> = Vec::new();
            for _ in 0..500 {
                open = sqlx::query_scalar(
                    "SELECT id FROM alerts WHERE resolved_at IS NULL ORDER BY id",
                )
                .fetch_all(&pool)
                .await
                .unwrap();
                if open == want {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            panic!("open alerts are {open:?}, expected {want:?}");
        }
    };

    let mut request = format!("{}/api/v1/agent/ws", base_url.replace("http", "ws"))
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer key-agent-a".parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    wait_for_open(&["agent-b"]).await;
    socket.close(None).await.unwrap();
    wait_for_open(&["agent-a", "agent-b"]).await;
}
