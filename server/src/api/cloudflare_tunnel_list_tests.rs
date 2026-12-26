//! The DNS states of the route list, against a fake Cloudflare API that counts
//! the requests.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

use axum::{
    extract::{Path, Query, State},
    http::{Method, StatusCode},
    routing::get,
    Json, Router,
};
use serde_json::{json, Value};
use tokio::{sync::Barrier, time::Duration};

use super::write_tests::{send, state_for};

const TARGET: &str = "tunnel.cfargotunnel.com";

/// What the fake does instead of a normal answer.
#[derive(Clone)]
enum Fault {
    Hangs,
    Answers(StatusCode, Value),
}

#[derive(Default)]
struct Fake {
    hosts: Vec<String>,
    /// Name of the zone, which is its ID too, and account that owns it.
    zones: Vec<(String, &'static str)>,
    /// Records by zone.
    records: HashMap<String, Vec<Value>>,
    /// Set when another provider answers for the zones.
    partial: bool,
    /// Faults by zone, or for the list of zones when the name is empty.
    faults: HashMap<String, Fault>,
    /// The fake never returns more than this at once. 0 stands for no limit.
    page_size: usize,
    /// Set to answer only when so many zones are read at the same time.
    together: Option<Barrier>,
    now: AtomicUsize,
    most: AtomicUsize,
    requests: Mutex<Vec<String>>,
}

type Params = Query<HashMap<String, String>>;

impl Fake {
    fn zone(mut self, name: &str, records: Vec<Value>) -> Self {
        self.zones.push((name.into(), "account"));
        self.records.insert(name.into(), records);
        self
    }

    fn host(mut self, name: &str) -> Self {
        self.hosts.push(name.into());
        self
    }

    fn fault(mut self, zone: &str, fault: Fault) -> Self {
        self.faults.insert(zone.into(), fault);
        self
    }

    /// One page of a list with the filter for a name that Cloudflare has, which
    /// does not look at the case.
    fn page(
        &self,
        items: Vec<Value>,
        params: &HashMap<String, String>,
    ) -> (StatusCode, Json<Value>) {
        let number = |key: &str, default| params.get(key).map_or(default, |v| v.parse().unwrap());
        let items: Vec<_> = items
            .into_iter()
            .filter(|item| {
                let own = item["name"].as_str().unwrap();
                params
                    .get("name")
                    .is_none_or(|name| own.eq_ignore_ascii_case(name))
            })
            .collect();
        let mut size: usize = number("per_page", 20);
        if self.page_size > 0 {
            size = size.min(self.page_size);
        }
        let page: usize = number("page", 1);
        let shown: Vec<_> = items.iter().skip((page - 1) * size).take(size).collect();
        let info = json!({ "page": page, "total_pages": items.len().div_ceil(size) });
        let body = json!({ "success": true, "result": shown, "result_info": info });
        (StatusCode::OK, Json(body))
    }

    async fn fault_of(&self, zone: &str) -> Option<(StatusCode, Json<Value>)> {
        match self.faults.get(zone)?.clone() {
            Fault::Hangs => std::future::pending().await,
            Fault::Answers(status, body) => Some((status, Json(body))),
        }
    }

