//! Streams, credit and buffers on the side of the device.

use std::time::Duration;

use routerd_engine::engine::report::TelemetryConfig;
use routerd_engine::telemetry::{BufferLimits, Buffered, EventKind, Reading, SavedEvents};
use routerd_engine::TelemetryStreams;
use routerd_protocol::common::{FrameLimit, Uuid};
use routerd_protocol::handshake::{AuthContext, Principal};
use routerd_protocol::telemetry::{
    Ack, Credit, CreditBytes, Event, Gap, Samples, Sequence, SubscribeParams, Topic,
    MAX_TELEMETRY_FRAME_BYTES,
};
use routerd_protocol::{ErrorCode, RouterdFrame, Wire};
use serde_json::{json, Map, Number, Value};

use crate::support::*;

const ROOMY: BufferLimits = BufferLimits {
    event_bytes: 1 << 20,
    events: 1000,
    sample_bytes: 1 << 20,
    samples: 1000,
};

fn ids() -> Box<dyn FnMut() -> Uuid + Send> {
    let mut next = 0x57_0000;
    Box::new(move || {
        next += 1;
        uuid(next)
    })
}

fn streams(limits: BufferLimits) -> TelemetryStreams {
    TelemetryStreams::new(uuid(0xb), limits, ids())
}

fn data(n: u64) -> Map<String, Value> {
    Map::from_iter([("n".to_owned(), json!(n))])
}

fn emit(streams: &mut TelemetryStreams, numbers: std::ops::RangeInclusive<u64>) {
    for n in numbers {
        streams.event(EventKind::LinkState, data(n), START);
    }
}

fn reading(n: u64) -> Reading {
    let mut reading = Reading::default();
    reading.labels.insert("interface".into(), "eth0".into());
    reading.values.insert("n".into(), Number::from(n));
    reading
}

fn sample(streams: &mut TelemetryStreams, topic: Topic, numbers: std::ops::RangeInclusive<u64>) {
    for n in numbers {
        assert!(streams.sample(topic, [reading(n)], START + Duration::from_secs(n)));
    }
}

fn subscription(topics: &[&str], resume: Option<(&Uuid, u64)>) -> SubscribeParams {
    let topics: Vec<_> = topics.iter().map(|t| json!({"topic": t})).collect();
    let mut params = json!({ "topics": topics });
    if let Some((stream_id, after_seq)) = resume {
        params["resume"] = json!({"stream_id": stream_id, "after_seq": after_seq});
    }
    SubscribeParams::from_value(params).unwrap()
}

const ALL: [&str; 3] = ["events", "interface_counters", "system_load"];

fn grant(streams: &mut TelemetryStreams, bytes: usize) {
    streams.credit(&Credit {
        bytes: CreditBytes::new(bytes.try_into().unwrap()).unwrap(),
    });
}

fn cost(frame: &RouterdFrame) -> usize {
    frame.encode(FrameLimit::MAX).unwrap().len()
}

/// Everything there is credit for.
fn drain(streams: &mut TelemetryStreams) -> (Vec<Event>, Vec<Samples>) {
    let (mut events, mut samples) = (Vec::new(), Vec::new());
    while let Some(frame) = streams.next_frame(START) {
        match frame {
            RouterdFrame::Event(event) => {
                event.validate().unwrap();
                events.push(event);
            }
            RouterdFrame::Samples(frame) => samples.push(frame),
            other => panic!("{other:?}"),
        }
    }
    (events, samples)
}

fn sequence(events: &[Event]) -> Vec<u64> {
    events.iter().map(|event| event.seq.get()).collect()
}

fn gap(event: &Event) -> Option<(u64, u64, u64)> {
    let gap = event.gap().unwrap();
    gap.map(|g: Gap| (g.first_seq.get(), g.last_seq.get(), g.dropped))
}

fn ack(stream_id: &Uuid, seq: u64) -> Ack {
    Ack {
        stream_id: stream_id.clone(),
        seq: Sequence::new(seq).unwrap(),
    }
}

