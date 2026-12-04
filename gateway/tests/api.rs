//! Gateway management API over real mTLS on loopback, against a scratch
//! root (the apply path installs into a temp directory; no services are
//! touched). Certificates come from `panoptikon-gw pki` code.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use panoptikon_gw::api::{self, AppState, Priv};
use panoptikon_gw::import::{import_pfsense, ImportOptions};
use panoptikon_gw::model::DesiredState;
use panoptikon_gw::overlay::{self, Overlay};
use panoptikon_gw::pki;
use panoptikon_gw::store::{self, ApplyRequest, Caller, ChangeSource, Store};
use serde_json::{json, Value};

const CN: &str = "panoptikon-controller";

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn merged_fixture() -> DesiredState {
    let fx = manifest().join("tests/fixtures/pfsense");
    let (s, _) = import_pfsense(
        &std::fs::read(fx.join("config.xml")).unwrap(),
        Some(&fx.join("api")),
        &ImportOptions::default(),
    )
    .unwrap_or_else(|i| panic!("{}", i.report()));
    let o: Overlay = serde_json::from_str(
        &std::fs::read_to_string(manifest().join("tests/fixtures/overlay.json")).unwrap(),
    )
    .unwrap();
    overlay::apply(&s, &o).unwrap().0
}

struct Pki {
    server: PathBuf,
    client: PathBuf,
    intruder: PathBuf,
    foreign: PathBuf,
}

fn make_pki(dir: &Path) -> Pki {
    let ca = dir.join("ca");
    pki::init(&ca, "Test API CA", 30).unwrap();
    let server = dir.join("server");
    pki::issue(
        &ca,
        &server,
        pki::Kind::Server,
        "gateway",
        &["127.0.0.1".parse().unwrap()],
        &[],
        30,
    )
    .unwrap();
    let client = dir.join("client");
    pki::issue(&ca, &client, pki::Kind::Client, CN, &[], &[], 30).unwrap();
    let intruder = dir.join("intruder");
    pki::issue(&ca, &intruder, pki::Kind::Client, "intruder", &[], &[], 30).unwrap();
    // Same CN, signed by another CA.
    let other = dir.join("other-ca");
    pki::init(&other, "Other CA", 30).unwrap();
    let foreign = dir.join("foreign");
    pki::issue(&other, &foreign, pki::Kind::Client, CN, &[], &[], 30).unwrap();
    Pki {
        server,
        client,
        intruder,
        foreign,
    }
}

fn client(ca_dir: &Path, identity: Option<&Path>) -> reqwest::Client {
    let ca =
        reqwest::Certificate::from_pem(&std::fs::read(ca_dir.join("ca.crt")).unwrap()).unwrap();
    let mut b = reqwest::Client::builder()
        .use_rustls_tls()
        .tls_built_in_root_certs(false)
        .add_root_certificate(ca)
        .timeout(Duration::from_secs(60));
    if let Some(dir) = identity {
        let mut pem = std::fs::read(dir.join("client.crt")).unwrap();
        pem.extend(std::fs::read(dir.join("client.key")).unwrap());
        b = b.identity(reqwest::Identity::from_pem(&pem).unwrap());
    }
    b.build().unwrap()
}

struct Server {
    base: String,
    root: PathBuf,
    _stop: tokio::sync::oneshot::Sender<()>,
}

async fn start(root: &Path, tls_dir: &Path) -> Server {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let st = AppState::new(
        root.to_path_buf(),
        Priv::InProcess(root.to_path_buf()),
        [CN.to_string()].into_iter().collect(),
    );
    let cfg = api::tls::server_config(tls_dir).unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        api::tls::serve(listener, cfg, api::router(st), async {
            let _ = rx.await;
        })
        .await
        .unwrap();
    });
    Server {
        base: format!("https://127.0.0.1:{}/api/v1", addr.port()),
        root: root.to_path_buf(),
        _stop: tx,
    }
}

/// Bootstrap generation 1 with the CLI path and confirm it.
fn bootstrap(root: &Path) -> DesiredState {
    let state = merged_fixture();
    let st = Store::new(root);
    let caller = Caller {
        by: "cli:test".into(),
        op: "apply_state".into(),
        ..Default::default()
    };
    let out = st
        .apply_state(
            ApplyRequest {
                state: state.clone(),
                if_match: None,
                confirm_timeout: 60,
                source: ChangeSource::Cli,
                restored_from: None,
                enforce_protected: false,
            },
            &caller,
        )
        .unwrap();
    assert_eq!(out.generation, 1);
    st.confirm(&caller).unwrap();
    assert_eq!(st.current_generation(), Some(1));
    state
}

