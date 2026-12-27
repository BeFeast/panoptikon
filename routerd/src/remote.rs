//! The remote transport: routerd dials Core, again and again.

use std::time::Duration;

use anyhow::{Context, Result};
use routerd_core_client::backoff::{Backoff, MAX_RETRY, REFUSED_RETRY, STABLE_SESSION};
use routerd_protocol::handshake::{ClockState, CloseCode};
use routerd_protocol::session::CloseReason;
use routerd_protocol::ErrorCode;
use routerd_transport::mtls::HandshakeError;
use routerd_transport::{Admission, LinkEnd, RemoteCorePolicy, RouterdDialer};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, Instant};

use crate::cli::RemoteConfig;
use crate::random::jitter;

/// How a session with Core ended, as far as the next attempt depends on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// Part of every change. Core has to come back at once to confirm.
    PostApply,
    /// Only a person can fix it.
    Refused,
    /// Core has another session, so this one is not missed.
    Superseded,
    /// Anything else, with the time that the session was ready.
    Lost(Duration),
}

impl End {
    pub fn of(end: &LinkEnd, ready_for: Duration) -> Self {
        let refused = match end {
            LinkEnd::Closed(CloseReason::Peer(close) | CloseReason::Local(close)) => matches!(
                close.code,
                CloseCode::IdentityMismatch
                    | CloseCode::PeerNotAuthorized
                    | CloseCode::ProtocolUnsupported
            ),
            LinkEnd::Failed(error) => matches!(
                error.code,
                ErrorCode::IdentityMismatch
                    | ErrorCode::PeerNotAuthorized
                    | ErrorCode::ProtocolUnsupported
            ),
            LinkEnd::Closed(CloseReason::Disconnected) | LinkEnd::Io(_) => false,
        };
        if refused {
            Self::Refused
        } else {
            Self::Lost(ready_for)
        }
    }
}

/// Time until the next attempt.
fn wait(backoff: &mut Backoff, end: End, random: u32) -> Duration {
    match end {
        End::PostApply => Duration::ZERO,
        End::Refused => REFUSED_RETRY,
        End::Superseded => MAX_RETRY,
        End::Lost(ready_for) => {
            if ready_for >= STABLE_SESSION {
                backoff.reset();
            }
            backoff.next(random)
        }
    }
}

/// Without names and addresses, which the errors themselves can contain.
fn describe(error: &HandshakeError) -> &'static str {
    match error {
        HandshakeError::Io(_) => "Core cannot be reached",
        HandshakeError::Tls(_) => "TLS failed, check the certificates and the CA",
        HandshakeError::Timeout => "Core did not finish the TLS handshake in time",
        HandshakeError::WrongProtocol => "the peer does not speak this protocol",
        HandshakeError::NoName => "the certificate of the peer names no Core",
    }
}

/// A connection that the dialer has made.
pub struct Arrival {
    pub admission: Admission,
    /// Before the first packet of the connection.
    pub dialled: Instant,
    /// Where to report how the session ended. A dropped sender counts as a lost session.
    pub ended: oneshot::Sender<End>,
}

/// The way to Core, set up as far as it can fail without a connection.
pub struct Dialer {
    dialer: RouterdDialer,
    policy: RemoteCorePolicy,
}

impl Dialer {
    pub fn new(config: RemoteConfig) -> Result<Self> {
        let RemoteConfig {
            address,
            name,
            credentials,
            policy,
        } = config;
        let dialer = RouterdDialer::new(address, name, &credentials)
            .context("the certificate, key or CA cannot be used")?;
        Ok(Self { dialer, policy })
    }

    /// Dial Core until the receiver is gone. There is one connection at a time.
    pub async fn run(self, arrivals: mpsc::Sender<Arrival>) {
        let mut backoff = Backoff::default();
        loop {
            let dialled = Instant::now();
            // Never `Unsynced`, which would skip a check of the certificate.
            let end = match self.dialer.dial(ClockState::Synced, &self.policy).await {
                Ok(admission) => {
                    let is_refused = matches!(admission, Admission::Refused(_));
                    let (sender, ended) = oneshot::channel();
                    let arrival = Arrival {
                        admission,
                        dialled,
                        ended: sender,
                    };
                    if arrivals.send(arrival).await.is_err() {
                        return;
                    }
                    if is_refused {
                        End::Refused
                    } else {
                        ended.await.unwrap_or(End::Lost(Duration::ZERO))
                    }
                }
                Err(error) => {
                    tracing::warn!("no connection to Core: {}", describe(&error));
                    End::Lost(Duration::ZERO)
                }
            };
            sleep(wait(&mut backoff, end, jitter())).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use routerd_protocol::handshake::Close;

    use super::*;

    #[test]
    fn the_wait_depends_on_how_the_session_ended() {
        let mut backoff = Backoff::default();
        let mut next = |end| wait(&mut backoff, end, u32::MAX).as_secs();
        let lost = End::Lost(Duration::ZERO);
        assert_eq!([next(lost), next(lost), next(lost)], [1, 2, 4]);
        assert_eq!(next(End::PostApply), 0);
        assert_eq!(next(lost), 8);
        assert_eq!(next(End::Refused), 15 * 60);
        assert_eq!(next(End::Superseded), 60);
        assert_eq!(next(End::Lost(STABLE_SESSION)), 1);
    }

    #[test]
    fn a_refusal_is_told_from_a_lost_connection() {
        let close = |code| {
            LinkEnd::Closed(CloseReason::Peer(Close {
                code,
                message: None,
                protocols: Vec::new(),
            }))
        };
        let end = |end: &LinkEnd| End::of(end, Duration::ZERO);
        assert_eq!(end(&close(CloseCode::PeerNotAuthorized)), End::Refused);
        assert_eq!(end(&close(CloseCode::Shutdown)), End::Lost(Duration::ZERO));
        let gone = LinkEnd::Closed(CloseReason::Disconnected);
        assert_eq!(end(&gone), End::Lost(Duration::ZERO));
    }
}