    fn count(&self, start: &str) -> usize {
        let requests = self.requests.lock().unwrap();
        requests.iter().filter(|r| r.starts_with(start)).count()
    }
}

async fn configuration(State(fake): State<Arc<Fake>>) -> Json<Value> {
    let mut rules: Vec<_> = fake
        .hosts
        .iter()
        .map(|host| json!({ "hostname": host, "service": "http://192.0.2.1" }))
        .collect();
    rules.push(json!({ "service": "http_status:404" }));
    Json(json!({ "success": true, "result": { "config": { "ingress": rules } } }))
}

async fn zones(State(fake): State<Arc<Fake>>, Query(params): Params) -> (StatusCode, Json<Value>) {
    fake.requests.lock().unwrap().push("zones".into());
    if let Some(answer) = fake.fault_of("").await {
        return answer;
    }
    let zones = fake
        .zones
        .iter()
        .filter(|(_, account)| params.get("account.id").is_none_or(|id| id == account))
        .map(|(name, _)| {
            let setup = if fake.partial { "partial" } else { "full" };
            json!({ "id": name, "name": name, "type": setup })
        })
        .collect();
    fake.page(zones, &params)
}

async fn records(
    State(fake): State<Arc<Fake>>,
    Path(zone): Path<String>,
    Query(params): Params,
) -> (StatusCode, Json<Value>) {
    fake.requests
        .lock()
        .unwrap()
        .push(format!("records {zone}"));
    let now = fake.now.fetch_add(1, Ordering::SeqCst) + 1;
    fake.most.fetch_max(now, Ordering::SeqCst);
    if let Some(together) = &fake.together {
        together.wait().await;
    }
    fake.now.fetch_sub(1, Ordering::SeqCst);
    if let Some(answer) = fake.fault_of(&zone).await {
        return answer;
    }
    fake.page(fake.records[&zone].clone(), &params)
}

fn record(kind: &str, name: &str, content: &str, proxied: bool) -> Value {
    json!({ "id": name, "type": kind, "name": name, "content": content, "proxied": proxied })
}

fn ready(name: &str) -> Value {
    record("CNAME", name, TARGET, true)
}

/// Read the list through the real router. Returns the DNS state by host.
async fn list(fake: Fake) -> (Arc<Fake>, HashMap<String, Value>) {
    let fake = Arc::new(fake);
    let api = Router::new()
        .route(
            "/accounts/account/cfd_tunnel/tunnel/configurations",
            get(configuration),
        )
        .route("/zones", get(zones))
        .route("/zones/{zone}/dns_records", get(records))
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });

    let app = crate::api::router(state_for(&base).await);
    let answer = send(&app, Method::GET, "", None);
    let (status, body) = tokio::time::timeout(Duration::from_secs(12), answer)
        .await
        .expect("the list has to answer although Cloudflare does not");
    assert_eq!(status, StatusCode::OK, "{body}");

    // All routes are there, in their order.
    let routes = body["routes"].as_array().unwrap();
    let hosts: Vec<_> = routes
        .iter()
        .map(|r| r["hostname"].as_str().unwrap())
        .collect();
    assert_eq!(hosts, fake.hosts);
    let states = routes
        .iter()
        .map(|r| {
            (
                r["hostname"].as_str().unwrap().to_string(),
                r["dns"].clone(),
            )
        })
        .collect();
    (fake, states)
}

fn assert_unknown(dns: &Value, reason: &str) {
    assert_eq!(dns["status"], "unknown", "{dns}");
    assert_eq!(dns["configured"], false);
    let message = dns["message"].as_str().unwrap();
    assert!(message.contains(reason), "{message}");
}

#[tokio::test]
async fn many_routes_need_one_request_for_the_zones_and_one_per_zone_in_use() {
    let mut fake = Fake::default();
    for zone in ["example.com", "example.net", "unused.example"] {
        let hosts: Vec<_> = (0..100).map(|n| format!("h{n}.{zone}")).collect();
        fake = fake.zone(zone, hosts.iter().map(|host| ready(host)).collect());
        if zone != "unused.example" {
            fake.hosts.extend(hosts);
        }
    }
    let (fake, states) = list(fake).await;
    assert!(states.values().all(|dns| dns["status"] == "configured"));
    assert_eq!(states.len(), 200);
    assert_eq!(fake.count("zones"), 1);
    assert_eq!(fake.count("records example.com"), 1);
    assert_eq!(fake.count("records example.net"), 1);
    assert_eq!(fake.count(""), 3);
}

#[tokio::test]
async fn all_pages_of_zones_and_records_are_read() {
    let mut fake = Fake {
        page_size: 2,
        ..Fake::default()
    };
    for n in 0..5 {
        let zone = format!("zone{n}.example");
        let names: Vec<_> = (0..5).map(|m| format!("h{m}.{zone}")).collect();
        fake = fake.zone(&zone, names.iter().map(|name| ready(name)).collect());
    }
    let (fake, states) = list(fake.host("h4.zone4.example").host("h0.zone4.example")).await;
    assert_eq!(states["h4.zone4.example"]["status"], "configured");
    assert_eq!(states["h0.zone4.example"]["status"], "configured");
    // Three pages of zones, and three of the records of the only zone in use.
    assert_eq!(fake.count("zones"), 3);
    assert_eq!(fake.count("records"), 3);
}

