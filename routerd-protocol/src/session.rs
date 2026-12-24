//! Handshake and session state of both sides, without I/O.
//!
//! A [`CoreSession`] or [`RouterdSession`] owns no socket and no timer. The caller
//!
//! * passes received bytes to [`Session::receive`],
//! * writes what [`Session::poll_transmit`] returns, also after the session ended,
//! * calls [`Session::handle_timeout`] at [`Session::next_deadline`], and
//! * calls [`Session::end_of_stream`] when the peer stops sending.
//!
//! `now` is the time since any fixed point, read from a monotonic clock. A value
//! lower than an earlier one counts as the earlier one.
//!
//! ```text
//! Core      AwaitingHello ── hello / welcome ──► AwaitingReady ── ready ──► Active
//! routerd   (hello) AwaitingHelloAck ── welcome ──► AwaitingReady ── send_ready ──► Active
//! any       close ──► Closed        violation or timeout ──► Failed
//! ```
//!
//! A session authenticates nobody. The transport does that first and passes the
//! result in [`CoreConfig::expected_device`] and [`RouterdConfig::auth`].

use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use crate::capabilities::CapabilityReport;
use crate::common::{ErrorCode, FrameLimit, ProtocolError, Text, Uuid};
use crate::decode::Wire;
use crate::frame::{CoreFrame, Ping, RouterdFrame};
use crate::framing::{encode_frame, FrameDecoder};
use crate::handshake::{
    check_offer, select_version, verify_selection, AuthContext, Close, CloseCode, Hello, HelloAck,
    Principal, ProtocolRange, ProtocolVersion, Ready,
};
use crate::telemetry::Status;

/// Time for each step of the handshake.
pub const HANDSHAKE_STEP_TIMEOUT: Duration = Duration::from_secs(10);
/// Silence of the peer after which this side sends `ping`.
pub const PING_INTERVAL: Duration = Duration::from_secs(15);
/// Silence of the peer after which the session is dead.
pub const DEAD_INTERVAL: Duration = Duration::from_secs(45);

const MAX_CLOSE_MESSAGE_CHARS: usize = 1024;

/// What `hello` and `welcome` settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agreement {
    pub protocol: ProtocolVersion,
    pub device_id: Uuid,
    pub boot_id: Uuid,
    pub core_id: Uuid,
    pub core_instance_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NegotiatedSession {
    pub session_id: Uuid,
    pub agreement: Agreement,
}

/// How a session ended without a violation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseReason {
    /// This side called [`Session::close`].
    Local(Close),
    /// The peer sent `close`.
    Peer(Close),
    /// The stream ended between two frames, without `close`.
    Disconnected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Core waits for the first frame.
    AwaitingHello,
    /// routerd sent `hello` and waits for `welcome`.
    AwaitingHelloAck,
    /// Core waits for `ready`, or routerd has to send it.
    AwaitingReady(Agreement),
    Active(NegotiatedSession),
    Closed(CloseReason),
    /// The peer broke the contract or was silent for too long. A `close` that says
    /// why is queued.
    Failed(ProtocolError),
}

impl Phase {
    /// Whether the session is over.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Closed(_) | Self::Failed(_))
    }
}

/// Core's side of a session. It receives [`RouterdFrame`] and sends [`CoreFrame`].
pub type CoreSession = Session<Core>;
/// routerd's side of a session. It receives [`CoreFrame`] and sends [`RouterdFrame`].
pub type RouterdSession = Session<Routerd>;

#[derive(Debug, Clone)]
pub struct CoreConfig {
    pub core_id: Uuid,
    /// Random per start of Core.
    pub core_instance_id: Uuid,
    pub protocols: Vec<ProtocolRange>,
    /// Longest frame this Core accepts.
    pub max_frame_bytes: FrameLimit,
    /// The device the transport authenticated, `None` if it cannot name one.
    pub expected_device: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub struct RouterdConfig {
    /// Sent as the first frame. It also holds the supported versions and the longest
    /// frame this device accepts.
    pub hello: Hello,
    /// Lowest version that local policy accepts.
    pub minimum: ProtocolVersion,
    pub auth: AuthContext,
}

/// Type parameter of [`CoreSession`].
pub struct Core(CoreConfig);
/// Type parameter of [`RouterdSession`].
pub struct Routerd(RouterdConfig);

/// The trait cannot be named outside this crate, so there are exactly two endpoints
/// and nothing else can reach the transitions.
mod sealed {
    use super::*;