/// Id of the pending transaction (`GET /transactions`).
async fn pending_tx(c: &reqwest::Client, b: &str) -> String {
    let v: Value = c
        .get(format!("{b}/transactions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    v["pending"]["id"]
        .as_str()
        .expect("a pending transaction")
        .to_string()
}

/// `POST /confirm` or `/rollback` for the pending transaction, by id.
async fn decide(c: &reqwest::Client, b: &str, what: &str) -> (u16, Value) {
    let id = pending_tx(c, b).await;
    json_of(
        c.post(format!("{b}/{what}"))
            .json(&json!({ "transaction_id": id }))
            .send()
            .await
            .unwrap(),
    )
    .await
}

async fn json_of(r: reqwest::Response) -> (u16, Value) {
    let code = r.status().as_u16();
    let v = r.json::<Value>().await.unwrap_or(Value::Null);
    (code, v)
}

fn dnsmasq(root: &Path) -> String {
    std::fs::read_to_string(root.join("etc/dnsmasq.d/panoptikon-dhcp.conf")).unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mtls_is_required_and_cn_is_checked() {
    let tmp = tempfile::tempdir().unwrap();
    let p = make_pki(tmp.path());
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    let srv = start(&root, &p.server).await;
    let url = format!("{}/status", srv.base);

    // No client certificate: the handshake fails.
    assert!(client(&p.server, None).get(&url).send().await.is_err());
    // Certificate from another CA: the handshake fails.
    assert!(client(&p.server, Some(&p.foreign))
        .get(&url)
        .send()
        .await
        .is_err());
    // Right CA, CN not allowed: 403.
    let (code, v) = json_of(
        client(&p.server, Some(&p.intruder))
            .get(&url)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 403);
    assert_eq!(v["error"], "client_not_allowed");
    // Allowed client.
    let (code, v) = json_of(
        client(&p.server, Some(&p.client))
            .get(&url)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["generation"]["current"], 1);
    assert_eq!(v["pending"], Value::Null);
    assert_eq!(v["wan"]["ifname"], "ppp0");
    // Unknown path: JSON 404.
    let (code, v) = json_of(
        client(&p.server, Some(&p.client))
            .get(format!("{}/nope", srv.base))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 404);
    assert_eq!(v["error"], "not_found");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writes_go_through_apply_confirm_and_rollback() {
    let tmp = tempfile::tempdir().unwrap();
    let p = make_pki(tmp.path());
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let base_state = bootstrap(&root);
    let srv = start(&root, &p.server).await;
    let c = client(&p.server, Some(&p.client));
    let b = &srv.base;

    // GET desired state with ETag and generation.
    let r = c.get(format!("{b}/desired-state")).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let etag1 = r.headers()["etag"].to_str().unwrap().to_string();
    assert_eq!(r.headers()["x-panoptikon-generation"], "1");
    assert_eq!(etag1, store::etag(&base_state));
    let state: DesiredState = r.json().await.unwrap();
    assert_eq!(state, store::redact(&base_state));

    // PUT without If-Match: 428; with a stale one: 412.
    let mut changed = state.clone();
    changed
        .dns
        .host_overrides
        .push(panoptikon_gw::model::HostOverride {
            host: "api-test".into(),
            domain: "example.test".into(),
            ips: vec!["10.99.0.77".parse().unwrap()],
            description: Some("added over the API".into()),
            aliases: vec![],
        });
    let (code, v) = json_of(
        c.put(format!("{b}/desired-state"))
            .json(&changed)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 428, "{v}");
    let (code, v) = json_of(
        c.put(format!("{b}/desired-state"))
            .header("If-Match", "\"0000\"")
            .json(&changed)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 412, "{v}");
    assert_eq!(v["error"], "etag_mismatch");

    // Correct If-Match: installed, pending.
    let (code, v) = json_of(
        c.put(format!("{b}/desired-state?confirm_timeout=600"))
            .header("If-Match", &etag1)
            .header("X-Panoptikon-Actor", "alice")
            .json(&changed)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 202, "{v}");
    assert_eq!(v["status"], "pending");
    assert_eq!(v["generation"], 2);
    let tx = v["transaction"]["id"].as_str().unwrap().to_string();
    assert!(v["transaction"]["deadline"].as_u64().unwrap() > store::now() + 500);
    assert!(v["state_diff"]
        .as_str()
        .unwrap()
        .contains("api-test.example.test"));
    assert!(v["files_changed"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f == "etc/unbound/unbound.conf.d/panoptikon.conf"));
    assert!(v["rendered_diff"]
        .as_str()
        .unwrap()
        .contains("+\tlocal-data: \"api-test.example.test. A 10.99.0.77\""));
    let unbound =
        std::fs::read_to_string(srv.root.join("etc/unbound/unbound.conf.d/panoptikon.conf"))
            .unwrap();
    assert!(unbound.contains("api-test.example.test"), "installed");

    // Only one writer: everything else is refused while pending.
    let (code, v) = json_of(
        c.post(format!("{b}/dns/hosts"))
            .json(&json!({"host": "x", "domain": "example.test", "ips": ["10.99.0.78"]}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 409, "{v}");
    assert_eq!(v["error"], "transaction_pending");
    let (code, v) = json_of(
        c.post(format!("{b}/services/unbound/restart"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 409, "{v}");

    // The current state is still generation 1 until confirm.
    let r = c.get(format!("{b}/desired-state")).send().await.unwrap();
    assert_eq!(r.headers()["etag"].to_str().unwrap(), etag1);
    let (_, v) = json_of(c.get(format!("{b}/transactions")).send().await.unwrap()).await;
    assert_eq!(v["pending"]["id"], tx.as_str());
    assert_eq!(v["generations"][0]["status"], "pending");

    // Confirm: generation 2 becomes current.
    let (code, v) = decide(&c, b, "confirm").await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["status"], "confirmed");
    let r = c.get(format!("{b}/desired-state")).send().await.unwrap();
    assert_eq!(r.headers()["x-panoptikon-generation"], "2");
    let etag2 = r.headers()["etag"].to_str().unwrap().to_string();
    assert_ne!(etag2, etag1);
    let (code, _) = json_of(
        c.post(format!("{b}/confirm"))
            .json(&json!({"transaction_id": "0-0"}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 409, "nothing left to confirm");

    // Convenience endpoint: duplicate host -> 409, new reservation -> 202.
    let (code, v) = json_of(
        c.post(format!("{b}/dns/hosts"))
            .json(&json!({"host": "api-test", "domain": "example.test", "ips": ["10.99.0.79"]}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 409, "{v}");
    assert_eq!(v["error"], "already_exists");
    let (code, v) = json_of(
        c.get(format!("{b}/dns/hosts/api-test.example.test"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    let before = dnsmasq(&srv.root);
    let (code, v) = json_of(
        c.post(format!("{b}/dhcp/reservations"))
            .header("If-Match", &etag2)
            .json(&json!({"mac": "AA-BB-CC-00-09-01", "ip": "10.99.0.91", "hostname": "Printer-2"}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 202, "{v}");
    assert!(dnsmasq(&srv.root).contains("aa:bb:cc:00:09:01"));

    // Rollback restores the installed files and keeps generation 2.
    let (code, v) = decide(&c, b, "rollback").await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["status"], "rolled_back");
    assert_eq!(dnsmasq(&srv.root), before);
    let (_, v) = json_of(c.get(format!("{b}/transactions")).send().await.unwrap()).await;
    assert_eq!(v["current_generation"], 2);
    assert_eq!(v["pending"], Value::Null);
    assert_eq!(v["generations"][0]["generation"], 3);
    assert_eq!(v["generations"][0]["status"], "rolled_back");
    let (_, v) = json_of(
        c.get(format!("{b}/dhcp/reservations"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(!v.to_string().contains("aa:bb:cc:00:09:01"));

    // Protected fields cannot change over the API.
    let mut prot = changed.clone();
    prot.host.as_mut().unwrap().wan_monitor.alert_command = Some("touch /pwned".into());
    let (code, v) = json_of(
        c.put(format!("{b}/desired-state"))
            .header("If-Match", &etag2)
            .json(&prot)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 422, "{v}");
    assert_eq!(v["error"], "protected_field");
    assert_eq!(v["details"][0], "host");
    let (code, v) = json_of(
        c.post(format!("{b}/dry-run"))
            .json(&prot)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(v["valid"], false);
    assert_eq!(v["protected_fields"][0], "host");

    // Invalid state: carve-out outside any redirect zone.
    let (code, v) = json_of(
        c.post(format!("{b}/dns/zones"))
            .json(&json!({"name": "lonely.other.test", "kind": "carve_out", "ips": []}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 422, "{v}");
    assert_eq!(v["error"], "invalid_state");

    // Zones: a redirect zone renders into unbound.
    let (code, v) = json_of(
        c.post(format!("{b}/dns/zones?confirm_timeout=60"))
            .json(&json!({"name": "apps.example.test", "kind": "redirect", "ips": ["10.99.0.30"]}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 202, "{v}");
    let (code, _) = decide(&c, b, "confirm").await;
    assert_eq!(code, 200);
    let unbound =
        std::fs::read_to_string(srv.root.join("etc/unbound/unbound.conf.d/panoptikon.conf"))
            .unwrap();
    assert!(unbound.contains("local-zone: \"apps.example.test.\" redirect"));
    let (_, v) = json_of(c.get(format!("{b}/dns/zones")).send().await.unwrap()).await;
    assert_eq!(v["zones"][0]["name"], "apps.example.test");
    assert!(!v["custom_options"].as_array().unwrap().is_empty());

    // Restore generation 1 (needs If-Match), then confirm.
    let r = c.get(format!("{b}/desired-state")).send().await.unwrap();
    let etag = r.headers()["etag"].to_str().unwrap().to_string();
    let (code, _) = json_of(
        c.post(format!("{b}/generations/1/restore"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 428);
    let (code, v) = json_of(
        c.post(format!("{b}/generations/1/restore"))
            .header("If-Match", &etag)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 202, "{v}");
    let (code, _) = decide(&c, b, "confirm").await;
    assert_eq!(code, 200);
    let r = c.get(format!("{b}/desired-state")).send().await.unwrap();
    assert_eq!(r.headers()["etag"].to_str().unwrap(), etag1);
    let (_, v) = json_of(c.get(format!("{b}/generations/5")).send().await.unwrap()).await;
    assert_eq!(v["generation"]["source"], "restore");
    assert_eq!(v["generation"]["restored_from"], 1);
    assert_eq!(v["generation"]["current"], true);

    // Same state again: nothing recorded.
    let (code, v) = json_of(
        c.put(format!("{b}/desired-state"))
            .header("If-Match", &etag1)
            .json(&base_state)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["status"], "unchanged");

    // Audit: who (client CN), on whose behalf (actor), what.
    let (_, v) = json_of(c.get(format!("{b}/audit?lines=100")).send().await.unwrap()).await;
    let recs = v["records"].as_array().unwrap();
    let put = recs
        .iter()
        .find(|r| r["op"] == "put_desired_state" && r["result"] == "pending")
        .expect("audited put");
    assert_eq!(put["by"], CN);
    assert_eq!(put["actor"], "alice");
    assert!(put["diff"].as_str().unwrap().contains("api-test"));
    assert!(recs
        .iter()
        .any(|r| r["op"] == "put_desired_state" && r["result"] == "protected_field"));
    assert!(recs
        .iter()
        .any(|r| r["op"] == "rollback" && r["result"] == "ok"));
    assert!(recs.iter().any(|r| r["by"] == "cli:test"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unconfirmed_change_rolls_back_at_the_deadline() {
    let tmp = tempfile::tempdir().unwrap();
    let p = make_pki(tmp.path());
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    let srv = start(&root, &p.server).await;
    let c = client(&p.server, Some(&p.client));
    let b = &srv.base;
    let before = dnsmasq(&srv.root);
    let (code, v) = json_of(
        c.post(format!("{b}/dhcp/reservations?confirm_timeout=10"))
            .json(&json!({"mac": "aa:bb:cc:00:09:02", "ip": "10.99.0.92"}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 202, "{v}");
    assert_ne!(dnsmasq(&srv.root), before);
    tokio::time::sleep(Duration::from_secs(11)).await;
    // Any read resolves the expired transaction (the watcher's job on a host).
    let (_, v) = json_of(c.get(format!("{b}/status")).send().await.unwrap()).await;
    assert_eq!(v["pending"], Value::Null, "{v}");
    assert_eq!(v["generation"]["current"], 1);
    assert_eq!(dnsmasq(&srv.root), before, "files restored");
    let (code, v) = json_of(
        c.post(format!("{b}/dns/hosts?confirm_timeout=5"))
            .json(&json!({"host": "y", "domain": "example.test", "ips": ["10.99.0.80"]}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 400, "{v}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_only_endpoints_and_strict_arguments() {
    let tmp = tempfile::tempdir().unwrap();
    let p = make_pki(tmp.path());
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    // No state yet: 404 with a bootstrap hint.
    let srv = start(&root, &p.server).await;
    let c = client(&p.server, Some(&p.client));
    let b = &srv.base;
    let (code, v) = json_of(c.get(format!("{b}/desired-state")).send().await.unwrap()).await;
    assert_eq!(code, 404);
    assert!(v["message"].as_str().unwrap().contains("apply-state"));
    bootstrap(&root);

    // Leases + ARP from files below the root.
    std::fs::create_dir_all(root.join("var/lib/misc")).unwrap();
    std::fs::write(
        root.join("var/lib/misc/dnsmasq.leases"),
        "1796299200 aa:bb:cc:00:00:55 10.99.0.155 phone *\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("proc/net")).unwrap();
    std::fs::write(
        root.join("proc/net/arp"),
        "IP address       HW type     Flags       HW address            Mask     Device\n10.99.0.155      0x1         0x2         aa:bb:cc:00:00:55     *        ens19\n",
    )
    .unwrap();
    let (code, v) = json_of(c.get(format!("{b}/dhcp/leases")).send().await.unwrap()).await;
    assert_eq!(code, 200);
    assert_eq!(v["leases"][0]["online"], true);
    assert_eq!(v["leases"][0]["hostname"], "phone");
    let (_, v) = json_of(c.get(format!("{b}/arp")).send().await.unwrap()).await;
    assert_eq!(v["entries"][0]["complete"], true);

    for (path, body) in [
        ("diag/ping", json!({"host": "-f"})),
        ("diag/ping", json!({"host": "192.0.2.1; id"})),
        ("diag/ping", json!({"host": "192.0.2.1", "count": 50})),
        ("diag/traceroute", json!({"host": "$(id)"})),
        ("diag/dns", json!({"name": "example.test", "type": "ANY"})),
        ("diag/dns", json!({"name": "a b"})),
        (
            "diag/dns",
            json!({"name": "example.test", "server": "dns.example"}),
        ),
        ("diag/ping", json!({"host": "192.0.2.1", "extra": 1})),
    ] {
        let (code, v) = json_of(
            c.post(format!("{b}/{path}"))
                .json(&body)
                .send()
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(code, 400, "{path} {body}: {v}");
    }
    for q in [
        "unit=sshd",
        "unit=unbound&since=1h;id",
        "unit=unbound&lines=0",
        "",
    ] {
        let (code, v) = json_of(c.get(format!("{b}/logs?{q}")).send().await.unwrap()).await;
        assert_eq!(code, 400, "{q}: {v}");
    }
    let (code, _) = json_of(
        c.post(format!("{b}/services/nftables/restart"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 400);
    let (code, v) = json_of(
        c.get(format!("{b}/conntrack?top=500"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 400, "{v}");
    let (code, v) = json_of(c.get(format!("{b}/conntrack")).send().await.unwrap()).await;
    assert_eq!(code, 200, "{v}");
    let (code, v) = json_of(c.get(format!("{b}/ddns")).send().await.unwrap()).await;
    assert_eq!(code, 200, "{v}");
    assert!(!v["records"].as_array().unwrap().is_empty());
    let (code, v) = json_of(c.get(format!("{b}/dns/settings")).send().await.unwrap()).await;
    assert_eq!(code, 200, "{v}");
    assert!(v["upstream_servers"].is_array());
    let (code, v) = json_of(c.get(format!("{b}/dhcp/scope")).send().await.unwrap()).await;
    assert_eq!(code, 200, "{v}");
    let (code, v) = json_of(c.get(format!("{b}/nat/outbound")).send().await.unwrap()).await;
    assert_eq!(code, 200, "{v}");
    let (code, v) = json_of(c.get(format!("{b}/nat/forwards")).send().await.unwrap()).await;
    assert_eq!(code, 200, "{v}");
    let (code, v) = json_of(
        c.get(format!("{b}/dns/domain-overrides"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    let (code, v) = json_of(
        c.get(format!("{b}/transactions?limit=0"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 400, "{v}");
    // Malformed body: 400 JSON error.
    let (code, v) = json_of(
        c.post(format!("{b}/dry-run"))
            .body("{not json")
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 400);
    assert_eq!(v["error"], "bad_request");
}

/// Lab review of #945: B1 (lan protected and checked against the NIC),
/// B3 (replace never renames), B4 (every refused write is audited),
/// B5 (405 has the standard error body).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lab_review_fixes() {
    let tmp = tempfile::tempdir().unwrap();
    let p = make_pki(tmp.path());
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let base = bootstrap(&root);
    let srv = start(&root, &p.server).await;
    let c = client(&p.server, Some(&p.client));
    let b = &srv.base;
    let r = c.get(format!("{b}/desired-state")).send().await.unwrap();
    let etag = r.headers()["etag"].to_str().unwrap().to_string();

    // B1: lan is protected over the API.
    let mut moved = base.clone();
    moved.lan.address = "10.99.0.2".parse().unwrap();
    let (code, v) = json_of(
        c.put(format!("{b}/desired-state"))
            .header("If-Match", &etag)
            .json(&moved)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 422, "{v}");
    assert_eq!(v["error"], "protected_field");
    assert!(v["details"].as_array().unwrap().iter().any(|d| d == "lan"));
    let mut renamed_ppp = base.clone();
    renamed_ppp.wan.ppp_ifname = "ppp9".into();
    let (code, v) = json_of(
        c.put(format!("{b}/desired-state"))
            .header("If-Match", &etag)
            .json(&renamed_ppp)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 422, "{v}");
    // ... and checked against the LAN NIC on every path (dry-run, CLI).
    std::fs::write(
        root.join(".panoptikon-gw-lan-addrs"),
        "ens19 10.99.0.1/24\nens18 198.51.100.2/30\n",
    )
    .unwrap();
    let (_, v) = json_of(
        c.post(format!("{b}/dry-run"))
            .json(&base)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(v["valid"], true, "{v}");
    let (_, v) = json_of(
        c.post(format!("{b}/dry-run"))
            .json(&moved)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(v["valid"], false);
    assert!(
        v["errors"]
            .to_string()
            .contains("not configured on the LAN NIC"),
        "{v}"
    );
    let cli = Caller {
        by: "cli:test".into(),
        op: "apply_state".into(),
        ..Default::default()
    };
    let unbound_before =
        std::fs::read_to_string(root.join("etc/unbound/unbound.conf.d/panoptikon.conf")).unwrap();
    let e = Store::new(&root)
        .apply_state(
            ApplyRequest {
                state: moved.clone(),
                if_match: None,
                confirm_timeout: 60,
                source: ChangeSource::Cli,
                restored_from: None,
                enforce_protected: false,
            },
            &cli,
        )
        .unwrap_err();
    assert_eq!((e.status, e.error.as_str()), (422, "invalid_state"));
    assert!(e.details.iter().any(|d| d.contains("ens19")), "{e}");
    assert_eq!(
        std::fs::read_to_string(root.join("etc/unbound/unbound.conf.d/panoptikon.conf")).unwrap(),
        unbound_before,
        "nothing installed"
    );
    assert!(Store::new(&root).pending().is_none());

    // B3: a replace whose body names another key is refused.
    let (code, _) = json_of(
        c.post(format!("{b}/dns/zones?confirm_timeout=60"))
            .json(&json!({"name": "apps.example.test", "kind": "redirect", "ips": ["10.99.0.30"]}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 202);
    let (code, _) = decide(&c, b, "confirm").await;
    assert_eq!(code, 200);
    let (code, v) = json_of(
        c.put(format!("{b}/dns/zones/apps.example.test"))
            .json(&json!({"name": "other.example.test", "kind": "redirect", "ips": ["10.99.0.30"]}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 422, "{v}");
    assert_eq!(v["error"], "key_mismatch");
    let host = &base.dns.host_overrides[0];
    let mut h = serde_json::to_value(host).unwrap();
    h["host"] = json!("renamed");
    let (code, v) = json_of(
        c.put(format!("{b}/dns/hosts/{}", host.fqdn()))
            .json(&h)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 422, "{v}");
    assert_eq!(v["error"], "key_mismatch");

    // B5: wrong method -> 405 with the standard body.
    let (code, v) = json_of(c.delete(format!("{b}/status")).send().await.unwrap()).await;
    assert_eq!(code, 405);
    assert_eq!(v["error"], "method_not_allowed");
    assert!(v["message"].is_string());

    // B4: refusals decided by the API layer are audited too.
    let (code, _) = json_of(
        c.post(format!("{b}/dns/hosts"))
            .header("If-Match", "\"stale\"")
            .header("X-Panoptikon-Actor", "bob")
            .json(&json!({"host": "z", "domain": "example.test", "ips": ["10.99.0.81"]}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 412);
    let (code, _) = json_of(
        c.put(format!("{b}/desired-state"))
            .json(&base)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 428);
    let (code, _) = json_of(
        c.post(format!("{b}/generations/1/restore"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 428);
    let (code, _) = json_of(
        c.delete(format!("{b}/dhcp/reservations/aa:bb:cc:99:99:99"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 404);
    let (code, _) = json_of(
        c.post(format!("{b}/services/nftables/restart"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 400);
    let (code, _) = json_of(
        c.post(format!("{b}/dns/hosts"))
            .body("{broken")
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 400);
    let (code, _) = json_of(
        client(&p.server, Some(&p.intruder))
            .post(format!("{b}/confirm"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 403);
    let (_, v) = json_of(c.get(format!("{b}/audit?lines=200")).send().await.unwrap()).await;
    let recs = v["records"].as_array().unwrap();
    let has = |op: &str, result: &str| {
        recs.iter()
            .any(|r| r["op"].as_str().unwrap_or("").contains(op) && r["result"] == result)
    };
    assert!(has("POST /api/v1/dns/hosts", "etag_mismatch"), "{v}");
    assert!(recs
        .iter()
        .any(|r| r["result"] == "etag_mismatch" && r["actor"] == "bob"));
    assert!(has("PUT /api/v1/desired-state", "if_match_required"));
    assert!(has(
        "POST /api/v1/generations/1/restore",
        "if_match_required"
    ));
    assert!(has("DELETE /api/v1/dhcp/reservations/", "not_found"));
    assert!(has("POST /api/v1/services/nftables/restart", "bad_request"));
    assert!(has("POST /api/v1/dns/hosts", "bad_request"));
    assert!(has(
        "PUT /api/v1/dns/zones/apps.example.test",
        "key_mismatch"
    ));
    assert!(has("DELETE /api/v1/status", "method_not_allowed"));
    assert!(recs
        .iter()
        .any(|r| r["result"] == "client_not_allowed" && r["by"] == "intruder"));
    assert!(has("put_desired_state", "protected_field"));
    // Store refusals are logged once, not twice.
    assert_eq!(
        recs.iter()
            .filter(|r| r["result"] == "protected_field")
            .count(),
        2
    );
    // Reads are not audited.
    assert!(!recs
        .iter()
        .any(|r| r["op"].as_str().unwrap_or("").starts_with("GET")));
    // CLI confirm and rollback are audited.
    let st = Store::new(&root);
    assert!(st.audit_tail(500).iter().any(|r| r.by == "cli:test"));
}

fn cli() -> Caller {
    Caller {
        by: "cli:test".into(),
        op: "apply_state".into(),
        ..Default::default()
    }
}

fn cli_apply(root: &Path, state: DesiredState) -> Result<store::ApplyOutcome, store::StoreError> {
    Store::new(root).apply_state(
        ApplyRequest {
            state,
            if_match: None,
            confirm_timeout: 600,
            source: ChangeSource::Cli,
            restored_from: None,
            enforce_protected: false,
        },
        &cli(),
    )
}

/// Review r1, findings 2 and 3: remote decisions name the transaction and
/// never decide a local (CLI) transaction.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r1_remote_decisions_name_the_transaction_and_skip_local_ones() {
    let tmp = tempfile::tempdir().unwrap();
    let p = make_pki(tmp.path());
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let base = bootstrap(&root);
    let srv = start(&root, &p.server).await;
    let c = client(&p.server, Some(&p.client));
    let b = &srv.base;

    // Finding 3: confirm/rollback need the transaction id.
    let (code, v) = json_of(
        c.post(format!("{b}/dhcp/reservations"))
            .json(&json!({"mac": "aa:bb:cc:00:0a:01", "ip": "10.99.0.93"}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 202, "{v}");
    let tx = v["transaction"]["id"].as_str().unwrap().to_string();
    for what in ["confirm", "rollback"] {
        let (code, v) = json_of(c.post(format!("{b}/{what}")).send().await.unwrap()).await;
        assert_eq!(code, 400, "{what} without a transaction id: {v}");
        let (code, v) = json_of(
            c.post(format!("{b}/{what}"))
                .json(&json!({"transaction_id": "1-1"}))
                .send()
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(code, 409, "{what} of another transaction: {v}");
        assert_eq!(v["error"], "transaction_mismatch");
    }
    assert_eq!(pending_tx(&c, b).await, tx, "still pending");
    let (code, v) = decide(&c, b, "confirm").await;
    assert_eq!(code, 200, "{v}");

    // Finding 2: a pending CLI transaction is decided locally only.
    let mut local = base.clone();
    local.host.as_mut().unwrap().wan_monitor.consecutive = Some(5);
    let out = cli_apply(&root, local).unwrap();
    let ltx = out.transaction.unwrap().id;
    for what in ["confirm", "rollback"] {
        let (code, v) = decide(&c, b, what).await;
        assert_eq!(code, 409, "remote {what} of a CLI transaction: {v}");
        assert_eq!(v["error"], "local_transaction");
    }
    assert_eq!(pending_tx(&c, b).await, ltx);
    Store::new(&root).confirm(&cli()).unwrap();
}

/// Review r1, finding 6: positional outbound NAT edits need the snapshot ETag.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r1_outbound_edits_need_if_match() {
    let tmp = tempfile::tempdir().unwrap();
    let p = make_pki(tmp.path());
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    let srv = start(&root, &p.server).await;
    let c = client(&p.server, Some(&p.client));
    let b = &srv.base;
    let (_, out) = json_of(c.get(format!("{b}/nat/outbound")).send().await.unwrap()).await;
    let m = out["mappings"][0].clone();
    assert!(m.is_object(), "fixture has an outbound mapping: {out}");
    for r in [
        c.put(format!("{b}/nat/outbound/0")).json(&m),
        c.delete(format!("{b}/nat/outbound/0")),
        c.put(format!("{b}/nat/outbound")).json(&out),
        c.post(format!("{b}/nat/outbound")).json(&m),
    ] {
        let (code, v) = json_of(r.send().await.unwrap()).await;
        assert_eq!(code, 428, "{v}");
        assert_eq!(v["error"], "if_match_required");
    }
    assert!(Store::new(&root).pending().is_none());
}

/// Review r1, finding 7: executable configuration never leaves the gateway,
/// and a redacted value sent back keeps the stored one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r1_alert_command_is_redacted_and_preserved() {
    let tmp = tempfile::tempdir().unwrap();
    let p = make_pki(tmp.path());
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let base = bootstrap(&root);
    let secret = base
        .host
        .as_ref()
        .unwrap()
        .wan_monitor
        .alert_command
        .clone()
        .unwrap();
    let srv = start(&root, &p.server).await;
    let c = client(&p.server, Some(&p.client));
    let b = &srv.base;
    let r = c.get(format!("{b}/desired-state")).send().await.unwrap();
    let etag = r.headers()["etag"].to_str().unwrap().to_string();
    let text = r.text().await.unwrap();
    assert!(!text.contains(&secret), "alert command leaked");
    let mut state: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(state["host"]["wan_monitor"]["alert_command"], "<redacted>");
    let g = c
        .get(format!("{b}/generations/1"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!g.contains(&secret), "alert command leaked in generations");

    // The redacted state round-trips: other edits go through.
    state["dns"]["host_overrides"][0]["description"] = json!("edited remotely");
    let (code, v) = json_of(
        c.post(format!("{b}/dry-run"))
            .json(&state)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(v["valid"], true, "{code} {v}");
    let (code, v) = json_of(
        c.put(format!("{b}/desired-state"))
            .header("If-Match", &etag)
            .json(&state)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 202, "{v}");
    assert!(!v.to_string().contains(&secret));
    let (code, _) = decide(&c, b, "confirm").await;
    assert_eq!(code, 200);
    let (_, cur) = Store::new(&root).current().unwrap().unwrap();
    assert_eq!(
        cur.host.unwrap().wan_monitor.alert_command.as_deref(),
        Some(secret.as_str()),
        "stored command kept"
    );

    // A local change of the command does not reach remote diff views.
    let mut local = Store::new(&root).current().unwrap().unwrap().1;
    local.host.as_mut().unwrap().wan_monitor.alert_command =
        Some("curl -s https://hooks.example.test/T0K3N".into());
    cli_apply(&root, local).unwrap();
    Store::new(&root).confirm(&cli()).unwrap();
    for path in ["audit?lines=200", "transactions"] {
        let t = c
            .get(format!("{b}/{path}"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(!t.contains("T0K3N"), "{path} leaks the command");
        assert!(!t.contains(&secret), "{path} leaks the old command");
    }
}

/// Review r1, non-blocking: refusal audit follows the contract (only GET and
/// HEAD are reads; only the real dry-run and diagnostics routes are exempt),
/// and the delegated actor is recorded losslessly.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r1_refusal_audit_coverage_and_actor_encoding() {
    let tmp = tempfile::tempdir().unwrap();
    let p = make_pki(tmp.path());
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    let srv = start(&root, &p.server).await;
    let c = client(&p.server, Some(&p.client));
    let b = &srv.base;
    let r = c
        .request(reqwest::Method::OPTIONS, format!("{b}/dns/hosts"))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_client_error());
    let (code, _) = json_of(c.post(format!("{b}/nope/dry-run")).send().await.unwrap()).await;
    assert_eq!(code, 404);
    let (code, _) = json_of(c.post(format!("{b}/diag/nope")).send().await.unwrap()).await;
    assert_eq!(code, 404);
    let (code, _) = json_of(
        c.post(format!("{b}/dns/hosts"))
            .header("X-Panoptikon-Actor", "J%C3%BCrgen")
            .body("{broken")
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 400);
    let recs = Store::new(&root).audit_tail(200);
    let has = |op: &str| recs.iter().any(|r| r.op == op);
    assert!(has("OPTIONS /api/v1/dns/hosts"), "{recs:?}");
    assert!(has("POST /api/v1/nope/dry-run"), "{recs:?}");
    assert!(has("POST /api/v1/diag/nope"), "{recs:?}");
    assert!(
        recs.iter().any(|r| r.actor.as_deref() == Some("Jürgen")),
        "{recs:?}"
    );
}

/// Review r1, finding 4: reader reconciliation runs under the store lock.
#[test]
fn r1_sync_waits_for_the_store_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let base = bootstrap(&root);
    let mut next = base.clone();
    next.dns.host_overrides[0].description = Some("pending".into());
    cli_apply(&root, next).unwrap();
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join(store::STORE_REL).join("lock"))
        .unwrap();
    lock.lock().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let r2 = root.clone();
    std::thread::spawn(move || {
        let resp = panoptikon_gw::privileged::handle(&r2, panoptikon_gw::privileged::Request::Sync);
        tx.send(resp.ok).unwrap();
    });
    assert!(
        rx.recv_timeout(Duration::from_millis(500)).is_err(),
        "sync ran while another process held the store lock"
    );
    drop(lock);
    assert!(rx.recv_timeout(Duration::from_secs(10)).unwrap());
}

/// Review r1, finding 5: when the pending record cannot be written after the
/// install, that exact transaction is rolled back at once.
#[test]
fn r1_bookkeeping_failure_rolls_back_the_installed_change() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let base = bootstrap(&root);
    let before = dnsmasq(&root);
    // pending.json cannot be created: a non-empty directory is in its way.
    let blocker = root.join(store::STORE_REL).join("pending.json");
    std::fs::create_dir_all(blocker.join("x")).unwrap();
    let mut next = base.clone();
    next.dhcp
        .as_mut()
        .unwrap()
        .reservations
        .push(panoptikon_gw::model::Reservation {
            mac: "aa:bb:cc:00:0b:01".into(),
            ip: "10.99.0.94".parse().unwrap(),
            hostname: None,
            description: None,
            default_lease_secs: None,
            max_lease_secs: None,
            from_overlay: false,
        });
    let e = cli_apply(&root, next).unwrap_err();
    assert_eq!(e.status, 502, "{e}");
    assert_eq!(
        dnsmasq(&root),
        before,
        "the installed change was rolled back"
    );
    let applied = panoptikon_gw::apply::read_state(&root).unwrap();
    assert_eq!(applied.pending, None);
    assert_eq!(applied.confirmed, panoptikon_gw::apply::active_gen(&root));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn state_only_edits_also_need_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let pki = make_pki(dir.path());
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let mut state = bootstrap(&root);
    state.dns.host_overrides[0].description = Some("Label !".into());
    cli_apply(&root, state).unwrap();
    Store::new(&root).confirm(&cli()).unwrap();

    let server = start(&root, &pki.server).await;
    let c = client(&pki.server, Some(&pki.client));
    let b = &server.base;
    let r = c.get(format!("{b}/desired-state")).send().await.unwrap();
    let etag = r.headers()["etag"].clone();
    let mut state: Value = r.json().await.unwrap();
    state["dns"]["host_overrides"][0]["description"] = json!("Label ?");
    let (code, result) = json_of(
        c.put(format!("{b}/desired-state"))
            .header("if-match", etag)
            .json(&state)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 202, "{result}");
    assert_eq!(result["files_changed"], json!([]));
    let st = Store::new(&root);
    assert_eq!(st.current_generation(), Some(2));
    assert_eq!(decide(&c, b, "rollback").await.0, 200);
    assert_eq!(st.current_generation(), Some(2));
    assert_eq!(
        st.current().unwrap().unwrap().1.dns.host_overrides[0]
            .description
            .as_deref(),
        Some("Label !")
    );
}

/// Review r2 of #945, finding 1: a raw CLI `apply` starts only under the
/// store lock, so it never interleaves with a store decision.
#[test]
fn r2_raw_apply_waits_for_the_store_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let tree = tmp.path().join("tree");
    panoptikon_gw::render::write_tree(
        &panoptikon_gw::render::render(&merged_fixture(), None).unwrap(),
        &tree,
    )
    .unwrap();
    let dir = root.join(store::STORE_REL);
    std::fs::create_dir_all(&dir).unwrap();
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))
        .unwrap();
    lock.lock().unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_panoptikon-gw"))
        .args(["apply", "--foreground", "--confirm-timeout", "30", "--root"])
        .arg(&root)
        .arg("--rendered")
        .arg(&tree)
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    let installed = root.join("etc/dnsmasq.d/panoptikon-dhcp.conf").exists();
    if installed {
        let _ = child.kill();
    }
    assert!(
        !installed,
        "raw apply installed while the store lock was held"
    );
    drop(lock);
    for _ in 0..100 {
        if root.join("etc/dnsmasq.d/panoptikon-dhcp.conf").exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let st = std::process::Command::new(env!("CARGO_BIN_EXE_panoptikon-gw"))
        .args(["confirm", "--root"])
        .arg(&root)
        .status()
        .unwrap();
    assert!(st.success());
    assert!(child.wait().unwrap().success());
}

/// Review r2 of #945, finding 2: outbound edits need a concrete strong ETag
/// (no wildcard), and the outbound list carries the ETag of its snapshot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r2_outbound_needs_a_concrete_etag() {
    let tmp = tempfile::tempdir().unwrap();
    let p = make_pki(tmp.path());
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    let srv = start(&root, &p.server).await;
    let c = client(&p.server, Some(&p.client));
    let b = &srv.base;
    let r = c.get(format!("{b}/nat/outbound")).send().await.unwrap();
    let tag = r
        .headers()
        .get("etag")
        .map(|v| v.to_str().unwrap().to_string())
        .expect("outbound list has an ETag");
    let state_tag = c
        .get(format!("{b}/desired-state"))
        .send()
        .await
        .unwrap()
        .headers()["etag"]
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(tag, state_tag);
    let out: Value = r.json().await.unwrap();
    let m = out["mappings"][0].clone();
    for bad in ["*", &format!("W/{tag}"), &format!("{tag}, *")] {
        let (code, v) = json_of(
            c.put(format!("{b}/nat/outbound/0"))
                .header("If-Match", bad)
                .json(&m)
                .send()
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(code, 428, "If-Match {bad}: {v}");
    }
    assert!(Store::new(&root).pending().is_none());
    let (code, v) = json_of(
        c.put(format!("{b}/nat/outbound/0"))
            .header("If-Match", &tag)
            .json(&m)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(code == 200 || code == 202, "{v}");
}

/// UI-B (#948): `Status.wan.mtu` and `Status.wan.connected_since`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_reports_wan_mtu_and_session_start() {
    let tmp = tempfile::tempdir().unwrap();
    let p = make_pki(tmp.path());
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    let net = root.join("sys/class/net/ppp0");
    std::fs::create_dir_all(net.join("statistics")).unwrap();
    std::fs::write(net.join("operstate"), "unknown\n").unwrap();
    std::fs::write(net.join("mtu"), "1492\n").unwrap();
    std::fs::create_dir_all(root.join("run/panoptikon-gw")).unwrap();
    std::fs::write(root.join("run/panoptikon-gw/wan-up"), "1796299200\n").unwrap();
    let srv = start(&root, &p.server).await;
    let c = client(&p.server, Some(&p.client));
    let (_, v) = json_of(c.get(format!("{}/status", srv.base)).send().await.unwrap()).await;
    assert_eq!(v["wan"]["link_up"], true, "{v}");
    assert_eq!(v["wan"]["mtu"], 1492);
    assert_eq!(v["wan"]["connected_since"], 1796299200u64);
    // Link down: no session start, MTU still read.
    std::fs::write(net.join("operstate"), "down\n").unwrap();
    let (_, v) = json_of(c.get(format!("{}/status", srv.base)).send().await.unwrap()).await;
    assert_eq!(v["wan"]["connected_since"], Value::Null);
    assert_eq!(v["wan"]["mtu"], 1492);
}

/// UI-A (#951): a pending transaction carries its diffs, generations say
/// why they ended, and list GETs show the installed (pending) state with a
/// marker while `GET /desired-state` stays on the confirmed one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pending_views_diffs_and_reasons() {
    let tmp = tempfile::tempdir().unwrap();
    let p = make_pki(tmp.path());
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    let srv = start(&root, &p.server).await;
    let c = client(&p.server, Some(&p.client));
    let b = &srv.base;
    let (code, v) = json_of(
        c.post(format!("{b}/dns/hosts?confirm_timeout=600"))
            .header("X-Panoptikon-Actor", "alice")
            .json(&json!({"host": "pend", "domain": "example.test", "ips": ["10.99.0.95"]}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 202, "{v}");
    let tx = v["transaction"]["id"].as_str().unwrap().to_string();

    // The pending transaction carries its diffs (also after a reload).
    let (_, l) = json_of(c.get(format!("{b}/transactions")).send().await.unwrap()).await;
    assert_eq!(l["pending"]["id"], tx.as_str());
    assert!(
        l["pending"]["state_diff"]
            .as_str()
            .unwrap()
            .contains("pend.example.test"),
        "{l}"
    );
    assert!(l["pending"]["rendered_diff"]
        .as_str()
        .unwrap()
        .contains("local-data: \"pend.example.test. A 10.99.0.95\""));

    // Lists show the installed (pending) state, marked.
    let r = c.get(format!("{b}/dns/hosts")).send().await.unwrap();
    assert_eq!(r.headers()["x-panoptikon-pending"], tx.as_str());
    assert_eq!(r.headers()["x-panoptikon-generation"], "2");
    let hosts: Value = r.json().await.unwrap();
    assert!(hosts.to_string().contains("pend"), "{hosts}");
    for path in [
        "dhcp/reservations",
        "nat/forwards",
        "nat/outbound",
        "dns/zones",
        "dns/settings",
        "dhcp/scope",
        "dns/domain-overrides",
    ] {
        let r = c.get(format!("{b}/{path}")).send().await.unwrap();
        assert_eq!(r.status(), 200, "{path}");
        assert_eq!(r.headers()["x-panoptikon-pending"], tx.as_str(), "{path}");
    }
    // The desired state stays the confirmed one (If-Match base), marked.
    let r = c.get(format!("{b}/desired-state")).send().await.unwrap();
    assert_eq!(r.headers()["x-panoptikon-generation"], "1");
    assert_eq!(r.headers()["x-panoptikon-pending"], tx.as_str());
    assert!(!r.text().await.unwrap().contains("pend.example.test"));

    // Rolled back by an operator: the reason names them.
    let (code, _) = decide(&c, b, "rollback").await;
    assert_eq!(code, 200);
    let r = c.get(format!("{b}/dns/hosts")).send().await.unwrap();
    assert!(r.headers().get("x-panoptikon-pending").is_none());
    assert!(!r.text().await.unwrap().contains("pend"));
    let (_, l) = json_of(c.get(format!("{b}/transactions")).send().await.unwrap()).await;
    let g = &l["generations"][0];
    assert_eq!(g["status"], "rolled_back");
    let reason = g["reason"].as_str().unwrap_or_default();
    assert!(reason.starts_with("rolled back by"), "{g}");
    assert!(reason.contains(CN), "{g}");

    // Not confirmed in time: the reason says so.
    let (code, _) = json_of(
        c.post(format!("{b}/dns/hosts?confirm_timeout=10"))
            .json(&json!({"host": "late", "domain": "example.test", "ips": ["10.99.0.96"]}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 202);
    tokio::time::sleep(Duration::from_secs(11)).await;
    let (_, l) = json_of(c.get(format!("{b}/transactions")).send().await.unwrap()).await;
    let g = &l["generations"][0];
    assert_eq!(g["status"], "rolled_back", "{l}");
    assert_eq!(g["reason"], "confirm deadline expired");
    // Confirmed generations have no reason.
    assert_eq!(l["generations"][2]["reason"], Value::Null, "{l}");
}
