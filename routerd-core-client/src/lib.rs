//! Core's side of the **planned** Core↔routerd protocol, without I/O.
//!
//! [`CoreSessionManager`] looks after one device. It runs the handshake, reads the
//! state of the device, compares it with what Core has on record and tells the UI what
//! is possible. It opens no socket, reads no clock and writes no database: the caller
//! does all three. No daemon uses it yet.
//!
//! * [`reconcile()`](reconcile::reconcile) is the table of section 8.4 of the protocol
//!   ADR as a pure function.
//! * [`record`] is what Core has to keep in its database for a device.
//! * [`snapshot`] is what the UI shows.
//!
//! # Events and samples
//!
//! The manager subscribes, grants credit and finds out what is missing. The device keeps
//! an event until Core has stored it: save the polled events and
//! [`record`](CoreSessionManager::record) in one database transaction, then call
//! [`events_saved`](CoreSessionManager::events_saved).
//!
//! # What it never does by itself
//!
//! It sends `tx.stage`, `tx.apply`, `tx.confirm` and `tx.revert` only when the matching
//! method is called, once per call. After a reconnect it only reads. A difference
//! between the device and Core's record, or an edit made on the console, blocks changes
//! until an operator decides. It is never overwritten to make both sides match.

#![forbid(unsafe_code)]

pub mod backoff;
pub mod manager;
pub mod reconcile;
pub mod record;
pub mod snapshot;
pub mod telemetry;

pub use manager::{CoreEvent, CoreSessionManager, ManagerConfig, Refused};
pub use reconcile::{reconcile, Finding};
pub use record::DeviceRecord;
pub use snapshot::GatewaySessionSnapshot;
pub use telemetry::TelemetryConfig;