    /// Frames that exist in both directions and that the session handles itself.
    pub enum Control {
        Ping(Ping),
        Pong(Ping),
        Close(Close),
    }

    pub enum Class {
        Control(Control),
        Handshake,
        Application,
    }

    pub trait Endpoint: Sized {
        type Received;
        type Sent;

        fn decode(payload: &[u8], limit: FrameLimit) -> Result<Self::Received, ProtocolError>;
        fn encode(frame: &Self::Sent, limit: FrameLimit) -> Result<Vec<u8>, ProtocolError>;
        fn classify(frame: &Self::Received) -> Class;
        fn is_application(frame: &Self::Sent) -> bool;
        fn control(control: Control) -> Self::Sent;
        fn protocols(&self) -> &[ProtocolRange];
        /// Handle a handshake frame that arrived before the session is active.
        fn handshake(
            session: &mut Session<Self>,
            frame: &Self::Received,
        ) -> Result<(), ProtocolError>;
    }
}

use sealed::{Class, Control, Endpoint};

struct Queued {
    bytes: Vec<u8>,
    is_pong: bool,
}

/// State of one connection, see the [module documentation](self).
pub struct Session<E: Endpoint> {
    endpoint: E,
    phase: Phase,
    decoder: FrameDecoder,
    receive_limit: FrameLimit,
    send_limit: FrameLimit,
    outbox: VecDeque<Queued>,
    now: Duration,
    /// Start of the handshake step, or arrival of the last frame once active.
    since: Duration,
    last_ping: Duration,
    /// Nonces count up from 1, so these two describe every open `ping`.
    ping_sent: u64,
    ping_answered: u64,
    received_bytes: usize,
}

/// Leaves out the buffers, which must not end up in a log.
impl<E: Endpoint> fmt::Debug for Session<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

fn out_of_order() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::BadFrame,
        "a frame of that kind is not valid at this point of the session",
    )
}

fn misuse(message: &str) -> ProtocolError {
    ProtocolError::new(ErrorCode::Internal, message)
}

fn close_for(error: &ProtocolError, protocols: &[ProtocolRange]) -> Close {
    let code = match error.code {
        ErrorCode::ProtocolUnsupported => CloseCode::ProtocolUnsupported,
        ErrorCode::IdentityMismatch => CloseCode::IdentityMismatch,
        ErrorCode::Timeout => CloseCode::Timeout,
        _ => CloseCode::BadFrame,
    };
    let mut message = error.to_string();
    if let Some(path) = error.path() {
        message = format!("{message} at {path}");
    }
    let message: String = message.chars().take(MAX_CLOSE_MESSAGE_CHARS).collect();
    Close {
        code,
        message: Text::new(message).ok(),
        protocols: if code == CloseCode::ProtocolUnsupported {
            protocols.to_vec()
        } else {
            Vec::new()
        },
    }
}

