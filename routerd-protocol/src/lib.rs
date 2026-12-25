//! Contract types of the **planned** Core↔routerd protocol.
//!
//! `panoptikon-core` decides what a device should look like and
//! `panoptikon-routerd` decides whether a request is safe there. This crate
//! holds the JSON types both sides share, the pure checks on them, the framing and
//! the session state machines. It opens no socket, reads no clock, starts no process
//! and changes no network state. Neither daemon exists yet, so nothing here is
//! evidence of a shipped write path.
//!
//! # Decoding
//!
//! Decode untrusted bytes with [`CoreFrame::decode`], [`RouterdFrame::decode`]
//! or [`Wire::decode`]. They refuse duplicate object keys and integers outside
//! ±(2^53 − 1), run the cross-field checks, and return a [`ProtocolError`] with
//! a wire error code and a JSON Pointer. Plain `serde_json` calls check only the
//! shape of the types.
//!
//! # Sessions
//!
//! [`framing`] splits a byte stream into frames. [`session`] runs the handshake,
//! selects the version, answers `ping` and detects a silent peer. The caller moves
//! the bytes and supplies the time.
//!
//! # Strictness
//!
//! * What Core sends is closed. An unknown field is an error, because an ignored
//!   field could be a firewall restriction that silently does not apply.
//! * What routerd sends stays open for additive minor versions.
//!
//! # What is not checked here
//!
//! No signature, certificate or digest is verified. An [`Approval`] that decodes
//! is well-formed, not authentic.
//!
//! [`Approval`]: transaction::Approval

#![forbid(unsafe_code)]

#[macro_use]
mod decode;

pub mod capabilities;
pub mod common;
pub mod desired_state;
pub mod frame;
pub mod framing;
pub mod handshake;
pub mod results;
pub mod session;
pub mod telemetry;
pub mod transaction;

pub use common::{ErrorCode, ProtocolError, Revision};
pub use decode::Wire;
pub use frame::{CoreFrame, Operation, Request, RequestEnvelope, RouterdFrame};
pub use session::{CoreSession, RouterdSession};
