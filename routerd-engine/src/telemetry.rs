//! Event and sample streams with credit and bounded buffers.
//!
//! [`TelemetryStreams`] keeps what the device wants to tell Core until Core has it, or
//! until there is no more room. Nothing here waits: adding something always succeeds,
//! and the oldest entry makes room for it.
//!
//! | | Events | Samples |
//! |---|---|---|
//! | Examples | Transaction states, drift, links | Interface counters, load |
//! | Kept until | Core acknowledges them | They are sent |
//! | Sent | First, in order | After every event, newest first |
//! | When full | The oldest go, and a `gap` event takes their place | The oldest go, and the next frame of the topic has their number |
//!
//! The two have separate buffers, so no number of samples can displace an event.
//!
//! # Use
//!
//! The caller owns the session. It passes `credit` and `ack` frames to
//! [`credit`](TelemetryStreams::credit) and [`ack`](TelemetryStreams::ack), and calls
//! [`end_session`](TelemetryStreams::end_session) when a session ends or is replaced. It asks
//! [`next_frame`](TelemetryStreams::next_frame) for a frame **only when the session has
//! nothing else to write**. Responses then wait for at most one telemetry frame, and with
//! no credit for none.
//!
//! # Gaps
//!
//! A `gap` event has the `seq` of the last event that it replaces. So it comes where the
//! lost events would have been, `seq` only grows, and an `ack` for it works like any other.
//! It is made when it is sent, from what is missing between the position of Core and
//! the oldest event left. It therefore cannot get lost itself.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::time::Duration;

use routerd_protocol::capabilities::Limits;
use routerd_protocol::common::{FrameLimit, Uuid};
use routerd_protocol::telemetry::{
    Ack, Credit, CreditBalance, Event, Gap, Sample, Samples, Sequence, SubscribeParams, Timestamp,
    Topic, MAX_TELEMETRY_FRAME_BYTES,
};
use routerd_protocol::{ErrorCode, ProtocolError, RouterdFrame, Wire};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Number, Value};

use crate::store::millis;

/// Longest sample. It leaves room for the frame around it.
const MAX_SAMPLE_BYTES: usize = MAX_TELEMETRY_FRAME_BYTES - 1024;

/// Events that this engine or its caller can report. A `gap` is not one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    TransactionState,
    CapabilitiesChanged,
    StateDrift,
    LinkState,
    WanState,
    ServiceState,
    DhcpLease,
    IdentityChanged,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TransactionState => "tx.state",
            Self::CapabilitiesChanged => "capabilities.changed",
            Self::StateDrift => "state.drift",
            Self::LinkState => "link.state",
            Self::WanState => "wan.state",
            Self::ServiceState => "service.state",
            Self::DhcpLease => "dhcp.lease",
            Self::IdentityChanged => "identity.changed",
        }
    }
}

/// Most that is buffered. Bytes count as they are on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BufferLimits {
    pub event_bytes: usize,
    pub events: usize,
    pub sample_bytes: usize,
    pub samples: usize,
}

impl BufferLimits {
    /// Default bounds on the number of entries. Small entries need more memory than
    /// their bytes on the wire.
    pub const MAX_EVENTS: usize = 65_536;
    pub const MAX_SAMPLES: usize = 65_536;

    /// The sizes that the device advertises.
    pub fn advertised(limits: &Limits) -> Self {
        let bytes = |n| usize::try_from(n).unwrap_or(usize::MAX);
        Self {
            event_bytes: bytes(limits.event_buffer_bytes),
            events: Self::MAX_EVENTS,
            sample_bytes: bytes(limits.sample_buffer_bytes),
            samples: Self::MAX_SAMPLES,
        }
    }
}

/// What the buffers hold now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Buffered {
    pub events: usize,
    pub event_bytes: usize,
    pub samples: usize,
    pub sample_bytes: usize,
}

/// One reading of a topic, such as the counters of one interface.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reading {
    pub labels: BTreeMap<String, String>,
    pub values: BTreeMap<String, Number>,
}

