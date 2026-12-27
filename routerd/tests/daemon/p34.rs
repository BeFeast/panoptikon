//! P-34 on the simulated device: a backup, a factory reset, and imports that are signed, altered
//! and unsigned. Everything goes through the programs, as on a real device.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::process::{Command, Stdio};

use routerd::backup::Backup;
use routerd_core_client::manager::Answer;
use routerd_engine::PublicKey;
use routerd_protocol::common::{Generation, Uuid};
use routerd_protocol::results::ObservedState;
use routerd_protocol::telemetry::Status;
use routerd_protocol::transaction::{EvidenceType, StageResult, TransactionState};
use routerd_protocol::ErrorCode;
use serde_json::{json, Value};

use crate::base::{approver, document, generation, linux_json, uuid, variant};
use crate::core::{stage_params, Core, RawCore};
use crate::daemon::{is_ordinary_user, refused, Daemon, GuardProcess, Place};
use crate::simulator::APPROVER;

/// What is in every secret slot.
const SECRET: &str = "sentinel-that-must-not-leave";
const SLOTS: [&str; 2] = ["pppoe-password", "pppoe-user"];

fn policy() -> Value {
    json!({"management": [{"interface": "eth1", "hardware": "02:00:00:00:00:02",
        "address": "192.0.2.1/24", "ports": [443], "peers": ["192.0.2.0/24"]}]})
}

/// What only a person at the device can bring: the approver, the policy and the secrets.
fn set_up(place: &Place) {
    place.enroll(APPROVER);
    let secrets = place.path("state/secrets");
    if !secrets.exists() {
        DirBuilder::new().mode(0o700).create(&secrets).unwrap();
    }
    for slot in SLOTS {
        place.secret(&format!("state/secrets/{slot}"), SECRET);
    }
    place.secret("state/local-policy.json", &policy().to_string());
}

/// Exit the guard, forget what is on tmpfs, and boot.
async fn reboot(place: &Place, guard: GuardProcess) -> GuardProcess {
    drop(guard);
    fs::remove_dir_all(place.path("runtime")).unwrap();
    place.boot().await
}

async fn confirm(place: &Place, id: u64, doc: &Value) {
    let mut core = Core::new(place.socket());
    let pending = core.change(id, doc, 300).await;
    match core.confirm(&pending, APPROVER).await {
        Answer::Transaction(t) => assert_eq!(t.state, TransactionState::Confirmed),
        other => panic!("{other:?}"),
    }
}

fn with_runtime(place: &Place, arguments: &[&str]) -> Command {
    let mut command = place.ctl(&[]);
    command
        .arg("--runtime-dir")
        .arg(place.path("runtime"))
        .args(arguments);
    command
}

fn printed(command: &mut Command) -> String {
    let output = command.output().unwrap();
    let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
    assert!(output.status.success(), "{text}");
    text
}

fn backup(place: &Place, name: &str) -> (Backup, String) {
    let file = place.path(name);
    let text = printed(place.ctl(&["backup", "--output"]).arg(&file));
    let mode = fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    (Backup::decode(&fs::read(&file).unwrap()).unwrap(), text)
}

fn import(place: &Place, name: &str, more: &[&str]) -> Command {
    let mut command = with_runtime(place, &["import", "--input"]);
    command.arg(place.path(name)).args(more);
    command
}

fn device_key(place: &Place) -> PublicKey {
    let shown = printed(&mut place.ctl(&["device-key"]));
    let (_, key) = shown.trim().rsplit_once(' ').unwrap();
    PublicKey::try_from(key.to_owned()).unwrap()
}

/// Every file of the store.
fn store(place: &Place) -> BTreeMap<String, String> {
    let files = fs::read_dir(place.path("state/store")).unwrap();
    files
        .map(|file| {
            let file = file.unwrap();
            let name = file.file_name().into_string().unwrap();
            (name, fs::read_to_string(file.path()).unwrap())
        })
        .collect()
}

fn epoch(place: &Place) -> String {
    let head: Value = serde_json::from_str(&store(place)["head"]).unwrap();
    head["record"]["store_epoch"].as_str().unwrap().to_owned()
}

