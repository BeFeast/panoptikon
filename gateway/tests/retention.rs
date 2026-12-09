//! Retention of receipts and change records: nothing is deleted before it
//! is provably old in this boot, and any read failure keeps everything.

use std::path::{Path, PathBuf};

use panoptikon_gw::changes::IDEMPOTENCY_RETENTION_SECONDS as R;
use panoptikon_gw::retention::{prune_at, BootStamp, Outcome, BATCH};
use panoptikon_gw::store::{self, Store};
use serde_json::{json, Value};

const BOOT: &str = "boot-a";
const T0: u64 = 1000;

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        std::fs::create_dir_all(root.join(store::STORE_REL)).unwrap();
        Fixture { _temp: temp, root }
    }

    fn dir(&self) -> PathBuf {
        self.root.join(store::STORE_REL)
    }

    fn store(&self) -> Store {
        Store::new(&self.root)
    }

    fn receipt_path(&self, id: &str) -> PathBuf {
        self.dir().join("receipts").join(format!("{id}.json"))
    }

    fn record_path(&self, id: &str) -> PathBuf {
        self.dir().join("changes").join(format!("{id}.json"))
    }

    fn receipt(&self, id: &str, value: Value) {
        std::fs::create_dir_all(self.dir().join("receipts")).unwrap();
        std::fs::write(self.receipt_path(id), value.to_string()).unwrap();
    }

    /// A finished receipt about `change`, written at boot time `at`.
    fn finished(&self, id: &str, change: &str, at: Option<(&str, u64)>) {
        let mut value = json!({
            "fingerprint": "f",
            "reply": {"status": 200, "body": {"id": change}, "location": null},
            "change_id": change,
        });
        if let Some((boot, seconds)) = at {
            value["written"] = json!({"boot_id": boot, "seconds": seconds});
        }
        self.receipt(id, value);
    }

    fn record(&self, id: &str, status: &str) {
        std::fs::create_dir_all(self.dir().join("changes")).unwrap();
        std::fs::write(
            self.record_path(id),
            json!({"id": id, "created_at": 1, "status": status}).to_string(),
        )
        .unwrap();
    }

    fn prune(&self, now: u64) -> Outcome {
        prune_at(&self.store(), Some(at(BOOT, now)))
    }
}

fn at(boot: &str, seconds: u64) -> BootStamp {
    BootStamp {
        boot_id: boot.into(),
        seconds,
    }
}

fn id(n: u64) -> String {
    format!("chg-{n:064x}")
}

fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

#[test]
fn deletes_only_after_the_retention_window_of_this_boot() {
    let f = Fixture::new();
    let a = id(1);
    f.finished(&a, &a, Some((BOOT, T0)));
    f.record(&a, "confirmed");
    // An ancient mtime (wall clock far ahead) does not count.
    for path in [f.receipt_path(&a), f.record_path(&a)] {
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
            .unwrap();
    }

    let kept = f.prune(T0 + R - 1);
    assert_eq!(kept, Outcome::default());
    assert!(exists(&f.receipt_path(&a)) && exists(&f.record_path(&a)));

    let done = f.prune(T0 + R);
    assert_eq!((done.receipts_deleted, done.changes_deleted), (1, 1));
    assert!(done.skipped.is_none());
    assert!(!exists(&f.receipt_path(&a)) && !exists(&f.record_path(&a)));
}

#[test]
fn clock_jumps_and_missing_clock_delete_nothing() {
    let f = Fixture::new();
    let a = id(1);
    f.finished(&a, &a, Some((BOOT, T0)));
    f.record(&a, "confirmed");

    // Another boot, however far its clock is.
    assert_eq!(
        prune_at(&f.store(), Some(at("boot-b", u64::MAX))),
        Outcome::default()
    );
    // The boot clock reads behind the stamp.
    assert_eq!(f.prune(T0 - 1), Outcome::default());
    assert_eq!(f.prune(0), Outcome::default());
    // No clock: the pass is skipped.
    let none = prune_at(&f.store(), None);
    assert!(none.skipped.is_some());
    assert_eq!(none.receipts_deleted, 0);
    assert!(exists(&f.receipt_path(&a)) && exists(&f.record_path(&a)));
}

#[test]
fn receipts_from_an_earlier_boot_or_without_a_stamp_are_kept() {
    let f = Fixture::new();
    let (earlier, unstamped, old) = (id(1), id(2), id(3));
    f.finished(&earlier, &earlier, Some(("boot-0", 1)));
    f.finished(&unstamped, &unstamped, None);
    // Written before receipts carried change ids or stamps.
    f.receipt(
        &id(4),
        json!({"fingerprint": "f", "reply": {"status": 200, "body": {}, "location": null}}),
    );
    f.finished(&old, &old, Some((BOOT, T0)));

    let outcome = f.prune(u64::MAX);
    assert_eq!(outcome.receipts_deleted, 1);
    assert!(exists(&f.receipt_path(&earlier)));
    assert!(exists(&f.receipt_path(&unstamped)));
    assert!(exists(&f.receipt_path(&id(4))));
    assert!(!exists(&f.receipt_path(&old)));
}