#[tokio::test]
async fn the_states_and_messages_are_the_same_as_before() {
    let fake = Fake::default()
        .zone(
            "example.com",
            vec![
                ready("ready.example.com"),
                record("CNAME", "open.example.com", TARGET, false),
                record("A", "other.example.com", "192.0.2.8", true),
                // The wrong zone for a host of the zone below.
                record("A", "app.dev.example.com", "192.0.2.9", true),
            ],
        )
        .zone("dev.example.com", vec![ready("app.dev.example.com")])
        .host("Ready.example.com")
        .host("open.example.com")
        .host("other.example.com")
        .host("missing.example.com")
        .host("app.dev.example.com")
        .host("www.notexample.com")
        .host("app.foreign.example");
    let mut fake = fake;
    fake.zones.push(("foreign.example".into(), "other-account"));
    let (_, states) = list(fake).await;

    let expected =
        |status: &str, message: String, zone: Value, kind: Value, proxied: Value, target: &str| {
            json!({
                "configured": status == "configured", "status": status, "message": message,
                "zone_name": zone, "record_type": kind, "proxied": proxied, "target": target
            })
        };
    let com = || json!("example.com");
    let no_zone = |host: &str| {
        let message = format!("No managed Cloudflare zone was found for {host}. Add the zone to Cloudflare or create a proxied CNAME for {host} to {TARGET}.");
        expected(
            "zone_missing",
            message,
            Value::Null,
            Value::Null,
            Value::Null,
            TARGET,
        )
    };
    for (host, dns) in [
        (
            "Ready.example.com",
            expected("configured", format!("Ready.example.com has a proxied CNAME to {TARGET}."), com(), json!("CNAME"), json!(true), TARGET),
        ),
        (
            "open.example.com",
            expected("unproxied", format!("open.example.com points to {TARGET}, but the CNAME is not proxied."), com(), json!("CNAME"), json!(false), TARGET),
        ),
        (
            "other.example.com",
            expected("conflict", format!("other.example.com has a conflicting A record pointing to '192.0.2.8'. Replace it with a proxied CNAME to {TARGET}."), com(), json!("A"), json!(true), "192.0.2.8"),
        ),
        (
            "missing.example.com",
            expected("missing", format!("Create a proxied CNAME for missing.example.com to {TARGET}."), com(), Value::Null, Value::Null, TARGET),
        ),
        (
            "app.dev.example.com",
            expected("configured", format!("app.dev.example.com has a proxied CNAME to {TARGET}."), json!("dev.example.com"), json!("CNAME"), json!(true), TARGET),
        ),
        ("www.notexample.com", no_zone("www.notexample.com")),
        ("app.foreign.example", no_zone("app.foreign.example")),
    ] {
        assert_eq!(states[host], dns);
    }
}

#[tokio::test]
async fn a_zone_that_hangs_leaves_only_its_own_routes_unknown() {
    let fake = Fake::default()
        .zone("example.com", vec![ready("app.example.com")])
        .zone("slow.example", vec![])
        .host("app.example.com")
        .host("app.slow.example")
        .fault("slow.example", Fault::Hangs);
    let (_, states) = list(fake).await;
    assert_eq!(states["app.example.com"]["status"], "configured");
    assert_unknown(&states["app.slow.example"], "did not answer within");
    assert_eq!(states["app.slow.example"]["zone_name"], "slow.example");
}

#[tokio::test]
async fn a_list_of_zones_that_hangs_does_not_hide_the_routes() {
    let fake = Fake::default()
        .zone("example.com", vec![])
        .host("a.example.com")
        .host("b.example.com")
        .fault("", Fault::Hangs);
    let (_, states) = list(fake).await;
    assert_eq!(states.len(), 2);
    for dns in states.values() {
        assert_unknown(dns, "did not answer within");
    }
}

#[tokio::test]
async fn a_failed_lookup_is_the_reason_of_the_unknown_state() {
    let refusal = json!({
        "success": false, "result": null,
        "errors": [{ "code": 9109, "message": "Unauthorized to access requested resource" }]
    });
    let fake = Fake::default()
        .zone("example.com", vec![ready("app.example.com")])
        .zone("closed.example", vec![])
        .zone("broken.example", vec![])
        .host("app.example.com")
        .host("app.closed.example")
        .host("app.broken.example")
        .fault(
            "closed.example",
            Fault::Answers(StatusCode::FORBIDDEN, refusal.clone()),
        )
        .fault(
            "broken.example",
            Fault::Answers(StatusCode::OK, json!({ "success": true })),
        );
    let (_, states) = list(fake).await;
    assert_eq!(states["app.example.com"]["status"], "configured");
    assert_unknown(
        &states["app.closed.example"],
        "'app.closed.example': Unauthorized to access requested resource. Ensure the API token has Zone:Read permission for 'closed.example'.",
    );
    assert_unknown(&states["app.broken.example"], "The answer has no result");

    let fake = Fake::default()
        .zone("example.com", vec![])
        .host("app.example.com")
        .fault("", Fault::Answers(StatusCode::FORBIDDEN, refusal));
    let (_, states) = list(fake).await;
    assert_unknown(
        &states["app.example.com"],
        "Unauthorized to access requested resource",
    );
}