fn values(frame: &Samples) -> Vec<u64> {
    let items = frame.items.iter();
    items.map(|s| s.values["n"].as_u64().unwrap()).collect()
}

fn with_telemetry(max_events: usize) -> Engine {
    let mut engine = linux();
    engine
        .enable_telemetry(TelemetryConfig {
            stream_ids: ids(),
            max_events,
            max_samples: 1000,
            saved: None,
        })
        .unwrap();
    engine
}

#[test]
fn a_slow_consumer_gets_what_it_has_credit_for_and_its_answers() {
    let mut engine = with_telemetry(20);
    let params = json!({"topics": [{"topic": "events"}, {"topic": "system_load"}]});
    let answer = call(&mut engine, &core(1), "telemetry.subscribe", params);
    assert_eq!(answer.error, None);
    let status = |engine: &mut Engine| call(engine, &core(1), "status.get", json!({}));

    let streams = engine.telemetry_mut().unwrap();
    emit(streams, 1..=10);
    assert_eq!(streams.next_frame(START), None, "no credit, no frame");
    assert_eq!(status(&mut engine).error, None);

    // Credit for exactly two events.
    let streams = engine.telemetry_mut().unwrap();
    let mut other = self::streams(ROOMY);
    emit(&mut other, 1..=2);
    let two = other.buffered().event_bytes;
    grant(streams, two);
    let (events, samples) = drain(streams);
    assert_eq!((sequence(&events), samples.len()), (vec![1, 2], 0));
    let spent: usize = events
        .iter()
        .map(|e| cost(&RouterdFrame::Event(e.clone())))
        .sum();
    assert_eq!(spent, two);

    for n in 11..=50 {
        emit(streams, n..=n);
        assert!(streams.buffered().events <= 20);
    }
    sample(streams, Topic::SystemLoad, 1..=50);
    assert_eq!(streams.next_frame(START), None);

    // Every kind of request works without credit.
    let plan = plan_request(&engine);
    for (op, params) in [
        ("status.get", json!({})),
        ("capabilities.get", json!({})),
        ("config.plan", plan),
    ] {
        let response = call(&mut engine, &core(1), op, params);
        assert_eq!(response.error, None, "{op}");
    }

    let streams = engine.telemetry_mut().unwrap();
    grant(streams, 1 << 20);
    let (events, samples) = drain(streams);
    assert_eq!(gap(&events[0]), Some((3, 30, 28)));
    assert_eq!(sequence(&events), (30..=50).collect::<Vec<_>>());
    assert_eq!(samples.len(), 1);
    assert_eq!(values(&samples[0]), (1..=50).collect::<Vec<_>>());
}

fn plan_request(engine: &Engine) -> Value {
    let stage = stage_request(1, engine.revision(), &variant(1));
    json!({"expected": stage.expected, "desired": stage.desired})
}

#[test]
fn an_event_without_enough_credit_is_not_overtaken_by_samples() {
    let mut streams = streams(ROOMY);
    streams.subscribe(&subscription(&ALL, None));
    let long = Map::from_iter([("text".to_owned(), json!("x".repeat(5000)))]);
    streams.event(EventKind::WanState, long, START);
    sample(&mut streams, Topic::SystemLoad, 1..=5);
    for _ in 0..4 {
        grant(&mut streams, 1000);
        assert_eq!(streams.next_frame(START), None);
    }
    grant(&mut streams, 2000);
    assert!(matches!(
        streams.next_frame(START),
        Some(RouterdFrame::Event(_))
    ));
}

