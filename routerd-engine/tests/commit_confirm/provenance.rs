//! Every confirm leaves a signed record, and nothing else does.

use routerd_engine::confirm::{signed_message, ApprovalVerifier};
use routerd_engine::host::{CrashPoint, File, Slot, StoreFault, Target};
use routerd_engine::provenance::SignedProvenance;
use routerd_engine::settle::SafeState;
use routerd_engine::simulated_host::{Crash, DiskFault};
use routerd_engine::store::Event;
use routerd_engine::{Passkey, Store};
use routerd_protocol::common::ResourceKind;
use routerd_protocol::transaction::{
    ApprovalPurpose, ConfirmEvidence, EvidenceType, TransactionState,
};
use serde_json::{json, Value};

use crate::authenticator::{Authenticator, ORIGIN, RP_ID};
use crate::base::approver;
use crate::storage::{confirm_at_the_console, hang_in_confirm};
use crate::support::*;

fn stored(world: &World, file: File) -> Option<Value> {
    let text = world.host.peek(file)?;
    let sealed: Value = serde_json::from_str(&text).unwrap();
    Some(sealed["record"].clone())
}

/// The record in the slot that counts.
fn in_slot(world: &World) -> Option<SignedProvenance> {
    let lkg = world.store().lkg().unwrap().unwrap();
    lkg.record.provenance.map(|provenance| *provenance)
}

/// Generation 1 is from before this store. Generation 2 has a valid record if it was confirmed,
/// and otherwise the device has signed nothing about it.
pub fn assert_provenance(world: &World, is_at_rest: bool, what: &str) {
    let copy = stored(world, File::Provenance(generation(2)));
    if world.lkg() == 1 {
        assert_eq!(copy, None, "{what}");
        for slot in Slot::ALL {
            let text = world.host.peek(File::Lkg(slot)).unwrap_or_default();
            assert!(!text.contains("device_signature"), "{what}");
        }
        return;
    }
    let signed = in_slot(world).expect(what);
    signed.verify(approver(DEVICE).public()).expect(what);
    assert_eq!(signed.record.generation, generation(2), "{what}");
    if is_at_rest {
        assert_eq!(copy, Some(serde_json::to_value(&signed).unwrap()), "{what}");
    }
}

#[test]
fn a_confirm_is_recorded_with_everything_that_was_confirmed() {
    for target in TARGETS {
        let mut world = World::new(target);
        let doc = candidate(target, 1);
        let transaction = world.pending(100, &doc);
        let statement = world.engine().approval_statement(ApprovalPurpose::Confirm);
        let statement = statement.unwrap();
        let before = world.host.peek(File::Journal).unwrap();
        world.confirm(&transaction).unwrap();
        assert_provenance(&world, true, "confirmed");

        let record = in_slot(&world).unwrap().record;
        assert_eq!(record.statement(), statement);
        assert_eq!(record.document_digest, transaction.document_digest);
        assert_eq!(record.evidence_type, EvidenceType::OperatorSigned);
        assert_eq!(record.schema, document(&doc).schema);
        assert_eq!(record.routerd_version, env!("CARGO_PKG_VERSION"));
        assert!(!record.adapter_version.is_empty());
        let manifest = world.host.peek(File::Manifest(generation(2))).unwrap();
        let sealed = |text: &str| serde_json::from_str::<Value>(text).unwrap();
        assert_eq!(json!(record.manifest_digest), sealed(&manifest)["sha256"]);

        // The hash fixes the journal up to the confirm, and the next entry goes on from it.
        let last = sealed(before.lines().last().unwrap());
        assert_eq!(json!(record.journal_hash), last["sha256"]);
        let journal = world.journal();
        let decided = journal.entries.last().unwrap();
        assert!(matches!(decided.event, Event::Decided(_)));
        assert_eq!(decided.previous, record.journal_hash);

        // It is clear with whose key.
        let approval = record.approval.as_ref().unwrap();
        assert_eq!(approval.key_id, *approver(OPERATOR).public().key_id());
        let message = signed_message(&record.statement()).unwrap();
        world.approvers.verify(&message, approval).unwrap();
    }
}