#[tokio::test]
async fn the_rate_limit_stops_the_requests() {
    let limit = || Fault::Answers(StatusCode::TOO_MANY_REQUESTS, json!("slow down"));
    let mut fake = Fake::default();
    for n in 0..20 {
        let zone = format!("zone{n}.example");
        fake = fake
            .zone(&zone, vec![])
            .host(&format!("app.{zone}"))
            .fault(&zone, limit());
    }
    let (fake, states) = list(fake).await;
    assert_eq!(states.len(), 20);
    for dns in states.values() {
        assert_unknown(dns, "rate limit");
    }
    // Only the ones that had started already.
    assert!(fake.count("records") <= 4, "{}", fake.count("records"));

    let fake = Fake::default()
        .zone("example.com", vec![])
        .host("a.example.com")
        .host("b.example.com")
        .fault("", limit());
    let (fake, states) = list(fake).await;
    assert_unknown(&states["b.example.com"], "rate limit");
    assert_eq!(fake.count(""), 1);
}

#[tokio::test]
async fn four_zones_are_read_at_the_same_time() {
    let mut fake = Fake {
        together: Some(Barrier::new(4)),
        ..Fake::default()
    };
    for n in 0..8 {
        let zone = format!("zone{n}.example");
        let host = format!("app.{zone}");
        fake = fake.zone(&zone, vec![ready(&host)]).host(&host);
    }
    let (fake, states) = list(fake).await;
    assert!(states.values().all(|dns| dns["status"] == "configured"));
    assert_eq!(fake.most.load(Ordering::SeqCst), 4);
}

#[test]
fn names_are_compared_in_punycode() {
    for name in ["B\u{fc}cher.Example.com.", "xn--bcher-kva.example.com"] {
        assert_eq!(super::canonical_name(name), "xn--bcher-kva.example.com");
    }
    assert_eq!(super::canonical_name("*.Example.com"), "*.example.com");
    let wildcard = super::canonical_name("*.b\u{fc}cher.example.com");
    assert_eq!(wildcard, "*.xn--bcher-kva.example.com");
}

/// The DNS state of each host in the zone `example.com` with these records.
async fn states_with<const N: usize>(records: Vec<Value>, hosts: [&str; N]) -> [Value; N] {
    let mut fake = Fake::default().zone("example.com", records);
    fake.hosts = hosts.map(String::from).to_vec();
    let (fake, states) = list(fake).await;
    // Wildcards need no other request.
    assert_eq!(fake.count(""), 2);
    hosts.map(|host| states[host].clone())
}

#[tokio::test]
async fn a_wildcard_covers_hosts_without_a_record() {
    let hosts = [
        "app.example.com",
        "Deep.App.example.com",
        "*.dev.example.com",
    ];
    let states = states_with(vec![ready("*.example.com")], hosts).await;
    for (host, dns) in hosts.iter().zip(states) {
        let message = format!(
            "The wildcard record *.example.com covers {host} with a proxied CNAME to {TARGET}."
        );
        let expected = json!({
            "configured": true, "status": "configured", "message": message,
            "zone_name": "example.com", "record_type": "CNAME", "proxied": true,
            "target": TARGET, "wildcard": "*.example.com"
        });
        assert_eq!(dns, expected);
    }
}

#[tokio::test]
async fn a_wildcard_to_another_place_is_a_conflict() {
    for (kind, content) in [
        ("A", "192.0.2.8"),
        ("AAAA", "2001:db8::8"),
        ("CNAME", "other.cfargotunnel.com"),
    ] {
        let records = vec![
            record("TXT", "*.example.com", "text", false),
            record(kind, "*.example.com", content, true),
        ];
        let [dns] = states_with(records, ["app.example.com"]).await;
        assert_eq!(dns["status"], "conflict", "{dns}");
        assert_eq!(dns["configured"], false);
        assert_eq!(dns["target"], content);
        assert_eq!(dns["wildcard"], "*.example.com");
        let message = dns["message"].as_str().unwrap();
        assert!(message.contains("*.example.com covers app.example.com"));
        assert!(message.contains(&format!("'{content}'")), "{message}");
    }
}

#[tokio::test]
async fn a_wildcard_to_the_tunnel_without_proxy_is_not_ready() {
    let records = vec![record("CNAME", "*.example.com", TARGET, false)];
    let [dns] = states_with(records, ["app.example.com"]).await;
    assert_eq!(dns["status"], "unproxied", "{dns}");
    assert_eq!(dns["configured"], false);
    assert_eq!(dns["wildcard"], "*.example.com");
}