impl<E: Endpoint> Session<E> {
    fn start(endpoint: E, phase: Phase, receive_limit: FrameLimit, now: Duration) -> Self {
        Self {
            endpoint,
            phase,
            decoder: FrameDecoder::new(receive_limit),
            receive_limit,
            // Until the peer announces its limit, only the smallest one is safe.
            send_limit: FrameLimit::MIN,
            outbox: VecDeque::new(),
            now,
            since: now,
            last_ping: now,
            ping_sent: 0,
            ping_answered: 0,
            received_bytes: 0,
        }
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// The session, once the handshake is complete and while it lasts.
    pub fn negotiated(&self) -> Option<&NegotiatedSession> {
        match &self.phase {
            Phase::Active(session) => Some(session),
            _ => None,
        }
    }

    /// Longest frame the peer accepts.
    pub fn send_limit(&self) -> FrameLimit {
        self.send_limit
    }

    /// Take bytes from the front of `input` until there is a frame for the caller.
    ///
    /// `ping` and `pong` are handled here. Every other frame is returned after it was
    /// checked against the current phase, including those of the handshake and
    /// `close`. Call it again while it returns a frame. `None` means that all of
    /// `input` is used.
    ///
    /// An error ends the session, and later calls return it again. After a clean
    /// close, input is discarded.
    pub fn receive(
        &mut self,
        input: &mut &[u8],
        now: Duration,
    ) -> Result<Option<E::Received>, ProtocolError> {
        self.expire(now);
        loop {
            match &self.phase {
                Phase::Failed(error) => {
                    *input = &[];
                    return Err(error.clone());
                }
                Phase::Closed(_) => {
                    *input = &[];
                    return Ok(None);
                }
                _ => {}
            }
            let result = match self.decoder.decode(input) {
                Ok(Some(payload)) => {
                    self.received_bytes = payload.len();
                    self.accept(&payload)
                }
                Ok(None) => return Ok(None),
                Err(error) => Err(error),
            };
            match result {
                Ok(Some(frame)) => return Ok(Some(frame)),
                Ok(None) => {}
                Err(error) => self.fail(error),
            }
        }
    }

    /// Length of the frame that [`receive`](Self::receive) returned last, without its
    /// length prefix. This is what an event or a sample costs in credit.
    pub fn received_bytes(&self) -> usize {
        self.received_bytes
    }

    fn accept(&mut self, payload: &[u8]) -> Result<Option<E::Received>, ProtocolError> {
        let frame = E::decode(payload, self.receive_limit)?;
        let active = matches!(self.phase, Phase::Active(_));
        let for_caller = match E::classify(&frame) {
            Class::Control(Control::Close(close)) => {
                self.phase = Phase::Closed(CloseReason::Peer(close));
                true
            }
            Class::Control(Control::Ping(ping)) if active => {
                self.queue_pong(ping)?;
                false
            }
            Class::Control(Control::Pong(pong)) if active => {
                self.check_pong(pong)?;
                false
            }
            Class::Application if active => true,
            Class::Handshake if !active => {
                E::handshake(self, &frame)?;
                true
            }
            _ => return Err(out_of_order()),
        };
        self.since = self.now;
        Ok(for_caller.then_some(frame))
    }

    /// A peer that sends `ping` and never reads must not fill the memory. An unsent
    /// `pong` is therefore replaced by the answer to the newer `ping`.
    fn queue_pong(&mut self, ping: Ping) -> Result<(), ProtocolError> {
        let bytes = self.encode(&E::control(Control::Pong(ping)))?;
        match self.outbox.iter_mut().find(|queued| queued.is_pong) {
            Some(queued) => queued.bytes = bytes,
            None => self.outbox.push_back(Queued {
                bytes,
                is_pong: true,
            }),
        }
        Ok(())
    }

    /// A `pong` answers its `ping` and every earlier one, and only once.
    fn check_pong(&mut self, pong: Ping) -> Result<(), ProtocolError> {
        if pong.nonce <= self.ping_answered || pong.nonce > self.ping_sent {
            return Err(ProtocolError::at(
                ErrorCode::BadFrame,
                "/nonce",
                "the pong answers no open ping",
            ));
        }
        self.ping_answered = pong.nonce;
        Ok(())
    }

    fn encode(&self, frame: &E::Sent) -> Result<Vec<u8>, ProtocolError> {
        encode_frame(&E::encode(frame, self.send_limit)?, self.send_limit)
    }

    fn queue(&mut self, frame: &E::Sent) -> Result<(), ProtocolError> {
        let bytes = self.encode(frame)?;
        self.outbox.push_back(Queued {
            bytes,
            is_pong: false,
        });
        Ok(())
    }

    /// Queue a request, response, telemetry or flow control frame.
    ///
    /// The session sends handshake frames, `ping`, `pong` and `close` itself and
    /// refuses them here. An error changes nothing.
    pub fn send(&mut self, frame: &E::Sent) -> Result<(), ProtocolError> {
        if !matches!(self.phase, Phase::Active(_)) {
            return Err(misuse("the session is not active"));
        }
        if !E::is_application(frame) {
            return Err(misuse("the session itself sends frames of that kind"));
        }
        self.queue(frame)
    }

    /// The next bytes to write, one whole frame at a time, in the order of the calls.
    pub fn poll_transmit(&mut self) -> Option<Vec<u8>> {
        self.outbox.pop_front().map(|queued| queued.bytes)
    }

    /// End the session. Does nothing when it is already over.
    pub fn close(&mut self, close: Close) -> Result<(), ProtocolError> {
        if self.phase.is_terminal() {
            return Ok(());
        }
        close.validate()?;
        self.queue(&E::control(Control::Close(close.clone())))?;
        self.phase = Phase::Closed(CloseReason::Local(close));
        Ok(())
    }

    /// The peer will send nothing more. Inside a frame that is a failure.
    pub fn end_of_stream(&mut self) {
        if self.phase.is_terminal() {
            return;
        }
        match self.decoder.finish() {
            Ok(()) => self.phase = Phase::Closed(CloseReason::Disconnected),
            Err(error) => self.fail(error),
        }
    }

    fn fail(&mut self, error: ProtocolError) {
        let close = close_for(&error, self.endpoint.protocols());
        // It is far below the smallest frame limit, so this cannot fail. If it did,
        // the session would still end, only without an explanation.
        let _ = self.queue(&E::control(Control::Close(close)));
        self.phase = Phase::Failed(error);
    }

    fn expires_at(&self) -> Duration {
        self.since.saturating_add(match self.phase {
            Phase::Active(_) => DEAD_INTERVAL,
            _ => HANDSHAKE_STEP_TIMEOUT,
        })
    }

    fn ping_at(&self) -> Option<Duration> {
        matches!(self.phase, Phase::Active(_))
            .then(|| self.since.max(self.last_ping).saturating_add(PING_INTERVAL))
    }

    /// When to call [`Session::handle_timeout`], unless a frame arrives first.
    pub fn next_deadline(&self) -> Option<Duration> {
        if self.phase.is_terminal() {
            return None;
        }
        let expires = self.expires_at();
        Some(self.ping_at().map_or(expires, |ping| ping.min(expires)))
    }

    fn expire(&mut self, now: Duration) {
        self.now = self.now.max(now);
        if !self.phase.is_terminal() && self.now >= self.expires_at() {
            self.fail(ProtocolError::new(
                ErrorCode::Timeout,
                "the peer did not answer in time",
            ));
        }
    }

    /// Do what is due at `now`: end a silent session or send `ping`. An early call
    /// does nothing.
    pub fn handle_timeout(&mut self, now: Duration) {
        self.expire(now);
        if self.ping_at().is_none_or(|at| self.now < at) {
            return;
        }
        self.last_ping = self.now;
        self.ping_sent += 1;
        let ping = Ping {
            nonce: self.ping_sent,
        };
        if let Err(error) = self.queue(&E::control(Control::Ping(ping))) {
            self.fail(error);
        }
    }
}

impl Session<Core> {
    /// Wait for the `hello` of an authenticated device.
    pub fn new(config: CoreConfig, now: Duration) -> Result<Self, ProtocolError> {
        check_offer(&config.protocols).map_err(|e| e.within("/protocols"))?;
        let limit = config.max_frame_bytes;
        Ok(Self::start(Core(config), Phase::AwaitingHello, limit, now))
    }

