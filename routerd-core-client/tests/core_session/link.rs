//! A Core, a device and the connection between them.

use std::time::Duration;

use routerd_core_client::manager::{Answer, ApplyRequest, ConfirmRequest, Outcome, StageRequest};
use routerd_core_client::record::{KnownConfig, LostEvents};
use routerd_core_client::snapshot::{BlockReason, Connection, PendingTransaction, WriteAccess};
use routerd_core_client::{
    CoreEvent, CoreSessionManager, DeviceRecord, Finding, GatewaySessionSnapshot, ManagerConfig,
    Refused, TelemetryConfig,
};
use routerd_engine::engine::commit::Progress;
use routerd_engine::engine::report;
use routerd_engine::host::Target;
use routerd_engine::telemetry::SavedEvents;
use routerd_engine::{Host, Session, TelemetryStreams};
use routerd_protocol::common::{Actor, FrameLimit, RequestId, Text, Uuid};
use routerd_protocol::framing::encode_frame;
use routerd_protocol::handshake::{
    AuthContext, ClockState, Close, CloseCode, Hello, ProtocolVersion, SUPPORTED_PROTOCOLS,
};
use routerd_protocol::session::RouterdConfig;
use routerd_protocol::telemetry::{CreditBytes, Event, Samples, Topic, TopicSubscription};
use routerd_protocol::transaction::{
    ConfirmEvidence, ConfirmWindowSeconds, PlanReport, TransactionState, TransactionStatus,
};
use routerd_protocol::{CoreFrame, RequestEnvelope, RouterdFrame, RouterdSession};
use serde_json::Value;

use crate::base::source;
use crate::support::*;

/// The clock of Core has nothing to do with the one of the device.
const CORE_START: Duration = secs(5_000_000);
const STEP: Duration = ms(50);

/// The device end of a connection.
struct DeviceEnd {
    session: RouterdSession,
    auth: AuthContext,
    /// Device time at which the handshake finished.
    opened: Duration,
}

pub struct Link {
    pub world: World,
    pub core: CoreSessionManager,
    device: Option<DeviceEnd>,
    /// Whether a connection can be made.
    pub up: bool,
    /// Protocol versions of the device.
    pub protocols: Vec<routerd_protocol::handshake::ProtocolRange>,
    /// Requests of the next kind get lost together with the connection. With `true`
    /// the device handles the request first, so that only the answer is lost.
    pub lose: Option<(&'static str, bool)>,
    /// Requests that reached the device.
    pub requests: Vec<RequestEnvelope>,
    /// Every event since the last [`Link::take_events`].
    pub events: Vec<CoreEvent>,
    /// What the database of Core has.
    pub saved: DeviceRecord,
    pub time: Duration,
    /// Whether routerd has telemetry, and how many events it keeps.
    pub max_events: Option<usize>,
    /// What the next routerd finds of the events of the last one.
    pub kept: Option<SavedEvents>,
    /// Core does not get to its events.
    pub stalled: bool,
    /// Core stops before it can acknowledge what it saved.
    pub never_ack: bool,
    /// What the database of Core has about events, also after a restart of Core.
    pub stored: Vec<Event>,
    pub lost: Vec<LostEvents>,
    pub samples: Vec<Samples>,
    stream_ids: u64,
    sessions: u64,
    next_session_id: Option<Uuid>,
}

fn manager(record: DeviceRecord, instance: u64, now: Duration) -> CoreSessionManager {
    let config = ManagerConfig {
        core_id: uuid(1),
        core_instance_id: uuid(0xc000 + instance),
        protocols: SUPPORTED_PROTOCOLS.to_vec(),
        max_frame_bytes: FrameLimit::MAX,
        telemetry: TelemetryConfig {
            topics: [Topic::Events, Topic::SystemLoad]
                .map(|topic| TopicSubscription {
                    topic,
                    min_interval_ms: None,
                })
                .to_vec(),
            window: CreditBytes::MIN,
        },
        random: Box::new(|| u32::MAX),
    };
    CoreSessionManager::new(config, record, now)
}

impl Link {
    pub fn new(world: World, record: DeviceRecord) -> Self {
        Self {
            world,
            core: manager(record.clone(), 0, CORE_START),
            device: None,
            up: true,
            protocols: SUPPORTED_PROTOCOLS.to_vec(),
            lose: None,
            requests: Vec::new(),
            events: Vec::new(),
            saved: record,
            time: CORE_START,
            max_events: Some(1000),
            kept: None,
            stalled: false,
            never_ack: false,
            stored: Vec::new(),
            lost: Vec::new(),
            samples: Vec::new(),
            stream_ids: 0,
            sessions: 0,
            next_session_id: None,
        }
    }

