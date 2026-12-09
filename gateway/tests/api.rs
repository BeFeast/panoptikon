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
    merged_fixture_from(&manifest().join("tests/fixtures"))
}

fn merged_fixture_from(fixtures: &Path) -> DesiredState {
    let fx = fixtures.join("pfsense");
    let (s, _) = import_pfsense(
        &std::fs::read(fx.join("config.xml")).unwrap(),
        Some(&fx.join("api")),
        &ImportOptions::default(),
    )
    .unwrap_or_else(|i| panic!("{}", i.report()));
    let o: Overlay =
        serde_json::from_str(&std::fs::read_to_string(fixtures.join("overlay.json")).unwrap())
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
    let cfg = api::tls::server_config(tls_dir, root).unwrap();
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
    bootstrap_state(root, merged_fixture())
}

fn bootstrap_state(root: &Path, state: DesiredState) -> DesiredState {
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
                plan_digest: None,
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

// Started explicitly by scripts/test-gateway-ui.sh. Use the same router,
// mTLS and isolated apply engine as the API integration tests.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "loopback Gateway fixture for Playwright"]
async fn playwright_gateway() {
    let directory = PathBuf::from(std::env::var_os("GATEWAY_E2E_DIR").unwrap());
    let fixtures = PathBuf::from(std::env::var_os("GATEWAY_E2E_FIXTURES").unwrap());
    let root = directory.join("root");
    std::fs::create_dir(&root).unwrap();
    let pki = make_pki(&directory);
    bootstrap_state(&root, merged_fixture_from(&fixtures));

    std::fs::create_dir_all(root.join("var/lib/misc")).unwrap();
    std::fs::write(
        root.join("var/lib/misc/dnsmasq.leases"),
        format!(
            "{} 02:00:00:00:00:55 10.99.0.155 e2e-phone *\n",
            store::now() + 3600
        ),
    )
    .unwrap();
    let server = start(&root, &pki.server).await;
    std::fs::write(
        directory.join("gateway-ready"),
        server.base.strip_suffix("/api/v1").unwrap(),
    )
    .unwrap();
    std::future::pending::<()>().await;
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
    let r = c
        .get(format!("{}/desired-state", server.base))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let tag = r.headers()["etag"].clone();
    let mut state: Value = r.json().await.unwrap();
    state["dns"]["host_overrides"][0]["description"] = json!(key);
    let (dry_status, dry) = json_of(
        c.post(format!("{}/dry-run", server.base))
            .header("If-Match", tag.clone())
            .json(&state)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(dry_status, 200, "{dry}");
    assert_eq!(dry["valid"], true, "{dry}");
    let (status, change) = json_of(
        c.post(format!("{}/changes", server.base))
            .header("Idempotency-Key", key)
            .header("If-Match", tag)
            .json(&json!({
                "operation": "apply_desired_state",
                "state": state,
                "plan_digest": dry["plan_digest"],
            }))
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

fn history_record(root: &Path, number: u64, created: u64) {
    let id = format!("chg-{number:064x}");
    let dir = root.join(store::STORE_REL).join("changes");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{id}.json")),
        json!({"id": id, "created_at": created, "status": "confirmed"}).to_string(),
    )
    .unwrap();
}

#[tokio::test]
async fn change_history_limits_and_cursor() {
    let temp = tempfile::tempdir().unwrap();
    let pki = make_pki(temp.path());
    let root = temp.path().join("root");
    for n in 0..205 {
        history_record(&root, n, 10);
    }
    let server = start(&root, &pki.server).await;
    let c = client(&temp.path().join("ca"), Some(&pki.client));
    let url = format!("{}/changes", server.base);

    let (status, first) = json_of(c.get(&url).send().await.unwrap()).await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["changes"].as_array().unwrap().len(), 50);
    assert_eq!(first["changes"][0]["id"], format!("chg-{:064x}", 0));
    assert_eq!(first["changes"][49]["id"], format!("chg-{:064x}", 49));
    assert!(first["pending_change_id"].is_null());
    let cursor = first["next"].as_str().unwrap();

    // Insert a newer change after the first read. The prior boundary still
    // starts at the next ID even though the first page has shifted.
    history_record(&root, 205, 11);
    let (status, second) = json_of(
        c.get(&url)
            .query(&[("limit", "200"), ("before", cursor)])
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 200, "{second}");
    let ids: Vec<_> = second["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        (50..205)
            .map(|n| format!("chg-{n:064x}"))
            .collect::<Vec<_>>()
    );
    assert!(second.get("next").is_none());

    let (status, max) = json_of(c.get(&url).query(&[("limit", 200)]).send().await.unwrap()).await;
    assert_eq!(status, 200, "{max}");
    assert_eq!(max["changes"].as_array().unwrap().len(), 200);
    assert!(max["next"].is_string());

    for query in [
        "limit=0",
        "limit=201",
        "before=",
        "before=bad",
        "before=10.local-../etc",
        "before=18446744073709551616.local-1",
    ] {
        let (status, body) = json_of(c.get(format!("{url}?{query}")).send().await.unwrap()).await;
        assert_eq!(status, 400, "{query}: {body}");
        assert_eq!(body["code"], "bad_request");
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn confirming_does_not_wait_for_history_io() {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let temp = tempfile::tempdir().unwrap();
    let pki = make_pki(temp.path());
    let root = temp.path().join("root");
    bootstrap(&root);
    for n in 0..250 {
        history_record(&root, n, 10);
    }
    let server = start(&root, &pki.server).await;
    let c = client(&temp.path().join("ca"), Some(&pki.client));
    let change = submit_configuration(&c, &server, "history-list-confirm-apply").await;
    let id = change["id"].as_str().unwrap();

    // Pause the directory scan on one file. Opening the write end only
    // succeeds once the listing has reached the FIFO.
    let slow_id = format!("chg-{:064x}", 999);
    let fifo = root
        .join(store::STORE_REL)
        .join("changes")
        .join(format!("{slow_id}.json"));
    assert!(std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    let listing = tokio::spawn({
        let request = c.get(format!("{}/changes?before=11.local-1", server.base));
        async move { json_of(request.send().await.unwrap()).await }
    });
    let mut writer = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&fifo)
            {
                Ok(writer) => break writer,
                Err(e) if e.raw_os_error() == Some(libc::ENXIO) => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(e) => panic!("opening stalled history fixture: {e}"),
            }
        }
    })
    .await
    .expect("listing did not reach the stalled history file");

    let confirmed = tokio::time::timeout(
        Duration::from_secs(5),
        decision(&c, &server, id, "confirm", "history-list-confirm-decision"),
    )
    .await;
    let still_listing = !listing.is_finished();
    // Put the FIFO outside this page's boundary so resolution only opens it once.
    write!(
        writer,
        "{}",
        json!({"created_at": 12, "id": slow_id, "status": "confirmed"})
    )
    .unwrap();
    drop(writer);

    let (status, body) = confirmed.expect("confirm waited for the history read");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "confirmed");
    assert!(still_listing);
    let (status, page) = listing.await.unwrap();
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["changes"].as_array().unwrap().len(), 50);
    assert!(page["next"].is_string());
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
    std::fs::read_to_string(root.join("etc/panoptikon-gw/dhcp-hosts")).unwrap_or_default()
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

