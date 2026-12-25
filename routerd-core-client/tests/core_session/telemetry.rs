//! Events and samples from the engine to Core.

use routerd_core_client::snapshot::{Connection, Disconnect, Subscription};
use routerd_core_client::CoreEvent;
use routerd_engine::host::Target;
use routerd_engine::telemetry::{EventKind, Reading};
use routerd_protocol::telemetry::{Event, Topic};
use routerd_protocol::ErrorCode;
use serde_json::{json, Map, Number, Value};

use crate::link::*;
use crate::support::*;

const HANDSHAKE_AND_READS: std::time::Duration = secs(3);

fn data(n: u64, size: usize) -> Map<String, Value> {
    Map::from_iter([
        ("n".to_owned(), json!(n)),
        ("text".to_owned(), json!("x".repeat(size))),
    ])
}

fn emit(link: &mut Link, numbers: std::ops::RangeInclusive<u64>, size: usize) {
    let now = link.world.now();
    for n in numbers {
        let streams = link.streams();
        streams.event(EventKind::LinkState, data(n, size), now);
    }
}

fn load(link: &mut Link, n: u64) {
    let now = link.world.now();
    let mut reading = Reading::default();
    reading.values.insert("n".to_owned(), Number::from(n));
    assert!(link.streams().sample(Topic::SystemLoad, [reading], now));
}

fn numbers(events: &[Event]) -> Vec<u64> {
    events
        .iter()
        .map(|e| e.data["n"].as_u64().unwrap())
        .collect()
}

fn sequence(events: &[Event]) -> Vec<u64> {
    events.iter().map(|e| e.seq.get()).collect()
}

fn ranges(link: &Link) -> Vec<(u64, u64, u64)> {
    let lost = link.lost.iter().map(|lost| lost.range);
    lost.map(|gap| (gap.first_seq.get(), gap.last_seq.get(), gap.dropped))
        .collect()
}

fn resets(link: &Link) -> usize {
    let events = link.events.iter();
    events
        .filter(|event| matches!(event, CoreEvent::StreamReset { .. }))
        .count()
}

fn take_offline(link: &mut Link) {
    link.up = false;
    link.cut();
}

fn bring_back(link: &mut Link) {
    link.up = true;
    link.core.reconnect(link.time);
    link.run(HANDSHAKE_AND_READS);
    assert_eq!(link.snapshot().connection, Connection::Online);
}

#[test]
fn events_arrive_are_stored_and_then_forgotten_by_the_device() {
    let mut link = Link::in_sync();
    assert_eq!(link.snapshot().telemetry.subscription, Subscription::Active);
    emit(&mut link, 1..=5, 10);
    load(&mut link, 1);
    link.pump();
    assert_eq!(sequence(&link.stored), [1, 2, 3, 4, 5]);
    assert_eq!(link.samples.len(), 1);
    assert_eq!(link.streams().buffered(), Default::default());
    let position = link.snapshot().telemetry.events.unwrap();
    assert_eq!((position.last_seq, position.lost), (5, 0));
    assert_eq!(link.saved.events, Some(position));
}

/// A Core that does not get to its events still reads the connection.
#[test]
fn a_slow_core_holds_back_events_and_nothing_else() {
    let mut link = Link::in_sync();
    link.stalled = true;
    emit(&mut link, 1..=50, 8000);
    for n in 1..=50 {
        load(&mut link, n);
    }
    link.pump();
    let left = link.streams().buffered();
    assert_eq!(left.events, 50, "nothing is acknowledged");
    assert_eq!(left.samples, 50, "events go first and used the credit");

    // Much longer than a session without answers lasts.
    link.requests.clear();
    let session = session_id(&mut link);
    link.run(secs(120));
    assert_eq!(session_id(&mut link), session);
    assert!(link.asked_for("status.get") >= 3);
    assert!(link.snapshot().status_age_ms.unwrap() <= 31_000);
    assert_eq!(link.stored, []);

    link.stalled = false;
    link.pump();
    assert_eq!(numbers(&link.stored), (1..=50).collect::<Vec<_>>());
    assert_eq!(ranges(&link), []);
    let samples: usize = link.samples.iter().map(|s| s.items.len()).sum();
    assert_eq!(samples, 50);
    assert_eq!(link.streams().buffered(), Default::default());
    assert_eq!(session_id(&mut link), session);
}