    fn answer_hello(&mut self, hello: &Hello) -> Result<(), ProtocolError> {
        let config = &self.endpoint.0;
        if config
            .expected_device
            .as_ref()
            .is_some_and(|expected| *expected != hello.device_id)
        {
            return Err(ProtocolError::at(
                ErrorCode::IdentityMismatch,
                "/device_id",
                "the device is not the one that was authenticated",
            ));
        }
        let protocol = select_version(&config.protocols, &hello.protocols)?;
        let welcome = HelloAck {
            core_id: config.core_id.clone(),
            core_instance_id: config.core_instance_id.clone(),
            protocol,
            max_frame_bytes: config.max_frame_bytes,
        };
        let agreement = Agreement {
            protocol,
            device_id: hello.device_id.clone(),
            boot_id: hello.boot_id.clone(),
            core_id: welcome.core_id.clone(),
            core_instance_id: welcome.core_instance_id.clone(),
        };
        self.send_limit = hello.max_frame_bytes;
        self.queue(&CoreFrame::HelloAck(welcome))?;
        self.phase = Phase::AwaitingReady(agreement);
        Ok(())
    }
}

impl Session<Routerd> {
    /// Queue `hello` for an authenticated peer and wait for `welcome`.
    pub fn new(config: RouterdConfig, now: Duration) -> Result<Self, ProtocolError> {
        config.hello.validate()?;
        let reachable = config.hello.protocols.iter().any(|range| {
            config.minimum
                <= ProtocolVersion {
                    major: range.major,
                    minor: range.max_minor,
                }
        });
        if !reachable {
            return Err(ProtocolError::new(
                ErrorCode::ProtocolUnsupported,
                "the local minimum is above every supported version",
            ));
        }
        let limit = config.hello.max_frame_bytes;
        let hello = RouterdFrame::Hello(config.hello.clone());
        let mut session = Self::start(Routerd(config), Phase::AwaitingHelloAck, limit, now);
        session.queue(&hello)?;
        Ok(session)
    }

