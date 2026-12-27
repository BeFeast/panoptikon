//! Whole changes on the simulated device, and what is left of them after a restart.

use std::fs::{DirBuilder, Permissions};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::process::Command;

use routerd_core_client::manager::Answer;
use routerd_core_client::CoreEvent;
use routerd_engine::PublicKey;
use routerd_protocol::common::Generation;
use routerd_protocol::results::ObservedState;
use routerd_protocol::transaction::{EndReason, TransactionState};
use routerd_protocol::ErrorCode;
use serde_json::{json, Value};

use crate::authenticator::{Authenticator, ORIGIN, RP_ID};
use crate::base::{approver, document, generation, linux_json, uuid, variant};
use crate::core::{Core, RawCore};
use crate::daemon::{is_ordinary_user, refused, Place};
use crate::setup::own;

pub const APPROVER: &str = "operator";

/// The simulated device with an approver.
fn place() -> Place {
    let place = Place::new();
    place.enroll(APPROVER);
    place
}

pub fn refusal(answer: Answer) -> ErrorCode {
    match answer {
        Answer::Refused(error) => error.code,
        other => panic!("{other:?}"),
    }
}

/// What the device runs, over a session of its own.
async fn assert_runs(place: &Place, doc: Option<&Value>, confirmed: Generation) {
    let mut core = RawCore::connect(&place.socket()).await;
    let revision = core.ask("status.get", json!({})).await.result.unwrap()["revision"].clone();
    assert_eq!(revision["confirmed_generation"], json!(confirmed));
    let state: ObservedState = core
        .ask("state.observe", json!({}))
        .await
        .into_result()
        .unwrap();
    let expected = doc.map(|doc| document(doc).resources).unwrap_or_default();
    assert_eq!(state.resources, expected);
}

#[tokio::test]
async fn a_confirmed_change_survives_a_restart() {
    if !is_ordinary_user("simulator::a_confirmed_change_survives_a_restart") {
        return;
    }
    let place = place();
    let daemon = place.start(&mut place.simulator());
    let doc = linux_json();
    let mut core = Core::new(place.socket());
    let pending = core.change(100, &doc, 300).await;
    assert_eq!(
        pending.device.as_ref().unwrap().confirmed_generation,
        generation(0)
    );
    assert_eq!(pending.active_generation, Some(generation(1)));

    match core.confirm(&pending, APPROVER).await {
        Answer::Transaction(t) => assert_eq!(t.state, TransactionState::Confirmed),
        other => panic!("{other:?}"),
    }
    assert_eq!(core.outcome(100).await.state, TransactionState::Confirmed);
    core.wait("event about the confirm", |core| {
        core.events.iter().find_map(|event| match event {
            CoreEvent::DeviceEvent(event) => {
                (event.kind == "tx.state" && event.data["state"] == "confirmed").then_some(())
            }
            _ => None,
        })
    })
    .await;
    drop(core);
    assert_runs(&place, Some(&doc), generation(1)).await;
    let secret = std::fs::read_to_string(place.path("state/device-key")).unwrap();
    assert!(!daemon.log().contains(secret.trim()));
    daemon.stop();

    let daemon = place.start(&mut place.simulator());
    assert_runs(&place, Some(&doc), generation(1)).await;
    // The next change starts from there and goes back to it.
    let mut core = Core::new(place.socket());
    core.change(101, &variant(1), 300).await;
    core.revert(101);
    assert_eq!(core.outcome(101).await.state, TransactionState::Reverted);
    drop(core);
    assert_runs(&place, Some(&doc), generation(1)).await;
    daemon.stop();
}