    /// Core and a device at generation 1, connected and in sync.
    pub fn in_sync() -> Self {
        let world = World::new(Target::Linux);
        let record = record_of(&world);
        let mut link = Self::new(world, record);
        link.settle();
        assert_eq!(link.snapshot().writes, WriteAccess::Allowed);
        link.take_events();
        link.requests.clear();
        link
    }

    /// Core stops and starts again with what `record` has.
    pub fn restart_core(&mut self, record: DeviceRecord) {
        self.sessions += 1;
        self.device = None;
        self.events.clear();
        self.saved = record.clone();
        self.core = manager(record, self.sessions, self.time);
    }

    /// The connection breaks without a word.
    pub fn cut(&mut self) {
        self.device = None;
        self.core.disconnected(self.time);
        self.drain();
    }

    /// The next session gets an ID that was used before.
    pub fn reuse_session_id(&mut self, id: &Uuid) {
        self.next_session_id = Some(id.clone());
    }

    /// Bytes that the engine would never send.
    pub fn inject(&mut self, payload: &str) {
        let frame = encode_frame(payload.as_bytes(), FrameLimit::MAX).unwrap();
        self.core.receive(&frame, self.time);
        self.drain();
    }

    pub fn send_confirm_without_evidence(&mut self, id: u64) -> Refused {
        let request = ConfirmRequest {
            transaction_id: uuid(id),
            evidence: Vec::new(),
            actor: actor(),
        };
        self.core.confirm(request, self.time).unwrap_err()
    }

    pub fn is_connected(&self) -> bool {
        self.device.is_some()
    }

    pub fn streams(&mut self) -> &mut TelemetryStreams {
        let streams = self.world.engine().telemetry_mut();
        streams.expect("telemetry is enabled")
    }

    /// A new routerd gets its telemetry before anyone connects.
    fn equip(&mut self) {
        let (Some(engine), Some(max_events)) = (&mut self.world.engine, self.max_events) else {
            return;
        };
        if engine.telemetry().is_some() {
            return;
        }
        self.stream_ids += 1;
        let mut next = 0x57_0000 + self.stream_ids * 0x100;
        engine
            .enable_telemetry(report::TelemetryConfig {
                stream_ids: Box::new(move || {
                    next += 1;
                    uuid(next)
                }),
                max_events,
                max_samples: 1000,
                saved: self.kept.take(),
            })
            .unwrap();
    }

    fn connect(&mut self) {
        self.equip();
        let now = self.world.now();
        if !self.up || self.world.engine.is_none() {
            self.core.connect_failed(self.time);
            return;
        }
        let auth = core(1);
        let hello = Hello {
            device_id: uuid(0xd),
            boot_id: self.world.host.boot_id(),
            protocols: self.protocols.clone(),
            max_frame_bytes: FrameLimit::MAX,
            clock_state: ClockState::Synced,
            software: Text::new("routerd test").unwrap(),
            revision: self.world.engine().revision(),
        };
        let minimum = ProtocolVersion { major: 1, minor: 0 };
        let config = RouterdConfig {
            hello,
            minimum,
            auth: auth.clone(),
        };
        if let Some(streams) = self.world.engine().telemetry_mut() {
            streams.end_session();
        }
        self.device = Some(DeviceEnd {
            session: RouterdSession::new(config, now).unwrap(),
            auth,
            opened: now,
        });
        self.core.connected(self.time).unwrap();
    }

