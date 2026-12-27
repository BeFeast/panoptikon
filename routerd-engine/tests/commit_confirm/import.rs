//! An operator imports the document of a backup. It is checked and stored, and never applied.

use routerd_engine::engine::import::{Import, Imported};
use routerd_engine::host::{File, Target};
use routerd_engine::simulated_host::Landed;
use routerd_engine::store::{Event, ImportRecord};
use routerd_protocol::common::{Actor, Generation, Sha256};
use routerd_protocol::transaction::{ConfigStage, DesiredSource, TransactionState};
use routerd_protocol::{ErrorCode, ProtocolError};
use serde_json::{json, Value};

use crate::support::*;

fn import(id: u64, doc: &Value, signed_by: Option<Sha256>) -> Import {
    Import {
        transaction_id: uuid(id),
        document: document(doc),
        signed_by,
        actor: Actor::new("operator@example.test").unwrap(),
    }
}

fn run(world: &mut World, id: u64, doc: &Value) -> Result<Imported, ProtocolError> {
    let now = world.now();
    let request = import(id, doc, None);
    let result = world.engine().import(&local(), request, now);
    if !world.routerd.is_running() {
        world.engine = None;
    }
    result
}

fn records(world: &World) -> Vec<ImportRecord> {
    let entries = world.journal().entries.into_iter();
    entries
        .filter_map(|entry| match entry.event {
            Event::BackupImported(record) => Some(record),
            _ => None,
        })
        .collect()
}

fn disk(world: &World) -> [Option<String>; 3] {
    [File::Head, File::Journal, File::Document(generation(2))].map(|file| world.host.peek(file))
}

/// Stage, apply and confirm go on from the number, and they have no shortcut either.
#[test]
fn an_imported_document_takes_the_way_of_every_change() {
    for target in TARGETS {
        let mut world = World::new(target);
        let doc = candidate(target, 1);
        let key = Sha256::new("a".repeat(64)).unwrap();
        let now = world.now();
        let request = import(100, &doc, Some(key.clone()));
        let imported = world.engine().import(&local(), request, now).unwrap();
        assert_eq!(imported, Imported::Stored(generation(2)));

        // Nothing runs, boots or waits because of it.
        assert_eq!(world.lkg(), 1);
        world.converge();
        world.assert_at_rest();
        assert!(world.runs(&base_doc(target)));
        assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
        let [record] = &records(&world)[..] else {
            panic!("one import");
        };
        assert_eq!(record.transaction_id, uuid(100));
        assert_eq!(record.signed_by, Some(key));

        // It is there after a boot too.
        world.host.cut_power();
        world.converge();
        world.assert_at_rest();
        let now = world.now();
        let stage = ConfigStage {
            transaction_id: uuid(101),
            expected: world.engine().revision(),
            desired: DesiredSource::Restore(generation(2)),
            drift_digest: None,
            actor: Actor::new("operator@example.test").unwrap(),
            comment: None,
        };
        let staged = world.engine().stage(&core(1), &stage, now).unwrap();
        let staged = staged.transaction.unwrap();
        assert_eq!(staged.document_digest, record.document_digest);
        world.start_apply(&staged);
        world.host.advance(ms(10));
        world.confirm(&staged).unwrap();
        world.converge();
        world.assert_at_rest();
        assert!(world.runs(&doc));
        assert_eq!(world.lkg(), 3);
    }
}

/// Nothing is left of an import that is refused.
#[test]
fn a_document_that_does_not_fit_the_device_is_refused_whole() {
    let target = Target::Linux;
    let mut world = World::new(target);
    let mut slot = candidate(target, 1);
    slot["resources"]["wan.pppoe"]["password"] = json!({"secret_ref": "not-there"});
    let mut management = candidate(target, 1);
    management["resources"]["firewall.filter"]["rules"]
        .as_array_mut()
        .unwrap()
        .insert(
            0,
            json!({"id": uuid(99), "action": "drop", "match": {"protocol": "tcp",
                "destination_ports": [443]}}),
        );
    let mut port = candidate(target, 1);
    port["resources"]["interfaces"]["items"][0]["name"] = json!("eth7");
    let before = disk(&world);
    for (doc, code) in [
        (slot, ErrorCode::SecretMissing),
        (management, ErrorCode::LocalPolicyViolation),
        (port, ErrorCode::AdapterCheckFailed),
    ] {
        let Imported::Refused(findings) = run(&mut world, 100, &doc).unwrap() else {
            panic!("{code:?} was accepted");
        };
        assert!(findings.iter().any(|f| f.code == code), "{findings:?}");
        assert_eq!(disk(&world), before, "{code:?}");
    }
    assert_eq!(
        run(&mut world, 100, &base_doc(target)).unwrap(),
        Imported::NoChange
    );
    assert_eq!(disk(&world), before);
}