/// A server that allows several client CNs (the default helper allows one).
async fn start_allowing(root: &Path, tls_dir: &Path, cns: &[&str]) -> Server {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let st = AppState::new(
        root.to_path_buf(),
        Priv::InProcess(root.to_path_buf()),
        cns.iter().map(|c| c.to_string()).collect(),
    );
    let tls = api::tls::server_config(tls_dir, root).unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        api::tls::serve(listener, tls, api::router(st), async {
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

/// A server started against a TLS dir whose pins fail the startup check:
/// models a restart where the operator bypasses that check, to show the
/// request path still fails closed.
async fn start_allowing_unchecked(root: &Path, tls_dir: &Path, cns: &[&str]) -> Server {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let st = AppState::new(
        root.to_path_buf(),
        Priv::InProcess(root.to_path_buf()),
        cns.iter().map(|c| c.to_string()).collect(),
    );
    let tls = api::tls::server_config_unchecked(tls_dir, root).unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        api::tls::serve(listener, tls, api::router(st), async {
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

async fn status_code(c: &reqwest::Client, server: &Server) -> (u16, Value) {
    json_of(
        c.get(format!("{}/status", server.base))
            .send()
            .await
            .unwrap(),
    )
    .await
}

fn pin(dir: &Path) -> String {
    pki::pin_line(&dir.join(pki::CLIENT_CERT)).unwrap()
}

/// Pin file in the TLS dir, marker under the scratch root next to it (the
/// layout of `make_pki` + `root`).
fn pin_paths(tls_dir: &Path) -> api::tls::PinPaths {
    api::tls::PinPaths::new(tls_dir, &tls_dir.parent().unwrap().join("root"))
}

/// Add pins the documented way (`pki pins-install --pin`: validated,
/// atomic, with the marker that keeps pinning in force).
fn write_pins(tls_dir: &Path, lines: &[String]) {
    api::tls::install_pins(&pin_paths(tls_dir), None, lines).unwrap();
}

/// `pki pins-revoke --spki` for the key of a pin line.
fn revoke(tls_dir: &Path, line: &str) {
    let spki = line.split_once(' ').unwrap().1;
    api::tls::revoke_pin(&pin_paths(tls_dir), spki).unwrap();
}

/// `pki pins-unrevoke --spki` (deliberate re-enable of a revoked key).
fn unrevoke(tls_dir: &Path, spki: &str) {
    api::tls::unrevoke_pin(&pin_paths(tls_dir), spki).unwrap();
}

/// #959: a pinned client key can be revoked alone. Planned rotation keeps
/// the Controller connected; a distinct client is untouched by both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_key_pins_rotate_and_revoke_one_key() {
    const BACKUP: &str = "panoptikon-backup";
    let tmp = tempfile::tempdir().unwrap();
    let p = make_pki(tmp.path());
    let ca = tmp.path().join("ca");
    let rotated = tmp.path().join("rotated");
    pki::issue(&ca, &rotated, pki::Kind::Client, CN, &[], &[], 30).unwrap();
    let backup = tmp.path().join("backup");
    pki::issue(&ca, &backup, pki::Kind::Client, BACKUP, &[], &[], 30).unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    let srv = start_allowing(&root, &p.server, &[CN, BACKUP]).await;

    // One reqwest client per identity: each keeps its connection open, so
    // the checks below also cover connections made before a pin change.
    let old = client(&p.server, Some(&p.client));
    let new = client(&p.server, Some(&rotated));
    let other = client(&p.server, Some(&backup));
    let all = [(&old, "old"), (&new, "new"), (&other, "backup")];

    // Before migration (no pin file): CA and CN only, as in v1.1.
    for (c, who) in all {
        assert_eq!(status_code(c, &srv).await.0, 200, "{who}");
    }

    // Migration: pin the keys in use. An unlisted key of an allowed CN fails.
    write_pins(&p.server, &[pin(&p.client), pin(&backup)]);
    assert_eq!(status_code(&old, &srv).await.0, 200);
    assert_eq!(status_code(&other, &srv).await.0, 200);
    let (code, v) = status_code(&new, &srv).await;
    assert_eq!(code, 403, "{v}");
    assert_eq!(v["error"], "client_key_not_pinned");

    // Planned rotation, overlap: both Controller keys are pinned.
    write_pins(&p.server, &[pin(&rotated)]);
    for (c, who) in all {
        assert_eq!(status_code(c, &srv).await.0, 200, "{who}");
    }

    // The old key is removed (planned retirement or emergency revocation):
    // it fails on its open connection and on a fresh one; the others work.
    revoke(&p.server, &pin(&p.client));
    let (code, v) = status_code(&old, &srv).await;
    assert_eq!(code, 403, "{v}");
    assert_eq!(v["error"], "client_key_not_pinned");
    let (code, _) = status_code(&client(&p.server, Some(&p.client)), &srv).await;
    assert_eq!(code, 403);
    let (code, v) = status_code(&new, &srv).await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["desired"]["generation"], 2);
    assert_eq!(status_code(&other, &srv).await.0, 200);

    // A key pinned under another CN does not count for its own CN.
    let backup_pin = pin(&backup).split_once(' ').unwrap().1.to_string();
    revoke(&p.server, &pin(&backup));
    // A revoked key comes back only after a deliberate unrevoke.
    api::tls::install_pins(&pin_paths(&p.server), None, &[format!("{CN} {backup_pin}")])
        .unwrap_err();
    unrevoke(&p.server, &backup_pin);
    write_pins(&p.server, &[format!("{CN} {backup_pin}")]);
    assert_eq!(status_code(&other, &srv).await.0, 403);
    assert_eq!(status_code(&new, &srv).await.0, 200);
    revoke(&p.server, &format!("{CN} {backup_pin}"));
    unrevoke(&p.server, &backup_pin);
    write_pins(&p.server, &[pin(&backup)]);
    assert_eq!(status_code(&other, &srv).await.0, 200);

    // A broken pin file trusts nobody, and refuses to start a server.
    let pins_path = p.server.join(pki::CLIENT_PINS);
    std::fs::write(&pins_path, "garbage\n").unwrap();
    for (c, who) in all {
        assert_eq!(status_code(c, &srv).await.0, 403, "{who}");
    }
    assert!(api::tls::server_config(&p.server, &root).is_err());

    // Recovery from a broken file: deny-all, then add the pins again.
    api::tls::revoke_all_pins(&pin_paths(&p.server)).unwrap();
    write_pins(&p.server, &[pin(&rotated), pin(&backup)]);
    // The file disappears while pinning is in force: every client is refused,
    // on open connections and new ones, and a restart does not reopen access.
    assert_eq!(status_code(&new, &srv).await.0, 200);
    std::fs::remove_file(&pins_path).unwrap();
    for (c, who) in all {
        assert_eq!(status_code(c, &srv).await.0, 403, "{who}");
    }
    let (code, _) = status_code(&client(&p.server, Some(&p.client)), &srv).await;
    assert_eq!(code, 403);
    assert!(api::tls::server_config(&p.server, &root).is_err());
    let restarted = start_allowing_unchecked(&root, &p.server, &[CN, BACKUP]).await;
    assert_eq!(
        status_code(&client(&p.server, Some(&rotated)), &restarted)
            .await
            .0,
        403
    );

    // Recovery is adding the pins again, effective at once without a restart.
    write_pins(&p.server, &[pin(&rotated), pin(&backup)]);
    assert_eq!(status_code(&new, &srv).await.0, 200);
    assert_eq!(status_code(&old, &srv).await.0, 403);

    // Leaving pinning is explicit: disable, and only a restart returns to
    // CA + CN; the running server stays closed.
    api::tls::disable_pins(&pin_paths(&p.server)).unwrap();
    assert_eq!(status_code(&new, &srv).await.0, 403);
    let fresh = start_allowing(&root, &p.server, &[CN, BACKUP]).await;
    assert_eq!(
        status_code(&client(&p.server, Some(&p.client)), &fresh)
            .await
            .0,
        200
    );
}

/// #959: the only Controller key is compromised and no replacement exists
/// yet. `pki pins-revoke-all` cuts it off at once (open connection too),
/// survives a restart without blocking startup, and a later install of the
/// replacement pin restores access without a restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revoke_all_cuts_off_the_last_key_until_a_replacement_is_pinned() {
    let tmp = tempfile::tempdir().unwrap();
    let p = make_pki(tmp.path());
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    write_pins(&p.server, &[pin(&p.client)]);
    let srv = start_allowing(&root, &p.server, &[CN]).await;
    let only = client(&p.server, Some(&p.client));
    assert_eq!(status_code(&only, &srv).await.0, 200);

    api::tls::revoke_all_pins(&pin_paths(&p.server)).unwrap();
    let (code, v) = status_code(&only, &srv).await;
    assert_eq!(code, 403, "{v}");
    assert_eq!(v["error"], "client_key_not_pinned");
    // Restart: the server starts and keeps refusing the key.
    let restarted = start_allowing(&root, &p.server, &[CN]).await;
    assert_eq!(
        status_code(&client(&p.server, Some(&p.client)), &restarted)
            .await
            .0,
        403
    );

    // Replacement key enrolled later: access returns without a restart.
    let ca = tmp.path().join("ca");
    let replacement = tmp.path().join("replacement");
    pki::issue(&ca, &replacement, pki::Kind::Client, CN, &[], &[], 30).unwrap();
    write_pins(&p.server, &[pin(&replacement)]);
    let new = client(&p.server, Some(&replacement));
    assert_eq!(status_code(&new, &restarted).await.0, 200);
    assert_eq!(status_code(&new, &srv).await.0, 200);
    assert_eq!(status_code(&only, &srv).await.0, 403);
}

/// A server with a given helper; returns the state too (to look at the
/// refusal audit queue).
async fn start_with_helper(
    root: &Path,
    tls_dir: &Path,
    helper: Priv,
) -> (Server, std::sync::Arc<AppState>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let st = AppState::new(
        root.to_path_buf(),
        helper,
        [CN.to_string()].into_iter().collect(),
    );
    let tls = api::tls::server_config(tls_dir, root).unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let app = api::router(st.clone());
    tokio::spawn(async move {
        api::tls::serve(listener, tls, app, async {
            let _ = rx.await;
        })
        .await
        .unwrap();
    });
    (
        Server {
            base: format!("https://127.0.0.1:{}/api/v1", addr.port()),
            root: root.to_path_buf(),
            _stop: tx,
        },
        st,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn saturated_helper_reads_leave_room_for_transaction_decisions() {
    use panoptikon_gw::privileged::{self, Request};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let tmp = tempfile::tempdir().unwrap();
    let pki = make_pki(tmp.path());
    let root = tmp.path().join("root");
    bootstrap(&root);
    let socket = tmp.path().join("helper.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let (server, _) = start_with_helper(&root, &pki.server, Priv::Socket(socket)).await;
    let client = client(&pki.server, Some(&pki.client));
    let url = format!("{}/firewall/ruleset", server.base);

    // Hold all three read connections open while others try to enter.
    let mut reads = tokio::task::JoinSet::new();
    for _ in 0..3 {
        let request = client.get(&url).timeout(Duration::from_secs(170));
        reads.spawn(async move { json_of(request.send().await.unwrap()).await });
    }
    let limit = Duration::from_secs(5);
    let held = tokio::time::timeout(limit, async {
        let mut held = Vec::new();
        for _ in 0..3 {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            conn.read_to_end(&mut request).await.unwrap();
            assert!(matches!(
                serde_json::from_slice(&request).unwrap(),
                Request::Ruleset
            ));
            held.push(conn);
        }
        held
    })
    .await
    .expect("all read slots should be occupied");

    // Run every transaction request independently, as systemd does.
    let helper = tokio::spawn({
        let root = root.clone();
        async move {
            while let Ok((mut conn, _)) = listener.accept().await {
                let root = root.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    conn.read_to_end(&mut request).await.unwrap();
                    let request = serde_json::from_slice(&request).unwrap();
                    assert!(
                        !matches!(request, Request::Ruleset),
                        "an extra read reached the helper"
                    );
                    let reply =
                        tokio::task::spawn_blocking(move || privileged::handle(&root, request))
                            .await
                            .unwrap();
                    conn.write_all(&serde_json::to_vec(&reply).unwrap())
                        .await
                        .unwrap();
                });
            }
        }
    });

    tokio::time::timeout(limit, async {
        let (a, b, c) = tokio::join!(
            client.get(&url).send(),
            client.get(&url).send(),
            client.get(&url).send(),
        );
        for response in [a.unwrap(), b.unwrap(), c.unwrap()] {
            assert_eq!(response.status(), 503);
            assert_eq!(response.headers()["retry-after"], "1");
            let (_, error) = json_of(response).await;
            assert_eq!(error["code"], "helper_busy");
            assert_eq!(error["retryable"], true);
        }
    })
    .await
    .expect("excess reads should be refused promptly");

    let change = submit_configuration(&client, &server, "helper-capacity-submit").await;
    let id = change["id"].as_str().unwrap();
    let (status, change) = tokio::time::timeout(
        limit,
        decision(&client, &server, id, "confirm", "helper-capacity-confirm"),
    )
    .await
    .expect("confirm should complete while reads are saturated");
    assert_eq!(status, 200, "{change}");
    assert_eq!(change["status"], "confirmed");

    let change = submit_configuration(&client, &server, "helper-capacity-rollback-submit").await;
    let id = change["id"].as_str().unwrap();
    let (status, change) = tokio::time::timeout(
        limit,
        decision(&client, &server, id, "rollback", "helper-capacity-rollback"),
    )
    .await
    .expect("rollback should complete while reads are saturated");
    assert_eq!(status, 202, "{change}");
    assert_eq!(change["status"], "rolled_back");

    // Expire both deadlines to exercise the read-triggered rollback backstop.
    let confirmed_generation = Store::new(&root).current_generation();
    let change = submit_configuration(&client, &server, "helper-capacity-expired-submit").await;
    let id = change["id"].as_str().unwrap();
    update_apply_state(&root, |state| state.deadline = Some(apply::uptime() - 1.0));
    let mut pending = Store::new(&root).pending().unwrap();
    pending.deadline = store::now() - 1;
    std::fs::write(
        root.join(store::STORE_REL).join("pending.json"),
        serde_json::to_vec(&pending).unwrap(),
    )
    .unwrap();
    let response = tokio::time::timeout(
        limit,
        client.get(format!("{}/changes/{id}", server.base)).send(),
    )
    .await
    .expect("reconciliation should complete while reads are saturated")
    .unwrap();
    let (status, change) = json_of(response).await;
    assert_eq!(status, 200, "{change}");
    assert_eq!(change["status"], "rolled_back");
    assert_eq!(apply::active_gen(&root), confirmed_generation);

    assert!(
        reads.try_join_next().is_none(),
        "reads should still be held"
    );
    for mut conn in held {
        conn.write_all(br#"{"ok":true,"result":{"ruleset":{"nftables":[]}}}"#)
            .await
            .unwrap();
    }
    while let Some(result) = reads.join_next().await {
        assert_eq!(result.unwrap().0, 200);
    }
    helper.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stalled_submit_bounds_conflicts_and_leaves_room_for_refusal_audit() {
    use panoptikon_gw::privileged::{self, Request};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let tmp = tempfile::tempdir().unwrap();
    let pki = make_pki(tmp.path());
    let root = tmp.path().join("root");
    let mut state = bootstrap(&root);
    let socket = tmp.path().join("helper.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let (server, _) = start_with_helper(&root, &pki.server, Priv::Socket(socket)).await;
    let client = client(&pki.server, Some(&pki.client));
    let url = format!("{}/changes", server.base);
    let store = Store::new(&root);
    let (generation, confirmed) = store.current().unwrap().unwrap();
    let etag = store::etag(generation, &confirmed);
    state.dns.host_overrides[0].description = Some("admission test".into());
    let dry = panoptikon_gw::changes::dry_run(
        &store,
        state.clone(),
        Some(&etag),
        &Caller {
            by: CN.into(),
            actor: None,
            op: "dryRun".into(),
            target: None,
        },
    )
    .unwrap();
    let body = json!({
        "operation": "apply_desired_state",
        "state": state,
        "plan_digest": dry.plan_digest,
    });
    let submit = |key: &str| {
        client
            .post(&url)
            .header("Idempotency-Key", key)
            .header("If-Match", &etag)
            .json(&body)
    };

    let first = tokio::spawn({
        let request = submit("held-first-submit");
        async move { json_of(request.send().await.unwrap()).await }
    });
    let (mut held_submit, request) = tokio::time::timeout(Duration::from_secs(5), async {
        let (mut conn, _) = listener.accept().await.unwrap();
        let mut body = Vec::new();
        conn.read_to_end(&mut body).await.unwrap();
        (conn, serde_json::from_slice::<Request>(&body).unwrap())
    })
    .await
    .expect("first submit should reach the helper");
    assert!(matches!(&request, Request::SubmitChange { .. }));

    let audit = tokio::spawn({
        let root = root.clone();
        async move {
            while let Ok((mut conn, _)) = listener.accept().await {
                let mut body = Vec::new();
                conn.read_to_end(&mut body).await.unwrap();
                let request = serde_json::from_slice(&body).unwrap();
                assert!(matches!(&request, Request::Audit { .. }));
                let reply = privileged::handle(&root, request);
                conn.write_all(&serde_json::to_vec(&reply).unwrap())
                    .await
                    .unwrap();
            }
        }
    });

    let (status, error) = tokio::time::timeout(Duration::from_secs(5), async {
        let response = client.post(&url).body("{").send().await.unwrap();
        json_of(response).await
    })
    .await
    .expect("the invalid write should be refused while the submit is stalled");
    assert_eq!(status, 400, "{error}");
    assert!(store.audit_tail(10).iter().any(|record| {
        record.by == CN && record.op == "POST /api/v1/changes" && record.result == "bad_request"
    }));

    let (status, error) = tokio::time::timeout(Duration::from_secs(13), async {
        json_of(submit("overlapping-submit").send().await.unwrap()).await
    })
    .await
    .expect("the concurrent submit should be refused within the protocol lock wait");
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "change_in_progress");
    assert_eq!(error["retryable"], true);
    assert!(!first.is_finished());

    let reply = tokio::task::spawn_blocking(move || privileged::handle(&root, request))
        .await
        .unwrap();
    held_submit
        .write_all(&serde_json::to_vec(&reply).unwrap())
        .await
        .unwrap();
    drop(held_submit);
    let (status, change) = first.await.unwrap();
    assert_eq!(status, 202, "{change}");
    audit.abort();
}

fn pin_refusal_records(root: &Path) -> Vec<Value> {
    std::fs::read_to_string(root.join(store::AUDIT_REL))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .filter(|v: &Value| v["result"] == "client_key_not_pinned")
        .collect()
}

async fn refused_write(c: &reqwest::Client, srv: &Server, i: usize) -> (u16, Value) {
    json_of(
        c.post(format!("{}/changes", srv.base))
            .header("Idempotency-Key", format!("unpinned-write-{i:03}"))
            .header("X-Panoptikon-Actor", "alice")
            .json(&json!({"operation": "dns_restart"}))
            .send()
            .await
            .unwrap(),
    )
    .await
}

/// #959 review 7/8: a key-pin refusal never involves the privileged helper.
/// With a helper socket that accepts and never answers (at capacity, or
/// hung), refused writes still get their 403 at once, the helper sees no
/// connection, and nothing is written to the audit log (refusals are
/// journal-only). The pinned key keeps working.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pin_refusals_skip_the_helper_and_the_audit_log() {
    let tmp = tempfile::tempdir().unwrap();
    let p = make_pki(tmp.path());
    let ca = tmp.path().join("ca");
    let other = tmp.path().join("other-key");
    pki::issue(&ca, &other, pki::Kind::Client, CN, &[], &[], 30).unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    write_pins(&p.server, &[pin(&p.client)]);
    let sock = tmp.path().join("stuck-helper.sock");
    let stuck = tokio::net::UnixListener::bind(&sock).unwrap();
    let held = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new()));
    {
        let held = held.clone();
        tokio::spawn(async move {
            while let Ok((conn, _)) = stuck.accept().await {
                held.lock().await.push(conn);
            }
        });
    }
    let (srv, _st) = start_with_helper(&root, &p.server, Priv::Socket(sock)).await;
    let unpinned = client(&p.server, Some(&other));
    const N: usize = 50;
    let started = std::time::Instant::now();
    for i in 0..N {
        let (code, v) = refused_write(&unpinned, &srv, i).await;
        assert_eq!(code, 403, "{v}");
        assert_eq!(v["error"], "client_key_not_pinned");
    }
    // Reads, HEAD-like probes and unknown routes are refused the same way.
    let (code, v) = json_of(
        unpinned
            .get(format!("{}/nope", srv.base))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(code, 403, "{v}");
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "refusals waited for the helper: {:?}",
        started.elapsed()
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        held.lock().await.len(),
        0,
        "no helper connection for refusals"
    );
    assert!(
        pin_refusal_records(&root).is_empty(),
        "refusals are journal-only"
    );
}

/// #959 review 6: `pki pin` fails (non-zero, nothing on stdout) on anything
/// but a readable certificate; it never prints a hash of empty input.
#[test]
fn pki_pin_fails_without_a_certificate() {
    let tmp = tempfile::tempdir().unwrap();
    let p = make_pki(tmp.path());
    let run = |path: &Path| {
        std::process::Command::new(env!("CARGO_BIN_EXE_panoptikon-gw"))
            .args(["pki", "pin", "--cert"])
            .arg(path)
            .output()
            .unwrap()
    };
    let empty = tmp.path().join("empty.crt");
    std::fs::write(&empty, "").unwrap();
    let garbage = tmp.path().join("garbage.crt");
    std::fs::write(&garbage, "not a certificate\n").unwrap();
    for bad in [
        tmp.path().join("missing.crt"),
        empty,
        garbage,
        p.client.join("client.key"),
        tmp.path().to_path_buf(),
    ] {
        let out = run(&bad);
        assert!(!out.status.success(), "{}", bad.display());
        assert!(out.stdout.is_empty(), "{}: {:?}", bad.display(), out.stdout);
    }
    let out = run(&p.client.join("client.crt"));
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap().trim(),
        pin(&p.client)
    );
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
    // An unreadable lease file is 503, not an empty list.
    let lease_file = root.join("var/lib/misc/dnsmasq.leases");
    let saved = std::fs::read(&lease_file).unwrap();
    std::fs::remove_file(&lease_file).unwrap();
    std::fs::create_dir(&lease_file).unwrap();
    let (code, v) = json_of(c.get(format!("{b}/dhcp/leases")).send().await.unwrap()).await;
    assert_eq!(code, 503, "{v}");
    assert_eq!(v["code"], "leases_unreadable");
    std::fs::remove_dir(&lease_file).unwrap();
    std::fs::write(&lease_file, saved).unwrap();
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
            plan_digest: None,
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
    assert_eq!(capabilities["contract_version"], "1.3.0");
    let r = c.get(format!("{base}/desired-state")).send().await.unwrap();
    let tag = r.headers()["etag"].clone();
    let mut state: Value = r.json().await.unwrap();
    assert_eq!(state["host"]["wan_monitor"]["alert_command"], "<redacted>");
    state["dns"]["host_overrides"][0]["description"] = json!("Changed with v1.1");
    let response = c
        .post(format!("{base}/dry-run"))
        .json(&state)
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["etag"], tag);
    let (status, legacy_dry) = json_of(response).await;
    assert_eq!(status, 200, "{legacy_dry}");
    assert_eq!(legacy_dry["base_etag"], tag.to_str().unwrap());
    let (status, dry) = json_of(
        c.post(format!("{base}/dry-run"))
            .header("If-Match", tag.clone())
            .json(&state)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 200, "{dry}");
    assert_eq!(dry["valid"], true, "{dry}");
    assert_eq!(dry["plan_digest"].as_str().unwrap().len(), 64);
    assert_eq!(legacy_dry["plan_digest"], dry["plan_digest"]);
    let body = json!({"operation": "apply_desired_state", "state": state, "plan_digest": dry["plan_digest"]});
    let mut changed = body.clone();
    changed["state"]["dns"]["host_overrides"][0]["description"] = json!("Different payload");
    let (status, error) = json_of(
        c.post(format!("{base}/changes"))
            .header("Idempotency-Key", "different-payload-key")
            .header("If-Match", tag.clone())
            .json(&changed)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "plan_changed");
    assert!(Store::new(&root).pending().is_none());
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
    let s = start(&root, &pki.server).await;
    let c = client(&pki.server, Some(&pki.client));
    let base = &s.base;
    let (http, error) = json_of(
        c.post(format!("{base}/dry-run"))
            .json(&merged_fixture())
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(http, 404, "{error}");
    assert_eq!(error["code"], "not_found");
    let state = bootstrap(&root);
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
    assert_eq!(http, 428);
    assert_eq!(error["code"], "dry_run_required");
    assert_eq!(error["source"], "gateway");
    assert_eq!(error["retryable"], false);
    assert!(error["request_id"].is_string());
    // Stale If-Match on dry-run returns 412 etag_mismatch.
    let (http, error) = json_of(
        c.post(format!("{base}/dry-run"))
            .header("If-Match", "\"stale\"")
            .json(&state)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(http, 412, "{error}");
    assert_eq!(error["code"], "etag_mismatch");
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

fn write_lease(root: &Path, mac: &str, ip: std::net::Ipv4Addr) {
    std::fs::create_dir_all(root.join("var/lib/misc")).unwrap();
    std::fs::write(
        root.join("var/lib/misc/dnsmasq.leases"),
        format!("{} {mac} {ip} other *\n", store::now() + 3600),
    )
    .unwrap();
}

/// Re-review of #961, finding 2: rollback switches stored generations and
/// never runs the lease check, even when a lease now conflicts with the
/// generation it goes back to.
#[test]
fn rollback_ignores_lease_conflicts() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let base = bootstrap(&root);
    let kept = base.dhcp.as_ref().unwrap().reservations[0].clone();
    let mut next = base.clone();
    next.dhcp.as_mut().unwrap().reservations.remove(0);
    cli_apply(&root, next).unwrap();
    write_lease(&root, "02:00:00:00:00:99", kept.ip);
    Store::new(&root).rollback(&cli()).unwrap();
    let (_, current) = Store::new(&root).current().unwrap().unwrap();
    assert!(current.dhcp.unwrap().reservations.contains(&kept));
}

/// Lab review of #945, B1: a remote write cannot move the LAN address. The
/// API and unbound bind it, so a moved address would cut off LAN DNS and the
/// API itself until the confirm deadline. Dry-run and apply both refuse it.
#[test]
fn remote_writes_cannot_change_the_lan() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let base = bootstrap(&root);
    let st = Store::new(&root);
    let (generation, current) = st.current().unwrap().unwrap();
    let tag = store::etag(generation, &current);
    for change in [
        (|s: &mut DesiredState| s.lan.address = "10.99.0.2".parse().unwrap())
            as fn(&mut DesiredState),
        |s: &mut DesiredState| s.lan.prefix = 16,
    ] {
        let mut moved = base.clone();
        change(&mut moved);
        let dry = st.dry_run(moved.clone(), Some(&tag), true).unwrap();
        assert!(!dry.valid, "{:?}", dry.protected_fields);
        assert!(dry.protected_fields.iter().any(|p| p == "lan"));
        let err = st
            .apply_state(
                ApplyRequest {
                    state: moved,
                    if_match: Some(tag.clone()),
                    plan_digest: None,
                    confirm_timeout: 60,
                    source: ChangeSource::Api,
                    restored_from: None,
                    enforce_protected: true,
                },
                &Caller {
                    by: CN.into(),
                    op: "apply_desired_state".into(),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert_eq!(err.status, 422, "{err:?}");
        assert_eq!(err.error, "protected_field");
        assert!(err.details.iter().any(|d| d == "lan"), "{:?}", err.details);
        assert!(st.pending().is_none());
        assert_eq!(st.current_generation(), Some(generation));
    }
}

/// #1017 lab kill-helper: SIGKILL of the root helper while it armed the
/// rollback guards left the engine's generation pending with no guard and no
/// store transaction. Every later write was refused as transaction_pending
/// until a manual rollback or a reboot. Once the deadline has passed, the
/// next write rolls it back first, as the backstop would.
#[test]
fn unrecorded_pending_generation_is_rolled_back_after_its_deadline() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let base = bootstrap(&root);
    let st = Store::new(&root);
    let confirmed = st.current_generation().unwrap();
    let mut next = base.clone();
    next.dns.host_overrides[0].description = Some("helper killed".into());
    cli_apply(&root, next.clone()).unwrap();
    let engine = apply::read_state(&root).unwrap();
    let orphan = engine.pending.expect("engine generation pending");
    // The helper died before the store recorded the transaction.
    std::fs::remove_file(root.join(store::STORE_REL).join("pending.json")).unwrap();
    assert!(st.pending().is_none());

    // Before the deadline a write is refused: a guard may still decide it.
    let err = cli_apply(&root, next.clone()).unwrap_err();
    assert_eq!(err.error, "transaction_pending", "{err:?}");
    assert_eq!(apply::read_state(&root).unwrap().pending, Some(orphan));

    // Past the deadline (scratch roots have no backstop grace) a read leaves
    // it alone; the next write rolls it back first and applies.
    update_apply_state(&root, |s| s.deadline = Some(0.0));
    assert!(st.sync_locked().unwrap().is_none());
    assert_eq!(apply::read_state(&root).unwrap().pending, Some(orphan));
    let out = cli_apply(&root, next).unwrap();
    let after = apply::read_state(&root).unwrap();
    assert!(
        after.pending.is_some_and(|n| n != orphan),
        "{after:?} {out:?}"
    );
    assert_eq!(st.current_generation(), Some(confirmed));
}

/// Review of #1023: an orphan that never reached the daemons is dropped
/// without a service restore; one that was switched in gets the full
/// rollback.
#[test]
fn unrecorded_orphan_cleanup_depends_on_whether_it_was_switched_in() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let base = bootstrap(&root);
    let st = Store::new(&root);
    let confirmed = apply::read_state(&root).unwrap().confirmed;
    let mut next = base.clone();
    next.dns.host_overrides[0].description = Some("orphan".into());

    // Switched in: full rollback.
    cli_apply(&root, next.clone()).unwrap();
    let switched = apply::read_state(&root).unwrap().pending.unwrap();
    assert_eq!(
        apply::guard_unrecorded(&root, switched).unwrap(),
        apply::OrphanOutcome::RolledBack
    );
    st.sync_locked().unwrap();
    assert_eq!(apply::active_gen(&root), confirmed);

    // Pending recorded while arming, before the switch: the generation
    // exists, `active` still names the previous one, nothing was applied.
    update_apply_state(&root, |s| {
        *s = apply::State {
            pending: Some(switched),
            prev: confirmed,
            deadline: Some(0.0),
            boot_id: s.boot_id.clone(),
            services: [("unbound.service".to_string(), true)].into(),
            ..apply::State::default()
        }
    });
    assert_eq!(
        apply::guard_unrecorded(&root, switched).unwrap(),
        apply::OrphanOutcome::Discarded
    );
    let after = apply::read_state(&root).unwrap();
    assert_eq!(after.pending, None, "{after:?}");
    assert_eq!(after.confirmed, confirmed);
    assert!(after.restore.is_none());
    assert_eq!(apply::active_gen(&root), confirmed);
    assert_eq!(
        apply::guard_unrecorded(&root, switched).unwrap(),
        apply::OrphanOutcome::Gone
    );
    // The protocol still works.
    cli_apply(&root, next).unwrap();
}

fn dry_run_current(store: &Store, state: DesiredState) -> store::DryRun {
    let (generation, base) = store.current().unwrap().unwrap();
    let tag = store::etag(generation, &base);
    store.dry_run(state, Some(&tag), false).unwrap()
}

/// Re-review #3 of #961: restoring a confirmed generation never runs the
/// shadowing or lease checks; pre-existing shadowing and a lease conflict
/// do not block it.
#[test]
fn restore_with_existing_shadowing_and_leases_succeeds() {
    use panoptikon_gw::model::{OutboundMapping, Protocol};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let mut shadowed = merged_fixture();
    shadowed.nat.outbound_mappings.push(OutboundMapping {
        source: "10.99.0.44/32".into(),
        protocol: Some(Protocol::Udp),
        source_port: Some(500),
        static_port: false,
        description: Some("random UDP 500".into()),
    });
    shadowed.nat.outbound_mappings.push(OutboundMapping {
        source: "10.99.0.44/32".into(),
        protocol: None,
        source_port: None,
        static_port: true,
        description: Some("static Any".into()),
    });
    shadowed.nat.outbound_mappings.push(OutboundMapping {
        source: "10.99.0.44/32".into(),
        protocol: Some(Protocol::Udp),
        source_port: None,
        static_port: true,
        description: Some("shadowed".into()),
    });
    let base = bootstrap_state(&root, shadowed);
    let first = Store::new(&root).current_generation().unwrap();
    let kept = base.dhcp.as_ref().unwrap().reservations[0].clone();
    let mut next = base.clone();
    next.nat.outbound_mappings.pop();
    next.dhcp.as_mut().unwrap().reservations.remove(0);
    cli_apply(&root, next).unwrap();
    Store::new(&root).confirm(&cli()).unwrap();
    write_lease(&root, "02:00:00:00:00:99", kept.ip);
    let st = Store::new(&root);
    let (_, current) = st.current().unwrap().unwrap();
    // The dry run of the same state reports both, as warnings.
    let dry = dry_run_current(&st, base.clone());
    assert!(dry.valid, "{dry:?}");
    let codes: Vec<&str> = dry
        .confirm_warnings
        .iter()
        .map(|w| w.code.as_str())
        .collect();
    assert!(
        codes.contains(&"outbound_shadowed") && codes.contains(&"lease_conflict"),
        "{dry:?}"
    );
    // Restore installs the generation as a new pending one.
    let out = st
        .restore(first, Some(store::content_etag(&current)), 60, &cli())
        .unwrap();
    let restored = Store::new(&root).load_generation(out.generation).unwrap();
    assert_eq!(restored.nat.outbound_mappings, base.nat.outbound_mappings);
    assert!(restored.dhcp.unwrap().reservations.contains(&kept));
}

#[test]
fn scoped_custom_dns_allows_import_unrelated_apply_and_restore() {
    use base64::Engine;

    let custom = "forward-zone:\nname: \"scoped.example.test.\"\nforward-addr: fe80::1%igb0\n";
    let xml = include_str!("fixtures/pfsense/config.xml");
    let (prefix, rest) = xml.split_once("<custom_options>").unwrap();
    let (_, suffix) = rest.split_once("</custom_options>").unwrap();
    let xml = format!(
        "{prefix}<custom_options>{}</custom_options>{suffix}",
        base64::engine::general_purpose::STANDARD.encode(custom)
    );
    let (imported, issues) = import_pfsense(xml.as_bytes(), None, &ImportOptions::default())
        .unwrap_or_else(|i| panic!("{}", i.report()));
    let zone_warning = |warning: &String| warning.contains("IPv6 zone ID in forward-addr");
    assert!(issues.warnings.iter().any(zone_warning));
    let options = imported.dns.custom_options.as_ref().unwrap();
    assert_eq!(options.verbatim, custom);

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let base = bootstrap_state(&root, imported);
    let st = Store::new(&root);
    let first = st.current_generation().unwrap();
    let mut next = base.clone();
    next.dhcp.as_mut().unwrap().reservations[0].description = Some("Unrelated DHCP edit".into());
    let dry = st.dry_run(next.clone(), None, false).unwrap();
    assert!(dry.valid, "{dry:?}");
    assert!(dry.warnings.iter().any(zone_warning));
    cli_apply(&root, next).unwrap();
    st.confirm(&cli()).unwrap();

    let (_, current) = st.current().unwrap().unwrap();
    st.restore(first, Some(store::content_etag(&current)), 60, &cli())
        .unwrap();
    st.confirm(&cli()).unwrap();
    let (_, restored) = st.current().unwrap().unwrap();
    assert_eq!(restored.dns.custom_options, base.dns.custom_options);
    assert_eq!(restored.dhcp, base.dhcp);
}

/// Re-review #3 of #961: an unreadable lease file is a dry-run warning; the
/// apply goes through without reading it.
#[test]
fn unreadable_leases_only_warn_in_dry_run() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let base = bootstrap(&root);
    // A directory in place of the file: every read fails.
    std::fs::create_dir_all(root.join("var/lib/misc/dnsmasq.leases")).unwrap();
    let mut add = base.clone();
    add.dhcp
        .as_mut()
        .unwrap()
        .reservations
        .push(panoptikon_gw::model::Reservation {
            mac: "02:00:00:00:00:98".into(),
            ip: "10.99.0.44".parse().unwrap(),
            hostname: None,
            description: None,
            default_lease_secs: None,
            max_lease_secs: None,
            from_overlay: false,
        });
    let dry = dry_run_current(&Store::new(&root), add.clone());
    assert!(dry.valid, "{dry:?}");
    assert_eq!(dry.confirm_warnings.len(), 1, "{dry:?}");
    assert_eq!(dry.confirm_warnings[0].code, "leases_unreadable");
    assert!(dry
        .warnings
        .iter()
        .any(|w| w.contains("DHCP leases could not be read")));
    cli_apply(&root, add).unwrap();
}

/// An empty lease file: nothing to report.
#[test]
fn empty_lease_file_reports_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let base = bootstrap(&root);
    std::fs::create_dir_all(root.join("var/lib/misc")).unwrap();
    std::fs::write(root.join("var/lib/misc/dnsmasq.leases"), "").unwrap();
    let mut add = base.clone();
    add.dhcp.as_mut().unwrap().reservations[0].ip = "10.99.0.44".parse().unwrap();
    let dry = dry_run_current(&Store::new(&root), add);
    assert!(dry.valid && dry.confirm_warnings.is_empty(), "{dry:?}");
}