#[test]
fn an_offline_overflow_is_one_gap_and_the_rest_in_order() {
    let by_count = BufferLimits {
        events: 10,
        ..ROOMY
    };
    let by_bytes = BufferLimits {
        event_bytes: 2000,
        ..ROOMY
    };
    for limits in [by_count, by_bytes] {
        let mut streams = streams(limits);
        for n in 1..=50 {
            emit(&mut streams, n..=n);
            let used = streams.buffered();
            assert!(used.events <= limits.events && used.event_bytes <= limits.event_bytes);
        }
        let kept = streams.buffered().events as u64;
        assert!(kept > 1 && kept < 50);
        let lost = 50 - kept;
        streams.subscribe(&subscription(&["events"], None));
        grant(&mut streams, 1 << 20);
        let (events, _) = drain(&mut streams);
        assert_eq!(gap(&events[0]), Some((1, lost, lost)));
        assert_eq!(sequence(&events), (lost..=50).collect::<Vec<_>>());
        assert!(events[1..].iter().all(|e| gap(e).is_none()));

        // Acknowledged up to the gap. It does not come again.
        let id = events[0].stream_id.clone();
        streams.ack(&ack(&id, lost)).unwrap();
        streams.end_session();
        streams.subscribe(&subscription(&["events"], None));
        grant(&mut streams, 1 << 20);
        let (events, _) = drain(&mut streams);
        assert_eq!(sequence(&events), (lost + 1..=50).collect::<Vec<_>>());
    }
}

#[test]
fn a_buffer_without_room_reports_everything_as_lost() {
    let mut streams = streams(BufferLimits { events: 0, ..ROOMY });
    emit(&mut streams, 1..=3);
    streams.subscribe(&subscription(&["events"], None));
    grant(&mut streams, 1 << 20);
    let (events, _) = drain(&mut streams);
    assert_eq!(events.len(), 1);
    assert_eq!(gap(&events[0]), Some((1, 3, 3)));
}

#[test]
fn a_new_session_resumes_after_the_last_stored_event() {
    let mut streams = streams(ROOMY);
    emit(&mut streams, 1..=6);
    streams.subscribe(&subscription(&["events"], None));
    grant(&mut streams, 1 << 20);
    let (events, _) = drain(&mut streams);
    let id = events[0].stream_id.clone();

    // Credit does not outlive the session.
    streams.end_session();
    streams.subscribe(&subscription(&["events"], Some((&id, 4))));
    assert_eq!(streams.next_frame(START), None);
    grant(&mut streams, 1 << 20);
    assert_eq!(sequence(&drain(&mut streams).0), [5, 6]);
    assert_eq!(streams.buffered().events, 2, "the first four are stored");

    // Core went back to an old backup. The device cannot help and says so.
    streams.end_session();
    streams.subscribe(&subscription(&["events"], Some((&id, 1))));
    grant(&mut streams, 1 << 20);
    let (events, _) = drain(&mut streams);
    assert_eq!(gap(&events[0]), Some((2, 4, 3)));
    assert_eq!(sequence(&events), [4, 5, 6]);

    // Another stream: only what was never acknowledged.
    streams.end_session();
    streams.subscribe(&subscription(&["events"], Some((&uuid(9), 77))));
    grant(&mut streams, 1 << 20);
    assert_eq!(sequence(&drain(&mut streams).0), [5, 6]);

    let e = streams.ack(&ack(&id, 7)).unwrap_err();
    assert_eq!(e.code, ErrorCode::SchemaInvalid);
    streams.ack(&ack(&uuid(9), 700)).unwrap();
    assert_eq!(streams.buffered().events, 2);
    streams.ack(&ack(&id, 6)).unwrap();
    assert_eq!(streams.buffered().events, 0);
}

/// The numbers were used for events that this device does not know.
#[test]
fn a_position_ahead_of_the_device_starts_a_new_stream() {
    let mut streams = streams(BufferLimits { events: 3, ..ROOMY });
    emit(&mut streams, 1..=5);
    let old = streams.save().stream_id;
    streams.subscribe(&subscription(&["events"], Some((&old, 9))));
    grant(&mut streams, 1 << 20);
    let (events, _) = drain(&mut streams);
    assert!(events.iter().all(|event| event.stream_id != old));
    assert_eq!(gap(&events[0]), Some((1, 2, 2)));
    assert_eq!(sequence(&events), [2, 3, 4, 5]);
    assert_eq!(events[1].data, data(3));
}

