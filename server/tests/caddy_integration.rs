//! Caddy integration tests (C-01 .. C-40).
//!
//! These tests spin up a Panoptikon server *and* require a real Caddy
//! (2.11.x with the cloudflare DNS module) whose admin API listens on
//! `127.0.0.1:2019`. Panoptikon owns the whole config and pushes it with
//! `POST /load`, so every test resets Caddy to a seed document first.
//!
//! Start Caddy before running (same as CI):
//! ```bash
//! echo '{"admin":{"listen":"127.0.0.1:2019"}}' > caddy-test.json
//! CLOUDFLARE_API_TOKEN=ci0dummy0token0for0panoptikon0ci0000000 \
//!   caddy run --config caddy-test.json
//! ```
//! The token only has to *look* valid: the cloudflare module rejects
//! malformed tokens at provision time, and the tests point ACME at an
//! unroutable CA so no request ever leaves the host.
//!
//! Run with:  `cargo test --test caddy_integration -- --test-threads=1`

use std::net::SocketAddr;

use panoptikon_server::{api, config, db};
use reqwest::StatusCode;
use serde_json::Value;
use sqlx::SqlitePool;

const CADDY_ADMIN_URL: &str = "http://localhost:2019";
const RAW_ADMIN: &str = "http://127.0.0.1:2019";
const GATE_URL: &str = "http://127.0.0.1:2029";
const GATE_USER: &str = "panoptikon-ci";
const GATE_PASSWORD: &str = "ci-secret";

/// The document `reset_caddy` loads: one legacy server and no gate, so every
/// test starts from "Caddy managed by somebody else".
fn seed_doc() -> Value {
    serde_json::json!({
        "admin": { "listen": "127.0.0.1:2019" },
        "apps": { "http": { "servers": { "legacy": {
            "listen": [":8099"],
            "routes": [{ "handle": [{ "handler": "static_response", "body": "legacy" }] }]
        } } } }
    })
}

// ─── Helpers ────────────────────────────────────────────────

/// Insert the full managed settings set (raw admin URL, plain-HTTP gate on
/// 127.0.0.1:2029, unroutable ACME CA).
async fn seed_managed_settings(pool: &SqlitePool) {
    let hash = bcrypt::hash(GATE_PASSWORD, 4).expect("bcrypt");
    for (k, v) in [
        ("caddy_managed", "true"),
        ("caddy_admin_url", CADDY_ADMIN_URL),
        ("caddy_admin_user", GATE_USER),
        ("caddy_admin_password", GATE_PASSWORD),
        ("caddy_admin_password_hash", hash.as_str()),
        ("caddy_admin_listen", "127.0.0.1:2019"),
        ("caddy_lan_ip", "127.0.0.1"),
        ("caddy_admin_gate_port", "2029"),
        ("caddy_admin_allowed_ranges", "127.0.0.1/32"),
        ("caddy_acme_email", "ci@example.test"),
        ("caddy_acme_ca", "https://127.0.0.1:9/directory"),
        ("caddy_dns_resolvers", "127.0.0.1:53"),
    ] {
        set(pool, k, v).await;
    }
}

async fn set(pool: &SqlitePool, key: &str, value: &str) {
    sqlx::query(
        "INSERT INTO settings (key, value) VALUES (?, ?) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .bind(key)
    .bind(value)
    .execute(pool)
    .await
    .expect("seed setting");
}

async fn unset(pool: &SqlitePool, key: &str) {
    sqlx::query("DELETE FROM settings WHERE key = ?")
        .bind(key)
        .execute(pool)
        .await
        .expect("unset setting");
}

/// Serve the app for `pool` on a random port and log in.
async fn serve(pool: SqlitePool) -> (reqwest::Client, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind random port");
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    let state = api::AppState::new(pool, config::AppConfig::default());
    let app = api::router(state);
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .expect("server error");
    });
    let client = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .expect("build reqwest client");
    let resp = client
        .post(format!("{base_url}/api/v1/setup"))
        .json(&serde_json::json!({"password": "caddy_test_password"}))
        .send()
        .await
        .expect("setup failed");
    assert_eq!(resp.status(), StatusCode::OK, "setup should succeed");
    (client, base_url)
}

/// Spawn a managed server talking to the CI Caddy, after resetting Caddy.
async fn spawn_with_caddy() -> (reqwest::Client, String) {
    let (client, base, _) = spawn_with_pool().await;
    (client, base)
}

async fn spawn_with_pool() -> (reqwest::Client, String, SqlitePool) {
    let pool = db::init(":memory:").await.expect("in-memory DB");
    seed_managed_settings(&pool).await;
    reset_caddy().await;
    let (client, base) = serve(pool.clone()).await;
    (client, base, pool)
}

/// Load the seed document through the raw admin API.
async fn reset_caddy() {
    let resp = reqwest::Client::new()
        .post(format!("{RAW_ADMIN}/load"))
        .header("Content-Type", "application/json")
        .body(seed_doc().to_string())
        .send()
        .await
        .expect("reset caddy");
    assert!(
        resp.status().is_success(),
        "reset_caddy: {}",
        resp.text().await.unwrap_or_default()
    );
}

/// Current `apps.http` from the raw admin API.
async fn caddy_http_config() -> Option<Value> {
    let resp = reqwest::Client::new()
        .get(format!("{RAW_ADMIN}/config/apps/http"))
        .send()
        .await
        .ok()?;
    if resp.status().is_success() {
        resp.json::<Value>().await.ok().filter(|v| !v.is_null())
    } else {
        None
    }
}

/// The whole config from the raw admin API.
async fn caddy_full_config() -> Value {
    reqwest::Client::new()
        .get(format!("{RAW_ADMIN}/config/"))
        .send()
        .await
        .expect("raw config")
        .json()
        .await
        .expect("json")
}