#[test]
fn only_the_console_imports_and_only_between_changes() {
    let target = Target::Linux;
    let doc = candidate(target, 1);
    let mut world = World::new(target);
    let before = disk(&world);
    let now = world.now();
    // Core does not get to know what the checks say either.
    let mut bad = doc.clone();
    bad["resources"]["wan.pppoe"]["password"] = json!({"secret_ref": "not-there"});
    for doc in [&doc, &bad] {
        let request = import(100, doc, None);
        let error = world.engine().import(&core(1), request, now).unwrap_err();
        assert_eq!(error.code, ErrorCode::GrantMissing);
        assert_eq!(disk(&world), before);
    }

    world.stage(101, &candidate(target, 2));
    let before = disk(&world);
    let error = run(&mut world, 100, &doc).unwrap_err();
    assert_eq!(error.code, ErrorCode::TransactionOpen);
    assert_eq!(disk(&world), before);

    let mut world = World::new(target);
    world.pending(101, &candidate(target, 2));
    let before = disk(&world);
    let error = run(&mut world, 100, &doc).unwrap_err();
    assert_eq!(error.code, ErrorCode::TransactionOpen);
    assert_eq!(disk(&world), before);

    // The boot is not verified, so nobody knows what the device runs.
    let mut world = World::new(target);
    world.boot();
    world.start_routerd().unwrap();
    let before = disk(&world);
    let error = run(&mut world, 100, &doc).unwrap_err();
    assert_eq!(error.code, ErrorCode::WriteBlocked);
    assert_eq!(disk(&world), before);
}

/// A device that was edited can import. Whoever stages the generation has to accept the edit.
#[test]
fn an_import_does_not_ask_about_drift() {
    let target = Target::Linux;
    let mut world = World::new(target);
    let edited = document(&low_risk(target, 7)).resources;
    *world.live.lock().running_mut() = edited;
    let imported = run(&mut world, 100, &candidate(target, 1)).unwrap();
    assert_eq!(imported, Imported::Stored(generation(2)));
    assert!(world.runs(&low_risk(target, 7)));
}

/// No crash leaves a document without the entry that says where it is from.
#[test]
fn a_power_cut_in_every_write_of_an_import() {
    for target in TARGETS {
        let doc = candidate(target, 1);
        let mut world = World::new(target);
        let before = world.host.writes();
        run(&mut world, 100, &doc).unwrap();
        let writes = world.host.writes() - before;
        assert!(writes >= 7, "{writes} writes");
        let mut stored = 0;
        for landed in [Landed::Old, Landed::New, Landed::Torn] {
            for number in 1..=writes {
                let what = format!("{target:?} {landed:?} write {number}");
                let mut world = World::new(target);
                world.host.cut_at_write(number, landed);
                let _ = run(&mut world, 100, &doc);
                assert!(!world.host.is_powered(), "{what}");
                let has_document = world.host.peek(File::Document(generation(2))).is_some();
                let count = records(&world).len();
                assert!(!has_document || count == 1, "{what}");
                stored += usize::from(has_document);

                world.converge();
                world.assert_at_rest();
                assert_eq!(world.lkg(), 1, "{what}");
                assert_ne!(world.outcome(100), Some(TransactionState::Confirmed));
                // It can be repeated, under another ID as a new run of `ctl` has it.
                let again = run(&mut world, 101, &doc).unwrap();
                let Imported::Stored(number) = again else {
                    panic!("{what}: {again:?}");
                };
                assert!(number > Generation::new(1).unwrap(), "{what}");
            }
        }
        assert!(stored > 0);
    }
}