#[test]
fn the_record_says_which_kind_of_evidence_there_was() {
    let target = Target::Linux;
    let mut world = World::new(target);
    world.pending(100, &candidate(target, 1));
    confirm_at_the_console(&mut world).unwrap();
    assert_provenance(&world, true, "console");
    let record = in_slot(&world).unwrap().record;
    assert_eq!(record.evidence_type, EvidenceType::Local);
    assert_eq!(record.approval, None);

    let key = Authenticator::first();
    let passkey = Passkey::new(&key.public_key(), RP_ID, vec![ORIGIN.to_owned()]).unwrap();
    let mut world = World::new(target);
    world.approvers.enroll_passkey(passkey).unwrap();
    world.start_routerd().unwrap();
    let transaction = world.pending(100, &candidate(target, 1));
    let statement = world.engine().approval_statement(ApprovalPurpose::Confirm);
    let message = signed_message(&statement.unwrap()).unwrap();
    let evidence = ConfirmEvidence {
        approval: Some(key.approve(&message)),
        ..world.signed()
    };
    let params = world.confirm_request(&transaction, evidence);
    world.send_confirm(&core(1), &params).unwrap();
    assert_provenance(&world, true, "passkey");
    let record = in_slot(&world).unwrap().record;
    let message = signed_message(&record.statement()).unwrap();
    let approval = record.approval.unwrap();
    assert!(approval.client_data.is_some());
    world.approvers.verify(&message, &approval).unwrap();
}

/// A refused confirm, a revert and a disk that takes no writes.
#[test]
fn nothing_is_signed_without_a_confirm() {
    for target in TARGETS {
        let mut world = World::new(target);
        let transaction = world.pending(100, &candidate(target, 1));
        let stranger = ConfirmEvidence {
            approval: Some(world.sign("somebody else", ApprovalPurpose::Confirm)),
            ..world.signed()
        };
        let params = world.confirm_request(&transaction, stranger);
        world.send_confirm(&core(1), &params).unwrap_err();
        assert_provenance(&world, true, "wrong approval");
        world.host.set_fault(Some(DiskFault::ReadOnly));
        world.confirm(&transaction).unwrap_err();
        world.host.set_fault(None);
        assert_provenance(&world, true, "no writes");
        world.converge();
        assert_eq!(world.lkg(), 1);
        assert_provenance(&world, true, "reverted");
    }
}

/// The guard and the settle step have no key. They only copy what is in the slot.
#[test]
fn a_crash_after_the_confirm_loses_no_record() {
    for target in TARGETS {
        for crash in [Crash::Process, Crash::Power] {
            let what = format!("{target:?} {crash:?}");
            let mut world = World::new(target);
            let transaction = world.pending(100, &candidate(target, 1));
            world.host.crash_at(CrashPoint::K8, crash);
            world.confirm(&transaction).unwrap_err();
            assert_eq!(world.host.peek(File::Provenance(generation(2))), None);
            assert_provenance(&world, false, &what);
            match crash {
                Crash::Process => {
                    world.tick(secs(WINDOW.into()));
                }
                Crash::Power => {
                    world.boot();
                }
            }
            assert!(world.engine.is_none(), "{what}: nobody with a key has run");
            assert_provenance(&world, true, &what);
        }
    }
}

const NO_COPY: [StoreFault; 3] = [StoreFault::Full, StoreFault::ReadOnly, StoreFault::Corrupt];

/// The slot has the record, so a copy that the disk refuses keeps no confirmed change open. The
/// next confirm makes the copy.
#[test]
fn a_copy_that_cannot_be_written_does_not_stop_the_cleanup() {
    for target in TARGETS {
        for fault in NO_COPY {
            let what = format!("{target:?} {fault:?}");
            let copy = File::Provenance(generation(2));
            let mut world = World::new(target);
            let transaction = world.pending(100, &candidate(target, 1));
            world.host.fail_writes(Some((copy, 0, fault)));
            world.confirm(&transaction).unwrap();
            assert_eq!(world.host.peek(File::Tx), None, "{what}");
            assert_eq!(world.outcome(100), Some(TransactionState::Confirmed));
            assert_eq!(world.host.peek(copy), None, "{what}");
            assert_provenance(&world, false, &what);
            world.converge();
            world.assert_at_rest();

            world.host.fail_writes(None);
            let signed = in_slot(&world).unwrap();
            let transaction = world.pending(101, &candidate(target, 2));
            world.confirm(&transaction).unwrap();
            assert_eq!(stored(&world, copy), Some(json!(signed)), "{what}");
            assert!(stored(&world, File::Provenance(generation(3))).is_some());
        }
    }
}