fn host_override(host: &str, domain: &str, ip: &str) -> panoptikon_gw::model::HostOverride {
    panoptikon_gw::model::HostOverride {
        host: host.into(),
        domain: domain.into(),
        ips: vec![ip.parse().unwrap()],
        description: None,
        aliases: Vec::new(),
    }
}

/// Imported blackhole overrides (`127.0.0.1`, `0.0.0.0`) do not block other
/// changes, and new non-host addresses only warn: the Gateway never blocks
/// on DNS override addresses.
#[test]
fn existing_blackhole_overrides_do_not_block_other_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let mut base = merged_fixture();
    let domain = base.dns.host_overrides[0].domain.clone();
    base.dns
        .host_overrides
        .push(host_override("ads", &domain, "127.0.0.1"));
    base.dns
        .host_overrides
        .push(host_override("tracker", &domain, "0.0.0.0"));
    // Bootstrap (no baseline yet): warnings only.
    let boot = cli_apply(&root, base.clone()).unwrap();
    assert!(boot
        .warnings
        .iter()
        .any(|w| w.starts_with("dns_override_unusual_address")));
    Store::new(&root).confirm(&cli()).unwrap();

    // An unrelated DHCP change: dry-run and apply pass, with warnings.
    let mut next = base.clone();
    next.dhcp
        .as_mut()
        .unwrap()
        .reservations
        .push(panoptikon_gw::model::Reservation {
            mac: "aa:bb:cc:00:0c:01".into(),
            ip: "10.99.0.95".parse().unwrap(),
            hostname: None,
            description: None,
            default_lease_secs: None,
            max_lease_secs: None,
            from_overlay: false,
        });
    let dry = dry_run_current(&Store::new(&root), next.clone());
    assert!(dry.valid, "{:?}", dry.errors);
    let unusual: Vec<_> = dry
        .warnings
        .iter()
        .filter(|w| w.starts_with("dns_override_unusual_address"))
        .collect();
    assert_eq!(unusual.len(), 2, "{:?}", dry.warnings);
    let out = cli_apply(&root, next.clone()).unwrap();
    assert!(out
        .warnings
        .iter()
        .any(|w| w.contains("127.0.0.1") && w.contains("loopback")));
    Store::new(&root).confirm(&cli()).unwrap();

    // A new override on the LAN broadcast address: a warning marked new, not a refusal.
    let broadcast = next.lan.broadcast().to_string();
    let mut bad = next.clone();
    bad.dns
        .host_overrides
        .push(host_override("bcast", &domain, &broadcast));
    let dry = dry_run_current(&Store::new(&root), bad.clone());
    assert!(dry.valid, "{:?}", dry.errors);
    assert!(
        dry.warnings.iter().any(|w| w.contains(&broadcast)
            && w.contains("LAN broadcast")
            && w.ends_with("(new record)")),
        "{:?}",
        dry.warnings
    );

    // A new blackhole applies with a warning.
    let mut hole = next.clone();
    hole.dns
        .host_overrides
        .push(host_override("blocked", &domain, "0.0.0.0"));
    let out = cli_apply(&root, hole).unwrap();
    assert!(out
        .warnings
        .iter()
        .any(|w| w.contains("blocked.") && w.contains("unspecified")));
}

