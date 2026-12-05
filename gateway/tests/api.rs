//! Gateway management API over real mTLS on loopback, against a scratch
//! root (the apply path installs into a temp directory; no services are
//! touched). Certificates come from `panoptikon-gw pki` code.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use panoptikon_gw::api::{self, AppState, Priv};
use panoptikon_gw::apply;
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
        Priv::in_process(root.to_path_buf()),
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
    assert_eq!(Some(out.generation), panoptikon_gw::apply::active_gen(root));
    st.confirm(&caller).unwrap();
    assert_eq!(st.current_generation(), Some(out.generation));
    state
}

async fn json_of(r: reqwest::Response) -> (u16, Value) {
    let code = r.status().as_u16();
    let v = r.json::<Value>().await.unwrap_or(Value::Null);
    (code, v)
}

fn protocol_lock(root: &Path) -> std::fs::File {
    let path = root.join(store::STORE_REL).join("protocol.lock");
    let lock = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    lock.lock().unwrap();
    lock
}

async fn submit_configuration(c: &reqwest::Client, server: &Server, key: &str) -> Value {
    submit_description(c, server, key, key).await
}

/// Submit the current desired state with a new host override description.
async fn submit_description(
    c: &reqwest::Client,
    server: &Server,
    key: &str,
    description: &str,
) -> Value {
    let r = c
        .get(format!("{}/desired-state", server.base))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let tag = r.headers()["etag"].clone();
    let mut state: Value = r.json().await.unwrap();
    state["dns"]["host_overrides"][0]["description"] = json!(description);
    let (status, change) = json_of(
        c.post(format!("{}/changes", server.base))
            .header("Idempotency-Key", key)
            .header("If-Match", tag)
            .json(&json!({"operation": "apply_desired_state", "state": state}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 202, "{change}");
    // The accepted response is durable before installation finishes.
    drop(protocol_lock(&server.root));
    assert!(apply::read_state(&server.root).unwrap().applied);
    change
}

async fn decision(
    c: &reqwest::Client,
    server: &Server,
    id: &str,
    verb: &str,
    key: &str,
) -> (u16, Value) {
    json_of(
        c.post(format!("{}/changes/{id}/{verb}", server.base))
            .header("Idempotency-Key", key)
            .send()
            .await
            .unwrap(),
    )
    .await
}

async fn export_ids(c: &reqwest::Client, server: &Server, after: u64, limit: usize) -> Vec<u64> {
    let (status, page) = json_of(
        c.get(format!(
            "{}/exports?after_generation={after}&limit={limit}",
            server.base
        ))
        .send()
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(status, 200, "{page}");
    page["exports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|snapshot| snapshot["generation"].as_u64().unwrap())
        .collect()
}

fn update_apply_state(root: &Path, update: impl FnOnce(&mut apply::State)) {
    let mut state = apply::read_state(root).unwrap();
    update(&mut state);
    std::fs::write(root.join(apply::STATE), serde_json::to_vec(&state).unwrap()).unwrap();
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
    assert_eq!(v["desired"]["generation"], 2);
    assert_eq!(v["pending_change_id"], Value::Null);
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
        c.post(format!("{b}/changes"))
            .header("Idempotency-Key", "forbidden-restart-01")
            .json(&json!({"operation": "restart_service", "service": "nftables"}))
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
    let (code, v) = json_of(c.get(format!("{b}/changes?limit=0")).send().await.unwrap()).await;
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn change_retry_confirm_and_export_share_the_apply_generation() {
    let dir = tempfile::tempdir().unwrap();
    let pki = make_pki(dir.path());
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    let old = Store::new(&root).current_generation().unwrap();
    let server = start(&root, &pki.server).await;
    let c = client(&pki.server, Some(&pki.client));
    let base = &server.base;
    let capabilities: Value = c
        .get(format!("{base}/capabilities"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(capabilities["contract_version"], "1.1.0");
    let r = c.get(format!("{base}/desired-state")).send().await.unwrap();
    let tag = r.headers()["etag"].clone();
    let mut state: Value = r.json().await.unwrap();
    assert_eq!(state["host"]["wan_monitor"]["alert_command"], "<redacted>");
    state["dns"]["host_overrides"][0]["description"] = json!("Changed with v1.1");
    let body = json!({"operation": "apply_desired_state", "state": state});
    let submit = |body: &Value| {
        c.post(format!("{base}/changes"))
            .header("Idempotency-Key", "config-change-key-01")
            .header("If-Match", tag.clone())
            .json(body)
    };
    let r = submit(&body).send().await.unwrap();
    assert_eq!(r.status(), 202);
    let location = r.headers()["location"].to_str().unwrap().to_string();
    let change: Value = r.json().await.unwrap();
    let n = change["generation"].as_u64().unwrap();
    let id = change["id"].as_str().unwrap();
    assert_eq!(location, format!("/api/v1/changes/{id}"));
    assert_eq!(change["status"], "applying");
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let r = c.get(format!("{base}/changes/{id}")).send().await.unwrap();
            let status: Value = r.json().await.unwrap();
            if status["status"] == "pending" {
                break;
            }
            assert_eq!(status["status"], "applying", "{status}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(Some(n), panoptikon_gw::apply::active_gen(&root));
    assert!(change["steps"].as_array().unwrap().len() >= 2);
    assert_eq!(Store::new(&root).current_generation(), Some(old));
    assert!(Store::new(&root)
        .confirmed_exports(old, 10)
        .unwrap()
        .is_empty());
    let r = c.get(format!("{base}/dns/hosts")).send().await.unwrap();
    assert_eq!(r.headers()["x-panoptikon-pending"], id);
    assert_eq!(r.headers()["x-panoptikon-generation"], n.to_string());
    let r = c.get(format!("{base}/desired-state")).send().await.unwrap();
    assert_eq!(r.headers()["etag"], tag);
    let status: Value = c
        .get(format!("{base}/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["desired"]["generation"], old);
    assert_eq!(status["applied"]["generation"], n);
    assert_eq!(status["observed"]["generation"], n);

    let (_, replay) = json_of(submit(&body).send().await.unwrap()).await;
    assert_eq!(replay, change);
    let (http, conflict) = json_of(
        submit(&json!({"operation":"update_ddns"}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(http, 409);
    assert_eq!(conflict["code"], "idempotency_conflict");

    let decide = || {
        c.post(format!("{base}/changes/{id}/confirm"))
            .header("Idempotency-Key", "decision-change-key-01")
    };
    let (http, confirmed) = json_of(decide().send().await.unwrap()).await;
    assert_eq!(http, 200, "{confirmed}");
    assert_eq!(confirmed["status"], "confirmed");
    let (_, decision_replay) = json_of(decide().send().await.unwrap()).await;
    assert_eq!(decision_replay, confirmed);
    let (http, conflict) = decision(&c, &server, id, "confirm", "different-confirm-key").await;
    assert_eq!(http, 409, "{conflict}");
    assert_eq!(conflict["code"], "transaction_decided");

    // Simulate a crash after committing the generation but before the
    // decision receipt was published. Replay must recover the committed result.
    let principal = serde_json::to_vec(&(CN, None::<&str>, "decision-change-key-01")).unwrap();
    let receipt_id = panoptikon_gw::import::sha256_hex(&principal);
    let receipt_path = root
        .join(store::STORE_REL)
        .join("receipts")
        .join(format!("chg-{receipt_id}.json"));
    let mut receipt: Value =
        serde_json::from_slice(&std::fs::read(&receipt_path).unwrap()).unwrap();
    receipt["reply"] = Value::Null;
    std::fs::write(receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let (http, recovered) = json_of(decide().send().await.unwrap()).await;
    assert_eq!(http, 200, "{recovered}");
    assert_eq!(recovered["status"], "confirmed");
    assert_eq!(recovered["generation"], n);
    let old_submission = submit(&body).send().await.unwrap();
    assert!(!old_submission
        .headers()
        .contains_key("x-panoptikon-pending"));
    assert_eq!(old_submission.json::<Value>().await.unwrap(), change);
    let exported: Value = c
        .get(format!("{base}/exports?after_generation={old}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(exported["exports"].as_array().unwrap().len(), 1);
    assert_eq!(exported["exports"][0]["generation"], n);
    assert_eq!(
        exported["exports"][0]["state"]["host"]["wan_monitor"]["alert_command"],
        "<redacted>"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unsupported_and_stale_writes_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let pki = make_pki(dir.path());
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let state = bootstrap(&root);
    let s = start(&root, &pki.server).await;
    let c = client(&pki.server, Some(&pki.client));
    let base = &s.base;
    assert_eq!(
        c.put(format!("{base}/desired-state"))
            .json(&state)
            .send()
            .await
            .unwrap()
            .status(),
        405
    );
    let (http, error) = json_of(
        c.post(format!("{base}/changes"))
            .header("Idempotency-Key", "stale-key-gateway-001")
            .header("If-Match", "\"stale\"")
            .json(&json!({"operation":"apply_desired_state","state":state}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(http, 412);
    assert_eq!(error["code"], "etag_mismatch");
    assert_eq!(error["source"], "gateway");
    assert_eq!(error["retryable"], false);
    assert!(error["request_id"].is_string());
    assert!(Store::new(&root).pending().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expired_generation_reverts_and_is_never_exported() {
    let dir = tempfile::tempdir().unwrap();
    let pki = make_pki(dir.path());
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    let old = Store::new(&root).current_generation().unwrap();
    let s = start(&root, &pki.server).await;
    let c = client(&pki.server, Some(&pki.client));
    let response = submit_configuration(&c, &s, "timeout-change-key-01").await;
    let id = response["id"].as_str().unwrap();
    update_apply_state(&root, |state| state.deadline = Some(apply::uptime() - 1.0));
    let (http, conflict) = decision(&c, &s, id, "confirm", "expired-confirm-key").await;
    assert_eq!(http, 409, "{conflict}");
    assert_eq!(conflict["code"], "transaction_decided");
    let (http, change) = json_of(
        c.get(format!("{}/changes/{id}", s.base))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(http, 200, "{change}");
    assert_eq!(change["status"], "rolled_back");
    assert_eq!(panoptikon_gw::apply::active_gen(&root), Some(old));
    assert!(Store::new(&root)
        .confirmed_exports(old, 10)
        .unwrap()
        .is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rollback_replays_and_recovers_an_interrupted_apply() {
    let dir = tempfile::tempdir().unwrap();
    let pki = make_pki(dir.path());
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    let old = Store::new(&root).current_generation().unwrap();
    let s = start(&root, &pki.server).await;
    let c = client(&pki.server, Some(&pki.client));

    let submitted = submit_configuration(&c, &s, "ordinary-rollback-change").await;
    let id = submitted["id"].as_str().unwrap();
    let rolled_back = decision(&c, &s, id, "rollback", "ordinary-rollback-decision").await;
    assert_eq!(rolled_back.0, 202, "{rolled_back:?}");
    assert_eq!(rolled_back.1["status"], "rolled_back");
    assert_eq!(
        decision(&c, &s, id, "rollback", "ordinary-rollback-decision").await,
        rolled_back
    );
    assert_eq!(apply::active_gen(&root), Some(old));

    let submitted = submit_configuration(&c, &s, "interrupted-apply-change").await;
    let id = submitted["id"].as_str().unwrap();
    let writer = protocol_lock(&root);
    update_apply_state(&root, |state| state.applied = false);
    for (verb, key) in [
        ("confirm", "interrupt-confirm-key"),
        ("rollback", "interrupt-rollback-key"),
    ] {
        let (http, busy) = decision(&c, &s, id, verb, key).await;
        assert_eq!(http, 409, "{busy}");
        assert_eq!(busy["code"], "change_in_progress");
        assert_eq!(busy["retryable"], true);
    }
    drop(writer);
    // The helper disappeared without marking the generation fully applied.
    let (http, conflict) = decision(&c, &s, id, "confirm", "interrupt-confirm-key").await;
    assert_eq!(http, 409, "{conflict}");
    assert_eq!(conflict["code"], "change_in_progress");
    let (http, rolled_back) = decision(&c, &s, id, "rollback", "interrupt-rollback-key").await;
    assert_eq!(http, 202, "{rolled_back}");
    assert_eq!(rolled_back["status"], "rolled_back");
    assert_eq!(apply::active_gen(&root), Some(old));
    assert!(export_ids(&c, &s, old, 2).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn api_cannot_decide_a_local_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let pki = make_pki(dir.path());
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let mut state = bootstrap(&root);
    state.dns.host_overrides[0].description = Some("Local change".into());
    let applied = cli_apply(&root, state).unwrap();
    let id = format!("local-{}", applied.generation);
    let s = start(&root, &pki.server).await;
    let c = client(&pki.server, Some(&pki.client));
    for (verb, key) in [
        ("confirm", "local-confirm-attempt"),
        ("rollback", "local-rollback-attempt"),
    ] {
        let (http, conflict) = decision(&c, &s, &id, verb, key).await;
        assert_eq!(http, 409, "{conflict}");
        assert_eq!(conflict["code"], "local_transaction");
    }
    assert_eq!(
        apply::read_state(&root).unwrap().pending,
        Some(applied.generation)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn confirm_replay_succeeds_through_export_failure_and_cursor_keeps_every_generation() {
    let dir = tempfile::tempdir().unwrap();
    let pki = make_pki(dir.path());
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    let old = Store::new(&root).current_generation().unwrap();
    let export_dir = root.join(store::STORE_REL).join("exports");
    let saved_exports = export_dir.with_extension("saved");
    std::fs::rename(&export_dir, &saved_exports).unwrap();
    std::fs::write(&export_dir, b"export sink unavailable").unwrap();
    let s = start(&root, &pki.server).await;
    let c = client(&pki.server, Some(&pki.client));

    let first = submit_configuration(&c, &s, "first-export-test-change").await;
    let id = first["id"].as_str().unwrap();
    let generation = first["generation"].as_u64().unwrap();
    let confirmed = decision(&c, &s, id, "confirm", "first-export-test-confirm").await;
    assert_eq!(confirmed.0, 200, "{confirmed:?}");
    assert_eq!(confirmed.1["status"], "confirmed");
    assert_eq!(Store::new(&root).current_generation(), Some(generation));
    assert_eq!(
        decision(&c, &s, id, "confirm", "first-export-test-confirm").await,
        confirmed
    );
    let (http, unavailable) = json_of(
        c.get(format!("{}/exports?after_generation={old}", s.base))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(http, 503, "{unavailable}");
    assert_eq!(unavailable["retryable"], true);

    std::fs::remove_file(&export_dir).unwrap();
    std::fs::rename(&saved_exports, &export_dir).unwrap();
    let second = submit_configuration(&c, &s, "second-export-test-change").await;
    let newest = second["generation"].as_u64().unwrap();
    let (http, latest) = decision(
        &c,
        &s,
        second["id"].as_str().unwrap(),
        "confirm",
        "second-export-test-confirm",
    )
    .await;
    assert_eq!(http, 200, "{latest}");
    assert!(!export_dir.join(format!("{generation}.json")).exists());
    assert_eq!(export_ids(&c, &s, 0, 1).await, vec![old]);
    assert_eq!(export_ids(&c, &s, old, 1).await, vec![generation]);
    assert_eq!(export_ids(&c, &s, generation, 1).await, vec![newest]);
    assert!(export_ids(&c, &s, newest, 1).await.is_empty());
    assert_eq!(export_ids(&c, &s, old, 10).await, vec![generation, newest]);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exports_created_before_the_api_group_are_reshared() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let dir = tempfile::tempdir().unwrap();
    let pki = make_pki(dir.path());
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    let generation = Store::new(&root).current_generation().unwrap();
    let export = root
        .join(store::STORE_REL)
        .join("exports")
        .join(format!("{generation}.json"));
    let group = root.join("etc/group");
    assert!(!group.exists());
    let gid = std::fs::metadata(&export).unwrap().gid();
    std::fs::set_permissions(&export, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(
        &group,
        format!("{}:x:{gid}:\n", panoptikon_gw::render::API_USER),
    )
    .unwrap();
    let s = start(&root, &pki.server).await;
    let c = client(&pki.server, Some(&pki.client));
    assert_eq!(export_ids(&c, &s, 0, 10).await, vec![generation]);
    assert_eq!(std::fs::metadata(&export).unwrap().mode() & 0o777, 0o640);
}

async fn status_of(c: &reqwest::Client, server: &Server) -> Value {
    let (code, v) = json_of(
        c.get(format!("{}/status", server.base))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    v
}

/// #960: many parallel reads share the bounded helper connections; none is
/// refused, and the change history stays paginated.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_reads_share_the_helper() {
    let dir = tempfile::tempdir().unwrap();
    let pki = make_pki(dir.path());
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    let s = start(&root, &pki.server).await;
    let c = client(&pki.server, Some(&pki.client));
    let first = submit_configuration(&c, &s, "concurrent-reads-change-1").await;
    let (http, _) = decision(
        &c,
        &s,
        first["id"].as_str().unwrap(),
        "confirm",
        "concurrent-reads-confirm-1",
    )
    .await;
    assert_eq!(http, 200);
    let second = submit_configuration(&c, &s, "concurrent-reads-change-2").await;

    let paths = [
        "status",
        "exports?after_generation=0",
        "changes?limit=1",
        "generations?limit=2",
        "dns/hosts",
        "audit?lines=5",
    ];
    let reads: Vec<_> = (0..48)
        .map(|i| {
            let c = c.clone();
            let url = format!("{}/{}", s.base, paths[i % paths.len()]);
            tokio::spawn(async move {
                let r = c.get(&url).send().await.unwrap();
                (url, r.status().as_u16(), r.text().await.unwrap())
            })
        })
        .collect();
    for read in reads {
        let (url, code, body) = read.await.unwrap();
        assert_eq!(code, 200, "{url}: {body}");
        if url.ends_with("changes?limit=1") {
            let page: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(page["changes"].as_array().unwrap().len(), 1);
            assert_eq!(page["changes"][0]["id"], second["id"]);
            assert_eq!(page["pending_change_id"], second["id"]);
        }
    }
}

/// #960: `GET /status` reuses a live observation for a short time, but
/// never across a change of the applied generation, and the reused answer
/// keeps its own `checked_at`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_reuses_observations_only_for_the_same_generation() {
    let dir = tempfile::tempdir().unwrap();
    let pki = make_pki(dir.path());
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    let s = start(&root, &pki.server).await;
    let c = client(&pki.server, Some(&pki.client));

    let before = status_of(&c, &s).await;
    let old = before["applied"]["generation"].as_u64().unwrap();
    assert_eq!(before["observed"]["generation"], old);
    let change = submit_configuration(&c, &s, "status-cache-change-01").await;
    let n = change["generation"].as_u64().unwrap();
    assert_ne!(n, old);
    // The applied generation changed: a fresh observation, at once.
    let after = status_of(&c, &s).await;
    assert_eq!(after["applied"]["generation"], n);
    assert_eq!(after["observed"]["generation"], n, "{after}");

    // Drift appears after the cached observation was taken.
    let primed_at = std::time::Instant::now();
    let primed = status_of(&c, &s).await;
    assert!(primed["observed"]["drift"].as_array().unwrap().is_empty());
    let link = root.join("etc/dnsmasq.d/panoptikon-dhcp.conf");
    assert!(std::fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
    std::fs::remove_file(&link).unwrap();
    std::fs::write(&link, "# edited by hand\n").unwrap();
    let reused = status_of(&c, &s).await;
    if primed_at.elapsed() < api::OBSERVATION_TTL {
        assert_eq!(reused["observed"], primed["observed"]);
    }
    tokio::time::sleep(api::OBSERVATION_TTL + Duration::from_millis(100)).await;
    let fresh = status_of(&c, &s).await;
    let drift = fresh["observed"]["drift"].as_array().unwrap();
    assert!(drift.iter().any(|d| d["code"] == "managed_link"), "{fresh}");
    assert_eq!(fresh["observed"]["matches_applied"], false);
    assert_eq!(fresh["observed"]["generation"], n);
}

/// #960: expired receipts are pruned on the next write; replays inside the
/// window, change records and the confirmed export queue survive.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expired_receipts_are_pruned_without_losing_exports() {
    let dir = tempfile::tempdir().unwrap();
    let pki = make_pki(dir.path());
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    let old = Store::new(&root).current_generation().unwrap();
    let s = start(&root, &pki.server).await;
    let c = client(&pki.server, Some(&pki.client));

    let first = submit_configuration(&c, &s, "prune-test-change-0001").await;
    let first_id = first["id"].as_str().unwrap().to_string();
    let first_gen = first["generation"].as_u64().unwrap();
    let (http, _) = decision(&c, &s, &first_id, "confirm", "prune-test-confirm-001").await;
    assert_eq!(http, 200);
    let receipts = root.join(store::STORE_REL).join("receipts");
    let expired: Vec<PathBuf> = std::fs::read_dir(&receipts)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(expired.len(), 2, "submit and confirm receipts");
    expire_receipts(&root, &expired);

    let second = submit_configuration(&c, &s, "prune-test-change-0002").await;
    for path in &expired {
        assert!(!path.exists(), "{} survived", path.display());
    }
    // The open change keeps its receipt and replays as before.
    let (code, replay) = decision(
        &c,
        &s,
        second["id"].as_str().unwrap(),
        "confirm",
        "prune-test-confirm-002",
    )
    .await;
    assert_eq!(code, 200, "{replay}");
    let (code, again) = decision(
        &c,
        &s,
        second["id"].as_str().unwrap(),
        "confirm",
        "prune-test-confirm-002",
    )
    .await;
    assert_eq!((code, &again), (200, &replay));
    // History is kept (far below the retained count).
    let (code, record) = json_of(
        c.get(format!("{}/changes/{first_id}", s.base))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 200, "{record}");
    assert_eq!(record["status"], "confirmed");
    let newest = second["generation"].as_u64().unwrap();
    assert_eq!(
        export_ids(&c, &s, 0, 10).await,
        vec![old, first_gen, newest]
    );
}

/// Make `receipts` prunable: two days old on the boot clock (same boot),
/// and outside the newest `RETAINED_RECEIPTS` (filler receipts created
/// after them).
fn expire_receipts(root: &Path, receipts: &[PathBuf]) {
    for path in receipts {
        let mut receipt: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let uptime = receipt["written"]["uptime"].as_f64().unwrap();
        receipt["written"]["uptime"] = json!(uptime - 2.0 * 86_400.0);
        std::fs::write(path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    }
    let dir = root.join(store::STORE_REL);
    let counter = dir.join("sequence.json");
    let counted: Value = serde_json::from_slice(&std::fs::read(&counter).unwrap()).unwrap();
    let mut next = counted["next"].as_u64().unwrap();
    for n in 0..panoptikon_gw::changes::RETAINED_RECEIPTS {
        let filler = json!({"fingerprint": "filler", "reply": null, "seq": next});
        std::fs::write(
            dir.join("receipts").join(format!("chg-{n:064x}.json")),
            filler.to_string(),
        )
        .unwrap();
        next += 1;
    }
    std::fs::write(&counter, json!({ "next": next }).to_string()).unwrap();
}

fn receipt_file(root: &Path, key: &str) -> PathBuf {
    let principal = serde_json::to_vec(&(CN, None::<&str>, key)).unwrap();
    root.join(store::STORE_REL).join("receipts").join(format!(
        "chg-{}.json",
        panoptikon_gw::import::sha256_hex(&principal)
    ))
}

/// Review #963: once the receipt of a submit is pruned, the same
/// Idempotency-Key starts a new change with a new id, and a late confirm of
/// the first attempt is refused instead of confirming the new generation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reused_key_never_reuses_a_change_id() {
    let dir = tempfile::tempdir().unwrap();
    let pki = make_pki(dir.path());
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    let s = start(&root, &pki.server).await;
    let c = client(&pki.server, Some(&pki.client));
    let key = "reused-change-key-0001";

    let first = submit_description(&c, &s, key, "first attempt").await;
    let first_id = first["id"].as_str().unwrap().to_string();
    let (http, _) = decision(&c, &s, &first_id, "confirm", "reused-confirm-key-01").await;
    assert_eq!(http, 200);

    // The retention window has passed and the submit receipt was pruned
    // (pruning itself is covered by `expired_receipts_are_pruned_...`).
    std::fs::remove_file(receipt_file(&root, key)).unwrap();
    let (http, refused) = decision(&c, &s, &first_id, "confirm", "reused-confirm-key-02").await;
    assert_eq!(http, 409, "{refused}");

    let second = submit_description(&c, &s, key, "second attempt").await;
    let second_id = second["id"].as_str().unwrap().to_string();
    assert_ne!(second_id, first_id, "change id reused");
    assert_ne!(second["generation"], first["generation"]);

    // The late confirm of attempt 1 does not touch attempt 2.
    let (http, late) = decision(&c, &s, &first_id, "confirm", "reused-confirm-key-03").await;
    assert_eq!(http, 409, "{late}");
    assert_eq!(late["code"], "transaction_decided");
    let (code, open) = json_of(
        c.get(format!("{}/changes/{second_id}", s.base))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 200, "{open}");
    assert_eq!(open["status"], "pending");
    let (code, history) = json_of(
        c.get(format!("{}/changes/{first_id}", s.base))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 200, "{history}");
    assert_eq!(history["status"], "confirmed");
    assert_eq!(history["generation"], first["generation"]);
    let (http, confirmed) = decision(&c, &s, &second_id, "confirm", "reused-confirm-key-04").await;
    assert_eq!(http, 200, "{confirmed}");
    assert_eq!(confirmed["generation"], second["generation"]);

    // The history pages with a cursor.
    let (code, page) = json_of(
        c.get(format!("{}/changes?limit=1", s.base))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 200, "{page}");
    assert_eq!(page["changes"][0]["id"], second_id);
    let cursor = page["next_cursor"].as_str().unwrap().to_string();
    let (code, page) = json_of(
        c.get(format!("{}/changes?limit=1&cursor={cursor}", s.base))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 200, "{page}");
    assert_eq!(page["changes"][0]["id"], first_id);
    assert!(page["next_cursor"].is_null());
    let (code, bad) = json_of(
        c.get(format!("{}/changes?cursor=nope", s.base))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        (code, bad["code"].as_str()),
        (400, Some("bad_request")),
        "{bad}"
    );
}
