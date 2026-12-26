//! Tunnel route writes through the real router, against a fake Cloudflare API.
//! They compare the complete configuration before and after a write.

use std::sync::{Arc, Mutex};

use axum::{
    body::Body,
    extract::{Query, State},
    http::{Method, Request, StatusCode},
    routing::{get, put},
    Json, Router,
};
use serde_json::{json, Value};
use tokio::{sync::Notify, time::Duration};
use tower::Service;

use super::{take_turn, WriteTurn};
use crate::api::{AppError, AppState};

type Change = Box<dyn FnOnce(&mut Value) + Send>;

struct Fake {
    /// Answer to a read of the configuration. A write replaces its `config`.
    read: Mutex<(StatusCode, Value)>,
    /// Answer to a write, when it is not accepted.
    refuse_write: Mutex<Option<(StatusCode, Value)>>,
    config_src: &'static str,
    /// Bodies of all configuration writes.
    writes: Mutex<Vec<Value>>,
    /// All requests for zones and DNS records.
    dns: Mutex<Vec<String>>,
    /// Account that owns the zone `example.com`.
    zone_account: Mutex<&'static str>,
    /// Records of the zone. `None` stands for one proxied CNAME to the tunnel for
    /// every host.
    records: Mutex<Option<Value>>,
    /// Method and body of all DNS writes.
    dns_writes: Mutex<Vec<(Method, Value)>>,
    /// A change made in the dashboard while Panoptikon looks at DNS.
    dashboard: Mutex<Option<Change>>,
    /// Set to hold a write until the test lets it go.
    hold: Mutex<Option<Arc<Notify>>>,
    write_arrived: Notify,
}

async fn read_config(State(fake): State<Arc<Fake>>) -> (StatusCode, Json<Value>) {
    let (status, body) = fake.read.lock().unwrap().clone();
    (status, Json(body))
}

async fn write_config(
    State(fake): State<Arc<Fake>>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    fake.write_arrived.notify_one();
    let hold = fake.hold.lock().unwrap().take();
    if let Some(hold) = hold {
        hold.notified().await;
    }
    fake.writes.lock().unwrap().push(body.clone());
    if let Some((status, body)) = fake.refuse_write.lock().unwrap().clone() {
        return (status, Json(body));
    }
    let answer = json!({ "success": true, "result": { "config": body["config"] } });
    *fake.read.lock().unwrap() = (StatusCode::OK, answer.clone());
    (StatusCode::OK, Json(answer))
}

#[derive(serde::Deserialize)]
struct Name {
    name: String,
    #[serde(rename = "account.id")]
    account: Option<String>,
}

async fn zones(State(fake): State<Arc<Fake>>, Query(query): Query<Name>) -> Json<Value> {
    fake.dns
        .lock()
        .unwrap()
        .push(format!("zone {}", query.name));
    if let Some(change) = fake.dashboard.lock().unwrap().take() {
        change(&mut fake.read.lock().unwrap().1["result"]["config"]);
    }
    let owner = *fake.zone_account.lock().unwrap();
    let asked = query.account.as_deref().is_none_or(|id| id == owner);
    let zones = if query.name == "example.com" && asked {
        json!([{ "id": "zone", "name": "example.com" }])
    } else {
        json!([])
    };
    Json(json!({ "success": true, "result": zones }))
}

async fn dns_records(State(fake): State<Arc<Fake>>, Query(query): Query<Name>) -> Json<Value> {
    fake.dns
        .lock()
        .unwrap()
        .push(format!("records {}", query.name));
    let records = fake.records.lock().unwrap().clone();
    let mut records = records.unwrap_or_else(|| cname(&query.name, true));
    let own = |record: &Value| record["name"] == query.name.as_str();
    records.as_array_mut().unwrap().retain(own);
    Json(json!({ "success": true, "result": records }))
}

fn cname(name: &str, proxied: bool) -> Value {
    json!([{
        "id": "record", "type": "CNAME", "name": name,
        "content": "tunnel.cfargotunnel.com", "proxied": proxied, "ttl": 300
    }])
}

async fn write_dns(
    State(fake): State<Arc<Fake>>,
    method: Method,
    Json(body): Json<Value>,
) -> Json<Value> {
    fake.dns_writes.lock().unwrap().push((method, body));
    Json(json!({ "success": true, "result": cname("written", true)[0] }))
}