    fn accept_welcome(&mut self, welcome: &HelloAck) -> Result<(), ProtocolError> {
        let RouterdConfig {
            hello,
            minimum,
            auth,
        } = &self.endpoint.0;
        if matches!(&auth.principal, Principal::Core(id) if *id != welcome.core_id) {
            return Err(ProtocolError::at(
                ErrorCode::IdentityMismatch,
                "/core_id",
                "the Core is not the one that was authenticated",
            ));
        }
        verify_selection(welcome.protocol, &hello.protocols, *minimum)?;
        self.phase = Phase::AwaitingReady(Agreement {
            protocol: welcome.protocol,
            device_id: hello.device_id.clone(),
            boot_id: hello.boot_id.clone(),
            core_id: welcome.core_id.clone(),
            core_instance_id: welcome.core_instance_id.clone(),
        });
        self.send_limit = welcome.max_frame_bytes;
        Ok(())
    }

    /// Finish the handshake after `welcome`. The grants come from
    /// [`RouterdConfig::auth`].
    ///
    /// If the frame is invalid or too long for Core, the session keeps waiting. If the
    /// time for this step is over, it fails.
    pub fn send_ready(
        &mut self,
        session_id: Uuid,
        capabilities: CapabilityReport,
        status: Status,
        now: Duration,
    ) -> Result<(), ProtocolError> {
        self.expire(now);
        let agreement = match &self.phase {
            Phase::AwaitingReady(agreement) => agreement.clone(),
            Phase::Failed(error) => return Err(error.clone()),
            _ => return Err(misuse("the session does not wait for ready")),
        };
        let ready = Ready {
            session_id: session_id.clone(),
            grants: self.endpoint.0.auth.grants.iter().copied().collect(),
            capabilities,
            status,
        };
        ready.validate()?;
        self.queue(&RouterdFrame::Ready(Box::new(ready)))?;
        self.phase = Phase::Active(NegotiatedSession {
            session_id,
            agreement,
        });
        self.since = self.now;
        Ok(())
    }
}

impl Endpoint for Core {
    type Received = RouterdFrame;
    type Sent = CoreFrame;

    fn decode(payload: &[u8], limit: FrameLimit) -> Result<RouterdFrame, ProtocolError> {
        RouterdFrame::decode(payload, limit)
    }

    fn encode(frame: &CoreFrame, limit: FrameLimit) -> Result<Vec<u8>, ProtocolError> {
        frame.encode(limit)
    }