    /// Returns whether there was something.
    fn drain(&mut self) -> bool {
        if self.stalled {
            return false;
        }
        let mut any = false;
        while let Some(event) = self.core.poll_event() {
            any = true;
            let stores = match &event {
                CoreEvent::RecordChanged => true,
                CoreEvent::DeviceEvent(event) => {
                    self.stored.push(event.as_ref().clone());
                    true
                }
                CoreEvent::EventsLost(lost) => {
                    self.lost.push(lost.clone());
                    true
                }
                CoreEvent::Samples(samples) => {
                    self.samples.push(samples.as_ref().clone());
                    false
                }
                _ => false,
            };
            if stores {
                // Through JSON, as a database keeps it.
                let text = serde_json::to_string(self.core.record()).unwrap();
                self.saved = serde_json::from_str(&text).unwrap();
            }
            self.events.push(event);
        }
        if any && !self.never_ack {
            self.core.events_saved(&self.saved, self.time);
        }
        any
    }

    /// Move bytes until both sides are quiet.
    pub fn pump(&mut self) {
        loop {
            let to_device: Vec<u8> = std::iter::from_fn(|| self.core.poll_transmit())
                .flatten()
                .collect();
            for piece in to_device.chunks(7) {
                self.device_receives(piece);
            }
            let mut to_core = Vec::new();
            if let Some(device) = &mut self.device {
                let now = self.world.now();
                let mut streams = self.world.engine.as_mut().and_then(|e| e.telemetry_mut());
                loop {
                    to_core.extend(std::iter::from_fn(|| device.session.poll_transmit()).flatten());
                    // Only when nothing else is left to write.
                    let next = streams.as_mut().and_then(|s| s.next_frame(now));
                    let Some(frame) = next.filter(|_| device.session.negotiated().is_some()) else {
                        break;
                    };
                    device.session.send(&frame).unwrap();
                }
            }
            for piece in to_core.chunks(1000) {
                self.core.receive(piece, self.time);
            }
            if self
                .device
                .as_ref()
                .is_some_and(|device| device.session.phase().is_terminal())
            {
                self.device = None;
                self.core.disconnected(self.time);
            }
            let handled = self.drain();
            if to_device.is_empty() && to_core.is_empty() && !handled {
                return;
            }
        }
    }

    fn device_receives(&mut self, mut bytes: &[u8]) {
        let now = self.world.now();
        while let Some(device) = &mut self.device {
            let Ok(Some(frame)) = device.session.receive(&mut bytes, now) else {
                return;
            };
            match frame {
                CoreFrame::HelloAck(_) => {
                    self.sessions += 1;
                    let engine = self.world.engine.as_mut().unwrap();
                    let capabilities = engine.capabilities().unwrap();
                    let status = engine.status(now).unwrap();
                    let fresh = uuid(0x5e55_0000 + self.sessions);
                    let id = self.next_session_id.take().unwrap_or(fresh);
                    device
                        .session
                        .send_ready(id, capabilities, status, now)
                        .unwrap();
                    device.opened = now;
                }
                CoreFrame::Request(envelope) => {
                    self.requests.push(envelope.clone());
                    let lost = self.lose.filter(|(op, _)| *op == envelope.op);
                    if lost.is_none_or(|(_, handled)| handled) {
                        let session = Session {
                            auth: &device.auth,
                            opened: device.opened,
                        };
                        let request = envelope.into_request().unwrap();
                        let engine = self.world.engine.as_mut().unwrap();
                        let response = engine.handle_session(session, &request, now);
                        let sent = device.session.send(&RouterdFrame::Response(response));
                        sent.unwrap();
                    }
                    if lost.is_some() {
                        self.lose = None;
                        self.cut();
                    }
                }
                CoreFrame::Close(_) => {}
                CoreFrame::Credit(credit) => self.streams().credit(&credit),
                CoreFrame::Ack(ack) => self.streams().ack(&ack).unwrap(),
                other => panic!("{other:?}"),
            }
        }
    }