fn events(place: &Place, kind: &str) -> Vec<Value> {
    store(place)["journal"]
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["record"]["event"].clone())
        .filter(|event| event["type"] == kind)
        .collect()
}

async fn status(core: &mut RawCore) -> Status {
    let status = core.ask("status.get", json!({})).await;
    status.into_result().unwrap()
}

/// Stage a stored generation, and apply and confirm it like every other change.
async fn restore(place: &Place, number: Generation, id: Uuid) {
    let mut core = RawCore::connect(&place.socket()).await;
    let params = json!({
        "transaction_id": id,
        "expected": status(&mut core).await.revision,
        "desired": {"restore_generation": number},
        "actor": "operator",
    });
    let staged: StageResult = core.ask("tx.stage", params).await.into_result().unwrap();
    let staged = staged.transaction.unwrap();
    assert_eq!(staged.state, TransactionState::Validated);
    let params = json!({
        "transaction_id": id,
        "generation": staged.generation,
        "plan_digest": staged.plan_digest,
        "confirm_window_seconds": 300,
        "actor": "operator",
    });
    let applied = core.ask("tx.apply", params).await;
    assert!(applied.error.is_none(), "{:?}", applied.error);
    // The device ends the session when the change is applied.
    while core.link.next().await.is_ok() {}
    let mut core = RawCore::connect(&place.socket()).await;
    let pending = core.transaction(id.clone()).await;
    let statement = core.statement(&pending).await;
    let approval = approver(APPROVER).approve(&statement).unwrap();
    let params = json!({
        "transaction_id": id,
        "generation": pending.generation,
        "confirm_challenge": pending.confirm_challenge,
        "evidence": [{"type": "operator_signed", "approval": approval}],
        "actor": "operator",
    });
    let confirmed = core.ask("tx.confirm", params).await;
    assert!(confirmed.error.is_none(), "{:?}", confirmed.error);
}

async fn runs(place: &Place) -> Value {
    let mut core = RawCore::connect(&place.socket()).await;
    let state = core.ask("state.observe", json!({})).await;
    let state: ObservedState = state.into_result().unwrap();
    json!(state.resources)
}

fn start(place: &Place) -> Daemon {
    place.start(&mut place.guarded())
}