#[tokio::test]
async fn a_record_of_the_host_wins_over_the_wildcard() {
    let records = vec![
        ready("*.example.com"),
        record("A", "a.example.com", "192.0.2.8", true),
        record("TXT", "text.example.com", "text", false),
        record("CNAME", "open.example.com", TARGET, false),
    ];
    let hosts = ["a.example.com", "text.example.com", "open.example.com"];
    let states = states_with(records, hosts).await;
    for (dns, status) in states.iter().zip(["conflict", "conflict", "unproxied"]) {
        assert_eq!(dns["status"], status, "{dns}");
        assert_eq!(dns.get("wildcard"), None);
    }

    let records = vec![
        record("A", "*.example.com", "192.0.2.8", true),
        ready("app.example.com"),
    ];
    let [dns] = states_with(records, ["app.example.com"]).await;
    assert_eq!(dns["status"], "configured", "{dns}");
}

#[tokio::test]
async fn only_the_closest_wildcard_counts() {
    let records = vec![
        ready("*.example.com"),
        record("A", "*.dev.example.com", "192.0.2.8", true),
    ];
    let hosts = ["a.dev.example.com", "b.a.dev.example.com", "a.example.com"];
    let [near, deep, other] = states_with(records, hosts).await;
    for dns in [near, deep] {
        assert_eq!(dns["status"], "conflict", "{dns}");
        assert_eq!(dns["wildcard"], "*.dev.example.com");
    }
    assert_eq!(other["wildcard"], "*.example.com");

    // It is not skipped when it has no address.
    let records = vec![
        ready("*.example.com"),
        record("TXT", "*.dev.example.com", "text", false),
    ];
    let [dns] = states_with(records, ["a.dev.example.com"]).await;
    assert_eq!(dns["status"], "missing", "{dns}");
}

#[tokio::test]
async fn an_existing_name_blocks_the_wildcard() {
    let records = vec![
        ready("*.example.com"),
        record("TXT", "text.example.com", "text", false),
        record("NS", "away.example.com", "ns.example.net", false),
        // Makes `parent` exist too, and a literal asterisk is no wildcard.
        record("TXT", "Long.Parent.example.com", "text", false),
        ready("x.*.star.example.com"),
    ];
    let blocked = [
        "a.text.example.com",
        "b.a.text.example.com",
        "a.away.example.com",
        "parent.example.com",
        "a.parent.example.com",
        "a.long.parent.example.com",
        "x.a.star.example.com",
        // The zone itself, and a wildcard route above a name that exists.
        "example.com",
        "*.parent.example.com",
    ];
    for dns in states_with(records.clone(), blocked).await {
        assert_eq!(dns["status"], "missing", "{dns}");
        assert_eq!(dns["configured"], false);
        assert_eq!(dns.get("wildcard"), None);
    }
    // Only whole labels count.
    let covered = ["mytext.example.com", "a.xparent.example.com"];
    for dns in states_with(records, covered).await {
        assert_eq!(dns["status"], "configured", "{dns}");
    }
}

#[tokio::test]
async fn a_wildcard_of_another_zone_does_not_count() {
    let fake = Fake::default()
        .zone("example.com", vec![ready("*.example.com")])
        .zone("dev.example.com", vec![])
        .host("app.dev.example.com");
    let (_, states) = list(fake).await;
    assert_eq!(states["app.dev.example.com"]["status"], "missing");
}

#[tokio::test]
async fn a_blocking_name_on_a_later_page_counts() {
    let mut fake = Fake {
        page_size: 1,
        ..Fake::default()
    };
    let text = record("TXT", "dev.example.com", "text", false);
    fake = fake.zone("example.com", vec![ready("*.example.com"), text]);
    let (_, states) = list(fake.host("app.dev.example.com")).await;
    assert_eq!(states["app.dev.example.com"]["status"], "missing");
}

#[tokio::test]
async fn a_wildcard_does_not_count_when_another_provider_answers() {
    let fake = Fake {
        partial: true,
        ..Fake::default()
    };
    let records = vec![ready("*.example.com"), ready("own.example.com")];
    let fake = fake.zone("example.com", records);
    let (_, states) = list(fake.host("app.example.com").host("own.example.com")).await;
    assert_eq!(states["app.example.com"]["status"], "missing");
    assert_eq!(states["own.example.com"]["status"], "configured");
}