/// Breaks one input of a pass.
type Setup = dyn Fn(&Fixture);

#[test]
fn any_read_failure_skips_the_whole_pass() {
    let old = id(1);
    let setups: Vec<(&str, Box<Setup>)> = vec![
        (
            "corrupt receipt",
            Box::new(|f| std::fs::write(f.receipt_path(&id(9)), b"{\"fingerp").unwrap()),
        ),
        (
            "unreadable receipt",
            Box::new(|f| std::fs::create_dir(f.receipt_path(&id(9))).unwrap()),
        ),
        (
            "bad stamp",
            Box::new(|f| {
                f.receipt(
                    &id(9),
                    json!({"fingerprint": "f", "reply": null, "change_id": id(9),
                        "written": {"boot_id": BOOT, "seconds": -5}}),
                )
            }),
        ),
        (
            "corrupt record",
            Box::new(|f| {
                std::fs::create_dir_all(f.dir().join("changes")).unwrap();
                std::fs::write(f.record_path(&id(9)), b"not json").unwrap()
            }),
        ),
        (
            "unlistable changes",
            Box::new(|f| std::fs::write(f.dir().join("changes"), b"").unwrap()),
        ),
    ];
    for (name, setup) in setups {
        let f = Fixture::new();
        f.finished(&old, &old, Some((BOOT, T0)));
        setup(&f);
        let outcome = f.prune(T0 + 10 * R);
        assert!(outcome.skipped.is_some(), "{name}: {outcome:?}");
        assert_eq!(outcome.receipts_deleted, 0, "{name}");
        assert!(exists(&f.receipt_path(&old)), "{name}");
    }

    // Unlistable receipts directory.
    let f = Fixture::new();
    f.record(&old, "confirmed");
    std::fs::write(f.dir().join("receipts"), b"").unwrap();
    let outcome = f.prune(T0 + 10 * R);
    assert!(outcome.skipped.is_some());
    assert!(exists(&f.record_path(&old)));
}

#[test]
fn decision_receipts_keep_their_change_record() {
    let f = Fixture::new();
    let (submit, confirm) = (id(1), id(2));
    f.finished(&submit, &submit, Some((BOOT, T0)));
    f.record(&submit, "confirmed");
    // The confirm names the change it decided and is younger.
    f.finished(&confirm, &submit, Some((BOOT, T0 + 100)));

    // Only the submit receipt is old, and its record is still named: keep both.
    assert_eq!(f.prune(T0 + R), Outcome::default());
    assert!(exists(&f.receipt_path(&submit)) && exists(&f.record_path(&submit)));

    // Both receipts have aged out: they go together with their record in
    // one pass, never the record while a receipt still names it.
    let outcome = f.prune(T0 + 100 + R);
    assert_eq!((outcome.receipts_deleted, outcome.changes_deleted), (2, 1));
    assert!(!exists(&f.receipt_path(&confirm)));
    assert!(!exists(&f.receipt_path(&submit)) && !exists(&f.record_path(&submit)));
}

#[test]
fn a_submit_receipt_deletes_the_record_it_names() {
    // Since change ids are random per submit, the receipt file (named by
    // the idempotency key) and the record it names have different ids.
    let f = Fixture::new();
    let (receipt, record) = (id(7), id(8));
    f.finished(&receipt, &record, Some((BOOT, T0)));
    f.record(&record, "rolled_back");

    let outcome = f.prune(T0 + R);
    assert_eq!((outcome.receipts_deleted, outcome.changes_deleted), (1, 1));
    assert!(!exists(&f.receipt_path(&receipt)) && !exists(&f.record_path(&record)));
}

#[test]
fn a_receipt_created_after_the_scan_aborts_the_whole_batch() {
    use panoptikon_gw::retention::prune_at_with_hook;
    let f = Fixture::new();
    let (a, b) = (id(1), id(2));
    f.finished(&a, &a, Some((BOOT, T0)));
    f.record(&a, "confirmed");
    f.finished(&b, &b, Some((BOOT, T0)));

    // A fresh decision receipt naming a candidate record lands between
    // the scan and the locked delete: nothing in the batch may go.
    let fresh = id(3);
    let hook = || {
        f.finished(&fresh, &a, Some((BOOT, T0 + R)));
    };
    let outcome = prune_at_with_hook(&f.store(), Some(at(BOOT, T0 + R)), &hook);
    assert!(outcome.skipped.is_some(), "{outcome:?}");
    assert_eq!(outcome.receipts_deleted, 0);
    assert!(exists(&f.receipt_path(&a)) && exists(&f.record_path(&a)));
    assert!(exists(&f.receipt_path(&b)));

    // The next pass sees the fresh receipt and keeps its record.
    let outcome = f.prune(T0 + R);
    assert_eq!(outcome.receipts_deleted, 1);
    assert!(!exists(&f.receipt_path(&b)));
    assert!(exists(&f.receipt_path(&a)) && exists(&f.record_path(&a)));
}