/// A state with one admin session whose Cloudflare API is at `base`.
pub(super) async fn state_for(base: &str) -> AppState {
    let pool = crate::db::init(":memory:").await.unwrap();
    for (key, value) in [
        ("test_cloudflare_api_base", base),
        ("cloudflare_api_token", "token"),
        ("cloudflare_account_id", "account"),
        ("cloudflare_tunnel_id", "tunnel"),
    ] {
        sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES (?, ?)")
            .bind(key)
            .bind(value)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO users (id, username, password_hash, role) VALUES ('u', 'admin-u', 'x', 'admin')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO sessions (token, expires_at, user_id) VALUES ('s', datetime('now', '+3600 seconds'), 'u')")
        .execute(&pool)
        .await
        .unwrap();
    AppState::new(pool, crate::config::AppConfig::default())
}

/// `route` is what follows `/cloudflare-tunnel/routes`.
pub(super) async fn send(
    app: &Router,
    method: Method,
    route: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(format!("/api/v1/cloudflare-tunnel/routes{route}"))
        .header("cookie", "panoptikon_session=s")
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .unwrap();
    let response = app.clone().call(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1_000_000)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

struct Panoptikon {
    fake: Arc<Fake>,
    state: AppState,
    app: Router,
}

impl Panoptikon {
    async fn with_config(config: Value) -> Self {
        let answer =
            json!({ "success": true, "errors": [], "result": { "version": 4, "config": config } });
        Self::with_answer(StatusCode::OK, answer, "cloudflare").await
    }

    async fn with_answer(status: StatusCode, answer: Value, config_src: &'static str) -> Self {
        let fake = Arc::new(Fake {
            read: Mutex::new((status, answer)),
            refuse_write: Mutex::default(),
            config_src,
            writes: Mutex::default(),
            dns: Mutex::default(),
            zone_account: Mutex::new("account"),
            records: Mutex::default(),
            dns_writes: Mutex::default(),
            dashboard: Mutex::default(),
            hold: Mutex::default(),
            write_arrived: Notify::new(),
        });
        let tunnel = |State(fake): State<Arc<Fake>>| async move {
            Json(json!({ "success": true, "result": { "config_src": fake.config_src } }))
        };
        let api = Router::new()
            .route(
                "/accounts/account/cfd_tunnel/tunnel/configurations",
                get(read_config).put(write_config),
            )
            .route("/accounts/account/cfd_tunnel/tunnel", get(tunnel))
            .route("/zones", get(zones))
            .route("/zones/zone/dns_records", get(dns_records).post(write_dns))
            .route(
                "/zones/zone/dns_records/record",
                put(write_dns).patch(write_dns),
            )
            .with_state(fake.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });

        let state = state_for(&base).await;
        Self {
            fake,
            app: crate::api::router(state.clone()),
            state,
        }
    }

    /// `route` is what follows `/cloudflare-tunnel/routes`.
    async fn send(&self, method: Method, route: &str, body: Option<Value>) -> (StatusCode, Value) {
        send(&self.app, method, route, body).await
    }

    async fn add(&self, body: Value) -> StatusCode {
        self.send(Method::POST, "", Some(body)).await.0
    }

    async fn edit(&self, route: &str, body: Value) -> StatusCode {
        self.send(Method::PUT, route, Some(body)).await.0
    }

    async fn remove(&self, route: &str) -> StatusCode {
        self.send(Method::DELETE, route, None).await.0
    }

    fn writes(&self) -> Vec<Value> {
        self.fake.writes.lock().unwrap().clone()
    }

    fn dns(&self) -> Vec<String> {
        self.fake.dns.lock().unwrap().clone()
    }

    /// Exactly one write was made, and it sent this and nothing else.
    fn assert_written(&self, config: &Value) {
        assert_eq!(self.writes(), [json!({ "config": config })]);
    }
}

const API: usize = 0;
const APP: usize = 1;
const CATCH_ALL: usize = 3;
const REGEX_PATH: &str = r"^/files/(a|b)+\.png?x=1&y#z%2F$";
const REGEX_ROUTE: &str =
    "/app.example.com?path=%5E%2Ffiles%2F(a%7Cb)%2B%5C.png%3Fx%3D1%26y%23z%252F%24";

/// A configuration with everything that Panoptikon does not show.
fn full_config() -> Value {
    json!({
        "ingress": [
            {
                "hostname": "app.example.com", "path": "/api", "service": "https://192.0.2.1:8443",
                "originRequest": {
                    "noTLSVerify": true,
                    "access": { "required": true, "teamName": "team", "audTag": ["tag"] }
                },
                "id": "7"
            },
            {
                "hostname": "app.example.com", "service": "http://192.0.2.2",
                "originRequest": { "httpHostHeader": "inner.example.com" }
            },
            { "hostname": "other.example.com", "path": "", "service": "ssh://192.0.2.3", "originRequest": {} },
            { "service": "http_status:503", "originRequest": { "connectTimeout": 5 } }
        ],
        "originRequest": { "connectTimeout": 10, "caPool": "/etc/ca.pem" },
        "warp-routing": { "enabled": true },
        "field-of-tomorrow": [1, { "a": null }]
    })
}

fn rules(config: &mut Value) -> &mut Vec<Value> {
    config["ingress"].as_array_mut().unwrap()
}

#[tokio::test]
async fn remove_takes_only_the_chosen_path_and_leaves_dns_alone() {
    for (route, index) in [
        ("/app.example.com?path=%2Fapi", API),
        ("/APP.example.com?path=", APP),
    ] {
        let panoptikon = Panoptikon::with_config(full_config()).await;
        assert_eq!(panoptikon.remove(route).await, StatusCode::OK, "{route}");

        let mut expected = full_config();
        rules(&mut expected).remove(index);
        panoptikon.assert_written(&expected);
        assert_eq!(panoptikon.dns(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn edit_changes_only_the_chosen_rule() {
    for (route, index, path) in [
        ("/app.example.com?path=%2Fapi", API, Some("/api")),
        ("/app.example.com?path=", APP, None),
    ] {
        let panoptikon = Panoptikon::with_config(full_config()).await;
        let mut body = json!({ "hostname": "app.example.com", "service": "http://192.0.2.9" });
        if let Some(path) = path {
            body["path"] = json!(path);
        }
        assert_eq!(panoptikon.edit(route, body).await, StatusCode::OK);

        let mut expected = full_config();
        expected["ingress"][index]["service"] = json!("http://192.0.2.9");
        panoptikon.assert_written(&expected);
    }
}

#[tokio::test]
async fn a_path_with_special_characters_names_its_rule() {
    let mut config = full_config();
    config["ingress"][API]["path"] = json!(REGEX_PATH);

    let panoptikon = Panoptikon::with_config(config.clone()).await;
    let body =
        json!({ "hostname": "app.example.com", "service": "http://192.0.2.9", "path": "/new" });
    assert_eq!(panoptikon.edit(REGEX_ROUTE, body).await, StatusCode::OK);
    let mut expected = config.clone();
    expected["ingress"][API]["service"] = json!("http://192.0.2.9");
    expected["ingress"][API]["path"] = json!("/new");
    panoptikon.assert_written(&expected);

    let panoptikon = Panoptikon::with_config(config.clone()).await;
    assert_eq!(panoptikon.remove(REGEX_ROUTE).await, StatusCode::OK);
    rules(&mut config).remove(API);
    panoptikon.assert_written(&config);
}

#[tokio::test]
async fn a_second_path_goes_in_front_of_the_rule_that_takes_the_whole_host() {
    let panoptikon = Panoptikon::with_config(full_config()).await;
    let body =
        json!({ "hostname": "app.example.com", "service": "http://192.0.2.9", "path": "/v2" });
    assert_eq!(panoptikon.add(body.clone()).await, StatusCode::CREATED);

    let mut expected = full_config();
    rules(&mut expected).insert(APP, body);
    panoptikon.assert_written(&expected);
}

#[tokio::test]
async fn a_new_host_goes_in_front_of_the_wildcard_or_catch_all_rule_that_takes_it() {
    let rule = json!({ "hostname": "new.example.com", "service": "http://192.0.2.9" });

    let panoptikon = Panoptikon::with_config(full_config()).await;
    assert_eq!(panoptikon.add(rule.clone()).await, StatusCode::CREATED);
    let mut expected = full_config();
    rules(&mut expected).insert(CATCH_ALL, rule.clone());
    panoptikon.assert_written(&expected);

    let mut config = full_config();
    config["ingress"][APP]["hostname"] = json!("*.example.com");
    let panoptikon = Panoptikon::with_config(config.clone()).await;
    assert_eq!(panoptikon.add(rule.clone()).await, StatusCode::CREATED);
    rules(&mut config).insert(APP, rule);
    panoptikon.assert_written(&config);
}

/// Hosts and paths of the written rules, for tests of the order.
async fn order_after_edit(before: Value, route: &str, body: Value) -> Vec<String> {
    let panoptikon = Panoptikon::with_config(json!({ "ingress": before })).await;
    assert_eq!(panoptikon.edit(route, body).await, StatusCode::OK);
    panoptikon.writes()[0]["config"]["ingress"]
        .as_array()
        .unwrap()
        .iter()
        .map(|rule| {
            let text = |field: &str| rule[field].as_str().unwrap_or_default().to_string();
            text("hostname") + &text("path")
        })
        .collect()
}

#[tokio::test]
async fn an_edited_rule_moves_only_when_it_would_hide_or_be_hidden() {
    let rule = |host: &str, path: &str| json!({ "hostname": host, "path": path, "service": "http://192.0.2.1" });
    let last = json!({ "service": "http_status:404" });
    let body = |host: &str, path: &str| rule(host, path);

    // Behind the rule for the whole host it would never match.
    let before = json!([rule("a.example.com", ""), rule("b.example.com", "/x"), last]);
    assert_eq!(
        order_after_edit(
            before,
            "/b.example.com?path=%2Fx",
            body("a.example.com", "/x")
        )
        .await,
        ["a.example.com/x", "a.example.com", ""]
    );

    // Without its path it would take the requests of the next rule.
    let before = json!([
        rule("a.example.com", "/x"),
        rule("a.example.com", "/y"),
        last
    ]);
    assert_eq!(
        order_after_edit(
            before,
            "/a.example.com?path=%2Fx",
            body("a.example.com", "")
        )
        .await,
        ["a.example.com/y", "a.example.com", ""]
    );

    // Otherwise it stays where it was.
    let before = json!([
        rule("a.example.com", "/x"),
        rule("b.example.com", "/y"),
        last
    ]);
    assert_eq!(
        order_after_edit(
            before,
            "/a.example.com?path=%2Fx",
            body("a.example.com", "")
        )
        .await,
        ["a.example.com", "b.example.com/y", ""]
    );
}

#[tokio::test]
async fn a_second_rule_with_the_same_host_and_path_is_refused() {
    let panoptikon = Panoptikon::with_config(full_config()).await;
    for (host, path) in [("App.Example.com", " /api "), ("app.example.com", "/")] {
        let body = json!({ "hostname": host, "path": path, "service": "http://192.0.2.9" });
        assert_eq!(panoptikon.add(body.clone()).await, StatusCode::CONFLICT);
        let route = "/other.example.com?path=";
        assert_eq!(panoptikon.edit(route, body).await, StatusCode::CONFLICT);
    }
    assert_eq!(panoptikon.writes(), Vec::<Value>::new());
    assert_eq!(panoptikon.dns(), Vec::<String>::new());
}

#[tokio::test]
async fn a_client_that_names_no_path_never_hits_several_rules() {
    let body = json!({ "hostname": "app.example.com", "service": "http://192.0.2.9" });
    let panoptikon = Panoptikon::with_config(full_config()).await;
    assert_eq!(
        panoptikon.remove("/app.example.com").await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        panoptikon.edit("/app.example.com", body).await,
        StatusCode::CONFLICT
    );
    assert_eq!(panoptikon.writes(), Vec::<Value>::new());

    // One rule is enough to know which one is meant, also when it has a path.
    let mut config = full_config();
    rules(&mut config).remove(APP);
    let panoptikon = Panoptikon::with_config(config.clone()).await;
    assert_eq!(panoptikon.remove("/app.example.com").await, StatusCode::OK);
    rules(&mut config).remove(API);
    panoptikon.assert_written(&config);
}

#[tokio::test]
async fn nothing_is_written_when_the_chosen_rule_is_gone_or_not_unique() {
    let body = json!({ "hostname": "app.example.com", "service": "http://192.0.2.9" });
    let mut twice = full_config();
    let copy = twice["ingress"][API].clone();
    rules(&mut twice).insert(APP, copy);

    for (config, route) in [
        (full_config(), "/app.example.com?path=%2Fgone"),
        (full_config(), "/app.example.com?path=%2FAPI"),
        (full_config(), "/app.example.com?path=%2F"),
        (full_config(), "/app.example.com?path=%2Fapi%20"),
        (full_config(), "/gone.example.com?path="),
        (twice, "/app.example.com?path=%2Fapi"),
    ] {
        let panoptikon = Panoptikon::with_config(config).await;
        assert_eq!(panoptikon.remove(route).await, StatusCode::CONFLICT);
        assert_eq!(
            panoptikon.edit(route, body.clone()).await,
            StatusCode::CONFLICT
        );
        assert_eq!(panoptikon.writes(), Vec::<Value>::new(), "{route}");
        assert_eq!(panoptikon.dns(), Vec::<String>::new(), "{route}");
    }
}

#[tokio::test]
async fn nothing_is_written_when_the_configuration_cannot_be_read() {
    let ok = |result: Value| (StatusCode::OK, json!({ "success": true, "result": result }));
    let with_rule = |rule: Value| {
        let mut config = full_config();
        rules(&mut config).insert(0, rule);
        ok(json!({ "config": config }))
    };
    let answers = [
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "success": true, "result": { "config": full_config() } }),
        ),
        (
            StatusCode::OK,
            json!({ "success": false, "result": { "config": full_config() } }),
        ),
        (
            StatusCode::OK,
            json!({ "result": { "config": full_config() } }),
        ),
        ok(Value::Null),
        ok(json!({})),
        ok(json!({ "config": "text" })),
        ok(json!({ "config": { "ingress": null } })),
        ok(json!({ "config": { "ingress": { "0": {} } } })),
        with_rule(json!("text")),
        with_rule(json!({ "hostname": "x.example.com" })),
        with_rule(json!({ "hostname": 5, "service": "http://192.0.2.1" })),
        with_rule(
            json!({ "hostname": "x.example.com", "path": ["/a"], "service": "http://192.0.2.1" }),
        ),
    ];
    let body = json!({ "hostname": "new.example.com", "service": "http://192.0.2.9" });
    for (status, answer) in answers {
        let text = format!("{status} {answer}");
        let panoptikon = Panoptikon::with_answer(status, answer, "cloudflare").await;
        let route = "/other.example.com?path=";
        assert_eq!(
            panoptikon.add(body.clone()).await,
            StatusCode::BAD_GATEWAY,
            "{text}"
        );
        assert_eq!(
            panoptikon.edit(route, body.clone()).await,
            StatusCode::BAD_GATEWAY,
            "{text}"
        );
        assert_eq!(
            panoptikon.remove(route).await,
            StatusCode::BAD_GATEWAY,
            "{text}"
        );
        assert_eq!(panoptikon.writes(), Vec::<Value>::new(), "{text}");
        assert_eq!(panoptikon.dns(), Vec::<String>::new(), "{text}");
    }
}

fn no_configuration() -> Value {
    json!({
        "success": false, "result": null,
        "errors": [{ "code": 1055, "message": "Configuration for tunnel not found" }]
    })
}

#[tokio::test]
async fn the_first_route_of_a_new_tunnel_is_written_with_a_catch_all_rule() {
    let rule = json!({ "hostname": "app.example.com", "service": "http://192.0.2.9" });
    for (status, answer) in [
        (
            StatusCode::OK,
            json!({ "success": true, "result": { "version": 0, "config": null } }),
        ),
        (StatusCode::NOT_FOUND, no_configuration()),
    ] {
        let panoptikon = Panoptikon::with_answer(status, answer, "cloudflare").await;
        let (status, list) = panoptikon.send(Method::GET, "", None).await;
        assert_eq!((status, list), (StatusCode::OK, json!({ "routes": [] })));
        assert_eq!(panoptikon.add(rule.clone()).await, StatusCode::CREATED);
        panoptikon.assert_written(
            &json!({ "ingress": [rule.clone(), { "service": "http_status:404" }] }),
        );
    }
}

#[tokio::test]
async fn a_tunnel_managed_by_a_file_on_its_origin_is_not_written() {
    let panoptikon =
        Panoptikon::with_answer(StatusCode::NOT_FOUND, no_configuration(), "local").await;
    let rule = json!({ "hostname": "app.example.com", "service": "http://192.0.2.9" });
    assert_eq!(panoptikon.add(rule).await, StatusCode::BAD_GATEWAY);
    assert_eq!(panoptikon.writes(), Vec::<Value>::new());
}

#[tokio::test]
async fn a_dashboard_change_made_while_dns_is_checked_is_kept() {
    let panoptikon = Panoptikon::with_config(full_config()).await;
    let added = json!({ "hostname": "dashboard.example.com", "service": "http://192.0.2.7" });
    let rule = added.clone();
    *panoptikon.fake.dashboard.lock().unwrap() =
        Some(Box::new(move |config| rules(config).insert(0, rule)));

    let body =
        json!({ "hostname": "app.example.com", "path": "/api", "service": "http://192.0.2.9" });
    let route = "/app.example.com?path=%2Fapi";
    assert_eq!(panoptikon.edit(route, body).await, StatusCode::OK);

    let mut expected = full_config();
    expected["ingress"][API]["service"] = json!("http://192.0.2.9");
    rules(&mut expected).insert(0, added);
    panoptikon.assert_written(&expected);
}

#[tokio::test]
async fn simultaneous_writes_do_not_lose_each_other() {
    let panoptikon = Panoptikon::with_config(full_config()).await;
    let add = |n: usize| {
        panoptikon
            .add(json!({ "hostname": format!("h{n}.example.com"), "service": "http://192.0.2.9" }))
    };
    let (a, b, c, d) = tokio::join!(add(0), add(1), add(2), add(3));
    assert_eq!([a, b, c, d], [StatusCode::CREATED; 4]);

    let writes = panoptikon.writes();
    let mut hosts: Vec<_> = writes[3]["config"]["ingress"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|rule| rule["hostname"].as_str())
        .filter(|host| host.starts_with('h'))
        .collect();
    hosts.sort_unstable();
    assert_eq!(
        hosts,
        ["h0", "h1", "h2", "h3"].map(|host| format!("{host}.example.com"))
    );
}

/// The browser gives up after 15 seconds. The write it started must still keep
/// the next one out until Cloudflare has answered.
#[tokio::test]
async fn a_write_whose_client_left_still_finishes_before_the_next_one() {
    let panoptikon = Panoptikon::with_config(full_config()).await;
    let release = Arc::new(Notify::new());
    *panoptikon.fake.hold.lock().unwrap() = Some(release.clone());

    tokio::select! {
        _ = panoptikon.remove("/app.example.com?path=%2Fapi") => panic!("the write is held"),
        () = panoptikon.fake.write_arrived.notified() => {}
    }
    // The request above is dropped now, its write is not answered yet.
    assert!(panoptikon.state.cloudflare_tunnel_lock.try_lock().is_err());
    let (status, ()) = tokio::join!(panoptikon.remove("/other.example.com?path="), async {
        release.notify_one();
    });
    assert_eq!(status, StatusCode::OK);

    let mut expected = full_config();
    rules(&mut expected).remove(API);
    let first = json!({ "config": expected });
    rules(&mut expected).remove(1);
    assert_eq!(panoptikon.writes(), [first, json!({ "config": expected })]);
}

#[tokio::test]
async fn a_write_that_cloudflare_refuses_is_reported() {
    for status in [StatusCode::OK, StatusCode::BAD_REQUEST] {
        let panoptikon = Panoptikon::with_config(full_config()).await;
        *panoptikon.fake.refuse_write.lock().unwrap() = Some((
            status,
            json!({ "success": false, "errors": [{ "code": 1056, "message": "Bad configuration" }] }),
        ));
        let (status, body) = panoptikon
            .send(Method::DELETE, "/app.example.com?path=", None)
            .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        let message = body["message"].as_str().unwrap();
        assert!(message.contains("Bad configuration"), "{message}");
    }
}

/// Send a request that has to be refused, and return the message.
async fn refused(
    panoptikon: &Panoptikon,
    method: Method,
    route: &str,
    body: Option<Value>,
    expected: StatusCode,
) -> String {
    let (status, answer) = panoptikon.send(method, route, body).await;
    assert_eq!(status, expected, "{answer}");
    answer["message"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn an_edited_rule_does_not_hide_paths_that_count_for_its_new_host() {
    // These rules guard a path of all hosts, or of all hosts of a domain.
    for guard in [
        json!({ "path": "^/admin", "service": "http://192.0.2.5" }),
        json!({ "hostname": "", "path": "^/admin", "service": "http://192.0.2.5" }),
        json!({ "hostname": "*.example.com", "path": "^/admin", "service": "http://192.0.2.5" }),
    ] {
        let last = json!({ "service": "http_status:404" });
        let old = json!({ "hostname": "old.example.org", "service": "http://192.0.2.1" });
        let config = json!({ "ingress": [old, guard, last] });
        let panoptikon = Panoptikon::with_config(config).await;
        let new = json!({ "hostname": "new.example.com", "service": "http://192.0.2.1" });
        assert_eq!(
            panoptikon.edit("/old.example.org?path=", new.clone()).await,
            StatusCode::OK
        );
        panoptikon.assert_written(&json!({ "ingress": [guard, new, last] }));
    }
}

#[tokio::test]
async fn existing_paths_are_kept_and_compared_exactly() {
    let rule = |path: &str| json!({ "hostname": "app.example.com", "path": path, "service": "http://192.0.2.1" });
    let last = json!({ "service": "http_status:404" });
    let config = json!({ "ingress": [rule("/admin"), rule("/admin "), rule("/"), last] });

    let panoptikon = Panoptikon::with_config(config.clone()).await;
    let (_, list) = panoptikon.send(Method::GET, "", None).await;
    let paths: Vec<_> = list["routes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["path"])
        .collect();
    assert_eq!(paths, ["/admin", "/admin ", "/"]);

    assert_eq!(
        panoptikon.remove("/app.example.com?path=%2Fadmin%20").await,
        StatusCode::OK
    );
    panoptikon.assert_written(&json!({ "ingress": [rule("/admin"), rule("/"), last] }));

    // A new service leaves the path as it was.
    for (route, path, index) in [
        ("/app.example.com?path=%2Fadmin%20", "/admin ", 1),
        ("/app.example.com?path=%2F", "/", 2),
    ] {
        let panoptikon = Panoptikon::with_config(config.clone()).await;
        let mut body = rule(path);
        body["service"] = json!("http://192.0.2.9");
        assert_eq!(panoptikon.edit(route, body).await, StatusCode::OK);
        let mut expected = config.clone();
        expected["ingress"][index]["service"] = json!("http://192.0.2.9");
        panoptikon.assert_written(&expected);
    }
}

#[tokio::test]
async fn a_rule_with_the_root_path_still_takes_the_whole_host() {
    let rule = |path: &str| json!({ "hostname": "app.example.com", "path": path, "service": "http://192.0.2.1" });
    let last = json!({ "service": "http_status:404" });
    let panoptikon = Panoptikon::with_config(json!({ "ingress": [rule("/"), last] })).await;
    let whole_host = json!({ "hostname": "app.example.com", "service": "http://192.0.2.1" });
    assert_eq!(panoptikon.add(whole_host).await, StatusCode::CONFLICT);

    // A typed path is still cleaned up.
    assert_eq!(panoptikon.add(rule(" /new ")).await, StatusCode::CREATED);
    panoptikon.assert_written(&json!({ "ingress": [rule("/new"), rule("/"), last] }));
}

#[tokio::test]
async fn after_a_write_without_a_clear_answer_the_next_ones_wait() {
    for (status, answer) in [
        (StatusCode::BAD_GATEWAY, json!({ "success": false })),
        (StatusCode::OK, json!("not the documented form")),
    ] {
        let panoptikon = Panoptikon::with_config(full_config()).await;
        *panoptikon.fake.refuse_write.lock().unwrap() = Some((status, answer));
        let api = "/app.example.com?path=%2Fapi";
        let message = refused(
            &panoptikon,
            Method::DELETE,
            api,
            None,
            StatusCode::BAD_GATEWAY,
        )
        .await;
        assert!(message.contains("It may have been made"), "{message}");

        *panoptikon.fake.refuse_write.lock().unwrap() = None;
        let other = "/other.example.com?path=";
        let message = refused(
            &panoptikon,
            Method::DELETE,
            other,
            None,
            StatusCode::CONFLICT,
        )
        .await;
        assert!(
            message.contains("did not confirm the last change"),
            "{message}"
        );
        assert_eq!(panoptikon.writes().len(), 1);

        // The pause is over.
        let mut turn = panoptikon.state.cloudflare_tunnel_lock.lock().await;
        assert!(turn.is_some());
        *turn = Some(tokio::time::Instant::now());
        drop(turn);
        assert_eq!(panoptikon.remove(other).await, StatusCode::OK);
    }
}

#[tokio::test]
async fn a_write_that_waited_too_long_does_not_start() {
    let turn = WriteTurn::default();
    let running = turn.lock().await;
    let waited = take_turn(&turn, Duration::ZERO).await;
    assert!(matches!(waited, Err(AppError::Conflict(_))));
    drop(running);
    assert!(take_turn(&turn, Duration::ZERO).await.is_ok());
}

#[tokio::test]
async fn a_rule_that_got_another_service_is_not_changed() {
    let body =
        json!({ "hostname": "app.example.com", "path": "/api", "service": "http://192.0.2.9" });
    let shown = "/app.example.com?path=%2Fapi&service=https%3A%2F%2F192.0.2.1%3A8443";
    let stale = "/app.example.com?path=%2Fapi&service=http%3A%2F%2F192.0.2.1";

    let panoptikon = Panoptikon::with_config(full_config()).await;
    for (method, body) in [(Method::PUT, Some(body.clone())), (Method::DELETE, None)] {
        let message = refused(&panoptikon, method, stale, body, StatusCode::CONFLICT).await;
        assert!(message.contains("another service"), "{message}");
    }
    assert_eq!(panoptikon.writes(), Vec::<Value>::new());
    assert_eq!(panoptikon.edit(shown, body.clone()).await, StatusCode::OK);

    // It changes in the dashboard while Panoptikon looks at DNS.
    let panoptikon = Panoptikon::with_config(full_config()).await;
    *panoptikon.fake.dashboard.lock().unwrap() = Some(Box::new(|config| {
        config["ingress"][API]["service"] = json!("http://192.0.2.7");
    }));
    assert_eq!(panoptikon.edit(shown, body).await, StatusCode::CONFLICT);
    assert_eq!(panoptikon.writes(), Vec::<Value>::new());
}

#[tokio::test]
async fn dns_of_another_account_is_not_touched() {
    let panoptikon = Panoptikon::with_config(full_config()).await;
    *panoptikon.fake.zone_account.lock().unwrap() = "other-account";
    *panoptikon.fake.records.lock().unwrap() = Some(json!([]));
    let rule = json!({ "hostname": "new.example.com", "service": "http://192.0.2.9" });
    assert_eq!(
        panoptikon.add(rule).await,
        StatusCode::PRECONDITION_REQUIRED
    );
    assert_eq!(panoptikon.fake.dns_writes.lock().unwrap().len(), 0);
    assert_eq!(panoptikon.writes(), Vec::<Value>::new());
}

#[tokio::test]
async fn only_the_proxy_of_an_existing_record_is_switched_on() {
    let panoptikon = Panoptikon::with_config(full_config()).await;
    *panoptikon.fake.records.lock().unwrap() = Some(cname("new.example.com", false));
    let rule = json!({ "hostname": "new.example.com", "service": "http://192.0.2.9" });
    assert_eq!(panoptikon.add(rule).await, StatusCode::CREATED);
    assert_eq!(
        *panoptikon.fake.dns_writes.lock().unwrap(),
        [(Method::PATCH, json!({ "proxied": true }))]
    );
}

#[tokio::test]
async fn a_host_that_a_wildcard_covers_gets_its_own_record() {
    let new = json!({ "hostname": "new.example.com", "service": "http://192.0.2.9" });
    for (method, route) in [
        (Method::POST, ""),
        (Method::PUT, "/other.example.com?path="),
        (Method::DELETE, "/other.example.com?path="),
    ] {
        let panoptikon = Panoptikon::with_config(full_config()).await;
        *panoptikon.fake.records.lock().unwrap() = Some(cname("*.example.com", false));
        let body = (method != Method::DELETE).then(|| new.clone());
        let (status, answer) = panoptikon.send(method.clone(), route, body).await;
        assert!(status.is_success(), "{answer}");
        // The wildcard record is neither changed nor deleted.
        let created = json!({
            "type": "CNAME", "name": "new.example.com",
            "content": "tunnel.cfargotunnel.com", "ttl": 1, "proxied": true
        });
        let expected = if method == Method::DELETE {
            vec![]
        } else {
            vec![(Method::POST, created)]
        };
        assert_eq!(*panoptikon.fake.dns_writes.lock().unwrap(), expected);
    }
}

#[tokio::test]
async fn a_route_for_a_wildcard_host_does_not_change_its_record() {
    let rule = json!({ "hostname": "*.example.com", "service": "http://192.0.2.9" });
    let panoptikon = Panoptikon::with_config(full_config()).await;
    *panoptikon.fake.records.lock().unwrap() = Some(cname("*.example.com", false));
    let body = Some(rule.clone());
    let message = refused(&panoptikon, Method::POST, "", body, StatusCode::CONFLICT).await;
    assert!(message.contains("does not change wildcard records"));
    assert_eq!(panoptikon.fake.dns_writes.lock().unwrap().len(), 0);
    assert_eq!(panoptikon.writes(), Vec::<Value>::new());

    *panoptikon.fake.records.lock().unwrap() = Some(cname("*.example.com", true));
    assert_eq!(panoptikon.add(rule).await, StatusCode::CREATED);
    assert_eq!(panoptikon.fake.dns_writes.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn a_dns_change_that_stays_after_a_refused_write_is_reported() {
    let rule = json!({ "hostname": "new.example.com", "service": "http://192.0.2.9" });
    let refusal =
        json!({ "success": false, "errors": [{ "code": 1056, "message": "Bad configuration" }] });
    for (records, note) in [
        (json!([]), Some("'new.example.com' was created")),
        (
            cname("new.example.com", false),
            Some("'new.example.com' was switched to proxied"),
        ),
        (cname("new.example.com", true), None),
    ] {
        let panoptikon = Panoptikon::with_config(full_config()).await;
        *panoptikon.fake.records.lock().unwrap() = Some(records.clone());
        *panoptikon.fake.refuse_write.lock().unwrap() =
            Some((StatusCode::BAD_REQUEST, refusal.clone()));
        let body = Some(rule.clone());
        let message = refused(&panoptikon, Method::POST, "", body, StatusCode::BAD_GATEWAY).await;
        assert!(message.contains("Bad configuration"), "{message}");
        match note {
            Some(note) => assert!(message.contains(note), "{message}"),
            None => assert!(!message.contains("DNS"), "{message}"),
        }

        // The same route appears in the dashboard while DNS is changed.
        let panoptikon = Panoptikon::with_config(full_config()).await;
        *panoptikon.fake.records.lock().unwrap() = Some(records);
        let same = rule.clone();
        *panoptikon.fake.dashboard.lock().unwrap() =
            Some(Box::new(move |config| rules(config).insert(0, same)));
        let body = Some(rule.clone());
        let message = refused(&panoptikon, Method::POST, "", body, StatusCode::CONFLICT).await;
        assert!(
            message.contains(note.unwrap_or("already exists")),
            "{message}"
        );
    }
}

#[tokio::test]
async fn an_empty_configuration_of_a_locally_managed_tunnel_is_not_written() {
    let answer = json!({ "success": true, "result": { "version": 7, "config": null } });
    let panoptikon = Panoptikon::with_answer(StatusCode::OK, answer, "local").await;
    let rule = json!({ "hostname": "app.example.com", "service": "http://192.0.2.9" });
    assert_eq!(panoptikon.add(rule).await, StatusCode::BAD_GATEWAY);
    assert_eq!(panoptikon.writes(), Vec::<Value>::new());
    assert_eq!(panoptikon.dns(), Vec::<String>::new());
}

#[tokio::test]
async fn the_last_rule_stays_a_catch_all_rule() {
    let app = json!({ "hostname": "app.example.com", "service": "http://192.0.2.1" });
    let last = json!({ "hostname": "*", "service": "http_status:503" });
    let new = json!({ "hostname": "new.example.com", "service": "http://192.0.2.9" });

    let panoptikon = Panoptikon::with_config(json!({ "ingress": [app, last] })).await;
    assert_eq!(panoptikon.remove("/%2A?path=").await, StatusCode::CONFLICT);
    assert_eq!(
        panoptikon.edit("/%2A?path=", new.clone()).await,
        StatusCode::CONFLICT
    );
    assert_eq!(panoptikon.writes(), Vec::<Value>::new());
    assert_eq!(panoptikon.dns(), Vec::<String>::new());
    assert_eq!(panoptikon.add(new.clone()).await, StatusCode::CREATED);
    panoptikon.assert_written(&json!({ "ingress": [app, new, last] }));

    // A list that already has no such rule is not sent back.
    let panoptikon = Panoptikon::with_config(json!({ "ingress": [app] })).await;
    assert_eq!(panoptikon.add(new).await, StatusCode::CONFLICT);
    assert_eq!(panoptikon.writes(), Vec::<Value>::new());
    assert_eq!(panoptikon.dns(), Vec::<String>::new());
}

/// A rule that lets requests through only with Access.
fn protected(host: Option<&str>, path: &str) -> Value {
    let mut rule = json!({
        "path": path, "service": "http://192.0.2.5",
        "originRequest": { "access": { "required": true, "teamName": "team", "audTag": ["tag"] } }
    });
    if let Some(host) = host {
        rule["hostname"] = json!(host);
    }
    rule
}

fn open_rule(host: &str, path: &str) -> Value {
    json!({ "hostname": host, "path": path, "service": "http://192.0.2.1" })
}

fn with_last_rule(rules: &[Value]) -> Value {
    let mut rules = rules.to_vec();
    rules.push(json!({ "service": "http_status:404" }));
    json!({ "ingress": rules })
}

#[tokio::test]
async fn no_rule_is_put_in_front_of_one_that_access_protects() {
    let old = || open_rule("old.example.com", "^/admin");
    let add = "";
    let edit = "/old.example.com?path=%5E%2Fadmin";
    for (before, route, new, names) in [
        // A new host, in front of a rule for all hosts, a wildcard or that host.
        (
            vec![old(), protected(None, "^/admin")],
            edit,
            open_rule("new.example.com", "^/admin"),
            "'*' with path '^/admin'",
        ),
        (
            vec![old(), protected(Some("*.example.com"), "^/admin")],
            edit,
            open_rule("new.example.com", "^/admin"),
            "'*.example.com' with path '^/admin'",
        ),
        (
            vec![old(), protected(Some("new.example.com"), "^/x")],
            edit,
            open_rule("*.example.com", "^/admin"),
            "'new.example.com' with path '^/x'",
        ),
        // The same host, but now all of its paths.
        (
            vec![old(), protected(Some("*.example.com"), "/")],
            edit,
            open_rule("old.example.com", ""),
            "'*.example.com' with path '/'",
        ),
        (
            vec![protected(Some("*.example.com"), "/")],
            add,
            open_rule("app.example.com", "^/admin"),
            "'*.example.com' with path '/'",
        ),
    ] {
        let panoptikon = Panoptikon::with_config(with_last_rule(&before)).await;
        let method = if route.is_empty() {
            Method::POST
        } else {
            Method::PUT
        };
        let message = refused(&panoptikon, method, route, Some(new), StatusCode::CONFLICT).await;
        assert!(message.contains("protected by Access"), "{message}");
        assert!(message.contains(names), "{message}");
        assert!(message.contains("Cloudflare dashboard"), "{message}");
        assert_eq!(panoptikon.writes(), Vec::<Value>::new());
        assert_eq!(panoptikon.dns(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn changes_that_take_nothing_from_a_protected_rule_are_allowed() {
    // The protected rule stays in front of the new one.
    let guard = protected(None, "^/admin");
    let new = open_rule("app.example.com", "^/admin");
    let panoptikon = Panoptikon::with_config(with_last_rule(std::slice::from_ref(&guard))).await;
    assert_eq!(panoptikon.add(new.clone()).await, StatusCode::CREATED);
    panoptikon.assert_written(&with_last_rule(&[guard.clone(), new.clone()]));

    // The edited rule was in front before: another service, then another path.
    let mut service = new.clone();
    service["service"] = json!("http://192.0.2.9");
    for changed in [service, open_rule("app.example.com", "^/public")] {
        let before = with_last_rule(&[new.clone(), guard.clone()]);
        let panoptikon = Panoptikon::with_config(before).await;
        let route = "/app.example.com?path=%5E%2Fadmin";
        assert_eq!(
            panoptikon.edit(route, changed.clone()).await,
            StatusCode::OK
        );
        panoptikon.assert_written(&with_last_rule(&[changed, guard.clone()]));
    }

    // The edited rule needs Access itself.
    let own = protected(Some("old.example.com"), "^/admin");
    let panoptikon = Panoptikon::with_config(with_last_rule(&[own.clone(), guard.clone()])).await;
    let mut changed = own;
    changed["hostname"] = json!("new.example.com");
    let route = "/old.example.com?path=%5E%2Fadmin";
    let body =
        json!({ "hostname": "new.example.com", "path": "^/admin", "service": "http://192.0.2.5" });
    assert_eq!(panoptikon.edit(route, body).await, StatusCode::OK);
    panoptikon.assert_written(&with_last_rule(&[changed, guard]));

    // The hosts have nothing in common.
    let other = protected(Some("*.example.org"), "/");
    let panoptikon = Panoptikon::with_config(with_last_rule(std::slice::from_ref(&other))).await;
    assert_eq!(panoptikon.add(new.clone()).await, StatusCode::CREATED);
    panoptikon.assert_written(&with_last_rule(&[other, new]));
}
