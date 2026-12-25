//! Core's end of the event and sample streams.
//!
//! Credit is a window. The device may send as much as the window has room for, and room
//! comes back when [`poll_event`](crate::CoreSessionManager::poll_event) hands something
//! out. So the window also bounds what waits here, and a Core that is slow with telemetry
//! still reads the connection and gets its answers.

use std::collections::VecDeque;

use routerd_protocol::common::Uuid;
use routerd_protocol::telemetry::{
    Credit, CreditBytes, Event, Gap, Samples, Sequence, Topic, TopicSubscription,
    MAX_TELEMETRY_FRAME_BYTES,
};
use routerd_protocol::{ErrorCode, ProtocolError};

use crate::manager::CoreEvent;
use crate::record::{DeviceRecord, EventPosition, LostEvents};

/// Two of the longest frames. Credit is granted when half of the window is free, so
/// there is always enough for one of them once Core has caught up.
pub const MIN_WINDOW_BYTES: u32 = 2 * MAX_TELEMETRY_FRAME_BYTES as u32;

/// What Core wants to get from a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelemetryConfig {
    /// Nothing is subscribed if this is empty.
    pub topics: Vec<TopicSubscription>,
    /// Most bytes that are on their way or wait in the manager. At least
    /// [`MIN_WINDOW_BYTES`] are used.
    pub window: CreditBytes,
}

impl Default for TelemetryConfig {
    /// Events only, with a window of 1 MiB.
    fn default() -> Self {
        Self {
            topics: vec![TopicSubscription {
                topic: Topic::Events,
                min_interval_ms: None,
            }],
            window: CreditBytes::new(1 << 20).unwrap_or(CreditBytes::MAX),
        }
    }
}

/// Credit of one session.
pub(crate) struct Window {
    size: u64,
    /// The device may still send this much.
    granted: u64,
    /// Received and not handed out yet.
    held: u64,
}

impl Window {
    pub(crate) fn new(config: &TelemetryConfig) -> Self {
        Self {
            size: config.window.get().max(MIN_WINDOW_BYTES).into(),
            granted: 0,
            held: 0,
        }
    }

    pub(crate) fn received(&mut self, bytes: u64) -> Result<(), ProtocolError> {
        self.granted = self.granted.checked_sub(bytes).ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::BadFrame,
                "the device sent more telemetry than it has credit for",
            )
        })?;
        self.held += bytes;
        Ok(())
    }

    pub(crate) fn handed_out(&mut self, bytes: u64) {
        self.held = self.held.saturating_sub(bytes);
    }

    /// Credit to send now. Small amounts wait, so that not every event causes a frame.
    pub(crate) fn grant(&mut self) -> Option<Credit> {
        let free = self.size.saturating_sub(self.granted + self.held);
        if free < self.size / 2 {
            return None;
        }
        let bytes = u32::try_from(free)
            .ok()
            .and_then(|n| CreditBytes::new(n).ok())?;
        self.granted += free;
        Some(Credit { bytes })
    }
}

struct Waiting {
    /// Number of the session that paid for it.
    session: u64,
    bytes: u64,
    event: CoreEvent,
}

/// Position in a stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Position {
    pub stream_id: Uuid,
    pub seq: u64,
}

impl From<&EventPosition> for Position {
    fn from(position: &EventPosition) -> Self {
        Self {
            stream_id: position.stream_id.clone(),
            seq: position.last_seq,
        }
    }
}

/// Everything that outlives a session.
pub(crate) struct Inbox {
    waiting: VecDeque<Waiting>,
    /// The last event that arrived. Everything up to it is a duplicate.
    received: Option<Position>,
    /// The last event in the database.
    saved: Option<Position>,
    pub samples_dropped: u64,
}

impl Inbox {
    pub(crate) fn new(record: &DeviceRecord) -> Self {
        let position = record.events.as_ref().map(Position::from);
        Self {
            waiting: VecDeque::new(),
            received: position.clone(),
            saved: position,
            samples_dropped: 0,
        }
    }

    pub(crate) fn saved(&self) -> Option<&Position> {
        self.saved.as_ref()
    }