/// The same for a boot and for a guard that finish the confirm. OpenWrt does not start with the
/// recovery profile because of it.
#[test]
fn a_boot_does_not_need_the_copy() {
    for target in TARGETS {
        for fault in NO_COPY {
            for crash in [Crash::Process, Crash::Power] {
                let what = format!("{target:?} {fault:?} {crash:?}");
                let copy = File::Provenance(generation(2));
                let mut world = World::new(target);
                let transaction = world.pending(100, &candidate(target, 1));
                world.host.crash_at(CrashPoint::K8, crash);
                world.confirm(&transaction).unwrap_err();
                world.host.fail_writes(Some((copy, 0, fault)));
                if crash == Crash::Power {
                    let settled = world.boot();
                    assert!(matches!(settled.state, SafeState::Lkg(_)), "{what}");
                    let decided = settled.decided.unwrap();
                    assert_eq!(decided.state, TransactionState::Confirmed, "{what}");
                } else {
                    world.tick(secs(WINDOW.into()));
                }
                assert_eq!(world.host.peek(File::Tx), None, "{what}");
                assert_eq!(world.host.peek(copy), None, "{what}");
                world.converge();
                world.assert_at_rest();
                assert_eq!(world.lkg(), 2, "{what}");
                assert!(world.runs(&candidate(target, 1)), "{what}");
            }
        }
    }
}

/// What the boot needs is still a reason for the recovery profile: here `/etc/config` has a
/// candidate that nobody confirmed, although `lkg-copy` names the LKG.
#[test]
fn a_boot_with_an_unconfirmed_boot_configuration_is_still_refused() {
    let target = Target::OpenWrt;
    let mut world = World::new(target);
    world.pending(100, &candidate(target, 1));
    world.host.cut_power();
    let file = File::Uci(ResourceKind::DnsResolver);
    world
        .host
        .fail_writes(Some((file, 0, StoreFault::ReadOnly)));
    let settled = world.boot();
    assert!(
        matches!(settled.state, SafeState::Recovery(_)),
        "{settled:?}"
    );
}

/// The write of the slot hung. If it reaches the disk after all, so does the record.
#[test]
fn a_confirm_that_hung_has_its_record_if_it_counts() {
    for landed in [false, true] {
        let mut world = hang_in_confirm(Target::Linux);
        world.host.recover(landed);
        world.engine = None;
        world.converge();
        assert_eq!(world.lkg(), if landed { 2 } else { 1 });
        assert_provenance(&world, true, &format!("landed: {landed}"));
    }
}

#[test]
fn records_go_with_their_generation() {
    let target = Target::Linux;
    let mut world = World::new(target);
    for n in 1..=14 {
        let transaction = world.pending(100 + n, &candidate(target, n));
        world.confirm(&transaction).unwrap();
        world.converge();
    }
    let lkg = world.lkg();
    assert_eq!(lkg, 15);
    let mut kept = 0;
    for number in (2..=lkg).map(generation) {
        let has = |file| world.host.peek(file).is_some();
        let has_record = has(File::Provenance(number));
        assert_eq!(has_record, has(File::Manifest(number)), "{number}");
        if has_record {
            kept += 1;
            let value = stored(&world, File::Provenance(number)).unwrap();
            let signed: SignedProvenance = serde_json::from_value(value).unwrap();
            signed.verify(approver(DEVICE).public()).unwrap();
            assert_eq!(signed.record.generation, number);
        }
    }
    assert!((2..14).contains(&kept), "{kept}");
}

/// A slot from before there were records is read as it is.
#[test]
fn an_older_slot_has_no_record_and_still_counts() {
    let mut world = World::new(Target::Linux);
    let slot = world.host.peek(File::Lkg(Slot::A)).unwrap();
    assert!(!slot.contains("provenance"));
    assert_eq!(in_slot(&world), None);
    world.host.cut_power();
    world.converge();
    world.assert_at_rest();
    let store = Store::new(Box::new(world.host.inspect()));
    let lkg = store.lkg().unwrap().unwrap();
    let doc = store.lkg_document(&lkg).unwrap();
    assert_eq!(doc, Some(document(&base_doc(Target::Linux))));
}
