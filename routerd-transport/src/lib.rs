//! Transports of the **planned** Core↔routerd protocol.
//!
//! A transport does two things: it authenticates the peer, and it moves bytes. Everything
//! else is in `routerd-protocol` and is the same for both transports.
//!
//! * [`policy`] decides who a peer is and what it may do, as a pure function.
//! * [`unix`] is the local transport: the socket file, the listener of routerd and the
//!   connecting side of Core. The kernel names the peer (`SO_PEERCRED`). The break-glass
//!   `admin.sock` is a second socket of this kind. It lets in UID 0 only, and the one of Core
//!   never does.
//! * [`mtls`] is the remote transport: Core listens and routerd dials. Certificates name
//!   both peers, and the pin of the key decides.
//! * [`admission`] is the result of the decision, which is made before a byte of the
//!   protocol is read.
//! * [`mod@enroll`] gives a new device its certificate, for a one-time token.
//! * [`renew`] replaces the certificate, also one that has expired.
//! * [`registry`] is what Core knows about its devices, with approval and revocation.
//! * [`identity`] has the keys and certificates of devices.
//! * [`connection`] moves whole frames out and bytes in, with a limit on the time that a
//!   peer may take to read.
//! * [`link`] runs a [`RouterdSession`] or [`CoreSession`] on a connection.
//!
//! `tests/transport/conformance.rs` runs the same tests over both transports.
//!
//! # What is not here
//!
//! The rule that a new session replaces the old one of the same peer, and never one of the
//! other peer. It belongs to the daemon. So does closing
//! a live session whose pin was removed: it calls [`authorize_peer`] again for
//! [`Connection::peer`] when its policy changes. Approver keys, risk relaxations and
//! exposure limits are local policy too, and `routerd-engine` enforces them.
//!
//! The files or tables behind [`RegistryStore`] and [`DeviceIdentity`], and the change of
//! the key of Core (`identity.core_pin`). The Core session manager does not renew
//! certificates yet. A [`CoreLink`] or [`RenewalLink`] can.
//!
//! [`RouterdSession`]: routerd_protocol::RouterdSession
//! [`CoreSession`]: routerd_protocol::CoreSession

#![forbid(unsafe_code)]

pub mod admission;
pub mod connection;
pub mod enroll;
pub mod identity;
pub mod link;
pub mod mtls;
pub mod policy;
pub mod registry;
pub mod renew;
pub mod unix;

pub use admission::{Accepted, Admission};
pub use connection::{Connection, Progress};
pub use enroll::{enroll, EnrollmentListener, EnrollmentTarget, EnrollmentToken};
pub use identity::{DeviceCa, DeviceIdentity, DeviceKey};
pub use link::{CoreLink, LinkEnd, RouterdLink};
pub use mtls::{CoreListener, RouterdDialer, TlsCredentials};
pub use policy::{
    authorize_peer, AdminSocketPolicy, AuthError, DevicePolicy, LocalSocketPolicy, PeerAudit,
    PeerIdentity, RemoteCorePolicy,
};
pub use registry::{DeviceRegistry, RegistryState, RegistryStore};
pub use renew::RenewalLink;
pub use unix::{connect, connect_admin, AdminListener, RouterdListener, SocketConfig, SocketMode};