/// The whole way, once with the identity of before and once with a new one.
#[tokio::test]
async fn p34_a_backup_brings_the_configuration_back_after_a_factory_reset() {
    if !is_ordinary_user("p34::p34_a_backup_brings_the_configuration_back_after_a_factory_reset") {
        return;
    }
    for keep in [false, true] {
        let place = Place::new();
        set_up(&place);
        let guard = place.boot().await;
        let daemon = start(&place);
        let doc = linux_json();
        let nothing = refused(place.ctl(&["backup", "--output"]).arg(place.path("backup")));
        assert!(nothing.contains("nothing was confirmed"), "{nothing}");
        assert!(!place.path("backup").exists());
        confirm(&place, 100, &doc).await;

        // The confirm is signed, and the backup shows it to everybody. routerd goes on.
        let key = device_key(&place);
        let (made, text) = backup(&place, "backup");
        assert!(
            text.contains(&format!("--device-public-key {key}")),
            "{text}"
        );
        made.verify(&key).unwrap();
        assert_eq!(made.document, document(&doc));
        let record = &made.provenance.as_ref().unwrap().record;
        assert_eq!(record.generation, generation(1));
        assert_eq!(record.device_id, uuid(0xd));
        assert_eq!(record.store_epoch.as_str(), epoch(&place));
        assert_eq!(record.evidence_type, EvidenceType::OperatorSigned);
        let approval = record.approval.as_ref().unwrap();
        assert_eq!(approval.key_id, *approver(APPROVER).public().key_id());
        let slots: Vec<&str> = made.secret_slots.iter().map(|slot| slot.as_str()).collect();
        assert_eq!(slots, SLOTS);

        // It has names and public halves only.
        let file = fs::read_to_string(place.path("backup")).unwrap();
        let written: Value = serde_json::from_str(&file).unwrap();
        assert_eq!(written["local_policy"], policy());
        let private = fs::read_to_string(place.path("state/device-key")).unwrap();
        for hidden in [
            SECRET,
            private.trim(),
            approver(APPROVER).public().to_string().as_str(),
        ] {
            assert!(!file.contains(hidden) && !text.contains(hidden));
        }
        // A backup is never written over another file, and never into the state directory.
        let again = refused(place.ctl(&["backup", "--output"]).arg(place.path("backup")));
        assert!(again.contains("left as it is"), "{again}");
        assert_eq!(fs::read_to_string(place.path("backup")).unwrap(), file);
        for inside in ["state/x", "state/store/tx.json", "state/secrets/x"] {
            let text = refused(place.ctl(&["backup", "--output"]).arg(place.path(inside)));
            assert!(text.contains("in the state directory"), "{text}");
            assert!(!place.path(inside).exists());
        }

        // No reset next to a routerd, and none by accident.
        let old = epoch(&place);
        let reset = |more: &[&str]| {
            let mut command = with_runtime(&place, &["factory-reset"]);
            command.args(more);
            command
        };
        assert!(refused(&mut reset(&["--yes"])).contains("another process uses"));
        let revision = status(&mut RawCore::connect(&place.socket()).await)
            .await
            .revision;
        daemon.stop();
        refused(&mut reset(&[]));
        assert_eq!(epoch(&place), old);

        let more: &[&str] = if keep {
            &["--yes", "--keep-identity"]
        } else {
            &["--yes"]
        };
        let text = printed(&mut reset(more));
        assert!(text.contains("recovery profile"), "{text}");
        assert_ne!(epoch(&place), old);
        for gone in ["approvers.json", "local-policy.json", "events.json"] {
            assert!(!place.path("state").join(gone).exists(), "{gone}");
        }
        for identity in ["identity.json", "device-key"] {
            assert_eq!(place.path("state").join(identity).exists(), keep);
        }
        assert_eq!(
            fs::read_dir(place.path("state/secrets")).unwrap().count(),
            0
        );
        let left = store(&place);
        assert!(
            !left.keys().any(|name| name.starts_with("gen-1")),
            "{left:?}"
        );
        assert!(events(&place, "decided").is_empty());
        // At once, without a boot, and the guard does not bring the old configuration back.
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let live = fs::read_to_string(place.path("runtime/simulated-device")).unwrap();
        let live: Value = serde_json::from_str(&live).unwrap();
        assert_eq!(live["recovery"], true);
        let shown = printed(&mut with_runtime(&place, &["status"]));
        assert!(shown.contains("recovery_profile"), "{shown}");

        // It boots without a configuration. Core sees a new epoch, and what it has planned for
        // the old one is refused.
        let guard = reboot(&place, guard).await;
        let daemon = start(&place);
        let mut core = RawCore::connect(&place.socket()).await;
        let now = status(&mut core).await.revision;
        assert_ne!(now.store_epoch, revision.store_epoch);
        assert_eq!(now.confirmed_generation, generation(0));
        let late = core
            .ask("tx.stage", stage_params(uuid(101), &json!(revision)))
            .await;
        assert_eq!(late.error.unwrap().code, ErrorCode::StaleGeneration);
        drop(core);
        daemon.stop();
        assert_eq!(device_key(&place) == key, keep);

        // The signature is good, and the document still has to fit the device.
        let named = ["--device-public-key", &key.to_string()].map(str::to_owned);
        let named: Vec<&str> = named.iter().map(String::as_str).collect();
        let who: &[&str] = if keep { &[] } else { &named };
        let before = store(&place);
        if !keep {
            let text = refused(&mut import(&place, "backup", &[]));
            assert!(text.contains("signed with another key"), "{text}");
        }
        let text = refused(&mut import(&place, "backup", who));
        assert!(text.contains("secret_missing"), "{text}");
        assert!(text.contains("/resources/wan.pppoe/password"), "{text}");
        assert_eq!(store(&place), before);

        set_up(&place);
        let text = printed(&mut import(&place, "backup", who));
        assert!(text.contains("Stored as generation 1."), "{text}");
        assert!(text.contains(key.key_id().as_str()), "{text}");
        let [record] = &events(&place, "backup_imported")[..] else {
            panic!("one import");
        };
        assert_eq!(record["signed_by"], json!(key.key_id()));

        // It runs only after the way of every change.
        let daemon = start(&place);
        assert_eq!(runs(&place).await, json!({}));
        restore(&place, generation(1), uuid(102)).await;
        assert_eq!(runs(&place).await, json!(document(&doc).resources));
        daemon.stop();
        let (made, _) = backup(&place, "backup-2");
        made.verify(&device_key(&place)).unwrap();
        assert_eq!(made.document, document(&doc));
        drop(guard);
    }
}