/// Import a 127.0.0.1 override, remove it, confirm, restore the import: the
/// restore succeeds (as on main) with a warning.
#[test]
fn restore_of_a_generation_with_a_loopback_override_only_warns() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let mut base = merged_fixture();
    let domain = base.dns.host_overrides[0].domain.clone();
    base.dns
        .host_overrides
        .push(host_override("ads", &domain, "127.0.0.1"));
    cli_apply(&root, base.clone()).unwrap();
    let st = Store::new(&root);
    st.confirm(&cli()).unwrap();
    let with_ads = st.current_generation().unwrap();

    let mut next = base.clone();
    next.dns.host_overrides.retain(|h| h.host != "ads");
    cli_apply(&root, next).unwrap();
    st.confirm(&cli()).unwrap();

    let caller = Caller {
        by: "cli:test".into(),
        op: "restore".into(),
        ..Default::default()
    };
    // A restore is a remote-style write: it needs the current ETag.
    let (_, current) = st.current().unwrap().unwrap();
    let out = st
        .restore(with_ads, Some(store::content_etag(&current)), 600, &caller)
        .unwrap();
    assert!(
        out.warnings
            .iter()
            .any(|w| w.starts_with("dns_override_unusual_address") && w.contains("127.0.0.1")),
        "{:?}",
        out.warnings
    );
}