#[test]
fn more_than_the_credit_ends_the_session() {
    let mut link = Link::in_sync();
    link.stalled = true;
    for seq in 1..=3 {
        let event = json!({
            "kind": "event", "stream_id": uuid(0x77), "seq": seq, "type": "link.state",
            "at": {"boot_id": uuid(0xb), "boot_ms": 1}, "data": data(seq, 60_000),
        });
        link.inject(&event.to_string());
    }
    assert!(matches!(
        link.snapshot().connection,
        Connection::Offline {
            reason: Disconnect::Failed {
                error: ErrorCode::BadFrame
            },
            ..
        }
    ));
}

#[test]
fn an_overflow_while_core_is_away_is_an_exact_gap_before_the_rest() {
    let mut link = Link::new(World::new(Target::Linux), Default::default());
    link.max_events = Some(10);
    link.settle();
    emit(&mut link, 1..=5, 10);
    link.pump();
    take_offline(&mut link);
    emit(&mut link, 6..=50, 10);
    bring_back(&mut link);

    assert_eq!(ranges(&link), [(6, 40, 35)]);
    let expected: Vec<u64> = (1..=5).chain(41..=50).collect();
    assert_eq!(sequence(&link.stored), expected);
    assert_eq!(numbers(&link.stored), expected);
    // The gap is handed out before the first event after it.
    let kinds: Vec<_> = link
        .events
        .iter()
        .filter_map(|event| match event {
            CoreEvent::EventsLost(_) => Some(0),
            CoreEvent::DeviceEvent(event) => Some(event.seq.get()),
            _ => None,
        })
        .collect();
    assert_eq!(kinds[4..7], [5, 0, 41]);

    let position = link.snapshot().telemetry.events.unwrap();
    assert_eq!((position.last_seq, position.lost), (50, 35));
    assert_eq!(position.last_gap.as_ref(), link.lost.first());
    assert_eq!(link.saved.events, Some(position));
}

#[test]
fn a_restarted_core_gets_only_what_it_has_not_stored() {
    let mut link = Link::in_sync();
    // Saved, and the acknowledgement never leaves.
    link.never_ack = true;
    emit(&mut link, 1..=5, 10);
    link.pump();
    assert_eq!(link.streams().buffered().events, 5);

    let record = link.saved.clone();
    link.restart_core(record);
    link.never_ack = false;
    emit(&mut link, 6..=8, 10);
    link.settle();
    assert_eq!(sequence(&link.stored), (1..=8).collect::<Vec<_>>());
    assert_eq!(link.streams().buffered().events, 0);

    // It stops with events that arrived and were not saved.
    link.stalled = true;
    emit(&mut link, 9..=12, 10);
    link.pump();
    let record = link.saved.clone();
    link.restart_core(record);
    link.stalled = false;
    link.settle();
    assert_eq!(sequence(&link.stored), (1..=12).collect::<Vec<_>>());
    assert_eq!((ranges(&link), resets(&link)), (vec![], 0));
}

/// The connection breaks while events wait in Core. They come again and are not
/// handed out twice.
#[test]
fn a_reconnect_brings_no_duplicates() {
    let mut link = Link::in_sync();
    link.stalled = true;
    emit(&mut link, 1..=4, 10);
    link.pump();
    take_offline(&mut link);
    emit(&mut link, 5..=6, 10);
    link.up = true;
    link.core.reconnect(link.time);
    link.run(HANDSHAKE_AND_READS);
    link.stalled = false;
    link.pump();
    assert_eq!(sequence(&link.stored), [1, 2, 3, 4, 5, 6]);
    assert_eq!(ranges(&link), []);
    assert_eq!(link.streams().buffered().events, 0);
}

