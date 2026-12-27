//! One device as Core sees it, over any number of sessions.
//!
//! The caller owns the transport, the clock, the random numbers and the database:
//!
//! * connect when [`wants_connection`](CoreSessionManager::wants_connection) says so and
//!   call [`connected`](CoreSessionManager::connected) or
//!   [`connect_failed`](CoreSessionManager::connect_failed),
//! * pass received bytes to [`receive`](CoreSessionManager::receive) and write what
//!   [`poll_transmit`](CoreSessionManager::poll_transmit) returns, also after the session
//!   ended,
//! * call [`disconnected`](CoreSessionManager::disconnected) at the end of the stream and
//!   [`handle_timeout`](CoreSessionManager::handle_timeout) at
//!   [`next_deadline`](CoreSessionManager::next_deadline), and
//! * drain [`poll_event`](CoreSessionManager::poll_event) after each of these, save the
//!   events of the device together with the record, call
//!   [`events_saved`](CoreSessionManager::events_saved), and write again.
//!
//! `now` is the time since any fixed point, read from a monotonic clock.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::time::Duration;

use routerd_protocol::capabilities::CapabilityReport;
use routerd_protocol::common::{
    Actor, FrameLimit, Generation, Label, NonEmpty, RequestId, Sha256, Text, Uuid,
};
use routerd_protocol::frame::{
    GenerationListParams, GenerationRef, NoParams, PageSize, RenewResponse, Response,
};
use routerd_protocol::handshake::{Close, CloseCode, Grant, Principal, ProtocolRange, Ready};
use routerd_protocol::results::{GenerationList, GenerationRecord, Subscribed};
use routerd_protocol::session::{CloseReason, CoreConfig, Phase as SessionPhase};
use routerd_protocol::telemetry::{
    Ack, DriftState, Event, Resume, Samples, Sequence, Status, SubscribeParams, WriteBlock,
};
use routerd_protocol::transaction::{
    Approval, ConfigApply, ConfigConfirm, ConfigPlan, ConfigRevert, ConfigStage, ConfirmEvidence,
    ConfirmWindowSeconds, DesiredSource, Phase, PlanReport, StageResult, TransactionRef,
    TransactionState, TransactionStatus,
};
use routerd_protocol::{
    CoreFrame, CoreSession, ErrorCode, Operation, ProtocolError, Request, RouterdFrame, Wire,
};

use crate::backoff::{Backoff, REFUSED_RETRY, STABLE_SESSION};
use crate::reconcile::{reconcile, Finding};
use crate::record::{DeviceRecord, KnownConfig, LostEvents, Unfinished};
use crate::snapshot::{
    recovery_step, BlockReason, ConfirmState, Connection, Disconnect, GatewaySessionSnapshot,
    PendingTransaction, Subscription, TelemetryState, WriteAccess,
};
use crate::telemetry::{Inbox, TelemetryConfig, Window};

/// A request without an answer for this long ends the session. The outcome is then read
/// in the next one.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// How often the status is read, which also finds drift.
pub const STATUS_INTERVAL: Duration = Duration::from_secs(30);
/// How often an open transaction is read.
pub const TRANSACTION_INTERVAL: Duration = Duration::from_secs(2);

/// Who this Core is and what it supports.
pub struct ManagerConfig {
    pub core_id: Uuid,
    /// Random per start of Core.
    pub core_instance_id: Uuid,
    pub protocols: Vec<ProtocolRange>,
    pub max_frame_bytes: FrameLimit,
    pub telemetry: TelemetryConfig,
    /// Uniform random numbers, used to spread reconnects.
    pub random: Box<dyn FnMut() -> u32 + Send>,
}

/// Why Core did not send a request. Nothing has changed anywhere.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("there is no reconciled session with the device")]
    Offline,
    #[error("changes are blocked: {0:?}")]
    WritesBlocked(BlockReason),
    #[error("a request that changes the device is not answered yet")]
    Busy,
    /// Also after a reconnect: a change that was planned before needs a new plan.
    #[error("there is no valid plan with this digest for the current state of the device")]
    PlanOutdated,
    #[error("the session in which the change was prepared is over")]
    SessionChanged,
    #[error("the transaction is not open, or it belongs to someone else")]
    NotOwnTransaction,
    #[error("the transaction is not validated, or is applied already")]
    NotValidated,
    #[error("the device needs a signed approval for this apply")]
    ApprovalRequired,
    #[error("the transaction cannot be confirmed: {0:?}")]
    NotConfirmable(ConfirmState),
    #[error("the device did not diverge, or it changed since the operator looked")]
    NothingToAdopt,
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
}

/// Parameters of [`CoreSessionManager::prepare_stage`]. The document is the one that was
/// planned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageRequest {
    /// New and random.
    pub transaction_id: Uuid,
    /// The plan that the operator approved.
    pub plan_digest: Sha256,
    /// The drift that the operator saw and agrees to overwrite.
    pub drift_digest: Option<Sha256>,
    pub actor: Actor,
    pub comment: Option<Label>,
}

/// A change that is in the record and not sent yet.
#[derive(Debug)]
#[must_use = "save the record, then pass this to commit_stage"]
pub struct PreparedStage {
    session_id: Uuid,
    params: ConfigStage,
}

/// Parameters of [`CoreSessionManager::apply`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyRequest {
    pub transaction_id: Uuid,
    /// The plan that the operator approved.
    pub plan_digest: Sha256,
    pub confirm_window_seconds: ConfirmWindowSeconds,
    pub actor: Actor,
    pub approval: Option<Approval>,
}

/// Parameters of [`CoreSessionManager::confirm`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmRequest {
    pub transaction_id: Uuid,
    pub evidence: Vec<ConfirmEvidence>,
    pub actor: Actor,
}

/// Parameters of [`CoreSessionManager::revert`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevertRequest {
    pub transaction_id: Uuid,
    pub actor: Actor,
    pub comment: Option<Label>,
}

/// How a transaction ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Confirmed, reverted or failed.
    Decided(Box<TransactionStatus>),
    /// The document is what the device runs already.
    NoChange,
    /// The request never took effect.
    NeverHappened,
    /// The device has no record any more. The request cannot take effect later, because
    /// the revision it was made for is gone.
    Forgotten,
}