#[tokio::test]
async fn p34_a_backup_without_a_valid_signature_is_refused() {
    if !is_ordinary_user("p34::p34_a_backup_without_a_valid_signature_is_refused") {
        return;
    }
    let place = Place::new();
    set_up(&place);
    let _guard = place.boot().await;
    let daemon = start(&place);
    confirm(&place, 100, &linux_json()).await;
    let key = device_key(&place);
    backup(&place, "backup");
    confirm(&place, 101, &variant(1)).await;
    let running = refused(&mut import(&place, "backup", &[]));
    assert!(running.contains("another process uses"), "{running}");
    daemon.stop();

    let good: Value =
        serde_json::from_str(&fs::read_to_string(place.path("backup")).unwrap()).unwrap();
    let before = store(&place);
    let mut document = good.clone();
    document["document"]["resources"]["dns.resolver"]["host_overrides"][0]["addresses"] =
        json!(["192.0.2.66"]);
    let mut policy = good.clone();
    policy["local_policy"]["management"][0]["ports"] = json!([22]);
    let mut record = good.clone();
    record["provenance"]["record"]["generation"] = json!(7);
    let mut unsigned = good.clone();
    unsigned["provenance"] = Value::Null;
    unsigned["device_signature"] = Value::Null;
    for (what, altered) in [
        ("document", &document),
        ("policy", &policy),
        ("record", &record),
        ("unsigned", &unsigned),
    ] {
        place.secret("altered", &altered.to_string());
        for more in [&[][..], &["--device-public-key", &key.to_string()]] {
            let text = refused(&mut import(&place, "altered", more));
            assert!(text.contains("no valid signature"), "{what}: {text}");
            assert_eq!(store(&place), before, "{what}");
        }
    }
    let stranger = approver("another device").public().to_string();
    let text = refused(&mut import(
        &place,
        "backup",
        &["--device-public-key", &stranger],
    ));
    assert!(text.contains("signed with another key"), "{text}");

    // With another form it is no backup, whatever the operator accepts.
    let mut more = good.clone();
    more["more"] = json!(1);
    let twice = good.to_string().replacen('{', "{\"secret_slots\":[],", 1);
    // The fields in their order, which is a struct for serde.
    let listed = json!([
        "format",
        "document",
        "provenance",
        "local_policy",
        "secret_slots",
        "device_signature",
    ]
    .map(|field| &good[field]));
    for text in [more.to_string(), twice, listed.to_string()] {
        place.secret("altered", &text);
        let text = refused(&mut import(&place, "altered", &["--unsigned"]));
        assert!(text.contains("not a backup"), "{text}");
    }
    assert_eq!(store(&place), before);

    // The operator says so, and the journal and the status tell it.
    place.secret("altered", &document.to_string());
    let text = printed(&mut import(&place, "altered", &["--unsigned"]));
    assert!(text.contains("NO valid signature"), "{text}");
    assert!(text.contains("Stored as generation 3."), "{text}");
    let [record] = &events(&place, "backup_imported")[..] else {
        panic!("one import");
    };
    assert_eq!(record["signed_by"], Value::Null);
    let shown = printed(&mut with_runtime(&place, &["status"]));
    assert!(shown.contains("WITHOUT a valid signature"), "{shown}");
    // It does not count as confirmed.
    let shown: Value =
        serde_json::from_str(&printed(&mut with_runtime(&place, &["status", "--json"]))).unwrap();
    assert_eq!(shown["lkg"]["generation"], 2);
    assert_eq!(shown["running"]["generation"], 2);

    // A policy on the device counts, also for a signed document: this takes the port away.
    place.secret("state/local-policy.json", &policy_on("eth0").to_string());
    let text = refused(&mut import(&place, "backup", &[]));
    assert!(text.contains("local_policy_violation"), "{text}");
}

