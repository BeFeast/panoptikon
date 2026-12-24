//! A protocol session on a connection.
//!
//! The link reads the clock, writes what the session has to send and passes on what it
//! receives. Frames, limits, order and timeouts are the business of the session.

use std::io;
use std::time::Duration;

use routerd_protocol::capabilities::CapabilityReport;
use routerd_protocol::common::{Text, Uuid};
use routerd_protocol::handshake::{Close, CloseCode, Hello, ProtocolVersion};
use routerd_protocol::session::{CloseReason, CoreConfig, NegotiatedSession, Phase, RouterdConfig};
use routerd_protocol::telemetry::Status;
use routerd_protocol::{
    CoreFrame, CoreSession, ErrorCode, ProtocolError, RouterdFrame, RouterdSession,
};
use tokio::time::Instant;

use crate::admission::Accepted;
use crate::connection::{Connection, Progress};
use crate::policy::{AuthError, PeerIdentity, TlsName, TlsPeer};

/// Time to tell the peer why the session ended.
pub const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// Why there are no more frames. Drop the link, which closes the connection.
#[derive(Debug, thiserror::Error)]
pub enum LinkEnd {
    /// `slow_consumer` from this side means that the peer did not read in time and was not
    /// told.
    #[error("the session was closed: {0:?}")]
    Closed(CloseReason),
    #[error("the session failed: {0}")]
    Failed(ProtocolError),
    #[error("the connection failed: {0}")]
    Io(#[from] io::Error),
}

/// The trait cannot be named outside this crate, so there are exactly two kinds of link.
mod sealed {
    use super::*;

    pub trait LinkSession {
        type Received;
        type Sent;
        /// Core always reads, so that both sides never wait for each other. routerd
        /// takes no request before its last answer is written. A peer that sends and
        /// never reads can therefore not fill the memory.
        const READS_WHILE_WRITING: bool;

        fn phase(&self) -> &Phase;
        fn receive(
            &mut self,
            input: &mut &[u8],
            now: Duration,
        ) -> Result<Option<Self::Received>, ProtocolError>;
        fn send(&mut self, frame: &Self::Sent) -> Result<(), ProtocolError>;
        fn close(&mut self, close: Close) -> Result<(), ProtocolError>;
        fn poll_transmit(&mut self) -> Option<Vec<u8>>;
        fn next_deadline(&self) -> Option<Duration>;
        fn handle_timeout(&mut self, now: Duration);
        fn end_of_stream(&mut self);
    }
}

use sealed::LinkSession;

macro_rules! link_session {
    ($session:ident, $received:ty, $sent:ty, reads_while_writing: $reads:literal) => {
        impl LinkSession for $session {
            type Received = $received;
            type Sent = $sent;
            const READS_WHILE_WRITING: bool = $reads;

            fn phase(&self) -> &Phase {
                $session::phase(self)
            }
            fn receive(
                &mut self,
                input: &mut &[u8],
                now: Duration,
            ) -> Result<Option<$received>, ProtocolError> {
                $session::receive(self, input, now)
            }
            fn send(&mut self, frame: &$sent) -> Result<(), ProtocolError> {
                $session::send(self, frame)
            }
            fn close(&mut self, close: Close) -> Result<(), ProtocolError> {
                $session::close(self, close)
            }
            fn poll_transmit(&mut self) -> Option<Vec<u8>> {
                $session::poll_transmit(self)
            }
            fn next_deadline(&self) -> Option<Duration> {
                $session::next_deadline(self)
            }
            fn handle_timeout(&mut self, now: Duration) {
                $session::handle_timeout(self, now)
            }
            fn end_of_stream(&mut self) {
                $session::end_of_stream(self)
            }
        }
    };
}

link_session!(RouterdSession, CoreFrame, RouterdFrame, reads_while_writing: false);
link_session!(CoreSession, RouterdFrame, CoreFrame, reads_while_writing: true);

/// routerd's end of a connection.
pub type RouterdLink = SessionLink<RouterdSession>;
/// Core's end of a connection, for a caller that needs no session manager.
pub type CoreLink = SessionLink<CoreSession>;

/// See the [module documentation](self).
pub struct SessionLink<S> {
    connection: Connection,
    session: S,
    /// The session counts its time from here.
    start: Instant,
    /// Received bytes, and how many of them the session has.
    input: Vec<u8>,
    used: usize,
    is_flushed: bool,
    close_by: Option<Instant>,
}

impl<S: LinkSession> SessionLink<S> {
    fn start(connection: Connection, session: S) -> Self {
        Self {
            connection,
            session,
            start: Instant::now(),
            input: Vec::new(),
            used: 0,
            is_flushed: false,
            close_by: None,
        }
    }

    pub fn session(&self) -> &S {
        &self.session
    }

    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Whether everything is written. Send telemetry only then, so that it delays an
    /// answer by one frame at most.
    pub fn is_flushed(&self) -> bool {
        self.is_flushed
    }

    /// Queue a frame. [`next`](Self::next) writes it.
    pub fn send(&mut self, frame: &S::Sent) -> Result<(), ProtocolError> {
        self.session.send(frame)?;
        self.is_flushed = false;
        Ok(())
    }

    /// End the session. Call [`next`](Self::next) until it fails, so that the peer learns
    /// the reason.
    pub fn close(&mut self, close: Close) -> Result<(), ProtocolError> {
        self.session.close(close)?;
        self.is_flushed = false;
        Ok(())
    }