/// Answer of the device to a request of the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Plan(Box<PlanReport>),
    Stage(Box<StageResult>),
    /// For apply, confirm and revert.
    Transaction(Box<TransactionStatus>),
    Refused(ProtocolError),
    /// The session ended first. For a change the outcome follows as
    /// [`CoreEvent::TransactionEnded`], or the transaction shows up as pending.
    Lost,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreEvent {
    /// Save [`CoreSessionManager::record`].
    RecordChanged,
    /// A generation that Core missed. Store it under the epoch.
    GenerationFetched {
        store_epoch: Uuid,
        record: Box<GenerationRecord>,
    },
    /// Another row of the reconciliation table matches, or the first one in a session.
    Reconciled(Finding),
    TransactionEnded {
        transaction_id: Uuid,
        outcome: Outcome,
    },
    Answered {
        request: RequestId,
        answer: Answer,
    },
    /// Store it under the device, `stream_id` and `seq`. It comes again if Core stops
    /// before the record is saved.
    DeviceEvent(Box<Event>),
    /// Store it, and show it as missing.
    EventsLost(LostEvents),
    /// The device lost its buffer, for example at a reboot. What Core had not received of
    /// the old stream is gone.
    StreamReset {
        old: Uuid,
        new: Uuid,
    },
    /// Best effort. It is not sent again.
    Samples(Box<Samples>),
}

enum Call {
    Capabilities,
    Status,
    Transaction(Uuid),
    Generations { before: Option<Generation> },
    Generation(Generation),
    Plan(DesiredSource),
    Stage(Uuid),
    Apply(Uuid),
    Confirm(Uuid),
    Revert(Uuid),
    Subscribe,
}

impl Call {
    /// Whether an operator waits for the answer.
    fn is_requested(&self) -> bool {
        matches!(
            self,
            Self::Plan(_) | Self::Stage(_) | Self::Apply(_) | Self::Confirm(_) | Self::Revert(_)
        )
    }

    fn transaction(&self) -> Option<&Uuid> {
        match self {
            Self::Transaction(id)
            | Self::Stage(id)
            | Self::Apply(id)
            | Self::Confirm(id)
            | Self::Revert(id) => Some(id),
            _ => None,
        }
    }
}

struct Sent {
    call: Call,
    at: Duration,
}

/// Reads the generations between Core's record and the device.
struct Fetch {
    target: KnownConfig,
    /// Generations up to this one are known.
    floor: Generation,
    /// An operator decided to take over the history of the device.
    adopted: bool,
    before: Option<Generation>,
    /// Oldest first.
    wanted: VecDeque<Generation>,
    has_target: bool,
}

/// What belongs to one session and ends with it.
struct Active {
    session_id: Uuid,
    grants: Vec<Grant>,
    since: Duration,
    calls: BTreeMap<RequestId, Sent>,
    has_capabilities: bool,
    /// The status is newer than every decision that Core knows.
    has_status: bool,
    plan: Option<(PlanReport, DesiredSource)>,
    prepared: Option<Uuid>,
    fetch: Option<Fetch>,
    next_status: Duration,
    next_poll: Duration,
    subscription: Subscription,
    window: Window,
}

impl Active {
    fn is_reconciled(&self) -> bool {
        self.has_capabilities && self.has_status
    }

    fn any_call(&self, matches: impl Fn(&Call) -> bool) -> bool {
        self.calls.values().any(|sent| matches(&sent.call))
    }
}

/// The last known state. It outlives a session.
#[derive(Default)]
struct View {
    capabilities: Option<CapabilityReport>,
    /// `open_transaction` is updated by every answer about the transaction.
    status: Option<Status>,
    status_at: Duration,
    /// When `open_transaction` was asked for. Its remaining time counts from here, so
    /// the countdown is never longer than the one of the device.
    open_at: Duration,
    finding: Option<Finding>,
}

impl View {
    fn open(&self) -> Option<&TransactionStatus> {
        self.status.as_ref()?.open_transaction.as_ref()
    }
}

struct Offline {
    reason: Disconnect,
    retry_at: Duration,
}

/// See the [module documentation](self).
pub struct CoreSessionManager {
    config: ManagerConfig,
    record: DeviceRecord,
    backoff: Backoff,
    /// `None` while a session lasts.
    offline: Option<Offline>,
    /// Stays after its end, until its last bytes are written.
    session: Option<CoreSession>,
    active: Option<Active>,
    view: View,
    events: VecDeque<CoreEvent>,
    inbox: Inbox,
    /// Number of sessions that were active so far.
    sessions: u64,
    last_request: u64,
    now: Duration,
}

impl fmt::Debug for CoreSessionManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreSessionManager")
            .field("record", &self.record)
            .field("session", &self.session)
            .field("finding", &self.view.finding)
            .finish_non_exhaustive()
    }
}

fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

fn close(code: CloseCode, message: &str) -> Close {
    Close {
        code,
        message: Text::new(message).ok(),
        protocols: Vec::new(),
    }
}

/// The outer error is a broken contract, the inner one an answer of the device.
fn decode<T: Wire>(response: Response) -> Result<Result<T, ProtocolError>, ProtocolError> {
    match response.error {
        Some(error) => Ok(Err(error)),
        None => response.into_result().map(Ok),
    }
}

fn broken<T>(message: &str) -> Result<T, ProtocolError> {
    Err(ProtocolError::new(ErrorCode::SchemaInvalid, message))
}

impl CoreSessionManager {
    /// Continue with what the database has about the device.
    pub fn new(config: ManagerConfig, record: DeviceRecord, now: Duration) -> Self {
        Self {
            inbox: Inbox::new(&record),
            sessions: 0,
            config,
            record,
            backoff: Backoff::default(),
            offline: Some(Offline {
                reason: Disconnect::NotConnectedYet,
                retry_at: now,
            }),
            session: None,
            active: None,
            view: View::default(),
            events: VecDeque::new(),
            last_request: 0,
            now,
        }
    }

    /// What has to be in the database.
    pub fn record(&self) -> &DeviceRecord {
        &self.record
    }

    /// What happened next. Events and samples of the device come after everything else,
    /// and taking one makes room for more.
    pub fn poll_event(&mut self) -> Option<CoreEvent> {
        if let Some(event) = self.events.pop_front() {
            return Some(event);
        }
        let (event, session, bytes) = self.inbox.pop(&mut self.record)?;
        if let Some(active) = self.active.as_mut().filter(|_| session == self.sessions) {
            active.window.handed_out(bytes);
            self.grant_credit();
        }
        Some(event)
    }

    /// `saved` is in the database, with every event that was polled before it was copied
    /// from [`record`](Self::record). The device can forget them now.
    ///
    /// Without a session the next one tells the device.
    pub fn events_saved(&mut self, saved: &DeviceRecord, now: Duration) {
        self.tick(now);
        if !self.inbox.save(&self.record, saved) {
            return;
        }
        let (Some(session), Some(_), Some(position)) =
            (&mut self.session, &self.active, self.inbox.saved())
        else {
            return;
        };
        if let Ok(seq) = Sequence::new(position.seq) {
            let ack = Ack {
                stream_id: position.stream_id.clone(),
                seq,
            };
            // If the session is over, the next one resumes from here.
            let _ = session.send(&CoreFrame::Ack(ack));
        }
    }