#[test]
fn a_restarted_routerd_starts_a_new_stream_and_earlier_gaps_stay_known() {
    let mut link = Link::new(World::new(Target::Linux), Default::default());
    link.max_events = Some(10);
    link.settle();
    emit(&mut link, 1..=3, 10);
    link.pump();
    take_offline(&mut link);
    emit(&mut link, 4..=20, 10);
    bring_back(&mut link);
    assert_eq!(ranges(&link), [(4, 10, 7)]);
    let old = link.snapshot().telemetry.events.unwrap().stream_id;

    // The buffer was in memory. The new one overflows too before Core is back.
    take_offline(&mut link);
    link.world.kill_routerd();
    link.world.start_routerd().unwrap();
    link.step(ms(50));
    emit(&mut link, 101..=115, 10);
    bring_back(&mut link);

    assert_eq!(resets(&link), 1);
    assert_eq!(ranges(&link), [(4, 10, 7), (1, 5, 5)]);
    assert_eq!(numbers(&link.stored[13..]), (106..=115).collect::<Vec<_>>());
    let position = link.snapshot().telemetry.events.unwrap();
    assert_ne!(position.stream_id, old);
    assert_eq!((position.last_seq, position.lost), (15, 12));
    assert_eq!(position.resets, 1);

    // Core restarts as well and still knows.
    let record = link.saved.clone();
    link.restart_core(record);
    link.settle();
    assert_eq!(link.snapshot().telemetry.events, Some(position));
    assert_eq!(resets(&link), 0);
}

#[test]
fn a_routerd_that_kept_its_buffer_continues_the_stream() {
    let mut link = Link::in_sync();
    emit(&mut link, 1..=3, 10);
    link.pump();
    take_offline(&mut link);
    emit(&mut link, 4..=6, 10);
    let text = serde_json::to_string(&link.streams().save()).unwrap();
    link.kept = Some(serde_json::from_str(&text).unwrap());
    link.world.kill_routerd();
    link.world.start_routerd().unwrap();
    link.step(ms(50));
    emit(&mut link, 7..=8, 10);
    bring_back(&mut link);
    assert_eq!(sequence(&link.stored), (1..=8).collect::<Vec<_>>());
    assert_eq!((ranges(&link), resets(&link)), (vec![], 0));
}

#[test]
fn every_step_of_a_transaction_is_an_event() {
    let mut link = Link::in_sync();
    link.change(100, &candidate(Target::Linux, 1));
    link.apply(101, &candidate(Target::Linux, 2));
    // Nobody confirms. The guard reverts, and the event tells it.
    link.run(secs(u64::from(WINDOW) + 10));
    link.assert_in_sync();

    let states = |id: u64| -> Vec<(String, String)> {
        let own = link.stored.iter().filter(|event| {
            event.kind == "tx.state" && event.data["transaction_id"] == json!(uuid(id))
        });
        let text = |v: &Value| v.as_str().unwrap_or("-").to_owned();
        own.map(|e| (text(&e.data["state"]), text(&e.data["phase"])))
            .collect()
    };
    let confirmed = states(100);
    assert_eq!(confirmed[0], ("validated".into(), "-".into()));
    assert_eq!(confirmed[1], ("applied_pending".into(), "applying".into()));
    assert_eq!(confirmed[2], ("applied_pending".into(), "applied".into()));
    assert_eq!(confirmed.last(), Some(&("confirmed".into(), "-".into())));
    let reverted = states(101);
    assert_eq!(reverted.last(), Some(&("reverted".into(), "-".into())));
    let last = link.stored.last().unwrap();
    assert_eq!(last.data["reason"], "deadline");
    assert_eq!(last.data["confirmed_generation"], 2);
    let count = link.stored.len() as u64;
    assert_eq!(sequence(&link.stored), (1..=count).collect::<Vec<_>>());
}

#[test]
fn a_device_without_telemetry_works_as_before() {
    let mut link = Link::new(World::new(Target::OpenWrt), Default::default());
    link.max_events = None;
    link.settle();
    link.assert_in_sync();
    let telemetry = link.snapshot().telemetry;
    assert_eq!(telemetry.subscription, Subscription::Off);
    assert_eq!(telemetry.events, None);
    assert_eq!(link.asked_for("telemetry.subscribe"), 0);
}