#[test]
fn saved_events_continue_and_broken_ones_are_refused() {
    let mut before = streams(ROOMY);
    emit(&mut before, 1..=5);
    let id = before.save().stream_id;
    before.ack(&ack(&id, 2)).unwrap();
    let saved = before.save();

    let mut after = streams(ROOMY);
    after.restore(saved.clone()).unwrap();
    assert_eq!(after.save(), saved);
    assert_eq!(after.buffered(), before.buffered());
    emit(&mut after, 6..=6);
    after.subscribe(&subscription(&["events"], Some((&id, 3))));
    grant(&mut after, 1 << 20);
    assert_eq!(sequence(&drain(&mut after).0), [4, 5, 6]);

    let broken: [fn(&mut SavedEvents); 5] = [
        |s| s.last_seq = 6,
        |s| s.last_seq = 1,
        |s| s.acked = 6,
        |s| s.stream_id = uuid(9),
        |s| drop(s.events.remove(1)),
    ];
    for change in broken {
        let mut saved = saved.clone();
        change(&mut saved);
        assert!(streams(ROOMY).restore(saved).is_err());
    }
}

#[test]
fn samples_make_room_for_samples_and_never_for_events() {
    let limits = BufferLimits {
        events: 10,
        samples: 20,
        ..ROOMY
    };
    let mut streams = streams(limits);
    emit(&mut streams, 1..=10);
    let events_before = streams.buffered().event_bytes;
    sample(&mut streams, Topic::InterfaceCounters, 1..=15);
    sample(&mut streams, Topic::SystemLoad, 16..=30);
    let used = streams.buffered();
    assert_eq!((used.events, used.event_bytes), (10, events_before));
    assert_eq!(used.samples, 20);

    streams.subscribe(&subscription(&ALL, None));
    grant(&mut streams, 1 << 20);
    let (events, samples) = drain(&mut streams);
    assert_eq!(sequence(&events), (1..=10).collect::<Vec<_>>());
    let frames: Vec<_> = samples
        .iter()
        .map(|f| (f.seq.get(), f.topic.as_str(), f.dropped, values(f)))
        .collect();
    assert_eq!(
        frames,
        [
            (1, "system_load", 0, (16..=30).collect::<Vec<_>>()),
            (2, "interface_counters", 10, (11..=15).collect()),
        ]
    );
    assert_ne!(samples[0].stream_id, events[0].stream_id);
    // The number is reported once.
    sample(&mut streams, Topic::InterfaceCounters, 31..=31);
    assert_eq!(drain(&mut streams).1[0].dropped, 0);
}

#[test]
fn with_little_credit_the_newest_samples_go_first() {
    let mut streams = streams(ROOMY);
    streams.subscribe(&subscription(&["system_load"], None));
    sample(&mut streams, Topic::SystemLoad, 1..=100);
    let bytes = streams.buffered().sample_bytes / 100;
    grant(&mut streams, 200 + 3 * bytes);
    let (_, samples) = drain(&mut streams);
    let sent = values(&samples[0]);
    assert!(!sent.is_empty() && sent.len() < 10, "{sent:?}");
    assert_eq!(sent.last(), Some(&100));
    assert!(sent.windows(2).all(|pair| pair[0] + 1 == pair[1]));
    let left = streams.buffered();
    let sent_total: usize = samples.iter().map(|f| f.items.len()).sum();
    assert_eq!(left.samples, 100 - sent_total);
}

#[test]
fn only_wanted_topics_are_sampled_and_not_too_often() {
    let mut streams = streams(ROOMY);
    sample(&mut streams, Topic::InterfaceCounters, 1..=3);
    sample(&mut streams, Topic::SystemLoad, 1..=3);
    let params = SubscribeParams::from_value(json!({
        "topics": [{"topic": "system_load", "min_interval_ms": 10_000}]
    }));
    streams.subscribe(&params.unwrap());
    assert_eq!(streams.buffered().samples, 3);
    // It also holds while Core is away.
    streams.end_session();
    let at = |s: u64| START + Duration::from_secs(s);
    assert!(!streams.sample(Topic::InterfaceCounters, [reading(4)], at(100)));
    assert!(!streams.sample(Topic::Events, [reading(4)], at(100)));
    assert!(!streams.sample(Topic::SystemLoad, [reading(4)], at(12)));
    assert!(streams.sample(Topic::SystemLoad, [reading(4), reading(5)], at(13)));
    assert_eq!(streams.buffered().samples, 5);
}

