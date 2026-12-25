//! What the engine itself reports as events.
//!
//! The journal and `tx.get` have the outcome of every transaction. An event only tells
//! Core to look, so losing one loses no decision.

use std::time::Duration;

use routerd_protocol::common::{Sha256, Uuid};
use routerd_protocol::handshake::{AuthContext, Principal};
use routerd_protocol::results::Subscribed;
use routerd_protocol::telemetry::{DriftState, SubscribeParams};
use routerd_protocol::transaction::{Phase, TransactionState};
use routerd_protocol::{ErrorCode, ProtocolError};
use serde_json::{json, Map, Value};

use super::{refuse, RouterdEngine};
use crate::adapter::Adapter;
use crate::telemetry::{BufferLimits, EventKind, SavedEvents, TelemetryStreams};

/// Parameters of [`RouterdEngine::enable_telemetry`].
pub struct TelemetryConfig {
    /// Gives a new random ID at every call.
    pub stream_ids: Box<dyn FnMut() -> Uuid + Send>,
    /// Bounds on the number of entries. The bounds in bytes are the advertised ones.
    pub max_events: usize,
    pub max_samples: usize,
    /// The events that an earlier process kept. Without them there is a new stream.
    pub saved: Option<SavedEvents>,
}

pub(super) struct Reporting {
    streams: TelemetryStreams,
    /// Digest of the drift reported last, `None` for no drift.
    drift: Option<Sha256>,
    capabilities: Sha256,
}

fn fields(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

impl<A: Adapter> RouterdEngine<A> {
    /// Offer `telemetry.subscribe`. Call it before the first session, because it changes
    /// the capability report.
    ///
    /// Of the transactions from before, only the newest is reported. The guard may have
    /// decided it while routerd was not running.
    pub fn enable_telemetry(&mut self, config: TelemetryConfig) -> Result<(), ProtocolError> {
        let limits = BufferLimits {
            events: config.max_events,
            samples: config.max_samples,
            ..BufferLimits::advertised(&self.adapter.probe().limits)
        };
        let mut streams = TelemetryStreams::new(self.boot_id.clone(), limits, config.stream_ids);
        if let Some(saved) = config.saved {
            streams.restore(saved)?;
        }
        self.telemetry = Some(Reporting {
            streams,
            drift: None,
            capabilities: Sha256::new("0".repeat(64))?,
        });
        let digest = match self.capabilities() {
            Ok(report) => report.digest,
            Err(error) => {
                self.telemetry = None;
                return Err(error);
            }
        };
        if let Some(reporting) = &mut self.telemetry {
            reporting.capabilities = digest;
        }
        let older = self.records.len().saturating_sub(1);
        for index in 0..older {
            let shown = self.shown_state(index);
            self.records[index].reported = shown;
        }
        self.report_transactions();
        Ok(())
    }

    pub fn telemetry(&self) -> Option<&TelemetryStreams> {
        self.telemetry.as_ref().map(|reporting| &reporting.streams)
    }

    /// The streams, to add events and samples of the platform and to connect a session.
    pub fn telemetry_mut(&mut self) -> Option<&mut TelemetryStreams> {
        self.telemetry
            .as_mut()
            .map(|reporting| &mut reporting.streams)
    }

    pub(super) fn subscribe(
        &mut self,
        auth: &AuthContext,
        params: &SubscribeParams,
    ) -> Result<Subscribed, ProtocolError> {
        // There is one position in the stream, and it belongs to Core.
        if !matches!(auth.principal, Principal::Core(_)) {
            return refuse(ErrorCode::OperationUnsupported, "only Core can subscribe");
        }
        if let Some(streams) = self.telemetry_mut() {
            streams.subscribe(params);
        }
        Ok(Subscribed {})
    }

    fn shown_state(&self, index: usize) -> Option<(TransactionState, Option<Phase>)> {
        let transaction = self.records.get(index)?.transaction.as_ref()?;
        let phase = (transaction.state == TransactionState::AppliedPending)
            .then(|| self.present(transaction, Duration::ZERO).phase)
            .flatten();
        Some((transaction.state, phase))
    }

    /// Add a `tx.state` event for every transaction that changed since the last call.
    pub(super) fn report_transactions(&mut self) {
        if self.telemetry.is_none() {
            return;
        }
        let confirmed = self.ledger.confirmed();
        for index in 0..self.records.len() {
            let shown = self.shown_state(index);
            let record = &mut self.records[index];
            if record.reported == shown {
                continue;
            }
            record.reported = shown;
            let (Some(transaction), Some((state, phase)), Some(reporting)) =
                (&record.transaction, shown, &mut self.telemetry)
            else {
                continue;
            };
            let data = json!({
                "transaction_id": transaction.transaction_id,
                "generation": transaction.generation,
                "base_generation": transaction.base_generation,
                "state": state,
                "phase": phase,
                "reason": transaction.reason,
                "confirmed_generation": confirmed,
            });
            reporting
                .streams
                .event(EventKind::TransactionState, fields(data), self.now);
        }
    }

    /// Look at the platform and report drift and capabilities that are not what they
    /// were at the last call. Call it from time to time. Does nothing without telemetry.
    pub fn check_platform(&mut self, now: Duration) -> Result<(), ProtocolError> {
        self.advance(now);
        self.report_transactions();
        if self.telemetry.is_none() {
            return Ok(());
        }
        let digest = self.capabilities()?.digest;
        let drift = self.status_at(Duration::ZERO).drift;
        let Some(reporting) = &mut self.telemetry else {
            return Ok(());
        };
        if reporting.capabilities != digest {
            let data = fields(json!({ "digest": digest }));
            reporting
                .streams
                .event(EventKind::CapabilitiesChanged, data, self.now);
            reporting.capabilities = digest;
        }
        // Unknown is also what every apply looks like. The status shows it.
        if drift.state != DriftState::Unknown && reporting.drift != drift.digest {
            let resources: Vec<_> = drift.items.iter().map(|item| &item.resource).collect();
            let data = fields(json!({
                "state": drift.state,
                "digest": drift.digest,
                "resources": resources,
            }));
            reporting
                .streams
                .event(EventKind::StateDrift, data, self.now);
            reporting.drift = drift.digest;
        }
        Ok(())
    }
}