#[tokio::test]
async fn the_keys_of_a_device_change_only_on_the_device() {
    if !is_ordinary_user("simulator::the_keys_of_a_device_change_only_on_the_device") {
        return;
    }
    let place = place();
    let printed = |arguments: &[&str]| {
        let output = place.ctl(arguments).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    assert!(refused(&mut place.ctl(&["device-key"])).contains("first start"));
    let daemon = place.start(&mut place.simulator());

    let shown = printed(&["device-key"]);
    let [device_id, id, key] = shown.trim().split(' ').collect::<Vec<_>>()[..] else {
        panic!("{shown}");
    };
    assert_eq!(device_id, uuid(0xd).as_str());
    let key = PublicKey::try_from(key.to_owned()).unwrap();
    assert_eq!(key.key_id().as_str(), id);

    // A running daemon has the list in memory.
    let own = approver(APPROVER).public().clone();
    let other = approver("somebody else").public().to_string();
    let enroll = ["approver", "enroll", "--public-key", &other];
    let remove = ["approver", "remove", "--key-id", own.key_id().as_str()];
    let files = || {
        ["identity.json", "device-key", "approvers.json"]
            .map(|name| std::fs::read(place.path("state").join(name)).unwrap())
    };
    let before = files();
    for change in [&enroll[..], &remove, &["new-device-key"]] {
        assert!(refused(&mut place.ctl(change)).contains("another process uses"));
        assert_eq!(files(), before, "{change:?}");
    }
    assert_eq!(printed(&["device-key"]), shown);
    let line = format!("{} {own}\n", own.key_id());
    assert_eq!(printed(&["approver", "list"]), line);
    daemon.stop();

    assert!(printed(&remove).contains("No approver key is enrolled"));
    assert!(refused(&mut place.ctl(&remove)).contains("no approver has the key"));
    assert!(printed(&["approver", "list"]).contains("No approver key is enrolled"));
    let daemon = place.start(&mut place.simulator());
    assert_eq!(printed(&["device-key"]), shown);
    let mut core = Core::new(place.socket());
    let pending = core.change(100, &linux_json(), 300).await;
    let answer = core.confirm(&pending, APPROVER).await;
    assert_eq!(refusal(answer), ErrorCode::ApprovalInvalid);
    drop(core);
    daemon.stop();

    // Nobody but an operator gives the device another key, whatever happens to the file.
    let file = place.path("state/device-key");
    let kept = std::fs::read_to_string(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    for _ in 0..2 {
        for command in [&mut place.simulator(), &mut place.ctl(&["device-key"])] {
            assert!(refused(command).contains("is missing"));
        }
        assert!(!file.exists());
    }
    // The first 32 bytes of the test vector in RFC 8032, which is a valid key.
    let other = "nWGxne/9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A=";
    place.secret("state/device-key", other);
    for command in [&mut place.simulator(), &mut place.ctl(&["device-key"])] {
        assert!(refused(command).contains("is not the key of this device"));
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), other);
    place.secret("state/device-key", &kept);
    place.start(&mut place.simulator()).stop();
    assert_eq!(printed(&["device-key"]), shown);
    std::fs::remove_file(&file).unwrap();
    let new = printed(&["new-device-key"]);
    assert_ne!(new, shown);
    assert_eq!(new.split(' ').next(), Some(device_id));
    // It still has the ID that the command line names.
    place.start(&mut place.simulator()).stop();
    assert_eq!(printed(&["device-key"]), new);

    std::fs::remove_dir_all(place.path("state")).unwrap();
    assert!(refused(&mut place.ctl(&enroll)).contains("cannot use the state directory"));
    assert!(!place.path("state").exists());
}

/// A restore that has everything of a clean stop but the record of the identity.
#[tokio::test]
async fn a_device_that_has_lost_only_its_record_gets_no_new_id() {
    if !is_ordinary_user("simulator::a_device_that_has_lost_only_its_record_gets_no_new_id") {
        return;
    }
    let place = Place::new();
    let nameless = || {
        let mut command = place.without_id();
        command
            .arg("--unix-socket")
            .arg(place.socket())
            .args(["--allowed-peer-uid", &own().uid.to_string()])
            .arg("--state-dir")
            .arg(place.path("state"));
        command
    };
    place.start(&mut nameless()).stop();
    let names = ["identity.json", "device-key", "events.json"];
    let [record, key, events] = names.map(|name| place.path("state").join(name));
    let read = |path| std::fs::read_to_string(path).unwrap();
    let kept = [&record, &key, &events].map(read);

    std::fs::remove_file(&record).unwrap();
    for _ in 0..2 {
        for command in [
            &mut nameless(),
            &mut place.ctl(&["device-key"]),
            &mut place.ctl(&["new-device-key"]),
        ] {
            let text = refused(command);
            assert!(text.contains("identity.json is missing"), "{text}");
        }
        assert!(!record.exists());
        assert_eq!([&key, &events].map(read), kept[1..]);
    }

    // The ID that Core knows brings back the same record.
    let id: Value = serde_json::from_str(&kept[0]).unwrap();
    let id = id["device_id"].as_str().unwrap();
    place.start(nameless().args(["--device-id", id])).stop();
    assert_eq!([&record, &key].map(read), kept[..2]);
    // And so does the file.
    std::fs::remove_file(&record).unwrap();
    place.secret("state/identity.json", &kept[0]);
    place.start(&mut nameless()).stop();
    assert_eq!([&record, &key].map(read), kept[..2]);
}

/// Then nobody could make the entry of a new state directory durable.
#[tokio::test]
async fn nothing_is_created_below_a_directory_that_cannot_be_read() {
    if !is_ordinary_user("simulator::nothing_is_created_below_a_directory_that_cannot_be_read") {
        return;
    }
    let place = Place::new();
    let above = place.path("above");
    let state = above.join("state");
    std::fs::create_dir(&above).unwrap();
    let mode = |mode| std::fs::set_permissions(&above, Permissions::from_mode(mode)).unwrap();
    let simulator = || {
        let mut command = place.local();
        command.arg("--state-dir").arg(&state);
        command
    };
    mode(0o300);
    let text = refused(&mut simulator());
    assert!(text.contains("cannot create the state directory"), "{text}");
    assert!(!state.exists());

    // Whoever makes it there has to make it durable too.
    DirBuilder::new().mode(0o700).create(&state).unwrap();
    place.start(&mut simulator()).stop();
    mode(0o700);
}

/// Startup, a look and both changes.
#[tokio::test]
async fn a_damaged_list_of_approvers_stops_everything_and_is_kept() {
    if !is_ordinary_user("simulator::a_damaged_list_of_approvers_stops_everything_and_is_kept") {
        return;
    }
    let place = place();
    let own = approver(APPROVER).public().clone();
    let other = approver("somebody else").public().to_string();
    let id = own.key_id().as_str();
    let key = Authenticator::first().public_key();
    let passkeys = |entry: &str| format!("{{\"ed25519\":[\"{own}\"],\"webauthn\":[{entry}]}}");
    let entry =
        |origin: &str| json!({"public_key": key, "rp_id": RP_ID, "origins": [origin]}).to_string();
    for damaged in [
        passkeys(&entry("http://gateway.example.test")),
        passkeys(&entry("https://192.0.2.1")),
        passkeys(&[entry(ORIGIN), entry(ORIGIN)].join(",")),
        passkeys(&json!([key, RP_ID, [ORIGIN]]).to_string()),
        passkeys(&entry(ORIGIN).replacen('{', "{\"rp_id\":\"example.test\",", 1)),
        "[[]]".to_owned(),
        format!("[[\"{own}\"]]"),
        format!("{{\"ed25519\":[\"{own}\",\"{own}\"]}}"),
        format!("{{\"ed25519\":[],\"ed25519\":[\"{own}\"]}}"),
        format!("{{\"ed25519\":[\"{own}\"],\"more\":1}}"),
    ] {
        let file = place.secret("state/approvers.json", &damaged);
        for command in [
            &mut place.simulator(),
            &mut place.ctl(&["approver", "list"]),
            &mut place.ctl(&["approver", "enroll", "--public-key", &other]),
            &mut place.ctl(&["approver", "remove", "--key-id", id]),
        ] {
            let text = refused(command);
            assert!(text.contains("approvers.json is damaged"), "{text}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), damaged);
        }
    }
}

#[tokio::test]
async fn a_passkey_is_enrolled_listed_and_removed_with_its_pages() {
    if !is_ordinary_user("simulator::a_passkey_is_enrolled_listed_and_removed_with_its_pages") {
        return;
    }
    let place = place();
    let key = Authenticator::first();
    let (public, id) = (key.public_key(), key.key_id());
    let enroll = |rp_id: &str, origins: &[&str]| {
        let mut command = place.ctl(&["approver", "enroll", "--passkey", &public]);
        command.args(["--rp-id", rp_id]);
        command.args(origins.iter().flat_map(|origin| ["--origin", *origin]));
        command
    };
    let printed = |command: &mut Command| {
        let output = command.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let list = || printed(&mut place.ctl(&["approver", "list"]));
    let file = || std::fs::read_to_string(place.path("state/approvers.json")).unwrap();
    let (before, listed) = (file(), list());
    for (rp_id, origin) in [
        (RP_ID, "http://gateway.example.test"),
        (RP_ID, "https://192.0.2.1"),
        (RP_ID, "https://gateway.example.test/"),
        (RP_ID, "https://other.example.test"),
        ("192.0.2.1", "https://192.0.2.1"),
    ] {
        let text = refused(&mut enroll(rp_id, &[origin]));
        assert!(
            text.contains("domain name") || text.contains("https://NAME"),
            "{text}"
        );
        assert_eq!(file(), before);
    }

    let other_port = "https://gateway.example.test:8443";
    let pages = [ORIGIN, other_port];
    assert!(printed(&mut enroll(RP_ID, &pages)).contains(&format!("Enrolled {id}")));
    let line = format!("{id} {public} rp_id={RP_ID} origin={ORIGIN} origin={other_port}\n");
    assert_eq!(list(), format!("{listed}{line}"));
    let enrolled = file();
    assert!(printed(&mut enroll(RP_ID, &pages)).contains("enrolled already"));
    assert!(refused(&mut enroll(RP_ID, &[ORIGIN])).contains("remove it first"));
    assert_eq!(file(), enrolled);
    printed(&mut place.ctl(&["approver", "remove", "--key-id", id.as_str()]));
    // It is the list of a version without passkeys again.
    assert_eq!((file(), list()), (before, listed));
}

#[tokio::test]
async fn a_requested_rollback_restores_the_device() {
    if !is_ordinary_user("simulator::a_requested_rollback_restores_the_device") {
        return;
    }
    let place = place();
    let daemon = place.start(&mut place.simulator());
    let mut core = Core::new(place.socket());
    core.change(100, &linux_json(), 300).await;
    core.revert(100);
    let ended = core.outcome(100).await;
    assert_eq!(ended.state, TransactionState::Reverted);
    assert_eq!(ended.reason, Some(EndReason::Requested));
    core.writable().await;
    drop(core);
    assert_runs(&place, None, generation(0)).await;
    daemon.stop();
}

#[tokio::test]
async fn an_unconfirmed_change_goes_back_at_the_deadline() {
    if !is_ordinary_user("simulator::an_unconfirmed_change_goes_back_at_the_deadline") {
        return;
    }
    // Without an approver there is nobody who could confirm.
    let place = Place::new();
    let daemon = place.start(&mut place.simulator());
    let mut core = Core::new(place.socket());
    // The shortest window that the device accepts.
    core.change(100, &linux_json(), 10).await;
    let ended = core.outcome(100).await;
    assert_eq!(ended.state, TransactionState::Reverted);
    assert_eq!(ended.reason, Some(EndReason::Deadline));
    drop(core);
    assert_runs(&place, None, generation(0)).await;
    daemon.stop();
}

#[tokio::test]
async fn a_crash_during_the_window_goes_back() {
    if !is_ordinary_user("simulator::a_crash_during_the_window_goes_back") {
        return;
    }
    let place = place();
    let mut daemon = place.start(&mut place.simulator());
    let mut core = Core::new(place.socket());
    core.change(100, &linux_json(), 300).await;
    daemon.signal("KILL");
    assert!(!daemon.wait().success());
    assert!(place.socket().exists(), "nobody was there to remove it");

    let daemon = place.start(&mut place.simulator());
    let ended = core.outcome(100).await;
    assert_eq!(ended.state, TransactionState::Reverted);
    assert_eq!(ended.reason, Some(EndReason::Reboot));
    drop(core);
    assert_runs(&place, None, generation(0)).await;
    daemon.stop();
}