/// The event buffer, for a device that keeps it over a restart of routerd.
///
/// **Use it once.** Remove it from the disk before the restored streams send anything:
/// an old copy would give new events numbers that were used already.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedEvents {
    pub stream_id: Uuid,
    /// Last event that Core has.
    pub acked: u64,
    /// Last event that has a number.
    pub last_seq: u64,
    /// The newest ones, up to `last_seq`.
    pub events: Vec<Event>,
}

impl Wire for SavedEvents {
    fn validate(&self) -> Result<(), ProtocolError> {
        let count = u64::try_from(self.events.len()).unwrap_or(u64::MAX);
        let first = self.last_seq.checked_sub(count).filter(|before| {
            self.last_seq <= Sequence::MAX.get()
                && self.acked <= self.last_seq
                && (*before..)
                    .zip(&self.events)
                    .all(|(seq, e)| e.stream_id == self.stream_id && e.seq.get() == seq + 1)
        });
        if first.is_none() {
            return Err(ProtocolError::new(
                ErrorCode::SchemaInvalid,
                "the saved events are not the end of one stream",
            ));
        }
        self.events.iter().try_for_each(Wire::validate)
    }
}

struct StoredEvent {
    event: Event,
    bytes: usize,
}

struct StoredSample {
    /// Position among the samples of all topics.
    order: u64,
    sample: Sample,
    bytes: usize,
}

#[derive(Default)]
struct TopicBuffer {
    items: VecDeque<StoredSample>,
    /// Lost since the last frame of the topic.
    dropped: u64,
    last_reading: Option<Duration>,
}

/// What ends with a session.
#[derive(Default)]
struct Subscriber {
    credit: CreditBalance,
    /// Last event sent. `None` without a subscription to events.
    sent: Option<u64>,
    samples: bool,
}

/// See the [module documentation](self).
pub struct TelemetryStreams {
    boot_id: Uuid,
    unix_at_boot_ms: Option<u64>,
    stream_ids: Box<dyn FnMut() -> Uuid + Send>,
    limits: BufferLimits,

    event_stream: Uuid,
    /// Without holes. The last one has the number `last_seq`.
    events: VecDeque<StoredEvent>,
    event_bytes: usize,
    last_seq: u64,
    acked: u64,

    sample_stream: Uuid,
    sample_seq: u64,
    topics: BTreeMap<Topic, TopicBuffer>,
    sample_bytes: usize,
    samples: usize,
    order: u64,
    /// Topics and intervals of the last subscription, which also hold while Core is away.
    /// Everything is kept before the first one.
    selected: Option<BTreeMap<Topic, Duration>>,

    subscriber: Subscriber,
}

impl fmt::Debug for TelemetryStreams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TelemetryStreams")
            .field("event_stream", &self.event_stream)
            .field("last_seq", &self.last_seq)
            .field("acked", &self.acked)
            .field("buffered", &self.buffered())
            .field("credit", &self.subscriber.credit)
            .finish_non_exhaustive()
    }
}