    fn classify(frame: &RouterdFrame) -> Class {
        match frame {
            RouterdFrame::Hello(_) | RouterdFrame::Ready(_) => Class::Handshake,
            RouterdFrame::Ping(ping) => Class::Control(Control::Ping(ping.clone())),
            RouterdFrame::Pong(pong) => Class::Control(Control::Pong(pong.clone())),
            RouterdFrame::Close(close) => Class::Control(Control::Close(close.clone())),
            RouterdFrame::Response(_)
            | RouterdFrame::Request(_)
            | RouterdFrame::Event(_)
            | RouterdFrame::Samples(_) => Class::Application,
        }
    }

    fn is_application(frame: &CoreFrame) -> bool {
        match frame {
            CoreFrame::Request(_)
            | CoreFrame::Response(_)
            | CoreFrame::Ack(_)
            | CoreFrame::Credit(_) => true,
            CoreFrame::HelloAck(_)
            | CoreFrame::Ping(_)
            | CoreFrame::Pong(_)
            | CoreFrame::Close(_) => false,
        }
    }

    fn control(control: Control) -> CoreFrame {
        match control {
            Control::Ping(ping) => CoreFrame::Ping(ping),
            Control::Pong(pong) => CoreFrame::Pong(pong),
            Control::Close(close) => CoreFrame::Close(close),
        }
    }

    fn protocols(&self) -> &[ProtocolRange] {
        &self.0.protocols
    }

    fn handshake(session: &mut Session<Self>, frame: &RouterdFrame) -> Result<(), ProtocolError> {
        match (&session.phase, frame) {
            (Phase::AwaitingHello, RouterdFrame::Hello(hello)) => session.answer_hello(hello),
            (Phase::AwaitingReady(agreement), RouterdFrame::Ready(ready)) => {
                session.phase = Phase::Active(NegotiatedSession {
                    session_id: ready.session_id.clone(),
                    agreement: agreement.clone(),
                });
                Ok(())
            }
            _ => Err(out_of_order()),
        }
    }
}

impl Endpoint for Routerd {
    type Received = CoreFrame;
    type Sent = RouterdFrame;

    fn decode(payload: &[u8], limit: FrameLimit) -> Result<CoreFrame, ProtocolError> {
        CoreFrame::decode(payload, limit)
    }

    fn encode(frame: &RouterdFrame, limit: FrameLimit) -> Result<Vec<u8>, ProtocolError> {
        frame.encode(limit)
    }

    fn classify(frame: &CoreFrame) -> Class {
        match frame {
            CoreFrame::HelloAck(_) => Class::Handshake,
            CoreFrame::Ping(ping) => Class::Control(Control::Ping(ping.clone())),
            CoreFrame::Pong(pong) => Class::Control(Control::Pong(pong.clone())),
            CoreFrame::Close(close) => Class::Control(Control::Close(close.clone())),
            CoreFrame::Request(_)
            | CoreFrame::Response(_)
            | CoreFrame::Ack(_)
            | CoreFrame::Credit(_) => Class::Application,
        }
    }

    fn is_application(frame: &RouterdFrame) -> bool {
        match frame {
            RouterdFrame::Response(_)
            | RouterdFrame::Request(_)
            | RouterdFrame::Event(_)
            | RouterdFrame::Samples(_) => true,
            RouterdFrame::Hello(_)
            | RouterdFrame::Ready(_)
            | RouterdFrame::Ping(_)
            | RouterdFrame::Pong(_)
            | RouterdFrame::Close(_) => false,
        }
    }

    fn control(control: Control) -> RouterdFrame {
        match control {
            Control::Ping(ping) => RouterdFrame::Ping(ping),
            Control::Pong(pong) => RouterdFrame::Pong(pong),
            Control::Close(close) => RouterdFrame::Close(close),
        }
    }

    fn protocols(&self) -> &[ProtocolRange] {
        &self.0.hello.protocols
    }

    fn handshake(session: &mut Session<Self>, frame: &CoreFrame) -> Result<(), ProtocolError> {
        match (&session.phase, frame) {
            (Phase::AwaitingHelloAck, CoreFrame::HelloAck(welcome)) => {
                session.accept_welcome(welcome)
            }
            _ => Err(out_of_order()),
        }
    }
}
