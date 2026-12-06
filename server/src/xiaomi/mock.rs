//! In-process mock of the MiWiFi HTTP API for tests.
//!
//! Serves the login flow and a few authenticated endpoints on a random
//! loopback port and counts logins, so tests can assert how often a caller
//! really authenticates against the router.

use axum::{
    body::Bytes,
    http::{Method, Uri},
    response::{Html, IntoResponse, Response},
    Json, Router,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct MockState {
    /// Successful logins (tokens issued).
    logins: AtomicUsize,
    /// All POSTs to the login endpoint, successful or not.
    login_attempts: AtomicUsize,
    /// Calls to authenticated endpoints, any token.
    authed_calls: AtomicUsize,
    reject_logins: AtomicBool,
    valid_token: Mutex<Option<String>>,
    /// `wifi_detail_all` interfaces (healthy desired state by default).
    radios: Mutex<Vec<Value>>,
    mlo_enable: Mutex<String>,
    uptime_s: Mutex<f64>,
    /// `hardware.mac` in the authenticated `misystem/status` (absent: none).
    status_mac: Mutex<Option<String>>,
    /// `topo_graph` payload (`graph` object); `None` answers 404.
    topo: Mutex<Option<Value>>,
    /// Decoded forms of every `set_wifi` POST.
    set_wifi_calls: Mutex<Vec<HashMap<String, String>>>,
    reboots: AtomicUsize,
    /// Hardware model reported by the unauthenticated `init_info`.
    hardware: Mutex<Option<String>>,
    /// Reject SHA256 (`logtype=2`) logins like the BE3600; plain works.
    reject_sha256: AtomicBool,
    /// Authed endpoints that answer code 401 to any token.
    rejecting_paths: Mutex<Vec<String>>,
    /// Authed endpoints answering HTTP 500 with this body.
    error_body: Mutex<Option<(String, String)>>,
    /// Leave `upTime` out of `misystem/status`.
    omit_uptime: AtomicBool,
    /// After a reboot, report the old uptime for this many status calls.
    stale_uptime_reads: AtomicUsize,
    pre_reboot_uptime: Mutex<f64>,
    /// After `set_wifi`, answer this many `wifi_detail_all` reads with an
    /// empty list.
    empty_radio_reads: AtomicUsize,
    empty_radios_after_set: AtomicUsize,
    /// Authed endpoint whose requests are held until released.
    hold_endpoint: Mutex<Option<String>>,
    /// Senders releasing held requests, in arrival order (`None` = released).
    held: Mutex<Vec<Option<tokio::sync::oneshot::Sender<()>>>>,
    /// Stop holding: release everything now and later.
    release_all: AtomicBool,
    /// Answer login POSTs with a 307 to this URL.
    login_redirect: Mutex<Option<String>>,
    /// Logins after a reboot that answer slowly, and how slowly.
    slow_logins: AtomicUsize,
    slow_login_ms: AtomicUsize,
}

fn healthy_radios() -> Vec<Value> {
    vec![
        json!({"ifname": "wl0", "status": "1", "bandwidth": "160", "channel": "40",
               "channelInfo": {"channel": "40"}, "txpwr": "max", "ssid": "Mock Mesh",
               "encryption": "psk2", "password": "mock-psk"}),
        json!({"ifname": "wl1", "status": "1", "bandwidth": "20", "channel": "0",
               "channelInfo": {"channel": "6"}, "txpwr": "max", "ssid": "Mock Mesh",
               "encryption": "psk2", "password": "mock-psk"}),
    ]
}

pub(crate) struct MockMiwifi {
    /// `host:port` to use as the router IP setting.
    pub addr: String,
    state: Arc<MockState>,
}

impl MockMiwifi {
    pub async fn start() -> Self {
        let state = Arc::new(MockState::default());
        *state.radios.lock().unwrap() = healthy_radios();
        *state.mlo_enable.lock().unwrap() = "0".to_string();
        *state.uptime_s.lock().unwrap() = 86_400.0;
        *state.hardware.lock().unwrap() = Some("RD15".to_string());
        let handler_state = state.clone();
        let app = Router::new().fallback(move |method: Method, uri: Uri, body: Bytes| {
            let state = handler_state.clone();
            async move {
                hold_if_requested(&state, uri.path()).await;
                slow_login_if_requested(&state, uri.path()).await;
                let is_status = uri.path().ends_with("/misystem/status");
                let response = handle(&state, method, uri, body);
                if is_status {
                    hold_if_requested(&state, "status-response").await;
                }
                response
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock MiWiFi");
        let addr = listener.local_addr().expect("mock addr").to_string();
        tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        Self { addr, state }
    }

    pub fn logins(&self) -> usize {
        self.state.logins.load(Ordering::SeqCst)
    }

    pub fn login_attempts(&self) -> usize {
        self.state.login_attempts.load(Ordering::SeqCst)
    }

    pub fn authed_calls(&self) -> usize {
        self.state.authed_calls.load(Ordering::SeqCst)
    }

    /// Forget the issued token, as a router does after a reboot or session purge.
    pub fn revoke_token(&self) {
        *self.state.valid_token.lock().unwrap() = None;
    }

    /// Make every login fail (wrong password).
    pub fn reject_logins(&self) {
        self.state.reject_logins.store(true, Ordering::SeqCst);
    }

    /// Override one field of a radio interface (`wl0` 5 GHz, `wl1` 2.4 GHz).
    pub fn set_radio(&self, ifname: &str, field: &str, value: &str) {
        let mut radios = self.state.radios.lock().unwrap();
        for r in radios.iter_mut() {
            if r["ifname"] == ifname {
                if field == "channel" {
                    r["channelInfo"]["channel"] = json!(value);
                }
                r[field] = json!(value);
            }
        }
    }

    pub fn radio(&self, ifname: &str, field: &str) -> Option<String> {
        let radios = self.state.radios.lock().unwrap();
        radios
            .iter()
            .find(|r| r["ifname"] == ifname)
            .and_then(|r| r[field].as_str().map(str::to_string))
    }

    pub fn set_mlo(&self, value: &str) {
        *self.state.mlo_enable.lock().unwrap() = value.to_string();
    }

    pub fn set_uptime(&self, seconds: f64) {
        *self.state.uptime_s.lock().unwrap() = seconds;
    }

    /// Report this MAC as `hardware.mac` in `misystem/status` (`None`: omit).
    pub fn set_status_mac(&self, mac: Option<&str>) {
        *self.state.status_mac.lock().unwrap() = mac.map(str::to_string);
    }

    /// Serve `topo_graph` with this `graph` object.
    pub fn set_topology(&self, graph: Value) {
        *self.state.topo.lock().unwrap() = Some(graph);
    }

    pub fn set_wifi_calls(&self) -> Vec<HashMap<String, String>> {
        self.state.set_wifi_calls.lock().unwrap().clone()
    }

    pub fn reboots(&self) -> usize {
        self.state.reboots.load(Ordering::SeqCst)
    }

    /// Hardware model in the unauthenticated `init_info` (`None`: 404).
    pub fn set_hardware(&self, hw: Option<&str>) {
        *self.state.hardware.lock().unwrap() = hw.map(str::to_string);
    }

    /// Behave like the BE3600: SHA256 logins fail, plain logins work.
    pub fn reject_sha256_logins(&self) {
        self.state.reject_sha256.store(true, Ordering::SeqCst);
    }

    /// Make an authed endpoint reject every token (code 401).
    pub fn reject_path(&self, endpoint: &str) {
        self.state
            .rejecting_paths
            .lock()
            .unwrap()
            .push(endpoint.to_string());
    }

    /// Make an authed endpoint fail with HTTP 500 and this body.
    pub fn fail_path_with_body(&self, endpoint: &str, body: &str) {
        *self.state.error_body.lock().unwrap() = Some((endpoint.to_string(), body.to_string()));
    }

    pub fn omit_uptime(&self) {
        self.state.omit_uptime.store(true, Ordering::SeqCst);
    }

    /// After the next reboot, keep reporting the old uptime `n` times.
    pub fn stale_uptime_after_reboot(&self, n: usize) {
        self.state.stale_uptime_reads.store(n, Ordering::SeqCst);
    }

    /// Remove a radio interface from `wifi_detail_all` (partial answer).
    pub fn remove_iface(&self, ifname: &str) {
        self.state
            .radios
            .lock()
            .unwrap()
            .retain(|r| r["ifname"] != ifname);
    }

    /// Delay the next `n` logins after a reboot by `ms` milliseconds.
    pub fn slow_logins_after_reboot(&self, n: usize, ms: u64) {
        self.state.slow_logins.store(n, Ordering::SeqCst);
        self.state
            .slow_login_ms
            .store(ms as usize, Ordering::SeqCst);
    }

    /// Hold every request to this endpoint (`xqsystem/login` included) until
    /// [`Self::release`].
    pub fn hold_path(&self, endpoint: &str) {
        *self.state.hold_endpoint.lock().unwrap() = Some(endpoint.to_string());
    }

    /// Requests held so far (released or not), in arrival order.
    pub fn held_count(&self) -> usize {
        self.state.held.lock().unwrap().len()
    }

    /// Let the `i`-th held request (arrival order) get its answer.
    pub fn release(&self, i: usize) {
        if let Some(tx) = self
            .state
            .held
            .lock()
            .unwrap()
            .get_mut(i)
            .and_then(Option::take)
        {
            let _ = tx.send(());
        }
    }

    /// Stop holding new requests; requests already held stay held.
    pub fn stop_holding(&self) {
        *self.state.hold_endpoint.lock().unwrap() = None;
    }

    /// Stop holding and release everything still waiting.
    pub fn release_all(&self) {
        self.state.release_all.store(true, Ordering::SeqCst);
        for tx in self.state.held.lock().unwrap().iter_mut() {
            if let Some(tx) = tx.take() {
                let _ = tx.send(());
            }
        }
    }

    /// Answer every login POST with a 307 redirect to `url`.
    pub fn redirect_logins_to(&self, url: &str) {
        *self.state.login_redirect.lock().unwrap() = Some(url.to_string());
    }

    /// Stop serving `topo_graph` (404), like an unreachable primary API.
    pub fn clear_topology(&self) {
        *self.state.topo.lock().unwrap() = None;
    }

    /// After each `set_wifi`, answer `n` radio reads with an empty list.
    pub fn empty_radios_after_set(&self, n: usize) {
        self.state.empty_radios_after_set.store(n, Ordering::SeqCst);
    }
}

async fn hold_if_requested(state: &MockState, path: &str) {
    let held = state
        .hold_endpoint
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|e| path.ends_with(e.as_str()));
    if !held || state.release_all.load(Ordering::SeqCst) {
        return;
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    state.held.lock().unwrap().push(Some(tx));
    let _ = rx.await;
}

async fn slow_login_if_requested(state: &MockState, path: &str) {
    if path != "/cgi-bin/luci/api/xqsystem/login" || state.reboots.load(Ordering::SeqCst) == 0 {
        return;
    }
    let n = state.slow_logins.load(Ordering::SeqCst);
    if n == 0 {
        return;
    }
    state.slow_logins.store(n - 1, Ordering::SeqCst);
    let ms = state.slow_login_ms.load(Ordering::SeqCst) as u64;
    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
}

/// Minimal `application/x-www-form-urlencoded` decoder for test bodies.
fn decode_form(body: &[u8]) -> HashMap<String, String> {
    fn unescape(s: &str) -> String {
        let bytes = s.replace('+', " ").into_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                let hex = String::from_utf8_lossy(&bytes[i + 1..i + 3]).into_owned();
                if let Ok(v) = u8::from_str_radix(&hex, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }
    String::from_utf8_lossy(body)
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            (unescape(k), unescape(v))
        })
        .collect()
}

fn handle(state: &MockState, method: Method, uri: Uri, body: Bytes) -> Response {
    let path = uri.path();

    if path == "/cgi-bin/luci/api/xqsystem/init_info" {
        return match state.hardware.lock().unwrap().clone() {
            Some(hw) => {
                Json(json!({"code": 0, "hardware": hw, "routername": "Mock"})).into_response()
            }
            None => (axum::http::StatusCode::NOT_FOUND, "not found").into_response(),
        };
    }

    if path == "/cgi-bin/luci/api/misystem/topo_graph" {
        return match state.topo.lock().unwrap().clone() {
            Some(graph) => Json(json!({"code": 0, "graph": graph})).into_response(),
            None => (axum::http::StatusCode::NOT_FOUND, "not found").into_response(),
        };
    }

    if path == "/cgi-bin/luci/web/home" {
        return Html(
            r#"<script>var key = "a2ffa5c9be07488bbb04a3a47d3c5f6a";
               var deviceId = "AA:BB:CC:DD:EE:FF";</script>"#,
        )
        .into_response();
    }

    if path == "/cgi-bin/luci/api/xqsystem/login" && method == Method::POST {
        state.login_attempts.fetch_add(1, Ordering::SeqCst);
        if let Some(url) = state.login_redirect.lock().unwrap().clone() {
            return (
                axum::http::StatusCode::TEMPORARY_REDIRECT,
                [(axum::http::header::LOCATION, url)],
            )
                .into_response();
        }
        if state.reject_logins.load(Ordering::SeqCst) {
            return Json(json!({"code": 401, "msg": "not auth"})).into_response();
        }
        let form = decode_form(&body);
        if state.reject_sha256.load(Ordering::SeqCst)
            && form.get("logtype").map(String::as_str) == Some("2")
        {
            return Json(json!({"code": 401, "msg": "not auth"})).into_response();
        }
        let n = state.logins.fetch_add(1, Ordering::SeqCst) + 1;
        let token = format!("tok{n}");
        *state.valid_token.lock().unwrap() = Some(token.clone());
        return Json(json!({"code": 0, "token": token})).into_response();
    }

    if let Some(rest) = path.strip_prefix("/cgi-bin/luci/;stok=") {
        state.authed_calls.fetch_add(1, Ordering::SeqCst);
        let (token, endpoint) = rest.split_once("/api/").unwrap_or((rest, ""));
        let valid = state.valid_token.lock().unwrap().as_deref() == Some(token);
        if !valid
            || state
                .rejecting_paths
                .lock()
                .unwrap()
                .iter()
                .any(|p| p == endpoint)
        {
            return Json(json!({"code": 401, "msg": "Invalid token"})).into_response();
        }
        if let Some((p, body)) = state.error_body.lock().unwrap().clone() {
            if p == endpoint {
                return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, body).into_response();
            }
        }
        return match endpoint {
            "misystem/devicelist" => Json(json!({
                "code": 0,
                "list": [
                    {"mac": "AA:BB:CC:00:00:01", "name": "Kitchen-Tablet", "online": 1, "ip": [{"ip": "10.0.0.21"}]},
                    {"mac": "AA:BB:CC:00:00:02", "name": "Hall-TV", "online": 1, "ip": [{"ip": "10.0.0.22"}]}
                ]
            }))
            .into_response(),
            "misystem/status" => {
                let mut up = *state.uptime_s.lock().unwrap();
                let stale = state.stale_uptime_reads.load(Ordering::SeqCst);
                if stale > 0 && state.reboots.load(Ordering::SeqCst) > 0 {
                    state.stale_uptime_reads.store(stale - 1, Ordering::SeqCst);
                    up = *state.pre_reboot_uptime.lock().unwrap();
                }
                let mut v = json!({"code": 0, "mem": {"usage": 0.5}, "cpu": {"load": 0.1}});
                if !state.omit_uptime.load(Ordering::SeqCst) {
                    v["upTime"] = json!(format!("{up:.2}"));
                }
                if let Some(mac) = state.status_mac.lock().unwrap().clone() {
                    v["hardware"] = json!({"mac": mac, "platform": "RD15"});
                }
                Json(v).into_response()
            }
            "xqnetwork/wifi_detail_all" => {
                let empty = state.empty_radio_reads.load(Ordering::SeqCst);
                if empty > 0 {
                    state.empty_radio_reads.store(empty - 1, Ordering::SeqCst);
                    return Json(json!({"code": 0, "info": []})).into_response();
                }
                Json(json!({"code": 0, "info": *state.radios.lock().unwrap()})).into_response()
            }
            "xqnetwork/wifi_connect_devices" => Json(json!({
                "code": 0,
                "list": [
                    {"mac": "AA:BB:CC:00:00:03", "ip": "10.0.0.23", "name": "laptop", "signal": -55, "band": "5G"}
                ]
            }))
            .into_response(),
            "xqnetwork/get_hostap_mlo" => Json(json!({
                "code": 0,
                "mlo_enable": *state.mlo_enable.lock().unwrap()
            }))
            .into_response(),
            "xqnetwork/set_wifi" if method == Method::POST => {
                let form = decode_form(&body);
                let ifname = match form.get("wifiIndex").map(String::as_str) {
                    Some("2") => "wl0",
                    Some("1") => "wl1",
                    _ => "",
                };
                {
                    let mut radios = state.radios.lock().unwrap();
                    for r in radios.iter_mut() {
                        if r["ifname"] == ifname {
                            let get = |k: &str| form.get(k).cloned().unwrap_or_default();
                            r["status"] = json!(get("on"));
                            r["bandwidth"] = json!(get("bandwidth"));
                            r["channel"] = json!(get("channel"));
                            r["channelInfo"]["channel"] = json!(get("channel"));
                            r["txpwr"] = json!(get("txpwr"));
                        }
                    }
                }
                state.set_wifi_calls.lock().unwrap().push(form);
                state.empty_radio_reads.store(
                    state.empty_radios_after_set.load(Ordering::SeqCst),
                    Ordering::SeqCst,
                );
                Json(json!({"code": 0})).into_response()
            }
            "xqsystem/reboot" if method == Method::POST => {
                state.reboots.fetch_add(1, Ordering::SeqCst);
                let old = *state.uptime_s.lock().unwrap();
                *state.pre_reboot_uptime.lock().unwrap() = old;
                *state.uptime_s.lock().unwrap() = 5.0;
                // A rebooted router forgets its sessions.
                *state.valid_token.lock().unwrap() = None;
                Json(json!({"code": 0})).into_response()
            }
            // Any other endpoint answers with a non-auth error code.
            _ => Json(json!({"code": 1523, "msg": "unsupported"})).into_response(),
        };
    }

    (axum::http::StatusCode::NOT_FOUND, "not found").into_response()
}