fn sequence(n: u64) -> Sequence {
    // 2^53 events do not happen.
    Sequence::new(n).unwrap_or(Sequence::MAX)
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// Cost of a frame, `None` if it is too long to be sent.
fn cost(frame: &RouterdFrame) -> Option<usize> {
    frame.encode(FrameLimit::MAX).ok().map(|bytes| bytes.len())
}

/// An event with its size. The data of one that is too long for a frame is left out, so
/// that Core still learns that something happened.
fn measured(mut event: Event) -> StoredEvent {
    let size = |event: &Event| cost(&RouterdFrame::Event(event.clone()));
    let bytes = size(&event).unwrap_or_else(|| {
        event.data = Map::from_iter([("truncated".to_owned(), Value::Bool(true))]);
        size(&event).unwrap_or(MAX_TELEMETRY_FRAME_BYTES)
    });
    StoredEvent { event, bytes }
}

impl TelemetryStreams {
    /// `stream_ids` gives a new random ID at every call.
    pub fn new(
        boot_id: Uuid,
        limits: BufferLimits,
        mut stream_ids: Box<dyn FnMut() -> Uuid + Send>,
    ) -> Self {
        Self {
            boot_id,
            unix_at_boot_ms: None,
            limits,
            event_stream: stream_ids(),
            events: VecDeque::new(),
            event_bytes: 0,
            last_seq: 0,
            acked: 0,
            sample_stream: stream_ids(),
            sample_seq: 0,
            topics: BTreeMap::new(),
            sample_bytes: 0,
            samples: 0,
            order: 0,
            selected: None,
            subscriber: Subscriber::default(),
            stream_ids,
        }
    }

    /// Continue the event stream of an earlier process. Samples are not kept.
    pub fn restore(&mut self, saved: SavedEvents) -> Result<(), ProtocolError> {
        saved.validate()?;
        self.events = saved.events.into_iter().map(measured).collect();
        self.event_bytes = self.events.iter().map(|stored| stored.bytes).sum();
        self.event_stream = saved.stream_id;
        self.last_seq = saved.last_seq;
        self.subscriber = Subscriber::default();
        self.acked = 0;
        self.trim(saved.acked);
        self.evict_events();
        Ok(())
    }

    pub fn save(&self) -> SavedEvents {
        SavedEvents {
            stream_id: self.event_stream.clone(),
            acked: self.acked,
            last_seq: self.last_seq,
            events: self.events.iter().map(|s| s.event.clone()).collect(),
        }
    }

    /// Wall time at which the device booted. Set it while the clock is synchronized, and
    /// `None` otherwise.
    pub fn set_boot_time(&mut self, unix_ms: Option<u64>) {
        self.unix_at_boot_ms = unix_ms;
    }

    pub fn buffered(&self) -> Buffered {
        Buffered {
            events: self.events.len(),
            event_bytes: self.event_bytes,
            samples: self.samples,
            sample_bytes: self.sample_bytes,
        }
    }

    fn timestamp(&self, now: Duration) -> Timestamp {
        let boot_ms = millis(now);
        Timestamp {
            boot_id: self.boot_id.clone(),
            boot_ms,
            unix_ms: self
                .unix_at_boot_ms
                .map(|boot| boot.saturating_add(boot_ms)),
        }
    }

    // ── Events ─────────────────────────────────────────────────────────────────────

    /// Add an event. If there is no room, the oldest ones are lost and reported as a gap.
    pub fn event(&mut self, kind: EventKind, data: Map<String, Value>, now: Duration) {
        self.last_seq += 1;
        let stored = measured(Event {
            stream_id: self.event_stream.clone(),
            seq: sequence(self.last_seq),
            kind: kind.as_str().to_owned(),
            at: self.timestamp(now),
            data,
        });
        self.event_bytes += stored.bytes;
        self.events.push_back(stored);
        self.evict_events();
    }

    fn evict_events(&mut self) {
        while self.events.len() > self.limits.events || self.event_bytes > self.limits.event_bytes {
            if !self.drop_oldest_event() {
                break;
            }
        }
    }

    fn drop_oldest_event(&mut self) -> bool {
        let Some(stored) = self.events.pop_front() else {
            return false;
        };
        self.event_bytes -= stored.bytes;
        true
    }

    /// Number before the oldest event that is left.
    fn before_first(&self) -> u64 {
        self.last_seq - count(self.events.len())
    }

    /// Core has everything up to `seq`.
    fn trim(&mut self, seq: u64) {
        self.acked = self.acked.max(seq);
        while self.before_first() < self.acked && self.drop_oldest_event() {}
    }

    /// Give what Core does not have a new stream, without hiding what is lost already.
    fn start_new_stream(&mut self) {
        let lost = self.before_first().saturating_sub(self.acked);
        self.event_stream = (self.stream_ids)();
        self.last_seq = lost;
        self.acked = 0;
        for stored in &mut self.events {
            self.last_seq += 1;
            let mut event = stored.event.clone();
            event.stream_id = self.event_stream.clone();
            event.seq = sequence(self.last_seq);
            *stored = measured(event);
        }
        self.event_bytes = self.events.iter().map(|stored| stored.bytes).sum();
        self.evict_events();
    }

    /// The event after `sent`, or the gap in its place, with its cost.
    fn next_event(&self, sent: u64, now: Duration) -> Option<(Event, usize)> {
        let before = self.before_first();
        if sent >= before {
            let index = usize::try_from(sent - before).ok()?;
            let stored = self.events.get(index)?;
            return Some((stored.event.clone(), stored.bytes));
        }
        let gap = Gap {
            first_seq: sequence(sent + 1),
            last_seq: sequence(before),
            dropped: before - sent,
        };
        let data = json!({
            "first_seq": gap.first_seq,
            "last_seq": gap.last_seq,
            "dropped": gap.dropped,
        });
        let stored = measured(Event {
            stream_id: self.event_stream.clone(),
            seq: gap.last_seq,
            kind: Event::GAP.to_owned(),
            at: self.timestamp(now),
            data: data.as_object().cloned().unwrap_or_default(),
        });
        Some((stored.event, stored.bytes))
    }

    // ── Samples ────────────────────────────────────────────────────────────────────

    /// Whether Core wants a reading of the topic by now. Ask before an expensive one.
    pub fn wants(&self, topic: Topic, now: Duration) -> bool {
        if topic == Topic::Events {
            return false;
        }
        let interval = match &self.selected {
            None => Duration::ZERO,
            Some(selected) => match selected.get(&topic) {
                Some(interval) => *interval,
                None => return false,
            },
        };
        let last = self.topics.get(&topic).and_then(|t| t.last_reading);
        last.is_none_or(|last| now >= last.saturating_add(interval))
    }

    /// Add the readings that were taken together at `now`. Keeps nothing and
    /// returns `false` if they are not [wanted](Self::wants).
    pub fn sample(
        &mut self,
        topic: Topic,
        readings: impl IntoIterator<Item = Reading>,
        now: Duration,
    ) -> bool {
        if !self.wants(topic, now) {
            return false;
        }
        let at = self.timestamp(now);
        let buffer = self.topics.entry(topic).or_default();
        buffer.last_reading = Some(now);
        for reading in readings {
            let sample = Sample {
                at: at.clone(),
                labels: reading.labels,
                values: reading.values,
            };
            let bytes = serde_json::to_vec(&sample).map_or(usize::MAX, |json| json.len());
            if bytes > MAX_SAMPLE_BYTES {
                buffer.dropped += 1;
                continue;
            }
            self.order += 1;
            self.samples += 1;
            self.sample_bytes += bytes;
            buffer.items.push_back(StoredSample {
                order: self.order,
                sample,
                bytes,
            });
        }
        while self.samples > self.limits.samples || self.sample_bytes > self.limits.sample_bytes {
            if !self.drop_oldest_sample() {
                break;
            }
        }
        true
    }

    fn drop_oldest_sample(&mut self) -> bool {
        let oldest = self
            .topics
            .values_mut()
            .filter(|topic| !topic.items.is_empty())
            .min_by_key(|topic| topic.items.front().map(|stored| stored.order));
        let Some(topic) = oldest else {
            return false;
        };
        if let Some(stored) = topic.items.pop_front() {
            topic.dropped += 1;
            self.samples -= 1;
            self.sample_bytes -= stored.bytes;
        }
        true
    }

    /// As many of the newest samples of one topic as the credit allows.
    fn next_samples(&mut self) -> Option<RouterdFrame> {
        let (topic, buffer) = self
            .topics
            .iter_mut()
            .filter(|(_, topic)| !topic.items.is_empty())
            .max_by_key(|(_, topic)| topic.items.back().map(|stored| stored.order))?;
        let mut frame = Samples {
            stream_id: self.sample_stream.clone(),
            seq: sequence(self.sample_seq + 1),
            topic: topic.as_str().to_owned(),
            dropped: buffer.dropped,
            items: Vec::new(),
        };
        let credit = self.subscriber.credit.remaining();
        let budget = usize::try_from(credit)
            .unwrap_or(usize::MAX)
            .min(MAX_TELEMETRY_FRAME_BYTES);
        let mut size = cost(&RouterdFrame::Samples(frame.clone()))?;
        let mut taken = 0;
        for stored in buffer.items.iter().rev() {
            // One more for the comma.
            size += stored.bytes + 1;
            if size > budget {
                break;
            }
            taken += 1;
        }
        if taken == 0 {
            return None;
        }
        for stored in buffer.items.drain(buffer.items.len() - taken..) {
            self.samples -= 1;
            self.sample_bytes -= stored.bytes;
            frame.items.push(stored.sample);
        }
        buffer.dropped = 0;
        self.sample_seq += 1;
        let frame = RouterdFrame::Samples(frame);
        let paid = self.subscriber.credit.try_spend(cost(&frame)?);
        debug_assert!(paid, "the size was counted before");
        Some(frame)
    }

    // ── Session ────────────────────────────────────────────────────────────────────

    /// `telemetry.subscribe`. It replaces an earlier subscription.
    ///
    /// `resume` says what Core has **stored**, so those events are given up. Events that
    /// it needs and that are gone come as a gap. A position in another stream means that
    /// Core has nothing of this one beyond what it has acknowledged.
    pub fn subscribe(&mut self, params: &SubscribeParams) {
        let mut selected = BTreeMap::new();
        for wanted in params.topics.iter() {
            let interval = wanted.min_interval_ms.map_or(0, |ms| ms.get());
            selected.insert(wanted.topic, Duration::from_millis(interval));
        }
        let events = selected.remove(&Topic::Events).is_some();
        self.topics.retain(|topic, buffer| {
            let keep = selected.contains_key(topic);
            if !keep {
                self.samples -= buffer.items.len();
                self.sample_bytes -= buffer.items.iter().map(|s| s.bytes).sum::<usize>();
            }
            keep
        });
        self.subscriber.samples = !selected.is_empty();
        self.selected = Some(selected);

        let resume = params
            .resume
            .as_ref()
            .filter(|resume| resume.stream_id == self.event_stream);
        let position = match resume {
            Some(resume) if resume.after_seq > self.last_seq => {
                // This device lost events that Core has. Their numbers are used.
                self.start_new_stream();
                0
            }
            Some(resume) => {
                self.trim(resume.after_seq);
                resume.after_seq
            }
            None => self.acked,
        };
        self.subscriber.sent = events.then_some(position);
    }

    pub fn credit(&mut self, credit: &Credit) {
        self.subscriber.credit.add(credit);
    }

    /// Core has stored events. An `ack` for an earlier stream has no effect. An error
    /// means that Core broke the contract, and the caller closes the session.
    pub fn ack(&mut self, ack: &Ack) -> Result<(), ProtocolError> {
        if ack.stream_id != self.event_stream {
            return Ok(());
        }
        if ack.seq.get() > self.last_seq {
            return Err(ProtocolError::at(
                ErrorCode::SchemaInvalid,
                "/seq",
                "the device has not sent this event",
            ));
        }
        self.trim(ack.seq.get());
        if let Some(sent) = &mut self.subscriber.sent {
            *sent = (*sent).max(ack.seq.get());
        }
        Ok(())
    }

    /// The session is over. Credit and subscription end with it, the buffers stay.
    pub fn end_session(&mut self) {
        self.subscriber = Subscriber::default();
    }

    /// The next frame that Core has asked for and has credit for.
    ///
    /// An event that is too long for the credit is waited for. A sample never overtakes
    /// it, because it would use up the credit again and again.
    pub fn next_frame(&mut self, now: Duration) -> Option<RouterdFrame> {
        if let Some(sent) = self.subscriber.sent {
            if let Some((event, bytes)) = self.next_event(sent, now) {
                if !self.subscriber.credit.try_spend(bytes) {
                    return None;
                }
                self.subscriber.sent = Some(event.seq.get());
                return Some(RouterdFrame::Event(event));
            }
        }
        if !self.subscriber.samples {
            return None;
        }
        self.next_samples()
    }
}