    /// Let time pass everywhere.
    pub fn step(&mut self, time: Duration) {
        self.time += time;
        self.equip();
        let (_, progress) = self.world.tick(time);
        if self.world.engine.is_none() && self.device.is_some() {
            self.cut();
        }
        if progress == Some(Progress::CloseSessions) {
            if let Some(device) = &mut self.device {
                let close = Close {
                    code: CloseCode::PostApply,
                    message: None,
                    protocols: Vec::new(),
                };
                device.session.close(close).unwrap();
            }
        }
        if let Some(device) = &mut self.device {
            device.session.handle_timeout(self.world.now());
        }
        self.core.handle_timeout(self.time);
        // Before a new connection, so that it is made later than the apply.
        let closing = progress == Some(Progress::CloseSessions);
        if !closing && self.core.wants_connection(self.time) {
            self.connect();
        }
        self.pump();
    }

    pub fn run(&mut self, time: Duration) {
        let end = self.time + time;
        while self.time < end {
            self.step(STEP.min(end - self.time));
        }
    }

    /// Enough time to connect and to read everything.
    pub fn settle(&mut self) {
        self.run(secs(3));
    }

    pub fn snapshot(&mut self) -> GatewaySessionSnapshot {
        let snapshot = self.core.snapshot(self.time);
        serde_json::to_string(&snapshot).expect("the UI gets it as JSON");
        snapshot
    }

    pub fn pending(&mut self) -> PendingTransaction {
        self.snapshot().pending.expect("a transaction is open")
    }

    pub fn take_events(&mut self) -> Vec<CoreEvent> {
        self.drain();
        std::mem::take(&mut self.events)
    }

    /// Rows of the table that matched, in order.
    pub fn rows(&self) -> Vec<u8> {
        self.events
            .iter()
            .filter_map(|event| match event {
                CoreEvent::Reconciled(finding) => Some(finding.row()),
                _ => None,
            })
            .collect()
    }

    pub fn fetched(&self) -> Vec<u64> {
        self.events
            .iter()
            .filter_map(|event| match event {
                CoreEvent::GenerationFetched { record, .. } => {
                    Some(record.summary.generation.get())
                }
                _ => None,
            })
            .collect()
    }

    pub fn outcome(&self, id: u64) -> Option<Outcome> {
        self.events.iter().find_map(|event| match event {
            CoreEvent::TransactionEnded {
                transaction_id,
                outcome,
            } if *transaction_id == uuid(id) => Some(outcome.clone()),
            _ => None,
        })
    }

    pub fn decided(&self, id: u64) -> TransactionStatus {
        match self.outcome(id) {
            Some(Outcome::Decided(transaction)) => *transaction,
            other => panic!("{other:?}"),
        }
    }

    pub fn answer(&mut self, request: RequestId) -> Answer {
        self.pump();
        self.events
            .iter()
            .find_map(|event| match event {
                CoreEvent::Answered {
                    request: id,
                    answer,
                } if *id == request => Some(answer.clone()),
                _ => None,
            })
            .expect("an answer")
    }

    /// Names of the operations that reached the device and can change something.
    pub fn changes(&self) -> Vec<&str> {
        self.requests
            .iter()
            .map(|request| request.op.as_str())
            .filter(|op| op.starts_with("tx.") && *op != "tx.get")
            .collect()
    }

    pub fn asked_for(&self, op: &str) -> usize {
        self.requests.iter().filter(|r| r.op == op).count()
    }

    pub fn plan(&mut self, doc: &Value) -> PlanReport {
        let request = self.core.plan(source(&document(doc)), self.time).unwrap();
        match self.answer(request) {
            Answer::Plan(plan) => *plan,
            other => panic!("{other:?}"),
        }
    }