    /// Take over what the database has. Returns `false` if that is nothing new.
    pub(crate) fn save(&mut self, current: &DeviceRecord, saved: &DeviceRecord) -> bool {
        let (Some(current), Some(saved)) = (&current.events, &saved.events) else {
            return false;
        };
        let known = self
            .saved
            .as_ref()
            .filter(|known| known.stream_id == saved.stream_id)
            .map_or(0, |known| known.seq);
        // A record that was saved before the last reset is about another stream.
        if saved.stream_id != current.stream_id
            || saved.last_seq > current.last_seq
            || saved.last_seq <= known
        {
            return false;
        }
        self.saved = Some(Position::from(saved));
        true
    }

    fn push(&mut self, session: u64, bytes: u64, event: CoreEvent) {
        self.waiting.push_back(Waiting {
            session,
            bytes,
            event,
        });
    }

    /// Hand out the next one and move the record to it. Returns the credit that it frees
    /// and the session that this belongs to.
    pub(crate) fn pop(&mut self, record: &mut DeviceRecord) -> Option<(CoreEvent, u64, u64)> {
        let Waiting {
            session,
            bytes,
            event,
        } = self.waiting.pop_front()?;
        match &event {
            CoreEvent::DeviceEvent(event) => {
                record.move_to(&event.stream_id, event.seq.get());
            }
            CoreEvent::EventsLost(lost) => {
                let position = record.move_to(&lost.stream_id, lost.range.last_seq.get());
                position.lost = position.lost.saturating_add(lost.range.dropped);
                position.last_gap = Some(lost.clone());
            }
            _ => {}
        }
        Some((event, session, bytes))
    }

    pub(crate) fn samples(&mut self, session: u64, bytes: u64, samples: Samples) {
        self.samples_dropped = self.samples_dropped.saturating_add(samples.dropped);
        self.push(session, bytes, CoreEvent::Samples(Box::new(samples)));
    }

    /// Sort in an event. Returns `false` for a duplicate, which holds no credit.
    ///
    /// What is missing before it is lost, whether the device says so or not: events come
    /// in order.
    pub(crate) fn event(
        &mut self,
        session: u64,
        bytes: u64,
        event: Event,
    ) -> Result<bool, ProtocolError> {
        let seq = event.seq.get();
        let gap = event.gap()?;
        if gap.is_some_and(|gap| gap.last_seq > event.seq) {
            return Err(ProtocolError::at(
                ErrorCode::SchemaInvalid,
                "/data/last_seq",
                "a gap cannot cover later events",
            ));
        }
        let stream_id = event.stream_id.clone();
        let before = match &self.received {
            Some(last) if last.stream_id == stream_id => last.seq,
            other => {
                if let Some(last) = other {
                    let reset = CoreEvent::StreamReset {
                        old: last.stream_id.clone(),
                        new: stream_id.clone(),
                    };
                    self.push(session, 0, reset);
                }
                // An earlier Core has read what is missing before the first event here.
                gap.map_or(seq, |gap| gap.first_seq.get()) - 1
            }
        };
        if seq <= before {
            return Ok(false);
        }
        self.received = Some(Position {
            stream_id: stream_id.clone(),
            seq,
        });
        // A gap usually has the number of the last event that it replaces.
        let replaces_itself = gap.is_some_and(|gap| gap.last_seq == event.seq);
        let last_lost = if replaces_itself { seq } else { seq - 1 };
        if last_lost > before {
            let lost = LostEvents {
                stream_id,
                range: Gap {
                    first_seq: Sequence::new(before + 1)?,
                    last_seq: Sequence::new(last_lost)?,
                    dropped: last_lost - before,
                },
            };
            let bytes = if replaces_itself { bytes } else { 0 };
            self.push(session, bytes, CoreEvent::EventsLost(lost));
        }
        if !replaces_itself {
            self.push(session, bytes, CoreEvent::DeviceEvent(Box::new(event)));
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_never_grants_more_than_its_size() {
        let mut window = Window::new(&TelemetryConfig {
            topics: Vec::new(),
            window: CreditBytes::MIN,
        });
        let size = u64::from(MIN_WINDOW_BYTES);
        assert_eq!(
            window.grant().map(|c| c.bytes.get()),
            Some(MIN_WINDOW_BYTES)
        );
        assert_eq!(window.grant(), None);
        window.received(size).unwrap();
        assert!(window.received(1).is_err());
        assert_eq!(window.grant(), None, "nothing was handed out");
        window.handed_out(size / 2 - 1);
        assert_eq!(window.grant(), None);
        window.handed_out(1);
        assert_eq!(
            window.grant().map(|c| c.bytes.get()),
            Some(MIN_WINDOW_BYTES / 2)
        );
        assert_eq!(window.granted + window.held, size);
    }
}