/// A management path on the wrong port.
fn policy_on(interface: &str) -> Value {
    let mut policy = policy();
    policy["management"][0]["interface"] = json!(interface);
    policy
}

/// The marker is there and some files are gone, as after a power cut.
#[tokio::test]
async fn p34_an_interrupted_factory_reset_is_finished_by_the_next_boot() {
    if !is_ordinary_user("p34::p34_an_interrupted_factory_reset_is_finished_by_the_next_boot") {
        return;
    }
    for finished_by_boot in [true, false] {
        let place = Place::new();
        set_up(&place);
        let guard = place.boot().await;
        let daemon = start(&place);
        confirm(&place, 100, &linux_json()).await;
        daemon.stop();
        let old = epoch(&place);
        drop(guard);
        fs::remove_dir_all(place.path("runtime")).unwrap();
        place.secret(
            "state/factory-reset.json",
            "{\"version\":1,\"keep_identity\":false}\n",
        );
        for name in ["approvers.json", "store/lkg.b", "device-key"] {
            fs::remove_file(place.path("state").join(name)).unwrap();
        }

        // Nobody takes what is left for a device.
        for command in [
            &mut place.ctl(&["approver", "list"]),
            &mut place.ctl(&["device-key"]),
            place.ctl(&["backup", "--output"]).arg(place.path("backup")),
        ] {
            let text = refused(command);
            assert!(text.contains("a factory reset has begun"), "{text}");
        }
        assert_eq!(epoch(&place), old);
        // Also those that need the runtime directory. A tainted device has nothing to decide.
        let runtime = place.path("runtime");
        DirBuilder::new().mode(0o700).create(&runtime).unwrap();
        place.secret("runtime/taint", "left");
        for arguments in [&["status"][..], &["resolve", "--keep", "lkg"]] {
            let text = refused(&mut with_runtime(&place, arguments));
            assert!(text.contains("a factory reset has begun"), "{text}");
        }
        assert_eq!(epoch(&place), old);
        fs::remove_dir_all(runtime).unwrap();

        let guard = if finished_by_boot {
            Some(place.boot().await)
        } else {
            None
        };
        let daemon = if finished_by_boot {
            start(&place)
        } else {
            // The guard is in this process, so its start is the boot.
            place.start(&mut place.simulator())
        };
        assert!(!place.path("state/factory-reset.json").exists());
        assert_ne!(epoch(&place), old);
        assert_eq!(runs(&place).await, json!({}));
        let mut core = RawCore::connect(&place.socket()).await;
        let revision = status(&mut core).await.revision;
        assert_eq!(revision.head_generation, generation(0));
        assert_eq!(revision.store_epoch.as_str(), epoch(&place));
        drop(core);
        daemon.stop();
        assert!(printed(&mut place.ctl(&["approver", "list"])).contains("No approver"));
        drop(guard);
    }
}

/// A backup after a new key says that it is not signed as a whole by the key of the confirm.
#[tokio::test]
async fn p34_a_backup_after_a_new_key_needs_the_next_confirm() {
    if !is_ordinary_user("p34::p34_a_backup_after_a_new_key_needs_the_next_confirm") {
        return;
    }
    let place = Place::new();
    set_up(&place);
    let _guard = place.boot().await;
    let daemon = start(&place);
    confirm(&place, 100, &linux_json()).await;
    daemon.stop();
    let old = device_key(&place);
    printed(&mut place.ctl(&["new-device-key"]));
    let key = device_key(&place);
    assert_ne!(key, old);
    let (made, text) = backup(&place, "backup");
    assert!(text.contains("no valid signature"), "{text}");
    assert!(text.contains("--unsigned"), "{text}");
    assert!(!text.contains("--device-public-key"), "{text}");
    made.verify(&key).unwrap_err();
    made.verify(&old).unwrap_err();
    let text = refused(&mut import(&place, "backup", &[]));
    assert!(text.contains("no valid signature"), "{text}");

    let daemon = start(&place);
    confirm(&place, 101, &variant(1)).await;
    daemon.stop();
    let (made, text) = backup(&place, "backup-2");
    assert!(!text.contains("Warning"), "{text}");
    made.verify(&key).unwrap();

    // A FIFO has no end that anybody could wait for.
    let made = Command::new("mkfifo").arg(place.path("fifo")).status();
    assert!(made.unwrap().success());
    let text = refused(&mut import(&place, "fifo", &["--unsigned"]));
    assert!(text.contains("is not a file"), "{text}");
}

