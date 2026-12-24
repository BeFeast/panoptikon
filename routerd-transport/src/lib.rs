//! Transports of the **planned** Core↔routerd protocol.
//!
//! A transport does two things: it authenticates the peer, and it moves bytes. Everything
//! else is in `routerd-protocol` and is the same for both transports. No daemon uses this
//! crate.
//!
//! * [`policy`] decides who a peer is and what it may do, as a pure function.
//! * [`unix`] is the local transport: the socket file, the listener of routerd and the
//!   connecting side of Core. The kernel names the peer (`SO_PEERCRED`).
//! * [`mtls`] is the remote transport: Core listens and routerd dials. Certificates name
//!   both peers, and the pin of the key decides.
//! * [`admission`] is the result of the decision, which is made before a byte of the
//!   protocol is read.
//! * [`connection`] moves whole frames out and bytes in, with a limit on the time that a
//!   peer may take to read.
//! * [`link`] runs a [`RouterdSession`] or [`CoreSession`] on a connection.
//!
//! `tests/transport/conformance.rs` runs the same tests over both transports.
//!
//! # What is not here
//!
//! The break-glass `admin.sock`, which is the only socket for UID 0, and the rule that a
//! new session of a Core replaces the old one. Both belong to the daemon. So does closing
//! a live session whose pin was removed: it calls [`authorize_peer`] again for
//! [`Connection::peer`] when its policy changes. Approver keys, risk relaxations and
//! exposure limits are local policy too, and `routerd-engine` enforces them.
//!
//! Enrollment, renewal and the storage of pins and keys. A device whose certificate has
//! expired cannot connect until they exist, not even to renew it.
//!
//! [`RouterdSession`]: routerd_protocol::RouterdSession
//! [`CoreSession`]: routerd_protocol::CoreSession

#![forbid(unsafe_code)]

pub mod admission;
pub mod connection;
pub mod link;
pub mod mtls;
pub mod policy;
pub mod unix;

pub use admission::{Accepted, Admission};
pub use connection::{Connection, Progress};
pub use link::{CoreLink, LinkEnd, RouterdLink};
pub use mtls::{CoreListener, RouterdDialer, TlsCredentials};
pub use policy::{
    authorize_peer, AuthError, DevicePolicy, LocalSocketPolicy, PeerAudit, PeerIdentity,
    RemoteCorePolicy,
};
pub use unix::{connect, RouterdListener, SocketConfig, SocketMode};