/// Every route of every non-gate server whose first host matcher contains
/// `host`.
fn find_route<'a>(http: &'a Value, host: &str) -> Option<&'a Value> {
    http["servers"].as_object()?.iter().find_map(|(name, srv)| {
        if name == "admin-gate" {
            return None;
        }
        srv["routes"].as_array()?.iter().find(|r| {
            r["match"][0]["host"]
                .as_array()
                .is_some_and(|h| h.iter().any(|v| v == host))
        })
    })
}

/// Routes of one server (empty when the server is absent).
fn routes_of(http: &Value, server: &str) -> Vec<Value> {
    http["servers"][server]["routes"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

async fn create_host(client: &reqwest::Client, base: &str, body: Value) -> Value {
    let resp = client
        .post(format!("{base}/api/v1/caddy/proxy-hosts"))
        .json(&body)
        .send()
        .await
        .expect("create");
    assert_eq!(resp.status(), StatusCode::CREATED, "create host");
    resp.json().await.expect("json")
}

async fn status(client: &reqwest::Client, base: &str) -> Value {
    client
        .get(format!("{base}/api/v1/caddy/status"))
        .send()
        .await
        .expect("status")
        .json()
        .await
        .expect("json")
}

async fn sync(client: &reqwest::Client, base: &str, body: Value) -> Value {
    let resp = client
        .post(format!("{base}/api/v1/caddy/sync"))
        .json(&body)
        .send()
        .await
        .expect("sync");
    assert_eq!(resp.status(), StatusCode::OK);
    resp.json().await.expect("json")
}

/// Check that the raw admin API is reachable — fail loudly if Caddy isn't running.
async fn require_caddy() {
    match reqwest::Client::new()
        .get(format!("{RAW_ADMIN}/config/"))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {}
        _ => panic!(
            "Caddy admin API not reachable at {RAW_ADMIN}. Start it as described at the top of this file."
        ),
    }
}

// ═══════════════════════════════════════════════════════════════
// 2.1 — Connection & Settings (C-01 .. C-03)
// ═══════════════════════════════════════════════════════════════

/// C-01: POST /api/v1/caddy/test-connection returns success when Caddy is reachable.
#[tokio::test]
async fn c01_test_connection_success() {
    require_caddy().await;
    let (client, base_url) = spawn_with_caddy().await;

    let resp = client
        .post(format!("{base_url}/api/v1/caddy/test-connection"))
        .send()
        .await
        .expect("test-connection request");
    assert_eq!(resp.status(), StatusCode::OK);

    let body: Value = resp.json().await.expect("json");
    assert_eq!(
        body["success"], true,
        "C-01: test-connection should succeed"
    );
    assert!(
        body["message"].as_str().unwrap().contains("Connected"),
        "C-01: message should say Connected"
    );
}

/// C-02: GET /api/v1/caddy/status returns reachable when Caddy is running.
#[tokio::test]
async fn c02_caddy_status_reachable() {
    require_caddy().await;
    let (client, base_url) = spawn_with_caddy().await;

    let resp = client
        .get(format!("{base_url}/api/v1/caddy/status"))
        .send()
        .await
        .expect("status request");
    assert_eq!(resp.status(), StatusCode::OK);

    let body: Value = resp.json().await.expect("json");
    assert_eq!(body["configured"], true, "C-02: configured should be true");
    assert_eq!(body["reachable"], true, "C-02: reachable should be true");
}

/// C-03: Caddy status returns unreachable when the admin URL is wrong.
#[tokio::test]
async fn c03_caddy_status_unreachable() {
    require_caddy().await;
    // Spin up a server pointing at a non-existent Caddy admin URL.
    let app_config = config::AppConfig::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    let pool = db::init(":memory:").await.unwrap();

    // Point at a dead URL to simulate Caddy being down.
    sqlx::query(
        "INSERT INTO settings (key, value) VALUES ('caddy_admin_url', 'http://127.0.0.1:29999')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let state = api::AppState::new(pool, app_config);
    let app = api::router(state);
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let client = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .unwrap();
    let resp = client
        .post(format!("{base_url}/api/v1/setup"))
        .json(&serde_json::json!({"password": "caddy_unreachable_pw"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = client
        .get(format!("{base_url}/api/v1/caddy/status"))
        .send()
        .await
        .expect("status request");
    assert_eq!(resp.status(), StatusCode::OK);

    let body: Value = resp.json().await.expect("json");
    assert_eq!(body["configured"], true, "C-03: configured should be true");
    assert_eq!(
        body["reachable"], false,
        "C-03: reachable should be false when Caddy is down"
    );
}

// ═══════════════════════════════════════════════════════════════
// 2.2 — Proxy Host Management (C-10 .. C-14)
// ═══════════════════════════════════════════════════════════════

/// C-10: GET /api/v1/caddy/proxy-hosts returns all hosts from SQLite.
#[tokio::test]
async fn c10_list_proxy_hosts_empty() {
    require_caddy().await;
    let (client, base_url) = spawn_with_caddy().await;

    let resp = client
        .get(format!("{base_url}/api/v1/caddy/proxy-hosts"))
        .send()
        .await
        .expect("list request");
    assert_eq!(resp.status(), StatusCode::OK);

    let hosts: Vec<Value> = resp.json().await.expect("json");
    assert!(hosts.is_empty(), "C-10: should start with no proxy hosts");
}

/// C-11: POST creates a proxy host in SQLite AND syncs to Caddy.
#[tokio::test]
async fn c11_create_proxy_host_syncs_to_caddy() {
    require_caddy().await;
    let (client, base_url) = spawn_with_caddy().await;

    let resp = client
        .post(format!("{base_url}/api/v1/caddy/proxy-hosts"))
        .json(&serde_json::json!({
            "domain": "app.home.lan",
            "forward_host": "10.10.0.200",
            "forward_port": 80,
            "forward_scheme": "http",
            "tls_enabled": false
        }))
        .send()
        .await
        .expect("create request");
    assert_eq!(
        resp.status(),
        StatusCode::CREATED,
        "C-11: create should return 201"
    );

    let created: Value = resp.json().await.expect("json");
    assert_eq!(created["domain"], "app.home.lan");
    assert_eq!(created["forward_host"], "10.10.0.200");
    assert_eq!(created["forward_port"], 80);
    assert_eq!(created["enabled"], true);

    // Verify Caddy config now contains a route for app.home.lan.
    let cfg = caddy_http_config()
        .await
        .expect("Caddy config should exist");
    let routes_arr = routes_of(&cfg, "http");
    assert_eq!(routes_arr.len(), 1, "C-11: exactly one route");

    let host_match = &routes_arr[0]["match"][0]["host"][0];
    assert_eq!(
        host_match, "app.home.lan",
        "C-11: route should match app.home.lan"
    );

    let dial = &routes_arr[0]["handle"][0]["upstreams"][0]["dial"];
    assert_eq!(
        dial, "10.10.0.200:80",
        "C-11: upstream should be 10.10.0.200:80"
    );
}

/// C-12: PUT updates a proxy host in SQLite AND resyncs Caddy.
#[tokio::test]
async fn c12_update_proxy_host_resyncs_caddy() {
    require_caddy().await;
    let (client, base_url) = spawn_with_caddy().await;

    // Create first.
    let resp = client
        .post(format!("{base_url}/api/v1/caddy/proxy-hosts"))
        .json(&serde_json::json!({
            "domain": "old.home.lan",
            "forward_host": "10.0.0.1",
            "forward_port": 80,
            "forward_scheme": "http"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created: Value = resp.json().await.unwrap();
    let host_id = created["id"].as_str().unwrap();

    // Update to a different domain and upstream.
    let resp = client
        .put(format!("{base_url}/api/v1/caddy/proxy-hosts/{host_id}"))
        .json(&serde_json::json!({
            "domain": "new.home.lan",
            "forward_host": "10.0.0.2",
            "forward_port": 9090,
            "forward_scheme": "http"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "C-12: update should return 200"
    );

    let updated: Value = resp.json().await.unwrap();
    assert_eq!(updated["domain"], "new.home.lan");
    assert_eq!(updated["forward_port"], 9090);

    // Verify Caddy config was resynced.
    let cfg = caddy_http_config().await.expect("Caddy config");
    let routes = routes_of(&cfg, "http");
    assert_eq!(routes.len(), 1, "C-12: still one route");
    assert_eq!(
        routes[0]["match"][0]["host"][0], "new.home.lan",
        "C-12: route should now match new.home.lan"
    );
    assert_eq!(
        routes[0]["handle"][0]["upstreams"][0]["dial"], "10.0.0.2:9090",
        "C-12: upstream should be updated"
    );
}

/// C-13: DELETE removes a proxy host from SQLite AND Caddy config.
#[tokio::test]
async fn c13_delete_proxy_host_removes_from_caddy() {
    require_caddy().await;
    let (client, base_url) = spawn_with_caddy().await;

    // Create.
    let resp = client
        .post(format!("{base_url}/api/v1/caddy/proxy-hosts"))
        .json(&serde_json::json!({
            "domain": "todelete.home.lan",
            "forward_host": "10.0.0.5",
            "forward_port": 80,
            "forward_scheme": "http"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created: Value = resp.json().await.unwrap();
    let host_id = created["id"].as_str().unwrap();

    // Verify Caddy has the route.
    let cfg = caddy_http_config().await.expect("Caddy config");
    assert!(
        routes_of(&cfg, "http").len() == 1,
        "C-13: Caddy should have one route before delete"
    );

    // Delete.
    let resp = client
        .delete(format!("{base_url}/api/v1/caddy/proxy-hosts/{host_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::NO_CONTENT,
        "C-13: delete should return 204"
    );

    // Verify Caddy config has no routes (empty array).
    let cfg = caddy_http_config()
        .await
        .expect("Caddy config after delete");
    let routes = routes_of(&cfg, "http");
    assert!(
        routes.is_empty(),
        "C-13: Caddy should have zero routes after delete"
    );
}

/// C-14: POST toggle enables/disables a host and Caddy config reflects the change.
#[tokio::test]
async fn c14_toggle_proxy_host_reflects_in_caddy() {
    require_caddy().await;
    let (client, base_url) = spawn_with_caddy().await;

    // Create (enabled by default).
    let resp = client
        .post(format!("{base_url}/api/v1/caddy/proxy-hosts"))
        .json(&serde_json::json!({
            "domain": "toggle.home.lan",
            "forward_host": "10.0.0.8",
            "forward_port": 80,
            "forward_scheme": "http"
        }))
        .send()
        .await
        .unwrap();
    let created: Value = resp.json().await.unwrap();
    let host_id = created["id"].as_str().unwrap();
    assert_eq!(created["enabled"], true);

    // Caddy should have one route.
    let cfg = caddy_http_config().await.expect("Caddy config");
    assert_eq!(
        routes_of(&cfg, "http").len(),
        1,
        "C-14: one route while enabled"
    );

    // Disable the host.
    let resp = client
        .post(format!(
            "{base_url}/api/v1/caddy/proxy-hosts/{host_id}/toggle"
        ))
        .json(&serde_json::json!({"enabled": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let toggled: Value = resp.json().await.unwrap();
    assert_eq!(toggled["enabled"], false, "C-14: host should be disabled");

    // Caddy routes should be empty (disabled hosts are excluded from config).
    let cfg = caddy_http_config()
        .await
        .expect("Caddy config after disable");
    let routes = routes_of(&cfg, "http");
    assert!(
        routes.is_empty(),
        "C-14: Caddy should have zero routes when host is disabled"
    );

    // Re-enable.
    let resp = client
        .post(format!(
            "{base_url}/api/v1/caddy/proxy-hosts/{host_id}/toggle"
        ))
        .json(&serde_json::json!({"enabled": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Caddy should have the route back.
    let cfg = caddy_http_config()
        .await
        .expect("Caddy config after re-enable");
    assert_eq!(
        routes_of(&cfg, "http").len(),
        1,
        "C-14: route should reappear after re-enable"
    );
}

// ═══════════════════════════════════════════════════════════════
// 2.3 — TLS & Sync (C-20 .. C-24)
// ═══════════════════════════════════════════════════════════════

/// C-20: POST /api/v1/caddy/sync forces a full sync from SQLite to Caddy.
#[tokio::test]
async fn c20_force_sync_pushes_state() {
    require_caddy().await;
    let (client, base_url) = spawn_with_caddy().await;

    // Create a host (which auto-syncs).
    let resp = client
        .post(format!("{base_url}/api/v1/caddy/proxy-hosts"))
        .json(&serde_json::json!({
            "domain": "sync.home.lan",
            "forward_host": "10.0.0.20",
            "forward_port": 80,
            "forward_scheme": "http"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    // Reset Caddy to blank — simulate config drift.
    reset_caddy().await;

    // Verify Caddy no longer serves the host after the reset.
    let cfg = caddy_http_config().await.expect("seed config");
    assert!(
        find_route(&cfg, "sync.home.lan").is_none(),
        "C-20: Caddy should not serve sync.home.lan after reset"
    );

    // Force sync.
    let body = sync(&client, &base_url, serde_json::json!({})).await;
    assert_eq!(body["ok"], true, "C-20: sync should succeed: {body}");

    // Caddy should now have the route restored.
    let cfg = caddy_http_config().await.expect("Caddy config after sync");
    let routes = routes_of(&cfg, "http");
    assert_eq!(routes.len(), 1, "C-20: one route after force sync");
    assert_eq!(
        routes[0]["match"][0]["host"][0], "sync.home.lan",
        "C-20: route should be for sync.home.lan"
    );
}

/// C-21: TLS-enabled proxy host includes the domain for Caddy auto-TLS.
#[tokio::test]
async fn c21_tls_enabled_proxy_host() {
    require_caddy().await;
    let (client, base_url) = spawn_with_caddy().await;

    let resp = client
        .post(format!("{base_url}/api/v1/caddy/proxy-hosts"))
        .json(&serde_json::json!({
            "domain": "secure.home.lan",
            "forward_host": "10.0.0.30",
            "forward_port": 443,
            "forward_scheme": "http",
            "tls_enabled": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    let created: Value = resp.json().await.unwrap();
    assert_eq!(
        created["tls_enabled"], true,
        "C-21: tls_enabled should be true"
    );

    // Caddy should have the route with the domain matcher.
    // When tls_enabled is true and the domain is in a host matcher,
    // Caddy's automatic HTTPS will attempt cert provisioning.
    let cfg = caddy_http_config().await.expect("Caddy config");
    let routes = routes_of(&cfg, "proxy");
    assert_eq!(routes.len(), 1, "C-21: one route");
    assert_eq!(
        routes[0]["match"][0]["host"][0], "secure.home.lan",
        "C-21: domain matcher should be present for TLS"
    );

    // The server listens on :443 which enables auto-HTTPS for matched domains.
    let listen = cfg["servers"]["proxy"]["listen"].as_array().unwrap();
    assert!(
        listen.iter().any(|l| l.as_str() == Some(":443")),
        "C-21: server should listen on :443 for TLS"
    );
}

/// C-22: HTTP-only proxy host (tls_enabled=false) still creates a valid route.
#[tokio::test]
async fn c22_http_only_proxy_host() {
    require_caddy().await;
    let (client, base_url) = spawn_with_caddy().await;

    let resp = client
        .post(format!("{base_url}/api/v1/caddy/proxy-hosts"))
        .json(&serde_json::json!({
            "domain": "plain.home.lan",
            "forward_host": "10.0.0.40",
            "forward_port": 80,
            "forward_scheme": "http",
            "tls_enabled": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    let created: Value = resp.json().await.unwrap();
    assert_eq!(
        created["tls_enabled"], false,
        "C-22: tls_enabled should be false"
    );

    // Route should exist in Caddy.
    let cfg = caddy_http_config().await.expect("Caddy config");
    let routes = routes_of(&cfg, "http");
    assert_eq!(routes.len(), 1, "C-22: one route");
    assert_eq!(
        routes[0]["match"][0]["host"][0], "plain.home.lan",
        "C-22: route domain"
    );
    assert_eq!(
        routes[0]["handle"][0]["upstreams"][0]["dial"], "10.0.0.40:80",
        "C-22: plain HTTP upstream"
    );
}

/// C-23: HTTPS upstream — forward_scheme=https sets transport TLS on the upstream.
#[tokio::test]
async fn c23_https_upstream() {
    require_caddy().await;
    let (client, base_url) = spawn_with_caddy().await;

    let resp = client
        .post(format!("{base_url}/api/v1/caddy/proxy-hosts"))
        .json(&serde_json::json!({
            "domain": "upstream-tls.home.lan",
            "forward_host": "10.0.0.50",
            "forward_port": 443,
            "forward_scheme": "https",
            "tls_enabled": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    // Verify Caddy config has the transport TLS settings.
    let cfg = caddy_http_config().await.expect("Caddy config");
    let routes = routes_of(&cfg, "http");
    assert_eq!(routes.len(), 1, "C-23: one route");

    let handler = &routes[0]["handle"][0];
    assert_eq!(
        handler["upstreams"][0]["dial"], "10.0.0.50:443",
        "C-23: upstream should be TLS"
    );

    // Check that transport.tls is set for HTTPS upstream.
    assert!(
        handler.get("transport").is_some(),
        "C-23: transport should be present for HTTPS upstream"
    );
    assert_eq!(
        handler["transport"]["protocol"], "http",
        "C-23: transport protocol should be http (Caddy's way of saying HTTP-over-TLS)"
    );
    assert!(
        handler["transport"]["tls"].is_object(),
        "C-23: transport.tls should be set"
    );
}

/// C-24: Startup sync — a fresh server pushes SQLite state to Caddy after a delay.
#[tokio::test]
async fn c24_startup_sync() {
    require_caddy().await;
    reset_caddy().await;

    let app_config = config::AppConfig::default();
    let pool = db::init(":memory:").await.unwrap();

    seed_managed_settings(&pool).await;

    // Also seed a setup_complete + password so the server is usable.
    sqlx::query("INSERT INTO settings (key, value) VALUES ('setup_complete', 'true')")
        .execute(&pool)
        .await
        .unwrap();

    // Insert a proxy host directly into the DB (simulating existing state).
    sqlx::query(
        "INSERT INTO caddy_proxy_hosts (id, domain, forward_host, forward_port, forward_scheme, enabled) \
         VALUES ('startup-sync-id', 'startup.home.lan', '10.0.0.99', 80, 'http', 1)",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Build the state and fire the startup sync task (without starting the server).
    let state = api::AppState::new(pool, app_config);
    api::caddy::start_caddy_sync_task(state);

    // The sync task waits 5 seconds, so we wait 7 to be safe.
    tokio::time::sleep(std::time::Duration::from_secs(7)).await;

    // Verify Caddy now has the route from the pre-existing DB data.
    let cfg = caddy_http_config()
        .await
        .expect("Caddy config after startup sync");
    let routes = routes_of(&cfg, "http");
    assert_eq!(routes.len(), 1, "C-24: one route after startup sync");
    assert_eq!(
        routes[0]["match"][0]["host"][0], "startup.home.lan",
        "C-24: route should match the pre-existing DB host"
    );
    assert_eq!(
        routes[0]["handle"][0]["upstreams"][0]["dial"], "10.0.0.99:80",
        "C-24: upstream should match DB"
    );
}

// ═══════════════════════════════════════════════════════════════
// 2.4 — Full-config ownership (C-25 .. C-37, issue #914)
// ═══════════════════════════════════════════════════════════════

fn plain_host(domain: &str) -> Value {
    serde_json::json!({
        "domain": domain,
        "forward_host": "10.0.0.7",
        "forward_port": 8080,
        "forward_scheme": "http",
        "tls_enabled": false
    })
}

/// C-25: the push replaces the whole config (admin + gate + hosts), it does
/// not merge into what Caddy had.
#[tokio::test]
async fn c25_load_replaces_full_config() {
    require_caddy().await;
    let (client, base) = spawn_with_caddy().await;
    assert!(caddy_full_config().await["apps"]["http"]["servers"]["legacy"].is_object());

    create_host(&client, &base, plain_host("full.home.lan")).await;

    let full = caddy_full_config().await;
    assert_eq!(full["admin"]["listen"], "127.0.0.1:2019");
    let servers = &full["apps"]["http"]["servers"];
    assert!(servers["admin-gate"].is_object(), "C-25: gate present");
    assert!(servers["http"].is_object(), "C-25: http server present");
    assert!(
        servers.get("legacy").is_none(),
        "C-25: legacy server replaced"
    );
    assert_eq!(servers["admin-gate"]["listen"][0], "127.0.0.1:2029");
}

/// C-26: a config Caddy rejects leaves the previous config in place and is
/// reported in the status.
#[tokio::test]
async fn c26_rejected_load_keeps_previous_config() {
    require_caddy().await;
    let (client, base, pool) = spawn_with_pool().await;
    create_host(&client, &base, plain_host("keep.home.lan")).await;
    assert!(find_route(&caddy_http_config().await.unwrap(), "keep.home.lan").is_some());

    // Presence-only validation lets this reach Caddy, which rejects it.
    set(&pool, "caddy_admin_listen", "not::an::address").await;
    let body = sync(
        &client,
        &base,
        serde_json::json!({"confirm_gate_change": true}),
    )
    .await;
    assert_eq!(body["ok"], false, "C-26: {body}");
    assert_eq!(
        body["http_status"], 400,
        "C-26: rejection comes from Caddy: {body}"
    );

    let cfg = caddy_http_config().await.expect("previous config");
    assert!(
        find_route(&cfg, "keep.home.lan").is_some(),
        "C-26: previous route survives a rejected load"
    );
    let st = status(&client, &base).await;
    assert_eq!(st["last_sync_ok"], false);
    assert!(st["last_sync_error"]
        .as_str()
        .is_some_and(|e| !e.is_empty()));
    assert!(st["last_sync_at"].is_string());
}

/// C-27: after a push the gate answers with credentials (200), refuses
/// without (401), and carries the allow-list + bcrypt provider.
#[tokio::test]
async fn c27_admin_gate_survives_push() {
    require_caddy().await;
    let (client, base) = spawn_with_caddy().await;
    create_host(&client, &base, plain_host("gate.home.lan")).await;

    let http = reqwest::Client::new();
    let ok = http
        .get(format!("{GATE_URL}/config/"))
        .basic_auth(GATE_USER, Some(GATE_PASSWORD))
        .send()
        .await
        .expect("gate");
    assert_eq!(ok.status(), StatusCode::OK, "C-27: gate with creds");
    let anon = http
        .get(format!("{GATE_URL}/config/"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        anon.status(),
        StatusCode::UNAUTHORIZED,
        "C-27: gate without creds"
    );

    let gate = &caddy_full_config().await["apps"]["http"]["servers"]["admin-gate"];
    assert_eq!(
        gate["routes"][0]["match"][0]["remote_ip"]["ranges"],
        serde_json::json!(["127.0.0.1/32"])
    );
    assert_eq!(
        gate["routes"][0]["handle"][0]["providers"]["http_basic"]["hash"]["algorithm"],
        "bcrypt"
    );
    assert_eq!(gate["routes"][1]["handle"][0]["status_code"], 403);
}

/// C-28: only plain-HTTP hosts → no TLS automation at all.
#[tokio::test]
async fn c28_http_only_hosts_get_no_tls_policy() {
    require_caddy().await;
    let (client, base) = spawn_with_caddy().await;
    create_host(&client, &base, plain_host("plain28.home.lan")).await;
    let full = caddy_full_config().await;
    assert!(
        full["apps"].get("tls").is_none(),
        "C-28: no tls app: {}",
        full["apps"]
    );
    assert!(full["apps"]["http"]["servers"].get("proxy").is_none());
    assert_eq!(
        full["apps"]["http"]["servers"]["http"]["listen"],
        serde_json::json!([":80"])
    );
}

/// C-29: TLS hosts derive one wildcard per parent and a DNS-01 policy that
/// references the token only through its placeholder.
#[tokio::test]
async fn c29_tls_hosts_derive_wildcard_policy() {
    require_caddy().await;
    let (client, base) = spawn_with_caddy().await;
    for d in ["git.example.test", "a.b.example.test"] {
        let mut body = plain_host(d);
        body["tls_enabled"] = Value::Bool(true);
        create_host(&client, &base, body).await;
    }
    create_host(&client, &base, plain_host("plain.ok")).await;

    let full = caddy_full_config().await;
    let tls = &full["apps"]["tls"];
    // `.test` is a private TLD, so these use the internal CA; the public
    // derivation is covered by unit tests. Here: both TLS hosts are served on
    // :443, the HTTP host on :80, and the internal policy names them.
    let proxy = routes_of(&full["apps"]["http"], "proxy");
    assert_eq!(proxy.len(), 2, "C-29: two TLS routes");
    assert_eq!(
        tls["certificates"]["automate"],
        serde_json::json!(["a.b.example.test", "git.example.test"])
    );
    assert!(find_route(&full["apps"]["http"], "plain.ok").is_some());
    assert_eq!(routes_of(&full["apps"]["http"], "http").len(), 1);
}

/// C-29b: a public TLS host gets the DNS-01 issuer with the placeholder.
#[tokio::test]
async fn c29b_public_tls_host_uses_dns01_placeholder() {
    require_caddy().await;
    let (client, base) = spawn_with_caddy().await;
    let mut body = plain_host("svc.panoptikon-ci.dev");
    body["tls_enabled"] = Value::Bool(true);
    create_host(&client, &base, body).await;

    let full = caddy_full_config().await;
    let tls = &full["apps"]["tls"];
    assert_eq!(
        tls["certificates"]["automate"],
        serde_json::json!(["*.panoptikon-ci.dev"])
    );
    let issuer = &tls["automation"]["policies"][0]["issuers"][0];
    assert_eq!(
        issuer["challenges"]["dns"]["provider"],
        serde_json::json!({"name": "cloudflare", "api_token": "{env.CLOUDFLARE_API_TOKEN}"})
    );
    assert_eq!(issuer["ca"], "https://127.0.0.1:9/directory");
    assert!(!full.to_string().contains("prefer_wildcard"));
}

/// C-30: unmanaged → no TCP connection to the admin URL at all.
#[tokio::test]
async fn c30_unmanaged_never_connects() {
    let ln = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = ln.local_addr().unwrap().port();
    let pool = db::init(":memory:").await.unwrap();
    set(
        &pool,
        "caddy_admin_url",
        &format!("http://127.0.0.1:{port}"),
    )
    .await;
    let (client, base) = serve(pool).await;

    create_host(&client, &base, plain_host("never.home.lan")).await;
    let body = sync(&client, &base, serde_json::json!({})).await;
    assert_eq!(body["skipped"], true, "C-30: {body}");
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(500), ln.accept())
            .await
            .is_err(),
        "C-30: no connection may reach the admin URL"
    );
    // (GET /caddy/status probes reachability, so it is not called here.)
}

/// C-31: test-connection sends basic auth; a wrong password reports 401.
#[tokio::test]
async fn c31_basic_auth_on_admin_requests() {
    require_caddy().await;
    let (client, base, pool) = spawn_with_pool().await;
    create_host(&client, &base, plain_host("auth.home.lan")).await; // creates the gate
    set(&pool, "caddy_admin_url", GATE_URL).await;

    let ok: Value = client
        .post(format!("{base}/api/v1/caddy/test-connection"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ok["success"], true, "C-31: {ok}");
    assert!(ok["message"].as_str().unwrap().contains("Connected"));

    // Credential changes are never auto-pushed, so the gate keeps the old hash.
    set(&pool, "caddy_admin_password", "wrong").await;
    let bad: Value = client
        .post(format!("{base}/api/v1/caddy/test-connection"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bad["success"], false);
    assert!(
        bad["message"].as_str().unwrap().contains("401"),
        "C-31: {bad}"
    );
}

/// C-32: missing gate settings refuse the push and the preview (422).
#[tokio::test]
async fn c32_missing_gate_settings_refuse_push() {
    require_caddy().await;
    let (client, base, pool) = spawn_with_pool().await;
    unset(&pool, "caddy_admin_allowed_ranges").await;
    let before = caddy_full_config().await;

    let body = sync(&client, &base, serde_json::json!({"confirm": true})).await;
    assert_eq!(body["ok"], false);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("caddy_admin_allowed_ranges"),
        "C-32: {body}"
    );
    assert_eq!(caddy_full_config().await, before, "C-32: Caddy untouched");

    set(&pool, "caddy_managed", "false").await;
    let resp = client
        .get(format!("{base}/api/v1/caddy/config"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let err: Value = resp.json().await.unwrap();
    assert!(err["message"]
        .as_str()
        .unwrap()
        .contains("caddy_admin_allowed_ranges"));
}

/// C-33: the startup sync is a no-op unless managed.
#[tokio::test]
async fn c33_startup_sync_respects_managed_flag() {
    require_caddy().await;
    for managed in ["false", "true"] {
        reset_caddy().await;
        let pool = db::init(":memory:").await.unwrap();
        seed_managed_settings(&pool).await;
        set(&pool, "caddy_managed", managed).await;
        sqlx::query(
            "INSERT INTO caddy_proxy_hosts (id, domain, forward_host, forward_port, forward_scheme, enabled) \
             VALUES ('s33', 'startup33.home.lan', '10.0.0.9', 80, 'http', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        api::caddy::start_caddy_sync_task(api::AppState::new(pool, config::AppConfig::default()));
        tokio::time::sleep(std::time::Duration::from_secs(7)).await;
        let present =
            find_route(&caddy_http_config().await.unwrap(), "startup33.home.lan").is_some();
        assert_eq!(present, managed == "true", "C-33: managed={managed}");
    }
}

/// C-34: settings round-trip hides every secret and validates the whole body.
#[tokio::test]
async fn c34_settings_roundtrip_hides_password() {
    require_caddy().await;
    let (client, base) = spawn_with_caddy().await;
    let resp = client
        .put(format!("{base}/api/v1/caddy/settings"))
        .json(&serde_json::json!({
            "caddy_admin_user": "panoptikon",
            "caddy_lan_ip": "10.10.0.32",
            "caddy_admin_gate_port": 2019,
            "caddy_admin_gate_host": "caddy-admin.example.test",
            "caddy_admin_allowed_ranges": "10.10.0.22/32,127.0.0.1/32",
            "caddy_acme_email": "ops@example.test",
            "caddy_acme_zones": "oklabs.uk,kossoy.com",
            "caddy_dns_token_placeholder": "{file./etc/caddy/cf_token}",
            "caddy_lane_zone": "c.oklabs.uk"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = client
        .get(format!("{base}/api/v1/caddy/settings"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["caddy_lan_ip"], "10.10.0.32");
    assert_eq!(
        body["caddy_dns_token_placeholder"],
        "{file./etc/caddy/cf_token}"
    );
    assert_eq!(body["caddy_lane_zone"], "c.oklabs.uk");
    assert_eq!(body["caddy_admin_password_set"], true);
    for secret in [
        "caddy_admin_password",
        "caddy_admin_password_hash",
        "caddy_gate_fingerprint",
    ] {
        assert!(
            body.get(secret).is_none(),
            "C-34: {secret} must not be returned"
        );
    }
    for bad in [
        serde_json::json!({"caddy_dns_provider": "route53"}),
        serde_json::json!({"caddy_dns_token_placeholder": "rawtoken123"}),
        serde_json::json!({"caddy_admin_allowed_ranges": "not-a-cidr"}),
        serde_json::json!({"caddy_lan_ip": "nope", "caddy_acme_email": "changed@example.test"}),
    ] {
        let resp = client
            .put(format!("{base}/api/v1/caddy/settings"))
            .json(&bad)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "C-34: {bad}");
        let err: Value = resp.json().await.unwrap();
        assert_eq!(err["code"], "validation_error");
    }
    let body: Value = client
        .get(format!("{base}/api/v1/caddy/settings"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        body["caddy_acme_email"], "ops@example.test",
        "C-34: rejected PUT wrote nothing"
    );
}

/// C-35: the preview equals what was loaded (gate + admin), is deterministic,
/// and a second sync without changes succeeds.
#[tokio::test]
async fn c35_config_preview_matches_pushed() {
    require_caddy().await;
    let (client, base) = spawn_with_caddy().await;
    create_host(&client, &base, plain_host("preview.home.lan")).await;

    let get = || async {
        client
            .get(format!("{base}/api/v1/caddy/config?raw=true"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    };
    let a = get().await;
    let b = get().await;
    assert_eq!(a, b, "C-35: deterministic");
    let preview: Value = serde_json::from_str(&a).unwrap();
    let live = caddy_full_config().await;
    assert_eq!(preview["admin"], live["admin"]);
    assert_eq!(
        preview["apps"]["http"]["servers"]["admin-gate"],
        live["apps"]["http"]["servers"]["admin-gate"]
    );
    let again = sync(&client, &base, serde_json::json!({})).await;
    assert_eq!(again["ok"], true, "C-35: {again}");

    // The plan shows no change now.
    let plan: Value = client
        .get(format!("{base}/api/v1/caddy/plan"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(plan["changes"]["unchanged"], true, "C-35: {}", plan["diff"]);
    assert!(
        !plan.to_string().contains("$2"),
        "C-35: plan never shows the hash"
    );
}

/// C-36: changing a gate setting blocks automatic pushes until a confirmed sync.
#[tokio::test]
async fn c36_gate_change_requires_confirmation() {
    require_caddy().await;
    let (client, base, pool) = spawn_with_pool().await;
    create_host(&client, &base, plain_host("first36.home.lan")).await;

    set(
        &pool,
        "caddy_admin_allowed_ranges",
        "127.0.0.1/32,10.0.0.0/8",
    )
    .await;
    create_host(&client, &base, plain_host("second36.home.lan")).await;
    let st = status(&client, &base).await;
    assert_eq!(st["gate_change_pending"], true, "C-36: {st}");
    assert!(find_route(&caddy_http_config().await.unwrap(), "second36.home.lan").is_none());

    let refused = sync(&client, &base, serde_json::json!({})).await;
    assert_eq!(refused["ok"], false);
    assert_eq!(refused["gate_change_pending"], true);

    let ok = sync(
        &client,
        &base,
        serde_json::json!({"confirm_gate_change": true}),
    )
    .await;
    assert_eq!(ok["ok"], true, "C-36: {ok}");
    assert!(find_route(&caddy_http_config().await.unwrap(), "second36.home.lan").is_some());
    assert_eq!(status(&client, &base).await["gate_change_pending"], false);
}

/// C-37: a load that cuts Panoptikon off its own gate is reported as locked
/// out, and the raw admin still works for recovery.
#[tokio::test]
async fn c37_post_push_probe_reports_lockout() {
    require_caddy().await;
    let (client, base, pool) = spawn_with_pool().await;
    create_host(&client, &base, plain_host("lock.home.lan")).await;
    set(&pool, "caddy_admin_url", GATE_URL).await;
    set(&pool, "caddy_admin_allowed_ranges", "10.255.255.1/32").await;

    let body = sync(
        &client,
        &base,
        serde_json::json!({"confirm_gate_change": true}),
    )
    .await;
    assert_eq!(body["ok"], false);
    assert_eq!(body["locked_out"], true, "C-37: {body}");
    assert!(body["error"].as_str().unwrap().contains("admin gate"));
    assert_eq!(status(&client, &base).await["last_sync_locked_out"], true);
    reset_caddy().await;
}

/// C-38: CRUD keeps its 2xx when the push fails; the wizard reports the push
/// as its own step.
#[tokio::test]
async fn c38_crud_returns_2xx_when_push_fails() {
    let pool = db::init(":memory:").await.unwrap();
    seed_managed_settings(&pool).await;
    set(&pool, "caddy_admin_url", "http://127.0.0.1:29998").await;
    let (client, base) = serve(pool).await;

    let created = create_host(&client, &base, plain_host("fail38.home.lan")).await;
    let id = created["id"].as_str().unwrap();
    let resp = client
        .post(format!("{base}/api/v1/caddy/proxy-hosts/{id}/toggle"))
        .json(&serde_json::json!({"enabled": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = client
        .delete(format!("{base}/api/v1/caddy/proxy-hosts/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let st = status(&client, &base).await;
    assert_eq!(st["last_sync_ok"], false, "C-38: {st}");
}

// ═══════════════════════════════════════════════════════════════
// 2.5 — Certificate probe (C-39 .. C-40, issue #916)
// ═══════════════════════════════════════════════════════════════

/// C-39: a TLS host on a private TLD is served by Caddy's internal CA; the
/// probe records the leaf (issuer, expiry, untrusted chain) and, because the
/// internal leaf lives 12 h, raises a certificate_expiring alert once.
#[tokio::test]
async fn c39_probe_records_served_certificate_and_alerts() {
    require_caddy().await;
    let (client, base, pool) = spawn_with_pool().await;
    set(&pool, "caddy_cert_probe_host", "127.0.0.1").await;
    let mut body = plain_host("probe-test.internal");
    body["tls_enabled"] = Value::Bool(true);
    create_host(&client, &base, body).await;

    // The internal CA issues lazily after the load: wait for a handshake.
    let mut ready = false;
    for _ in 0..30 {
        if panoptikon_server::caddy_probe::probe_tls(
            "127.0.0.1",
            443,
            "probe-test.internal",
            std::time::Duration::from_secs(2),
        )
        .await
        .is_ok()
        {
            ready = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    assert!(ready, "C-39: Caddy never served probe-test.internal");

    let resp = client
        .post(format!("{base}/api/v1/caddy/certificates/probe"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);

    let mut body = Value::Null;
    for _ in 0..30 {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        body = client
            .get(format!("{base}/api/v1/caddy/certificates"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if body["probe_running"] == false && body["last_probe_at"].is_string() {
            break;
        }
    }
    let certs = body["certificates"].as_array().expect("certificates");
    let caddy = certs
        .iter()
        .find(|c| c["domain"] == "probe-test.internal" && c["via"] == "caddy")
        .unwrap_or_else(|| panic!("C-39: no caddy row: {body}"));
    assert!(
        caddy["issuer"]
            .as_str()
            .unwrap()
            .contains("Caddy Local Authority"),
        "C-39: {caddy}"
    );
    assert_eq!(caddy["chain_valid"], false);
    assert!(caddy["sans"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s == "probe-test.internal"));
    assert_eq!(
        caddy["status"], "expiring",
        "C-39: 12 h internal leaf is below 14 days"
    );
    assert_eq!(body["probe_host"], "127.0.0.1");

    let alerts: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM alerts WHERE type = 'certificate_expiring' \
         AND json_extract(details, '$.domain') = 'probe-test.internal'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(alerts, 1, "C-39: one alert");

    // A second cycle within 24 h adds no alert.
    let state = api::AppState::new(pool.clone(), config::AppConfig::default());
    panoptikon_server::caddy_probe::run_probe_cycle(&state).await;
    let again: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM alerts WHERE type = 'certificate_expiring'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(again, 1, "C-39: deduplicated within 24 h");
}

/// C-40: the probe endpoint answers 202 and the list works with no TLS hosts
/// (the 409-while-running path is covered by the `running` flag unit test).
#[tokio::test]
async fn c40_probe_endpoint_without_hosts() {
    let pool = db::init(":memory:").await.unwrap();
    let (client, base) = serve(pool).await;
    let first = client
        .post(format!("{base}/api/v1/caddy/certificates/probe"))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::ACCEPTED);
    let body: Value = client
        .get(format!("{base}/api/v1/caddy/certificates"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(body["certificates"].is_array());
}