#[test]
fn nothing_too_long_for_a_frame_blocks_a_stream() {
    let mut streams = streams(ROOMY);
    let long = "x".repeat(MAX_TELEMETRY_FRAME_BYTES);
    let text = Map::from_iter([("text".to_owned(), json!(long))]);
    streams.event(EventKind::ServiceState, text, START);
    let mut huge = reading(1);
    huge.labels.insert("text".into(), long);
    assert!(streams.sample(Topic::SystemLoad, [huge, reading(2)], START));
    streams.subscribe(&subscription(&ALL, None));
    grant(&mut streams, 1 << 20);
    let (events, samples) = drain(&mut streams);
    assert_eq!(
        events[0].data,
        Map::from_iter([("truncated".into(), json!(true))])
    );
    assert_eq!((samples[0].dropped, values(&samples[0])), (1, vec![2]));

    // A full buffer is sent in frames that keep the limit.
    for n in 0..200 {
        let mut reading = reading(n);
        reading.labels.insert("text".into(), "x".repeat(1000));
        streams.sample(Topic::SystemLoad, [reading], START);
    }
    let (_, samples) = drain(&mut streams);
    assert!(samples.len() > 3);
    let total: usize = samples.iter().map(|f| f.items.len()).sum();
    assert_eq!(total, 200);
    assert_eq!(
        streams.buffered(),
        Buffered {
            events: 1,
            event_bytes: cost(&RouterdFrame::Event(events[0].clone())),
            ..Buffered::default()
        },
        "only the event waits for an acknowledgement"
    );
}

#[test]
fn the_wall_clock_is_added_only_when_it_is_known() {
    let mut streams = streams(ROOMY);
    emit(&mut streams, 1..=1);
    streams.set_boot_time(Some(1_700_000_000_000));
    emit(&mut streams, 2..=2);
    let events = streams.save().events;
    assert_eq!(events[0].at.unix_ms, None);
    assert_eq!(events[1].at.boot_ms, 1_000_000);
    assert_eq!(events[1].at.unix_ms, Some(1_700_001_000_000));
}

#[test]
fn the_engine_reports_transactions_and_drift_once() {
    let mut engine = with_telemetry(100);
    assert!(engine
        .capabilities()
        .unwrap()
        .supports_operation("telemetry.subscribe"));
    stage(&mut engine, 100, &variant(1)).unwrap();
    engine.status(START).unwrap();
    engine.status(START).unwrap();
    engine
        .abandon(&core(1), &revert_request(100, 2), START)
        .unwrap();
    engine.check_platform(START).unwrap();

    let mut changed = document(&linux_json()).resources;
    let other = document(&variant(7)).resources;
    changed.dns_resolver = other.dns_resolver;
    engine.adapter_mut().apply(&changed).unwrap();
    engine.check_platform(START).unwrap();
    engine.check_platform(START).unwrap();

    let events = engine.telemetry().unwrap().save().events;
    let seen: Vec<_> = events
        .iter()
        .map(|e| (e.kind.as_str(), e.data["state"].as_str().unwrap()))
        .collect();
    assert_eq!(
        seen,
        [
            ("tx.state", "validated"),
            ("tx.state", "reverted"),
            ("state.drift", "detected"),
        ]
    );
    assert_eq!(events[0].data["generation"], 2);
    assert_eq!(events[2].data["resources"], json!(["dns.resolver"]));
}

#[test]
fn only_core_can_subscribe() {
    let mut engine = with_telemetry(100);
    let local = AuthContext {
        principal: Principal::LocalAdmin,
        ..core(1)
    };
    let params = json!({"topics": [{"topic": "events"}]});
    let response = call(&mut engine, &local, "telemetry.subscribe", params);
    assert_eq!(
        response.error.unwrap().code,
        ErrorCode::OperationUnsupported
    );
}