    // ── Transport ──────────────────────────────────────────────────────────────────

    /// Whether it is time to connect. If the device connects to Core, only
    /// [`connected`](Self::connected) matters.
    pub fn wants_connection(&self, now: Duration) -> bool {
        self.offline
            .as_ref()
            .is_some_and(|offline| now >= offline.retry_at)
    }

    /// The transport has authenticated a new connection. It replaces an older one.
    pub fn connected(&mut self, now: Duration) -> Result<(), ProtocolError> {
        self.tick(now);
        let session = CoreSession::new(
            CoreConfig {
                core_id: self.config.core_id.clone(),
                core_instance_id: self.config.core_instance_id.clone(),
                protocols: self.config.protocols.clone(),
                max_frame_bytes: self.config.max_frame_bytes,
                expected_device: self.record.device_id.clone(),
            },
            self.now,
        )?;
        self.end(Disconnect::ClosedByCore {
            code: CloseCode::Superseded,
        });
        self.session = Some(session);
        self.offline = None;
        Ok(())
    }

    /// An attempt to connect did not work.
    pub fn connect_failed(&mut self, now: Duration) {
        self.tick(now);
        if self.offline.is_some() {
            self.set_offline(Disconnect::Unreachable);
        }
    }

    /// The device will send nothing more.
    pub fn disconnected(&mut self, now: Duration) {
        self.tick(now);
        if let Some(session) = &mut self.session {
            session.end_of_stream();
        }
        self.notice_end();
    }

    /// Connect again at once, for a new session or because an operator asks for it.
    pub fn reconnect(&mut self, now: Duration) {
        self.tick(now);
        self.close_session(CloseCode::Shutdown, "Core connects again");
        self.end(Disconnect::ClosedByCore {
            code: CloseCode::Shutdown,
        });
        if let Some(offline) = &mut self.offline {
            offline.retry_at = self.now;
        }
    }

