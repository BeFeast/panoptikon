//! What became of a connection. The same for both transports.

use routerd_protocol::common::{FrameLimit, Text};
use routerd_protocol::framing::encode_frame;
use routerd_protocol::handshake::{AuthContext, Close, CloseCode};
use routerd_protocol::{ProtocolError, RouterdFrame};
use tokio::time::Instant;

use crate::connection::Connection;
use crate::link::CLOSE_TIMEOUT;
use crate::policy::{authorize_peer, AuthError, PeerAudit, PeerPolicy};

/// A peer that the policy lets in. Nothing of the protocol was read from it yet.
#[derive(Debug)]
pub struct Accepted<G = AuthContext> {
    pub connection: Connection,
    pub auth: G,
    pub audit: PeerAudit,
}

/// Decision about one connection. Write its audit record either way.
#[derive(Debug)]
#[must_use = "the decision belongs in the audit journal"]
pub enum Admission<G = AuthContext> {
    Accepted(Accepted<G>),
    /// The connection is closed already.
    Refused(PeerAudit),
}

impl<G> Admission<G> {
    pub fn audit(&self) -> &PeerAudit {
        match self {
            Self::Accepted(accepted) => &accepted.audit,
            Self::Refused(audit) => audit,
        }
    }
}

/// `close: peer_not_authorized`, without the reason. It looks the same from both sides.
pub(crate) fn refusal_frame(reason: AuthError) -> Result<Vec<u8>, ProtocolError> {
    let close = RouterdFrame::Close(Close {
        code: CloseCode::PeerNotAuthorized,
        message: Text::new(ProtocolError::from(reason).message).ok(),
        protocols: Vec::new(),
    });
    let payload = close.encode(FrameLimit::MIN)?;
    encode_frame(&payload, FrameLimit::MIN)
}

/// Decide about a remote peer. A refused one is told so, and what it sent is dropped
/// without a look. That takes [`CLOSE_TIMEOUT`] at most.
pub(crate) async fn admit<P: PeerPolicy>(
    mut connection: Connection,
    policy: &P,
) -> Admission<P::Granted> {
    let result = authorize_peer(connection.peer(), policy);
    let audit = PeerAudit::new(connection.peer().clone(), &result);
    match result {
        Ok(auth) => Admission::Accepted(Accepted {
            connection,
            auth,
            audit,
        }),
        Err(reason) => {
            if let Ok(frame) = refusal_frame(reason) {
                connection.start_frame(frame);
                connection.finish(Instant::now() + CLOSE_TIMEOUT).await;
            }
            Admission::Refused(audit)
        }
    }
}