#[test]
fn a_candidate_changed_after_the_scan_aborts_the_whole_batch() {
    use panoptikon_gw::retention::prune_at_with_hook;
    let f = Fixture::new();
    let (a, b) = (id(1), id(2));
    f.finished(&a, &a, Some((BOOT, T0)));
    f.finished(&b, &b, Some((BOOT, T0)));

    // One candidate is rewritten after the scan: the batch is validated
    // before any delete, so the other candidate is not deleted either.
    let hook = || {
        f.finished(&b, &b, Some((BOOT, T0 + R)));
    };
    let outcome = prune_at_with_hook(&f.store(), Some(at(BOOT, T0 + R)), &hook);
    assert!(outcome.skipped.is_some(), "{outcome:?}");
    assert_eq!(outcome.receipts_deleted, 0);
    assert!(exists(&f.receipt_path(&a)) && exists(&f.receipt_path(&b)));
}

#[test]
fn intents_and_unfinished_changes_are_kept() {
    let f = Fixture::new();
    let (submit, intent, applying, plain) = (id(1), id(2), id(3), id(4));
    f.finished(&submit, &submit, Some((BOOT, T0)));
    f.record(&submit, "confirmed");
    // A decision intent (reply lost) is never deleted and keeps its change.
    f.receipt(
        &intent,
        json!({"fingerprint": "f", "reply": null, "change_id": submit,
            "written": {"boot_id": BOOT, "seconds": T0}}),
    );
    // A change that has not finished keeps its receipt.
    f.finished(&applying, &applying, Some((BOOT, T0)));
    f.record(&applying, "applying");
    f.finished(&plain, &plain, Some((BOOT, T0)));

    let outcome = f.prune(T0 + 10 * R);
    assert_eq!((outcome.receipts_deleted, outcome.changes_deleted), (1, 0));
    for path in [
        f.receipt_path(&submit),
        f.record_path(&submit),
        f.receipt_path(&intent),
        f.receipt_path(&applying),
        f.record_path(&applying),
    ] {
        assert!(exists(&path), "{}", path.display());
    }
    assert!(!exists(&f.receipt_path(&plain)));

    // An intent from before receipts named their change may refer to any
    // record: records stay, receipts without a record still go.
    let f = Fixture::new();
    f.finished(&submit, &submit, Some((BOOT, T0)));
    f.record(&submit, "confirmed");
    f.finished(&plain, &plain, Some((BOOT, T0)));
    f.receipt(&intent, json!({"fingerprint": "f", "reply": null}));
    let outcome = f.prune(T0 + 10 * R);
    assert_eq!((outcome.receipts_deleted, outcome.changes_deleted), (1, 0));
    assert!(exists(&f.record_path(&submit)) && exists(&f.receipt_path(&submit)));
    assert!(!exists(&f.receipt_path(&plain)));
}

#[test]
fn a_pass_deletes_a_bounded_batch_and_skips_a_held_lock() {
    let f = Fixture::new();
    let count = BATCH as u64 + 6;
    for n in 0..count {
        f.finished(&id(n), &id(n), Some((BOOT, T0)));
    }
    // Neither temp files nor other store files are ever touched.
    let temp = f
        .dir()
        .join("receipts")
        .join(format!(".{}.json.tmp-1", id(0)));
    std::fs::write(&temp, b"x").unwrap();
    std::fs::create_dir_all(f.dir().join("generations")).unwrap();
    std::fs::write(f.dir().join("generations").join("1.json"), b"{}").unwrap();

    // A write holds the protocol lock: skip without waiting or deleting.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(f.dir().join("protocol.lock"))
        .unwrap();
    lock.lock().unwrap();
    let started = std::time::Instant::now();
    let busy = f.prune(T0 + R);
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    assert!(busy.skipped.is_some());
    assert_eq!(busy.receipts_deleted, 0);
    drop(lock);

    let first = f.prune(T0 + R);
    assert_eq!(first.receipts_deleted, BATCH);
    assert!(first.more);
    let second = f.prune(T0 + R);
    assert_eq!(second.receipts_deleted, 6);
    assert!(!second.more);
    assert!(exists(&temp));
    assert!(exists(&f.dir().join("generations").join("1.json")));
}