    /// Plan and send a stage, and return its answer.
    pub fn try_stage(
        &mut self,
        id: u64,
        doc: &Value,
        drift: Option<routerd_protocol::common::Sha256>,
    ) -> Result<Answer, Refused> {
        let plan = self.plan(doc);
        let request = StageRequest {
            transaction_id: uuid(id),
            plan_digest: plan.plan_digest,
            drift_digest: drift,
            actor: actor(),
            comment: None,
        };
        let prepared = self.core.prepare_stage(request, self.time)?;
        self.drain();
        assert!(
            self.saved.unfinished(&uuid(id)).is_some(),
            "it is in the database before it is sent"
        );
        let request = self.core.commit_stage(prepared, self.time)?;
        Ok(self.answer(request))
    }

    pub fn stage(&mut self, id: u64, doc: &Value) -> TransactionStatus {
        match self.try_stage(id, doc, None).unwrap() {
            Answer::Stage(result) => result.transaction.unwrap(),
            other => panic!("{other:?}"),
        }
    }

    pub fn apply_request(transaction: &TransactionStatus) -> ApplyRequest {
        ApplyRequest {
            transaction_id: transaction.transaction_id.clone(),
            plan_digest: transaction.plan_digest.clone().unwrap(),
            confirm_window_seconds: ConfirmWindowSeconds::new(WINDOW).unwrap(),
            actor: actor(),
            approval: None,
        }
    }

    /// Stage, apply and connect again, up to the point where the operator can confirm.
    pub fn apply(&mut self, id: u64, doc: &Value) {
        let transaction = self.stage(id, doc);
        assert_eq!(transaction.state, TransactionState::Validated);
        self.core
            .apply(Self::apply_request(&transaction), self.time)
            .unwrap();
        self.settle();
        assert!(self.world.runs(doc));
    }

    pub fn confirm_request(&mut self, id: u64, evidence: ConfirmEvidence) -> ConfirmRequest {
        ConfirmRequest {
            transaction_id: uuid(id),
            evidence: vec![evidence],
            actor: actor(),
        }
    }

    /// The operator signs and clicks Confirm.
    pub fn send_confirm(&mut self, id: u64) -> Result<RequestId, Refused> {
        let evidence = self.world.signed();
        let request = self.confirm_request(id, evidence);
        self.core.confirm(request, self.time)
    }

    /// A whole change that ends confirmed.
    pub fn change(&mut self, id: u64, doc: &Value) {
        self.apply(id, doc);
        self.send_confirm(id).unwrap();
        self.settle();
        self.assert_in_sync();
    }

    /// Both sides have the same confirmed generation, and it is what runs.
    pub fn assert_in_sync(&mut self) {
        let snapshot = self.snapshot();
        assert_eq!(snapshot.connection, Connection::Online);
        assert_eq!(snapshot.finding, Some(Finding::InSync));
        assert_eq!(snapshot.writes, WriteAccess::Allowed);
        assert_eq!(snapshot.pending, None);
        let device = KnownConfig::from(&snapshot.device.unwrap());
        assert_eq!(snapshot.core, Some(device.clone()));
        assert_eq!(self.saved.known, Some(device));
        assert_eq!(self.saved.unfinished, []);
        self.world.assert_at_rest();
    }

    pub fn assert_blocked(&mut self, reason: BlockReason) {
        assert_eq!(self.snapshot().writes, WriteAccess::Blocked(reason));
    }

    /// Nothing that Core sent could have changed the device.
    pub fn assert_only_read(&self) {
        assert_eq!(self.changes(), Vec::<&str>::new());
    }
}

pub fn actor() -> Actor {
    Actor::new("operator@example.test").unwrap()
}

/// The record of a Core that is in sync with the device.
pub fn record_of(world: &World) -> DeviceRecord {
    let revision = world.engine.as_ref().unwrap().revision();
    DeviceRecord {
        device_id: Some(uuid(0xd)),
        known: Some(KnownConfig::from(&revision)),
        ..DeviceRecord::default()
    }
}

pub fn session_id(link: &mut Link) -> Uuid {
    link.snapshot().session_id.expect("a session")
}