    /// Handle received bytes, in pieces of any size.
    pub fn receive(&mut self, mut bytes: &[u8], now: Duration) {
        self.tick(now);
        while let Some(session) = &mut self.session {
            match session.receive(&mut bytes, self.now) {
                Ok(Some(frame)) => {
                    let bytes = u64::try_from(session.received_bytes()).unwrap_or(u64::MAX);
                    if let Err(error) = self.on_frame(frame, bytes) {
                        self.close_session(CloseCode::BadFrame, &error.message);
                        self.end(Disconnect::Failed { error: error.code });
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }
        self.notice_end();
    }

    /// The next bytes to write.
    pub fn poll_transmit(&mut self) -> Option<Vec<u8>> {
        self.session.as_mut()?.poll_transmit()
    }

    /// When to call [`handle_timeout`](Self::handle_timeout), or when to connect.
    pub fn next_deadline(&self) -> Option<Duration> {
        if let Some(offline) = &self.offline {
            return Some(offline.retry_at);
        }
        let session = self.session.as_ref().and_then(CoreSession::next_deadline);
        let active = self.active.as_ref().map(|active| {
            let answer = active.calls.values().map(|sent| sent.at + REQUEST_TIMEOUT);
            let poll = self.view.open().map(|_| active.next_poll);
            answer
                .chain(poll)
                .fold(active.next_status, |first, next| first.min(next))
        });
        session.into_iter().chain(active).min()
    }

    /// Do what is due at `now`. An early call does nothing.
    pub fn handle_timeout(&mut self, now: Duration) {
        self.tick(now);
        if let Some(session) = &mut self.session {
            session.handle_timeout(self.now);
        }
        self.notice_end();
        let Some(active) = &mut self.active else {
            return;
        };
        let overdue = |sent: &Sent| self.now >= sent.at + REQUEST_TIMEOUT;
        if active.calls.values().any(overdue) {
            // Whether the request took effect is found out in the next session.
            self.close_session(CloseCode::Timeout, "a request was not answered in time");
            self.end(Disconnect::Failed {
                error: ErrorCode::Timeout,
            });
            return;
        }
        if self.now >= active.next_status {
            active.next_status = self.now + STATUS_INTERVAL;
            if !active.has_capabilities {
                self.read_capabilities();
            }
            self.read_status();
        }
        if let (Some(active), Some(open)) = (&mut self.active, self.view.open()) {
            if self.now >= active.next_poll {
                active.next_poll = self.now + TRANSACTION_INTERVAL;
                let id = open.transaction_id.clone();
                self.read_transaction(id);
            }
        }
    }

    fn tick(&mut self, now: Duration) {
        self.now = self.now.max(now);
    }

    fn close_session(&mut self, code: CloseCode, message: &str) {
        if let Some(session) = &mut self.session {
            // A close is far below every frame limit.
            let _ = session.close(close(code, message));
        }
    }

    fn notice_end(&mut self) {
        let Some(session) = &self.session else {
            return;
        };
        let reason = match session.phase() {
            SessionPhase::Closed(CloseReason::Peer(close)) => {
                Disconnect::ClosedByDevice { code: close.code }
            }
            SessionPhase::Closed(CloseReason::Local(close)) => {
                Disconnect::ClosedByCore { code: close.code }
            }
            SessionPhase::Closed(CloseReason::Disconnected) => Disconnect::Lost,
            SessionPhase::Failed(error) => Disconnect::Failed {
                error: error.code.clone(),
            },
            _ => return,
        };
        self.end(reason);
    }

    /// Forget everything that belongs to the session. Does nothing without one.
    fn end(&mut self, reason: Disconnect) {
        if self.offline.is_some() {
            return;
        }
        if let Some(active) = self.active.take() {
            if self.now.saturating_sub(active.since) >= STABLE_SESSION {
                self.backoff.reset();
            }
            for (request, sent) in active.calls {
                if sent.call.is_requested() {
                    self.events.push_back(CoreEvent::Answered {
                        request,
                        answer: Answer::Lost,
                    });
                }
            }
        }
        let open = self.view.status.as_mut();
        if let Some(open) = open.and_then(|status| status.open_transaction.as_mut()) {
            // Only the next session can prove anything.
            open.confirm_challenge = None;
            open.apply_challenge = None;
        }
        self.set_offline(reason);
    }

    fn set_offline(&mut self, reason: Disconnect) {
        let post_apply = Disconnect::ClosedByDevice {
            code: CloseCode::PostApply,
        };
        let wait = if reason == post_apply {
            Duration::ZERO
        } else if reason.is_refusal() {
            REFUSED_RETRY
        } else {
            self.backoff.next((self.config.random)())
        };
        self.offline = Some(Offline {
            reason,
            retry_at: self.now + wait,
        });
    }

    // ── Requests ───────────────────────────────────────────────────────────────────

    fn send(&mut self, operation: Operation, call: Call) -> Result<RequestId, Refused> {
        let (Some(session), Some(active)) = (&mut self.session, &mut self.active) else {
            return Err(Refused::Offline);
        };
        let id = RequestId::new(self.last_request + 1)?;
        let request = Request { id, operation }.to_envelope()?;
        session.send(&CoreFrame::Request(request))?;
        self.last_request += 1;
        active.calls.insert(id, Sent { call, at: self.now });
        Ok(id)
    }

    /// Send a read of Core itself. These frames are small, so this fails only without a
    /// session, and then there is nothing to read.
    fn read(&mut self, operation: Operation, call: Call) {
        let _ = self.send(operation, call);
    }

    fn read_capabilities(&mut self) {
        let busy = |active: &Active| active.any_call(|call| matches!(call, Call::Capabilities));
        if !self.active.as_ref().is_some_and(busy) {
            self.read(Operation::CapabilitiesGet(NoParams {}), Call::Capabilities);
        }
    }

    /// The device answers in order. So a read that is on its way was sent after
    /// everything that Core knows, and one is enough.
    fn read_status(&mut self) {
        let busy = |active: &Active| active.any_call(|call| matches!(call, Call::Status));
        if !self.active.as_ref().is_some_and(busy) {
            self.read(Operation::StatusGet(NoParams {}), Call::Status);
        }
    }

    fn read_transaction(&mut self, transaction_id: Uuid) {
        let busy = |active: &Active| active.any_call(|c| c.transaction() == Some(&transaction_id));
        if !self.active.as_ref().is_some_and(busy) {
            self.read(
                Operation::TxGet(TransactionRef {
                    transaction_id: transaction_id.clone(),
                }),
                Call::Transaction(transaction_id),
            );
        }
    }

    /// Start the streams, once per session and only if the device has them.
    fn subscribe(&mut self) {
        let listed = |c: &CapabilityReport| c.supports_operation("telemetry.subscribe");
        let offered = self.view.capabilities.as_ref().is_some_and(listed);
        let idle = self.active.as_ref().is_some_and(|active| {
            active.subscription == Subscription::Off && active.grants.contains(&Grant::Observe)
        });
        let Ok(topics) = NonEmpty::new(self.config.telemetry.topics.clone()) else {
            return;
        };
        if !offered || !idle {
            return;
        }
        let resume = self.inbox.saved().map(|position| Resume {
            stream_id: position.stream_id.clone(),
            after_seq: position.seq,
        });
        let params = SubscribeParams { topics, resume };
        let sent = self.send(Operation::TelemetrySubscribe(params), Call::Subscribe);
        if let (Ok(_), Some(active)) = (sent, &mut self.active) {
            active.subscription = Subscription::Requested;
        }
    }

    fn grant_credit(&mut self) {
        let (Some(session), Some(active)) = (&mut self.session, &mut self.active) else {
            return;
        };
        if active.subscription != Subscription::Active {
            return;
        }
        if let Some(credit) = active.window.grant() {
            // It fails only when the session is over, and the credit with it.
            let _ = session.send(&CoreFrame::Credit(credit));
        }
    }

    /// Allow no change until the device has reported its status again.
    fn resync(&mut self) {
        if let Some(active) = &mut self.active {
            active.has_status = false;
        }
        self.read_status();
    }

    fn reconciled(&self) -> Result<(&Active, &Status), Refused> {
        match (&self.active, &self.view.status) {
            (Some(active), Some(status)) if active.is_reconciled() => Ok((active, status)),
            _ => Err(Refused::Offline),
        }
    }

    fn check_idle(&self) -> Result<(), Refused> {
        let changes = |call: &Call| call.is_requested() && !matches!(call, Call::Plan(_));
        match &self.active {
            Some(active) if active.any_call(changes) => Err(Refused::Busy),
            _ => Ok(()),
        }
    }

    /// `config.plan` for the current revision. It changes nothing and is possible while
    /// changes are blocked, for example because of a drift. The device refuses it while a change
    /// is applied and not decided, or if it does not know what it runs. The newest valid plan of a session can be staged.
    pub fn plan(&mut self, desired: DesiredSource, now: Duration) -> Result<RequestId, Refused> {
        self.tick(now);
        let (_, status) = self.reconciled()?;
        let params = ConfigPlan {
            expected: status.revision.clone(),
            desired: desired.clone(),
        };
        params.validate()?;
        self.send(Operation::ConfigPlan(params), Call::Plan(desired))
    }

    /// Put a change into the record. **Save the record**, then pass the result to
    /// [`commit_stage`](Self::commit_stage).
    ///
    /// If Core stops in between, the next session finds out that nothing happened.
    pub fn prepare_stage(
        &mut self,
        request: StageRequest,
        now: Duration,
    ) -> Result<PreparedStage, Refused> {
        self.tick(now);
        let (active, status) = self.reconciled()?;
        match self.writes() {
            WriteAccess::Allowed | WriteAccess::ApprovalRequired => {}
            WriteAccess::Blocked(BlockReason::Drift)
                if request.drift_digest.is_some()
                    && request.drift_digest == status.drift.digest => {}
            WriteAccess::Blocked(reason) => return Err(Refused::WritesBlocked(reason)),
        }
        self.check_idle()?;
        let capabilities = self.view.capabilities.as_ref().map(|c| &c.digest);
        let Some((_, desired)) = active.plan.as_ref().filter(|(plan, _)| {
            plan.valid
                && plan.plan_digest == request.plan_digest
                && plan.base == status.revision
                && Some(&plan.capability_digest) == capabilities
        }) else {
            return Err(Refused::PlanOutdated);
        };
        let prepared = PreparedStage {
            session_id: active.session_id.clone(),
            params: ConfigStage {
                transaction_id: request.transaction_id,
                expected: status.revision.clone(),
                desired: desired.clone(),
                drift_digest: request.drift_digest,
                actor: request.actor,
                comment: request.comment,
            },
        };
        self.record.unfinished.push(Unfinished {
            transaction_id: prepared.params.transaction_id.clone(),
            expected: prepared.params.expected.clone(),
            apply_session: None,
        });
        if let Some(active) = &mut self.active {
            active.prepared = Some(prepared.params.transaction_id.clone());
        }
        self.events.push_back(CoreEvent::RecordChanged);
        Ok(prepared)
    }

    /// Send `tx.stage` for a change that is in the database.
    pub fn commit_stage(
        &mut self,
        prepared: PreparedStage,
        now: Duration,
    ) -> Result<RequestId, Refused> {
        self.tick(now);
        let id = prepared.params.transaction_id.clone();
        match &mut self.active {
            Some(active)
                if active.session_id == prepared.session_id
                    && active.prepared.as_ref() == Some(&id) =>
            {
                active.prepared = None;
            }
            _ => return Err(Refused::SessionChanged),
        }
        let sent = self.send(Operation::TxStage(prepared.params), Call::Stage(id.clone()));
        if sent.is_err() {
            self.finish(&id, Outcome::NeverHappened);
        }
        sent
    }

    /// Give up a change that was not sent, for example because the database failed.
    pub fn discard_stage(&mut self, prepared: PreparedStage) {
        let id = prepared.params.transaction_id;
        if let Some(active) = &mut self.active {
            if active.prepared.as_ref() == Some(&id) {
                active.prepared = None;
                self.finish(&id, Outcome::NeverHappened);
            }
        }
    }

    fn own_open(&self, transaction_id: &Uuid) -> Result<&TransactionStatus, Refused> {
        if self.active.is_none() {
            return Err(Refused::Offline);
        }
        self.view
            .open()
            .filter(|open| open.transaction_id == *transaction_id)
            .filter(|_| self.record.unfinished(transaction_id).is_some())
            .ok_or(Refused::NotOwnTransaction)
    }

    /// Send `tx.apply` for a validated transaction. The device closes the session when
    /// the change is made.
    pub fn apply(&mut self, request: ApplyRequest, now: Duration) -> Result<RequestId, Refused> {
        self.tick(now);
        let (active, status) = self.reconciled()?;
        let session_id = active.session_id.clone();
        let open = self.own_open(&request.transaction_id)?;
        self.check_idle()?;
        if open.state != TransactionState::Validated {
            return Err(Refused::NotValidated);
        }
        if open.plan_digest.as_ref() != Some(&request.plan_digest) {
            return Err(Refused::PlanOutdated);
        }
        match status.write_block {
            None => {}
            Some(WriteBlock::UnconfirmedBudget) if request.approval.is_some() => {}
            Some(WriteBlock::UnconfirmedBudget) => return Err(Refused::ApprovalRequired),
            Some(block) => return Err(Refused::WritesBlocked(BlockReason::Device(block))),
        }
        let id = request.transaction_id;
        let params = ConfigApply {
            transaction_id: id.clone(),
            generation: open.generation,
            plan_digest: request.plan_digest,
            confirm_window_seconds: request.confirm_window_seconds,
            actor: request.actor,
            approval: request.approval,
        };
        params.validate()?;
        let sent = self.send(Operation::TxApply(params), Call::Apply(id.clone()))?;
        for own in &mut self.record.unfinished {
            if own.transaction_id == id {
                own.apply_session = Some(session_id.clone());
            }
        }
        self.events.push_back(CoreEvent::RecordChanged);
        Ok(sent)
    }

    /// Send `tx.confirm`, because an operator confirmed.
    ///
    /// Refused unless the change is applied and this session is newer than the apply.
    pub fn confirm(
        &mut self,
        request: ConfirmRequest,
        now: Duration,
    ) -> Result<RequestId, Refused> {
        self.tick(now);
        let mut open = self.own_open(&request.transaction_id)?.clone();
        self.check_idle()?;
        let state = self.confirm_state(&open);
        let challenge = match open.confirm_challenge.clone() {
            Some(challenge) if state == ConfirmState::Ready => challenge,
            _ => return Err(Refused::NotConfirmable(state)),
        };
        open.remaining_ms = self.remaining(&open);
        let id = request.transaction_id;
        let params = ConfigConfirm {
            transaction_id: id.clone(),
            generation: open.generation,
            confirm_challenge: challenge.clone(),
            evidence: request.evidence,
            actor: request.actor,
        };
        let principal = Principal::Core(self.config.core_id.clone());
        params.check_preconditions(&open, &challenge, &principal)?;
        self.send(Operation::TxConfirm(params), Call::Confirm(id))
    }

    /// Send `tx.revert`, because an operator wants to go back. It needs no approval and
    /// does not wait for another request.
    pub fn revert(&mut self, request: RevertRequest, now: Duration) -> Result<RequestId, Refused> {
        self.tick(now);
        let generation = self.own_open(&request.transaction_id)?.generation;
        let id = request.transaction_id;
        let params = ConfigRevert {
            transaction_id: id.clone(),
            generation,
            comment: request.comment,
            actor: request.actor,
        };
        self.send(Operation::TxRevert(params), Call::Revert(id))
    }

    /// Take over the history of a device that was replaced or that diverged, because an
    /// operator decided so. `seen` is what the operator was shown.
    ///
    /// This only reads from the device. To keep Core's version instead, adopt first and
    /// then plan, stage and confirm that version like every other change.
    pub fn adopt_device(&mut self, seen: &KnownConfig, now: Duration) -> Result<(), Refused> {
        self.tick(now);
        let (_, status) = self.reconciled()?;
        let target = KnownConfig::from(&status.revision);
        let decidable = matches!(
            self.view.finding.as_ref().map(Finding::deciding),
            Some(Finding::StoreReplaced { .. } | Finding::Diverged { .. })
        );
        if !decidable || target != *seen {
            return Err(Refused::NothingToAdopt);
        }
        self.start_fetch(target, Generation::MIN, true);
        Ok(())
    }

    // ── Answers ────────────────────────────────────────────────────────────────────

    /// An error means that the device broke the contract.
    /// `bytes` is its length.
    fn on_frame(&mut self, frame: RouterdFrame, bytes: u64) -> Result<(), ProtocolError> {
        match frame {
            RouterdFrame::Ready(ready) => self.on_ready(*ready),
            RouterdFrame::Response(response) => return self.on_response(response),
            RouterdFrame::Request(request) => {
                let answer = RenewResponse {
                    id: request.id,
                    result: None,
                    error: Some(ProtocolError::new(
                        ErrorCode::OperationUnsupported,
                        "this Core does not renew identities yet",
                    )),
                };
                if let Some(session) = &mut self.session {
                    session.send(&CoreFrame::Response(answer))?;
                }
            }
            RouterdFrame::Event(event) => self.on_event(event, bytes)?,
            RouterdFrame::Samples(samples) => {
                if let Some(active) = &mut self.active {
                    active.window.received(bytes)?;
                    self.inbox.samples(self.sessions, bytes, samples);
                }
            }
            // The session has handled the rest.
            RouterdFrame::Hello(_)
            | RouterdFrame::Ping(_)
            | RouterdFrame::Pong(_)
            | RouterdFrame::Close(_) => {}
        }
        Ok(())
    }

    /// Keep an event for the caller. For Core itself it only tells that something is
    /// worth reading.
    fn on_event(&mut self, event: Event, bytes: u64) -> Result<(), ProtocolError> {
        let Some(active) = &mut self.active else {
            return Ok(());
        };
        active.window.received(bytes)?;
        let (status, capabilities) = match event.kind.as_str() {
            "state.drift" | "tx.state" => (true, false),
            // One of the lost events may have been any of them.
            "capabilities.changed" | Event::GAP => (true, true),
            _ => (false, false),
        };
        if !self.inbox.event(self.sessions, bytes, event)? {
            active.window.handed_out(bytes);
            self.grant_credit();
            return Ok(());
        }
        if capabilities {
            self.read_capabilities();
        }
        if status {
            self.read_status();
        }
        Ok(())
    }

    fn on_ready(&mut self, ready: Ready) {
        let device = self
            .session
            .as_ref()
            .and_then(CoreSession::negotiated)
            .map(|session| session.agreement.device_id.clone());
        if self.record.device_id != device {
            // Only at the first contact. Later the session checks it.
            self.record.device_id = device;
            self.events.push_back(CoreEvent::RecordChanged);
        }
        self.sessions += 1;
        self.active = Some(Active {
            session_id: ready.session_id,
            grants: ready.grants,
            since: self.now,
            calls: BTreeMap::new(),
            has_capabilities: false,
            has_status: false,
            plan: None,
            prepared: None,
            fetch: None,
            next_status: self.now + STATUS_INTERVAL,
            next_poll: self.now + TRANSACTION_INTERVAL,
            subscription: Subscription::Off,
            window: Window::new(&self.config.telemetry),
        });
        self.view = View {
            capabilities: Some(ready.capabilities),
            status: Some(ready.status),
            status_at: self.now,
            open_at: self.now,
            finding: None,
        };
        // `ready` was made before the session existed, so it shows no challenge.
        self.read_capabilities();
        self.read_status();
    }

    fn on_response(&mut self, response: Response) -> Result<(), ProtocolError> {
        let id = response.id;
        let sent = self.active.as_mut().and_then(|a| a.calls.remove(&id));
        let Some(Sent { call, at }) = sent else {
            return broken("the response answers no open request");
        };
        let answer = match call {
            Call::Capabilities => {
                if let Ok(capabilities) = decode::<CapabilityReport>(response)? {
                    self.view.capabilities = Some(capabilities);
                    if let Some(active) = &mut self.active {
                        active.has_capabilities = true;
                    }
                    self.subscribe();
                    self.evaluate();
                }
                return Ok(());
            }
            Call::Status => {
                if let Ok(status) = decode::<Status>(response)? {
                    // A transaction that was open and is not any more has an outcome,
                    // also if it belongs to someone else.
                    let is_open = status.open_transaction.as_ref().map(|t| &t.transaction_id);
                    let same_store =
                        self.view.status.as_ref().is_some_and(|old| {
                            old.revision.store_epoch == status.revision.store_epoch
                        });
                    let ended = self
                        .view
                        .open()
                        .map(|open| &open.transaction_id)
                        .filter(|id| same_store && is_open != Some(*id))
                        .cloned();
                    self.view.status = Some(status);
                    self.view.status_at = at;
                    self.view.open_at = at;
                    if let Some(active) = &mut self.active {
                        active.has_status = true;
                    }
                    self.evaluate();
                    if let Some(id) = ended {
                        self.read_transaction(id);
                    }
                }
                return Ok(());
            }
            Call::Subscribe => {
                let subscription = match decode::<Subscribed>(response)? {
                    Ok(_) => Subscription::Active,
                    Err(error) => Subscription::Refused { error: error.code },
                };
                if let Some(active) = &mut self.active {
                    active.subscription = subscription;
                }
                self.grant_credit();
                return Ok(());
            }
            Call::Generations { before } => {
                match decode::<GenerationList>(response)? {
                    Ok(list) => self.on_generations(before, list)?,
                    Err(_) => self.stop_fetch(),
                }
                return Ok(());
            }
            Call::Generation(generation) => {
                self.on_generation(generation, decode(response)?)?;
                return Ok(());
            }
            Call::Transaction(id) => {
                match decode::<TransactionStatus>(response)? {
                    Ok(transaction) => self.on_transaction(&id, transaction, at)?,
                    Err(error) if error.code == ErrorCode::TransactionUnknown => {
                        self.on_unknown(&id);
                    }
                    // It is read again with the next status.
                    Err(_) => {}
                }
                return Ok(());
            }
            Call::Plan(desired) => match decode::<PlanReport>(response)? {
                Ok(plan) => {
                    if let Some(active) = &mut self.active {
                        active.plan = Some((plan.clone(), desired));
                    }
                    Answer::Plan(Box::new(plan))
                }
                Err(error) => self.on_refusal(error),
            },
            Call::Stage(id) => match decode::<StageResult>(response)? {
                Ok(result) => {
                    match &result.transaction {
                        Some(transaction) => self.on_transaction(&id, transaction.clone(), at)?,
                        None => {
                            self.finish(&id, Outcome::NoChange);
                            self.evaluate();
                        }
                    }
                    Answer::Stage(Box::new(result))
                }
                Err(error) => self.on_refusal(error),
            },
            Call::Apply(id) | Call::Confirm(id) | Call::Revert(id) => {
                match decode::<TransactionStatus>(response)? {
                    Ok(transaction) => {
                        self.on_transaction(&id, transaction.clone(), at)?;
                        Answer::Transaction(Box::new(transaction))
                    }
                    Err(error) => self.on_refusal(error),
                }
            }
        };
        self.events.push_back(CoreEvent::Answered {
            request: id,
            answer,
        });
        Ok(())
    }

    /// The device saw something that Core did not. Look again before anything else.
    fn on_refusal(&mut self, error: ProtocolError) -> Answer {
        if matches!(
            error.code,
            ErrorCode::CapabilityChanged
                | ErrorCode::CapabilityMissing
                | ErrorCode::SchemaUnsupported
                | ErrorCode::OperationUnsupported
        ) {
            self.read_capabilities();
        }
        self.resync();
        Answer::Refused(error)
    }

    fn on_transaction(
        &mut self,
        id: &Uuid,
        transaction: TransactionStatus,
        at: Duration,
    ) -> Result<(), ProtocolError> {
        if transaction.transaction_id != *id {
            return broken("the response is about another transaction");
        }
        transaction.validate()?;
        if transaction.state.is_decided() {
            self.close_open(id);
            self.finish(id, Outcome::Decided(Box::new(transaction)));
            // The last-known-good generation may be another one now.
            self.resync();
        } else if let Some(status) = &mut self.view.status {
            status.open_transaction = Some(transaction);
            self.view.open_at = at;
            self.evaluate();
        }
        Ok(())
    }

    /// The device does not know a transaction.
    fn on_unknown(&mut self, id: &Uuid) {
        self.close_open(id);
        let unchanged = match (self.record.unfinished(id), &self.view.status) {
            (Some(own), Some(status)) => own.expected == status.revision,
            _ => false,
        };
        let outcome = if unchanged {
            Outcome::NeverHappened
        } else {
            Outcome::Forgotten
        };
        self.finish(id, outcome);
        self.resync();
    }

    fn close_open(&mut self, id: &Uuid) {
        if let Some(status) = &mut self.view.status {
            status.open_transaction.take_if(|t| t.transaction_id == *id);
        }
    }

    fn finish(&mut self, id: &Uuid, outcome: Outcome) {
        if self.record.unfinished(id).is_some() {
            self.record
                .unfinished
                .retain(|own| own.transaction_id != *id);
            self.events.push_back(CoreEvent::RecordChanged);
        }
        self.events.push_back(CoreEvent::TransactionEnded {
            transaction_id: id.clone(),
            outcome,
        });
    }

    // ── Reconciliation ─────────────────────────────────────────────────────────────

    /// Find the row of the table and do what it says. All of it only reads.
    fn evaluate(&mut self) {
        let (Some(active), Some(status)) = (&mut self.active, &self.view.status) else {
            return;
        };
        if !active.is_reconciled() {
            return;
        }
        let target = KnownConfig::from(&status.revision);
        let finding = reconcile(&self.record, &self.config.core_id, status);

        let old = (self.record.known.clone(), self.record.diverged);
        match finding.below_block() {
            Finding::InSync => {
                self.record.known = Some(target.clone());
                self.record.diverged = false;
            }
            Finding::Diverged { .. } => self.record.diverged = true,
            _ => {}
        }
        if old != (self.record.known.clone(), self.record.diverged) {
            self.events.push_back(CoreEvent::RecordChanged);
        }

        let ahead = match finding.deciding() {
            Finding::DeviceAhead { known, .. } => Some(*known),
            _ => None,
        };
        let keep = |fetch: &mut Fetch| fetch.target != target || !fetch.adopted && ahead.is_none();
        active.fetch.take_if(keep);
        let fetches = active.fetch.is_some();

        let unresolved: Vec<Uuid> = match finding {
            // The device cannot know them.
            Finding::StoreReplaced { .. } => Vec::new(),
            _ => self
                .record
                .unfinished
                .iter()
                .map(|own| own.transaction_id.clone())
                .filter(|id| active.prepared.as_ref() != Some(id))
                .collect(),
        };
        // What is open has just been read, and is read again by the timer.
        let open = self.view.open().map(|open| open.transaction_id.clone());

        if self.view.finding.as_ref() != Some(&finding) {
            self.view.finding = Some(finding.clone());
            self.events.push_back(CoreEvent::Reconciled(finding));
            for id in unresolved {
                self.read_transaction(id);
            }
        } else {
            for id in unresolved
                .into_iter()
                .filter(|id| open.as_ref() != Some(id))
            {
                self.read_transaction(id);
            }
        }
        if let Some(floor) = ahead.filter(|_| !fetches) {
            self.start_fetch(target, floor, false);
        }
    }

    fn start_fetch(&mut self, target: KnownConfig, floor: Generation, adopted: bool) {
        let nothing_to_read = target.generation == Generation::MIN;
        let before = target.generation.successor();
        if let Some(active) = &mut self.active {
            active.fetch = Some(Fetch {
                target,
                floor,
                adopted,
                before,
                wanted: VecDeque::new(),
                has_target: nothing_to_read,
            });
        }
        if nothing_to_read {
            self.fetch_next();
        } else {
            self.read_generations(before);
        }
    }

    fn read_generations(&mut self, before: Option<Generation>) {
        self.read(
            Operation::GenerationList(GenerationListParams {
                before,
                limit: PageSize::MAX,
            }),
            Call::Generations { before },
        );
    }

    /// Changes stay blocked. The next status starts again.
    fn stop_fetch(&mut self) {
        if let Some(active) = &mut self.active {
            active.fetch = None;
        }
    }

    fn on_generations(
        &mut self,
        before: Option<Generation>,
        list: GenerationList,
    ) -> Result<(), ProtocolError> {
        let mut last = before;
        for item in &list.items {
            if last.is_some_and(|last| item.generation >= last) {
                return broken("the generations are not listed newest first");
            }
            last = Some(item.generation);
        }
        let Some(fetch) = self.active.as_mut().and_then(|a| a.fetch.as_mut()) else {
            return Ok(());
        };
        if fetch.before != before {
            return Ok(());
        }
        // A higher number proves nothing if the generation that Core knows is not part
        // of that history.
        let known = self.record.known.as_ref().filter(|_| !fetch.adopted);
        let differs = list.items.iter().any(|item| {
            known.is_some_and(|known| {
                item.generation == known.generation
                    && (Some(&item.document_digest) != known.digest.as_ref()
                        || item.state != TransactionState::Confirmed)
            })
        });
        if differs {
            self.record.diverged = true;
            self.events.push_back(CoreEvent::RecordChanged);
            self.stop_fetch();
            self.evaluate();
            return Ok(());
        }
        let missing = fetch.floor..=fetch.target.generation;
        for generation in list.items.iter().map(|item| item.generation) {
            if missing.contains(&generation) && generation != fetch.floor {
                fetch.wanted.push_front(generation);
            }
        }
        let more = list.items.len() >= usize::from(PageSize::MAX.get());
        if more && last.is_some_and(|last| last > fetch.floor) {
            fetch.before = last;
            self.read_generations(last);
        } else {
            self.fetch_next();
        }
        Ok(())
    }

    fn on_generation(
        &mut self,
        generation: Generation,
        result: Result<GenerationRecord, ProtocolError>,
    ) -> Result<(), ProtocolError> {
        let Some(fetch) = self.active.as_mut().and_then(|a| a.fetch.as_mut()) else {
            return Ok(());
        };
        let is_target = generation == fetch.target.generation;
        match result {
            Ok(record) => {
                if record.summary.generation != generation {
                    return broken("the response is about another generation");
                }
                record.document.validate()?;
                if is_target {
                    if Some(&record.summary.document_digest) != fetch.target.digest.as_ref() {
                        return broken("the generation does not have the reported digest");
                    }
                    fetch.has_target = true;
                }
                self.events.push_back(CoreEvent::GenerationFetched {
                    store_epoch: fetch.target.store_epoch.clone(),
                    record: Box::new(record),
                });
            }
            Err(_) if is_target => {
                self.stop_fetch();
                return Ok(());
            }
            // It was cleaned up in the meantime.
            Err(_) => {}
        }
        self.fetch_next();
        Ok(())
    }

    fn fetch_next(&mut self) {
        let Some(active) = &mut self.active else {
            return;
        };
        if let Some(generation) = active.fetch.as_mut().and_then(|f| f.wanted.pop_front()) {
            self.read(
                Operation::GenerationGet(GenerationRef { generation }),
                Call::Generation(generation),
            );
            return;
        }
        let Some(fetch) = active.fetch.take().filter(|fetch| fetch.has_target) else {
            return;
        };
        let epoch = fetch.target.store_epoch.clone();
        self.record.known = Some(fetch.target);
        self.record.diverged = false;
        self.events.push_back(CoreEvent::RecordChanged);
        let gone: Vec<Uuid> = self
            .record
            .unfinished
            .iter()
            .filter(|own| own.expected.store_epoch != epoch)
            .map(|own| own.transaction_id.clone())
            .collect();
        for id in gone {
            self.finish(&id, Outcome::Forgotten);
        }
        self.evaluate();
    }

    // ── State for the UI ───────────────────────────────────────────────────────────

    fn writes(&self) -> WriteAccess {
        use BlockReason as B;
        let blocked = WriteAccess::Blocked;
        let Some(active) = &self.active else {
            return blocked(B::Offline);
        };
        let (true, Some(status), Some(finding)) = (
            active.is_reconciled(),
            &self.view.status,
            &self.view.finding,
        ) else {
            return blocked(B::Reconciling);
        };
        match finding.deciding() {
            Finding::StoreReplaced { .. } => return blocked(B::StoreReplaced),
            Finding::WriteBlocked { block, .. } => return blocked(B::Device(*block)),
            Finding::OwnTransaction { .. } | Finding::UnknownTransaction { .. } => {
                return blocked(B::TransactionOpen)
            }
            Finding::DeviceAhead { .. } => return blocked(B::Reconciling),
            Finding::Diverged { .. } => return blocked(B::Diverged),
            Finding::InSync => {}
        }
        if !self.record.unfinished.is_empty() {
            return blocked(B::UnresolvedTransaction);
        }
        if !active.grants.contains(&Grant::Change) {
            return blocked(B::GrantMissing);
        }
        let can_stage = |c: &CapabilityReport| c.operations.iter().any(|op| op == "tx.stage");
        if !self.view.capabilities.as_ref().is_some_and(can_stage) {
            return blocked(B::ReadOnly);
        }
        match status.drift.state {
            DriftState::Detected => blocked(B::Drift),
            DriftState::Unknown => blocked(B::DriftUnknown),
            DriftState::None if status.write_block.is_some() => WriteAccess::ApprovalRequired,
            DriftState::None => WriteAccess::Allowed,
        }
    }

    fn remaining(&self, open: &TransactionStatus) -> Option<u64> {
        let passed = millis(self.now.saturating_sub(self.view.open_at));
        open.remaining_ms.map(|left| left.saturating_sub(passed))
    }

    fn confirm_state(&self, open: &TransactionStatus) -> ConfirmState {
        let Some(own) = self.record.unfinished(&open.transaction_id) else {
            return ConfirmState::NotOwn;
        };
        let Some(active) = &self.active else {
            return ConfirmState::Offline;
        };
        match open.phase {
            None | Some(Phase::Applying) => return ConfirmState::NotApplied,
            Some(Phase::Reverting) => return ConfirmState::Reverting,
            Some(Phase::Applied) => {}
        }
        if self.remaining(open).unwrap_or(0) == 0 {
            return ConfirmState::WaitingForDevice;
        }
        // The device checks this too. Core does not rely on it.
        if own.apply_session.as_ref() == Some(&active.session_id)
            || open.confirm_challenge.is_none()
        {
            return ConfirmState::ReconnectRequired;
        }
        if !active.grants.contains(&Grant::Decide) {
            return ConfirmState::GrantMissing;
        }
        ConfirmState::Ready
    }

    /// Everything the UI needs, at `now`.
    pub fn snapshot(&mut self, now: Duration) -> GatewaySessionSnapshot {
        self.tick(now);
        let connection = match (&self.offline, &self.active) {
            (Some(offline), _) => Connection::Offline {
                reason: offline.reason.clone(),
                retry_in_ms: millis(offline.retry_at.saturating_sub(self.now)),
            },
            (None, None) => Connection::Connecting,
            (None, Some(active)) if active.is_reconciled() => Connection::Online,
            (None, Some(_)) => Connection::Reconciling,
        };
        let status = self.view.status.as_ref();
        let pending = self.view.open().map(|open| {
            let is_own = self.record.unfinished(&open.transaction_id).is_some();
            let owner = match self.view.finding.as_ref().map(Finding::below_block) {
                Some(Finding::UnknownTransaction { owner, .. }) => Some(*owner),
                _ => None,
            };
            PendingTransaction {
                transaction: TransactionStatus {
                    remaining_ms: self.remaining(open),
                    ..open.clone()
                },
                other_owner: owner.filter(|_| !is_own),
                confirm: self.confirm_state(open),
                can_revert: is_own && self.active.is_some(),
            }
        });
        let applied = self
            .view
            .open()
            .filter(|open| open.state == TransactionState::AppliedPending)
            .map(|open| open.generation);
        GatewaySessionSnapshot {
            device_id: self.record.device_id.clone(),
            connection,
            session_id: self.active.as_ref().map(|a| a.session_id.clone()),
            stale: status.is_some() && self.active.is_none(),
            status_age_ms: status.map(|_| millis(self.now.saturating_sub(self.view.status_at))),
            boot_id: status.map(|s| s.boot_id.clone()),
            active_generation: applied.or(status.map(|s| s.applied_generation)),
            device: status.map(|s| s.revision.clone()),
            core: self.record.known.clone(),
            finding: self.view.finding.clone(),
            writes: self.writes(),
            recovery_step: status.and_then(|s| s.write_block).map(recovery_step),
            drift: status.map(|s| s.drift.clone()),
            pending,
            telemetry: TelemetryState {
                subscription: self
                    .active
                    .as_ref()
                    .map_or(Subscription::Off, |a| a.subscription.clone()),
                events: self.record.events.clone(),
                samples_dropped: self.inbox.samples_dropped,
            },
        }
    }
}