/// Issue #983: HTTP dry-run evaluates the submitted payload against If-Match,
/// rejects stale ETags with 412, and closes the ABA reservation + active lease
/// gap while keeping lease_conflict as a non-blocking warning.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dry_run_aba_rejects_stale_plan_and_surfaces_lease_warning() {
    let dir = tempfile::tempdir().unwrap();
    let pki = make_pki(dir.path());
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let _ = bootstrap(&root);
    let s = start(&root, &pki.server).await;
    let c = client(&pki.server, Some(&pki.client));
    let base = &s.base;

    // State A: read desired state and ETag.
    let read_a = c.get(format!("{base}/desired-state")).send().await.unwrap();
    let etag_a = read_a.headers()["etag"].to_str().unwrap().to_string();
    let gen_a = Store::new(&root).current_generation().unwrap();
    let state_a: Value = read_a.json().await.unwrap();

    // Candidate moves reservation 0 onto 10.99.0.44 (no active lease yet).
    let mut candidate = state_a.clone();
    candidate["dhcp"]["reservations"][0]["ip"] = json!("10.99.0.44");
    let (status, dry_a) = json_of(
        c.post(format!("{base}/dry-run"))
            .header("If-Match", &etag_a)
            .json(&candidate)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 200, "{dry_a}");
    assert_eq!(dry_a["valid"], true, "{dry_a}");
    assert!(
        dry_a["confirm_warnings"].as_array().unwrap().is_empty(),
        "{dry_a}"
    );
    let digest_a = dry_a["plan_digest"].as_str().unwrap().to_string();

    // State B confirmed: remove reservation 0.
    let (_, full_a) = Store::new(&root).current().unwrap().unwrap();
    let mut state_b = full_a;
    state_b.dhcp.as_mut().unwrap().reservations.remove(0);
    cli_apply(&root, state_b).unwrap();
    Store::new(&root).confirm(&cli()).unwrap();

    // Dry-run against A's stale If-Match returns the same 412 etag_mismatch conflict.
    let (status, err) = json_of(
        c.post(format!("{base}/dry-run"))
            .header("If-Match", &etag_a)
            .json(&candidate)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 412, "{err}");
    assert_eq!(err["code"], "etag_mismatch");

    // Another client now holds an active lease on 10.99.0.44, and A is restored (ABA).
    let leases = root.join("var/lib/misc/dnsmasq.leases");
    std::fs::create_dir_all(leases.parent().unwrap()).unwrap();
    std::fs::write(
        &leases,
        format!(
            "{} 02:00:00:00:00:99 10.99.0.44 other *\n",
            store::now() + 3600
        ),
    )
    .unwrap();
    let (gen_b, cur_b) = Store::new(&root).current().unwrap().unwrap();
    Store::new(&root)
        .restore(gen_a, Some(store::etag(gen_b, &cur_b)), 600, &cli())
        .unwrap();
    Store::new(&root).confirm(&cli()).unwrap();

    let read_a2 = c.get(format!("{base}/desired-state")).send().await.unwrap();
    let etag_a2 = read_a2.headers()["etag"].to_str().unwrap().to_string();
    assert_ne!(etag_a, etag_a2);

    // Submitting the old plan (A's ETag + digest) is refused with 409 plan_changed.
    let (status, err) = json_of(
        c.post(format!("{base}/changes"))
            .header("Idempotency-Key", "aba-old-plan-001")
            .header("If-Match", &etag_a)
            .json(&json!({
                "operation": "apply_desired_state",
                "state": candidate,
                "plan_digest": digest_a,
            }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 409, "{err}");
    assert_eq!(err["code"], "plan_changed");

    // Re-running dry-run against the restored ETag surfaces lease_conflict as a warning.
    let (status, dry_a2) = json_of(
        c.post(format!("{base}/dry-run"))
            .header("If-Match", &etag_a2)
            .json(&candidate)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 200, "{dry_a2}");
    assert_eq!(dry_a2["valid"], true, "{dry_a2}");
    assert!(
        dry_a2["confirm_warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "lease_conflict"),
        "{dry_a2}"
    );

    // Submitting with the fresh digest succeeds (lease_conflict is a warning, not a block).
    let (status, accepted) = json_of(
        c.post(format!("{base}/changes"))
            .header("Idempotency-Key", "aba-fresh-plan-002")
            .header("If-Match", &etag_a2)
            .json(&json!({
                "operation": "apply_desired_state",
                "state": candidate,
                "plan_digest": dry_a2["plan_digest"],
            }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 202, "{accepted}");
}

/// Issue #969: Gateway enforces server-side dry-run binding to (payload hash,
/// base ETag, actor) and expiry; confirm/rollback never require a dry-run token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn apply_desired_state_requires_matching_unexpired_dry_run_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let pki = make_pki(dir.path());
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let _ = bootstrap(&root);
    let s = start(&root, &pki.server).await;
    let c = client(&pki.server, Some(&pki.client));
    let base = &s.base;

    let read = c.get(format!("{base}/desired-state")).send().await.unwrap();
    let etag = read.headers()["etag"].to_str().unwrap().to_string();
    let mut candidate: Value = read.json().await.unwrap();
    candidate["dns"]["host_overrides"][0]["description"] = json!("issue-969");

    // 1. Submitting without plan_digest is refused with 428 dry_run_required.
    let (status, err) = json_of(
        c.post(format!("{base}/changes"))
            .header("Idempotency-Key", "no-dry-run-token-001")
            .header("If-Match", &etag)
            .header("X-Panoptikon-Actor", "alice")
            .json(&json!({
                "operation": "apply_desired_state",
                "state": candidate,
            }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 428, "{err}");
    assert_eq!(err["code"], "dry_run_required");

    // 2. Submitting a fabricated plan_digest without a prior dry-run is refused.
    let (status, err) = json_of(
        c.post(format!("{base}/changes"))
            .header("Idempotency-Key", "forged-dry-run-token-001")
            .header("If-Match", &etag)
            .header("X-Panoptikon-Actor", "alice")
            .json(&json!({
                "operation": "apply_desired_state",
                "state": candidate,
                "plan_digest": "a".repeat(64),
            }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 409, "{err}");
    assert_eq!(err["code"], "plan_changed");

    // 3. Alice runs dry-run; Bob cannot reuse Alice's dry-run token.
    let (status, dry) = json_of(
        c.post(format!("{base}/dry-run"))
            .header("If-Match", &etag)
            .header("X-Panoptikon-Actor", "alice")
            .json(&candidate)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 200, "{dry}");
    let digest = dry["plan_digest"].as_str().unwrap().to_string();

    let (status, err) = json_of(
        c.post(format!("{base}/changes"))
            .header("Idempotency-Key", "wrong-actor-token-001")
            .header("If-Match", &etag)
            .header("X-Panoptikon-Actor", "bob")
            .json(&json!({
                "operation": "apply_desired_state",
                "state": candidate,
                "plan_digest": digest,
            }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 409, "{err}");
    assert_eq!(err["code"], "plan_changed");

    // 4. Alice submitting a different payload or different ETag is refused.
    let mut modified = candidate.clone();
    modified["dns"]["host_overrides"][0]["description"] = json!("issue-969-tampered");
    let (status, err) = json_of(
        c.post(format!("{base}/changes"))
            .header("Idempotency-Key", "wrong-payload-token-001")
            .header("If-Match", &etag)
            .header("X-Panoptikon-Actor", "alice")
            .json(&json!({
                "operation": "apply_desired_state",
                "state": modified,
                "plan_digest": digest,
            }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 409, "{err}");
    assert_eq!(err["code"], "plan_changed");

    let (status, err) = json_of(
        c.post(format!("{base}/changes"))
            .header("Idempotency-Key", "wrong-etag-token-001")
            .header("If-Match", "\"999-wrong\"")
            .header("X-Panoptikon-Actor", "alice")
            .json(&json!({
                "operation": "apply_desired_state",
                "state": candidate,
                "plan_digest": digest,
            }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 409, "{err}");
    assert_eq!(err["code"], "plan_changed");

    // 5. Expiring Alice's dry-run ticket causes 409 dry_run_expired.
    let dry_dir = root.join(store::STORE_REL).join("dry-runs");
    for entry in std::fs::read_dir(&dry_dir).unwrap() {
        let path = entry.unwrap().path();
        let mut ticket: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        ticket["expires_at"] = json!(1);
        std::fs::write(&path, serde_json::to_vec(&ticket).unwrap()).unwrap();
    }
    let (status, err) = json_of(
        c.post(format!("{base}/changes"))
            .header("Idempotency-Key", "expired-dry-run-token-001")
            .header("If-Match", &etag)
            .header("X-Panoptikon-Actor", "alice")
            .json(&json!({
                "operation": "apply_desired_state",
                "state": candidate,
                "plan_digest": digest,
            }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 409, "{err}");
    assert_eq!(err["code"], "dry_run_expired");

    // 6. Fresh dry-run by Alice succeeds with 202, and confirm/rollback need no dry-run token.
    let (status, fresh_dry) = json_of(
        c.post(format!("{base}/dry-run"))
            .header("If-Match", &etag)
            .header("X-Panoptikon-Actor", "alice")
            .json(&candidate)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 200, "{fresh_dry}");
    let (status, accepted) = json_of(
        c.post(format!("{base}/changes"))
            .header("Idempotency-Key", "valid-dry-run-token-001")
            .header("If-Match", &etag)
            .header("X-Panoptikon-Actor", "alice")
            .json(&json!({
                "operation": "apply_desired_state",
                "state": candidate,
                "plan_digest": fresh_dry["plan_digest"],
            }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 202, "{accepted}");
    drop(protocol_lock(&root));
    let id = accepted["id"].as_str().unwrap();
    let (status, confirmed) = decision(&c, &s, id, "confirm", "confirm-without-dry-run-001").await;
    assert_eq!(status, 200, "{confirmed}");
    assert_eq!(confirmed["status"], "confirmed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_reconciles_pending_generation_after_boot_id_change() {
    let dir = tempfile::tempdir().unwrap();
    let pki = make_pki(dir.path());
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);
    let old = Store::new(&root).current_generation().unwrap();
    let s = start(&root, &pki.server).await;
    let c = client(&pki.server, Some(&pki.client));

    // Case 1: GET /changes/{id} is the first read after reboot while pending.
    let submitted = submit_configuration(&c, &s, "reboot-pending-change-read").await;
    let id = submitted["id"].as_str().unwrap();
    let pending_gen = submitted["generation"].as_u64().unwrap();
    assert_ne!(pending_gen, old);
    assert_eq!(apply::active_gen(&root), Some(pending_gen));

    // Simulate a reboot: kernel boot_id changed while both wall-clock pending.deadline
    // and previous-boot monotonic state.deadline are still in the future.
    update_apply_state(&root, |state| {
        state.boot_id = Some("00000000-0000-0000-0000-previousboot".into());
        state.deadline = Some(apply::uptime() + 3600.0);
    });
    assert!(
        Store::new(&root).pending().unwrap().deadline > store::now(),
        "wall-clock pending deadline must remain in the future"
    );

    let (http, change) = json_of(
        c.get(format!("{}/changes/{id}", s.base))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(http, 200, "{change}");
    assert_eq!(change["status"], "rolled_back", "{change}");
    assert!(change["deadline"].is_null(), "{change}");
    assert_eq!(apply::active_gen(&root), Some(old));
    assert!(Store::new(&root).pending().is_none());

    let (http, status_body) =
        json_of(c.get(format!("{}/status", s.base)).send().await.unwrap()).await;
    assert_eq!(http, 200, "{status_body}");
    assert!(status_body["pending_change_id"].is_null(), "{status_body}");
    assert_eq!(status_body["applied"]["generation"], old, "{status_body}");
    assert_eq!(status_body["desired"]["generation"], old, "{status_body}");

    // Case 2: GET /status is the first read after reboot while pending.
    let submitted2 = submit_configuration(&c, &s, "reboot-pending-status-read").await;
    let id2 = submitted2["id"].as_str().unwrap();
    let pending_gen2 = submitted2["generation"].as_u64().unwrap();
    assert_ne!(pending_gen2, old);
    assert_eq!(apply::active_gen(&root), Some(pending_gen2));

    update_apply_state(&root, |state| {
        state.boot_id = Some("00000000-0000-0000-0000-previousboot2".into());
        state.deadline = Some(apply::uptime() + 3600.0);
    });
    assert!(Store::new(&root).pending().unwrap().deadline > store::now());

    let resp = c.get(format!("{}/status", s.base)).send().await.unwrap();
    assert!(resp.headers().get("x-panoptikon-pending").is_none());
    let (http, status_body) = json_of(resp).await;
    assert_eq!(http, 200, "{status_body}");
    assert!(status_body["pending_change_id"].is_null(), "{status_body}");
    assert_eq!(status_body["applied"]["generation"], old, "{status_body}");
    assert_eq!(status_body["desired"]["generation"], old, "{status_body}");
    assert_eq!(apply::active_gen(&root), Some(old));
    assert!(Store::new(&root).pending().is_none());

    let (http, change2) = json_of(
        c.get(format!("{}/changes/{id2}", s.base))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(http, 200, "{change2}");
    assert_eq!(change2["status"], "rolled_back", "{change2}");
    assert!(change2["deadline"].is_null(), "{change2}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pki_cutover_swaps_mtls_identity_and_rejects_old_ca_client() {
    let dir = tempfile::tempdir().unwrap();
    let old_pki = make_pki(&dir.path().join("old"));
    let new_pki = make_pki(&dir.path().join("new"));
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    bootstrap(&root);

    let tls_dir = dir.path().join("live-tls");
    std::fs::create_dir_all(&tls_dir).unwrap();
    std::fs::copy(
        old_pki.server.join(panoptikon_gw::pki::CA_CERT),
        tls_dir.join(panoptikon_gw::pki::CA_CERT),
    )
    .unwrap();
    panoptikon_gw::api::tls::install_server(&tls_dir, &old_pki.server, None, &["127.0.0.1".into()])
        .unwrap();
    let old_pin =
        panoptikon_gw::pki::pin_line(&old_pki.client.join(panoptikon_gw::pki::CLIENT_CERT))
            .unwrap();
    let new_pin =
        panoptikon_gw::pki::pin_line(&new_pki.client.join(panoptikon_gw::pki::CLIENT_CERT))
            .unwrap();
    panoptikon_gw::api::tls::install_pins(
        &panoptikon_gw::api::tls::PinPaths::new(&tls_dir, &root),
        None,
        std::slice::from_ref(&old_pin),
    )
    .unwrap();

    // Before cutover: old client connects over real mTLS.
    let s1 = start(&root, &tls_dir).await;
    let old_client = client(&old_pki.server, Some(&old_pki.client));
    let (http, _) = json_of(
        old_client
            .get(format!("{}/status", s1.base))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(http, 200);
    drop(s1);

    // Run scripted cutover to the replacement CA + server + client pin.
    let report =
        panoptikon_gw::api::cutover::cutover(&panoptikon_gw::api::cutover::CutoverOptions {
            tls_dir: tls_dir.clone(),
            root: root.clone(),
            from: new_pki.server.clone(),
            ca_cert: None,
            pins: vec![new_pin],
            pins_from: None,
            deny_all: false,
            expected_names: vec!["127.0.0.1".into()],
            key_gid: None,
            backup_root: None,
            dry_run: false,
        })
        .unwrap();
    assert_eq!(report.installed_pins, 1);
    assert_eq!(report.revoked_old_keys, 1);

    // After cutover: old client fails TLS handshake, new client succeeds.
    let s2 = start(&root, &tls_dir).await;
    assert!(
        old_client
            .get(format!("{}/status", s2.base))
            .send()
            .await
            .is_err(),
        "client from compromised CA must be rejected after cutover"
    );
    let new_client = client(&new_pki.server, Some(&new_pki.client));
    let (http, _) = json_of(
        new_client
            .get(format!("{}/status", s2.base))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(http, 200);
}

// Finding 5: every shell block in docs/gateway-mtls-runbook.md must parse
// cleanly with `sh -n` (no bare `<placeholder>` syntax).
#[test]
fn mtls_runbook_shell_blocks_pass_sh_n() {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    let runbook_path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/gateway-mtls-runbook.md");
    let text = std::fs::read_to_string(&runbook_path)
        .unwrap_or_else(|e| panic!("reading {}: {e}", runbook_path.display()));

    let mut blocks: Vec<(usize, String)> = Vec::new();
    let mut in_sh = false;
    let mut start_line = 0usize;
    let mut current = String::new();

    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if !in_sh {
            if trimmed == "```sh" || trimmed == "```bash" {
                in_sh = true;
                start_line = idx + 1;
                current.clear();
            }
        } else if trimmed == "```" {
            blocks.push((start_line, std::mem::take(&mut current)));
            in_sh = false;
        } else {
            current.push_str(line);
            current.push('\n');
        }
    }
    assert!(!in_sh, "unclosed fenced shell block in runbook");
    assert!(
        !blocks.is_empty(),
        "expected at least one shell block in runbook"
    );

    for (line_no, script) in blocks {
        let mut child = Command::new("sh")
            .arg("-n")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawning sh -n");
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "runbook shell block starting at line {line_no} failed `sh -n`:\n{}\n--- script ---\n{script}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_observation_coalesces_caches_and_tracks_applied_generation() {
    use panoptikon_gw::privileged::{self, Request};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let tmp = tempfile::tempdir().unwrap();
    let pki = make_pki(tmp.path());
    let root = tmp.path().join("root");
    bootstrap(&root);
    let socket = tmp.path().join("helper.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();

    let observe_calls = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(tokio::sync::Notify::new());
    let first_started = Arc::new(tokio::sync::Notify::new());
    let helper = tokio::spawn({
        let root = root.clone();
        let observe_calls = observe_calls.clone();
        let gate = gate.clone();
        let first_started = first_started.clone();
        async move {
            while let Ok((mut conn, _)) = listener.accept().await {
                let root = root.clone();
                let observe_calls = observe_calls.clone();
                let gate = gate.clone();
                let first_started = first_started.clone();
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    conn.read_to_end(&mut raw).await.unwrap();
                    let req: Request = serde_json::from_slice(&raw).unwrap();
                    if matches!(req, Request::Observe) {
                        let n = observe_calls.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            first_started.notify_one();
                            gate.notified().await;
                        }
                    }
                    let reply = tokio::task::spawn_blocking(move || privileged::handle(&root, req))
                        .await
                        .unwrap();
                    conn.write_all(&serde_json::to_vec(&reply).unwrap())
                        .await
                        .unwrap();
                });
            }
        }
    });

    // Use a short TTL so expiry can be verified deterministically without long sleeps.
    let api_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = api_listener.local_addr().unwrap();
    let st = AppState::with_observe_ttl(
        root.clone(),
        Priv::Socket(socket),
        [CN.to_string()].into_iter().collect(),
        Duration::from_millis(1500),
    );
    let tls = api::tls::server_config(&pki.server, &root).unwrap();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        api::tls::serve(api_listener, tls, api::router(st), async {
            let _ = stop_rx.await;
        })
        .await
        .unwrap();
    });
    let srv = Server {
        base: format!("https://127.0.0.1:{}/api/v1", addr.port()),
        root: root.clone(),
        _stop: stop_tx,
    };
    let c = client(&pki.server, Some(&pki.client));
    let url = format!("{}/status", srv.base);

    // 1. Concurrent GET /status requests coalesce into a single Request::Observe.
    let mut concurrent = tokio::task::JoinSet::new();
    for _ in 0..4 {
        let req = c.get(&url);
        concurrent.spawn(async move { json_of(req.send().await.unwrap()).await });
    }
    tokio::time::timeout(Duration::from_secs(5), first_started.notified())
        .await
        .expect("first observe should reach the helper");
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(observe_calls.load(Ordering::SeqCst), 1);
    gate.notify_one();
    while let Some(res) = concurrent.join_next().await {
        let (code, body) = res.unwrap();
        assert_eq!(code, 200, "{body}");
        assert_eq!(body["applied"]["generation"], 2);
        assert_eq!(body["observed"]["generation"], 2);
    }
    assert_eq!(
        observe_calls.load(Ordering::SeqCst),
        1,
        "concurrent status polls should coalesce onto one helper Observe call"
    );

    // 2. Immediate follow-up poll within TTL hits the cache (0 new Observe calls).
    let (code, cached) = json_of(c.get(&url).send().await.unwrap()).await;
    assert_eq!(code, 200, "{cached}");
    assert_eq!(cached["observed"]["generation"], 2);
    assert_eq!(observe_calls.load(Ordering::SeqCst), 1);

    // 3. Submitting a change invalidates the cache and tracks the new applied generation.
    let submitted = submit_configuration(&c, &srv, "observe-cache-invalidate").await;
    let new_gen = submitted["generation"].as_u64().unwrap();
    assert_ne!(new_gen, 2);
    let (code, after_submit) = json_of(c.get(&url).send().await.unwrap()).await;
    assert_eq!(code, 200, "{after_submit}");
    assert_eq!(after_submit["applied"]["generation"], new_gen);
    assert_eq!(after_submit["observed"]["generation"], new_gen);
    assert_eq!(observe_calls.load(Ordering::SeqCst), 2);

    // 4. After TTL expiry, a fresh Request::Observe runs.
    tokio::time::sleep(Duration::from_millis(1600)).await;
    let (code, after_ttl) = json_of(c.get(&url).send().await.unwrap()).await;
    assert_eq!(code, 200, "{after_ttl}");
    assert_eq!(after_ttl["observed"]["generation"], new_gen);
    assert_eq!(observe_calls.load(Ordering::SeqCst), 3);

    helper.abort();
}

/// A retention pass paused in the middle of its scan holds no lock: a
/// confirm completes while it waits. Receipts carry their (random) change
/// id and a boot-scoped age stamp, and no receipt file is named by the
/// change id, so a pruned receipt can never revive an old change.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn confirming_does_not_wait_for_a_retention_scan() {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let temp = tempfile::tempdir().unwrap();
    let pki = make_pki(temp.path());
    let root = temp.path().join("root");
    bootstrap(&root);
    let server = start(&root, &pki.server).await;
    let c = client(&temp.path().join("ca"), Some(&pki.client));
    let change = submit_configuration(&c, &server, "retention-scan-confirm-apply").await;
    let id = change["id"].as_str().unwrap().to_owned();
    let receipts = root.join(store::STORE_REL).join("receipts");
    let read_receipts = |dir: &std::path::Path| {
        dir.read_dir()
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .map(|p| {
                (
                    p.clone(),
                    serde_json::from_slice::<Value>(&std::fs::read(p).unwrap()).unwrap(),
                )
            })
            .collect::<Vec<_>>()
    };
    let mine: Vec<_> = read_receipts(&receipts)
        .into_iter()
        .filter(|(_, r)| r["change_id"] == id)
        .collect();
    assert_eq!(mine.len(), 1, "{mine:?}");
    let (submit_path, submit) = &mine[0];
    assert_ne!(
        submit_path,
        &receipts.join(format!("{id}.json")),
        "submit receipt must not be named by its change id"
    );
    assert!(submit["written"]["boot_id"].is_string(), "{submit}");
    assert!(submit["written"]["seconds"].is_u64(), "{submit}");

    // Pause the receipt scan on one file. Opening the write end only
    // succeeds once the pass is reading the FIFO.
    let fifo = receipts.join(format!("chg-{:064x}.json", 0));
    assert!(std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    let pass = std::thread::spawn({
        let root = root.clone();
        move || panoptikon_gw::retention::prune(&Store::new(&root))
    });
    let mut writer = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&fifo)
            {
                Ok(writer) => break writer,
                Err(e) if e.raw_os_error() == Some(libc::ENXIO) => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(e) => panic!("opening stalled receipt fixture: {e}"),
            }
        }
    })
    .await
    .expect("the pass did not reach the stalled receipt");

    let confirmed = tokio::time::timeout(
        Duration::from_secs(5),
        decision(
            &c,
            &server,
            &id,
            "confirm",
            "retention-scan-confirm-decision",
        ),
    )
    .await;
    let still_scanning = !pass.is_finished();
    write!(writer, "{}", json!({"fingerprint": "f", "reply": null})).unwrap();
    drop(writer);

    let (status, body) = confirmed.expect("confirm waited for the retention scan");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "confirmed");
    assert!(still_scanning);
    let outcome = pass.join().unwrap();
    assert_eq!(outcome.receipts_deleted, 0, "{outcome:?}");
    assert_eq!(outcome.changes_deleted, 0, "{outcome:?}");
    // The stalled-scan fixture must not be read again: reading a FIFO
    // with no writer blocks forever.
    std::fs::remove_file(&fifo).unwrap();

    // Submit and decision receipts both name the change and are stamped;
    // a later submit under another key gets a different change id.
    let mine: Vec<_> = read_receipts(&receipts)
        .into_iter()
        .filter(|(_, r)| r["change_id"] == id)
        .collect();
    assert_eq!(mine.len(), 2, "{mine:?}");
    assert!(mine.iter().all(|(_, r)| r["written"]["seconds"].is_u64()));
    let second = submit_configuration(&c, &server, "retention-scan-second-apply").await;
    assert_ne!(second["id"], id);
}
