//! Local transport of the **planned** Core↔routerd protocol.
//!
//! A transport does two things: it authenticates the peer, and it moves bytes. Everything
//! else is in `routerd-protocol` and shared with the remote transport, which does not
//! exist yet. No daemon uses this crate.
//!
//! * [`policy`] decides who a peer is and what it may do, as a pure function.
//! * [`unix`] has the socket file, the listener and the connecting side. The kernel names
//!   the peer (`SO_PEERCRED`), and the decision is made before a byte is read.
//! * [`connection`] moves whole frames out and bytes in, with a limit on the time that a
//!   peer may take to read.
//! * [`link`] runs a [`RouterdSession`] or [`CoreSession`] on a connection.
//!
//! # What is not here
//!
//! The break-glass `admin.sock`, which is the only socket for UID 0, and the rule that a
//! new session of a Core replaces the old one. Both belong to the daemon. Approver keys,
//! risk relaxations and exposure limits are local policy too, and `routerd-engine`
//! enforces them.
//!
//! [`RouterdSession`]: routerd_protocol::RouterdSession
//! [`CoreSession`]: routerd_protocol::CoreSession

#![forbid(unsafe_code)]

pub mod connection;
pub mod link;
pub mod policy;
pub mod unix;

pub use connection::{Connection, Progress};
pub use link::{CoreLink, LinkEnd, RouterdLink};
pub use policy::{authorize_peer, AuthError, LocalSocketPolicy, PeerAudit, PeerIdentity};
pub use unix::{connect, Accepted, Admission, RouterdListener, SocketConfig, SocketMode};