    /// Write what is queued, answer `ping`, and wait for a frame from the peer.
    ///
    /// Frames of the handshake are returned too, and `close` is not: it ends the link. The
    /// error comes after the reason was sent to the peer, or after [`CLOSE_TIMEOUT`]. A
    /// remote peer also has this long to take the reason and close its end.
    ///
    /// Cancel safe, so it can be a branch of `select!` next to a timer of the engine.
    pub async fn next(&mut self) -> Result<S::Received, LinkEnd> {
        loop {
            self.session.handle_timeout(self.start.elapsed());
            if !self.connection.is_writing() {
                let frame = self.session.poll_transmit();
                self.is_flushed = frame.is_none();
                if let Some(frame) = frame {
                    self.connection.start_frame(frame);
                }
            }
            let writing = self.connection.is_writing();
            if self.session.phase().is_terminal() {
                let by = *self
                    .close_by
                    .get_or_insert_with(|| Instant::now() + CLOSE_TIMEOUT);
                if !writing {
                    if self.is_flushed {
                        self.connection.finish(by).await;
                        return Err(self.end());
                    }
                    continue;
                }
                match self.connection.exchange(false, Some(by)).await? {
                    Progress::Written => continue,
                    _ => return Err(self.end()),
                }
            }
            let reads = S::READS_WHILE_WRITING || !writing;
            if reads && self.used < self.input.len() {
                if let Some(frame) = self.take_frame() {
                    return Ok(frame);
                }
                continue;
            }
            let until = self.session.next_deadline().map(|at| self.start + at);
            match self.connection.exchange(reads, until).await? {
                Progress::Received(input) => {
                    self.input = input;
                    self.used = 0;
                }
                Progress::EndOfStream => self.session.end_of_stream(),
                Progress::Stalled => {
                    self.session
                        .close(Close {
                            code: CloseCode::SlowConsumer,
                            message: Text::new("the peer does not read").ok(),
                            protocols: Vec::new(),
                        })
                        .map_err(LinkEnd::Failed)?;
                    return Err(self.end());
                }
                Progress::Written | Progress::Idle => {}
            }
        }
    }

    /// The next frame in the bytes that are here. An error is in the phase of the session.
    fn take_frame(&mut self) -> Option<S::Received> {
        let mut rest = &self.input[self.used..];
        let received = self.session.receive(&mut rest, self.start.elapsed());
        self.used = self.input.len() - rest.len();
        received
            .ok()
            .flatten()
            .filter(|_| !self.session.phase().is_terminal())
    }

    fn end(&self) -> LinkEnd {
        match self.session.phase() {
            Phase::Failed(error) => LinkEnd::Failed(error.clone()),
            Phase::Closed(reason) => LinkEnd::Closed(reason.clone()),
            _ => LinkEnd::Closed(CloseReason::Disconnected),
        }
    }
}

impl SessionLink<RouterdSession> {
    /// Start a session with a peer that was let in. Principal and grants are the ones of
    /// the policy. `minimum` is the lowest protocol version of the local policy.
    pub fn new(
        accepted: Accepted,
        hello: Hello,
        minimum: ProtocolVersion,
    ) -> Result<Self, ProtocolError> {
        let config = RouterdConfig {
            hello,
            minimum,
            auth: accepted.auth,
        };
        let session = RouterdSession::new(config, Duration::ZERO)?;
        Ok(Self::start(accepted.connection, session))
    }

    /// Finish the handshake after `welcome`.
    pub fn send_ready(
        &mut self,
        session_id: Uuid,
        capabilities: CapabilityReport,
        status: Status,
    ) -> Result<(), ProtocolError> {
        let now = self.start.elapsed();
        self.session
            .send_ready(session_id, capabilities, status, now)?;
        self.is_flushed = false;
        Ok(())
    }

    pub fn negotiated(&self) -> Option<&NegotiatedSession> {
        self.session.negotiated()
    }
}

impl SessionLink<CoreSession> {
    /// Start a session with a routerd: the one that [`connect`](crate::connect) found, or
    /// one that [`AuthenticatedDevice::admit`](crate::mtls::AuthenticatedDevice::admit)
    /// let in. The latter has to say `hello` with the ID of its certificate, also if
    /// `config` expects no particular device.
    ///
    /// A device with an expired certificate is refused here too. It gets a
    /// [`RenewalLink`](crate::RenewalLink).
    pub fn new(connection: Connection, config: CoreConfig) -> Result<Self, ProtocolError> {
        if let PeerIdentity::MutualTls(TlsPeer {
            is_expired: true, ..
        }) = connection.peer()
        {
            return Err(AuthError::ExpiredCertificate.into());
        }
        Self::with_any_certificate(connection, config)
    }

    pub(crate) fn with_any_certificate(
        connection: Connection,
        mut config: CoreConfig,
    ) -> Result<Self, ProtocolError> {
        if let PeerIdentity::MutualTls(TlsPeer {
            name: TlsName::Routerd(device),
            ..
        }) = connection.peer()
        {
            if *config.expected_device.get_or_insert_with(|| device.clone()) != *device {
                return Err(ProtocolError::new(
                    ErrorCode::IdentityMismatch,
                    "the certificate is of another device",
                ));
            }
        }
        let session = CoreSession::new(config, Duration::ZERO)?;
        Ok(Self::start(connection, session))
    }

    pub fn negotiated(&self) -> Option<&NegotiatedSession> {
        self.session.negotiated()
    }
}
