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
    /// `topo_graph` payload (`graph` object); `None` answers 404.
    topo: Mutex<Option<Value>>,
    /// Decoded forms of every `set_wifi` POST.
    set_wifi_calls: Mutex<Vec<HashMap<String, String>>>,
    reboots: AtomicUsize,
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
        let handler_state = state.clone();
        let app = Router::new().fallback(move |method: Method, uri: Uri, body: Bytes| {
            let state = handler_state.clone();
            async move { handle(&state, method, uri, body) }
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
        if state.reject_logins.load(Ordering::SeqCst) {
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
        if !valid {
            return Json(json!({"code": 401, "msg": "Invalid token"})).into_response();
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
            "misystem/status" => Json(json!({
                "code": 0,
                "upTime": format!("{:.2}", *state.uptime_s.lock().unwrap()),
                "mem": {"usage": 0.5},
                "cpu": {"load": 0.1}
            }))
            .into_response(),
            "xqnetwork/wifi_detail_all" => {
                Json(json!({"code": 0, "info": *state.radios.lock().unwrap()})).into_response()
            }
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
                Json(json!({"code": 0})).into_response()
            }
            "xqsystem/reboot" if method == Method::POST => {
                state.reboots.fetch_add(1, Ordering::SeqCst);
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