/// Whoever starts first makes the file, and the others leave it as it is.
#[tokio::test]
async fn p34_backups_at_the_same_time_do_not_replace_each_other() {
    if !is_ordinary_user("p34::p34_backups_at_the_same_time_do_not_replace_each_other") {
        return;
    }
    let place = Place::new();
    set_up(&place);
    let _guard = place.boot().await;
    let daemon = start(&place);
    confirm(&place, 100, &linux_json()).await;
    fs::create_dir(place.path("out")).unwrap();
    fs::set_permissions(place.path("out"), fs::Permissions::from_mode(0o700)).unwrap();
    let running: Vec<_> = (0..6)
        .map(|_| {
            let mut command = place.ctl(&["backup", "--output"]);
            command.arg(place.path("out/backup"));
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
            command.spawn().unwrap()
        })
        .collect();
    let mut made = 0;
    for child in running {
        let output = child.wait_with_output().unwrap();
        if output.status.success() {
            made += 1;
        } else {
            let text = String::from_utf8(output.stderr).unwrap();
            assert!(text.contains("left as it is"), "{text}");
        }
    }
    assert_eq!(made, 1);
    // And no temporary file.
    assert_eq!(fs::read_dir(place.path("out")).unwrap().count(), 1);
    let text = fs::read(place.path("out/backup")).unwrap();
    let key = device_key(&place);
    Backup::decode(&text).unwrap().verify(&key).unwrap();
    daemon.stop();
}

/// Everything in the state directory.
fn state(place: &Place) -> BTreeMap<String, Vec<u8>> {
    let mut found = BTreeMap::new();
    for part in ["state", "state/store", "state/secrets"] {
        for file in fs::read_dir(place.path(part)).unwrap() {
            let file = file.unwrap();
            if file.file_type().unwrap().is_file() {
                let name = format!("{part}/{}", file.file_name().into_string().unwrap());
                found.insert(name, fs::read(file.path()).unwrap());
            }
        }
    }
    found
}

/// The device would go on with a configuration that nobody could bring back.
#[tokio::test]
async fn p34_a_reset_deletes_nothing_without_the_recovery_profile() {
    if !is_ordinary_user("p34::p34_a_reset_deletes_nothing_without_the_recovery_profile") {
        return;
    }
    let place = Place::new();
    set_up(&place);
    let guard = place.boot().await;
    let daemon = start(&place);
    confirm(&place, 100, &linux_json()).await;
    daemon.stop();
    drop(guard);
    let before = state(&place);
    // A directory cannot be replaced by a file, so the simulated device cannot change.
    let live = place.path("runtime/simulated-device");
    fs::remove_file(&live).unwrap();
    fs::create_dir(&live).unwrap();
    let reset = || with_runtime(&place, &["factory-reset", "--yes"]);
    let text = refused(&mut reset());
    assert!(text.contains("nothing was deleted"), "{text}");
    assert_eq!(state(&place), before);

    // It can be repeated. What was open before is not shown any more, and what is true stays.
    fs::remove_dir(&live).unwrap();
    let stale = ["taint", "guard.ack", "revert-request", "reset-request"];
    for name in stale {
        place.secret(&format!("runtime/{name}"), "left");
    }
    let shown = printed_whatever(&mut with_runtime(&place, &["status"]));
    assert!(shown.contains("Tainted:          yes"), "{shown}");
    let text = printed(&mut reset());
    assert!(!text.contains("Warning"), "{text}");
    for name in stale {
        assert!(!place.path("runtime").join(name).exists(), "{name}");
    }
    assert!(place.path("runtime/active").exists());
    let shown = printed(&mut with_runtime(&place, &["status"]));
    assert!(shown.contains("Tainted:          no"), "{shown}");
    assert!(shown.contains("recovery_profile"), "{shown}");
}

/// The output of a command that can fail.
fn printed_whatever(command: &mut Command) -> String {
    let output = command.output().unwrap();
    String::from_utf8([output.stdout, output.stderr].concat()).unwrap()
}
