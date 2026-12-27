//! Decision engine of the **planned** `panoptikon-routerd`, with a simulated device.
//!
//! [`RouterdEngine`] owns generation numbers, replay protection and `config.plan`. It
//! performs no I/O: the caller passes requests and the device uptime, and an
//! [`Adapter`] describes the platform. Nothing here needs a privilege.
//!
//! # Commit-confirm
//!
//! A change needs a revert that works without routerd. An engine made with
//! [`RouterdEngine::new`] has none, so it is read-only: [`RouterdEngine::handle`]
//! refuses `tx.stage`, `tx.apply`, `tx.confirm` and `tx.revert` with `write_blocked`, and
//! the capability report lists no `tx.*`.
//!
//! [`RouterdEngine::with_commit_confirm`] adds the write path. Four parts share a
//! [`Host`], which has the files, the lock and the boot-scoped clock:
//!
//! * [`store`] has the records. One durable write to a last-known-good slot is the only
//!   thing that confirms a change.
//! * [`engine::commit`] stages, applies and confirms. It changes the device only with a
//!   durable `tx.json`, an acknowledgement of the guard and the lock.
//! * [`guard`] is another process. It restores the last-known-good configuration at the
//!   deadline, on request, and when routerd dies or hangs.
//! * [`settle`] selects the configuration at every boot and closes an open transaction.
//!
//! Two more are for a person at the device and need no routerd: [`inspect`] only reads, and
//! [`taint`] records which side is right when the store and the live state came apart.
//!
//! [`keys`] has the Ed25519 keys: those of the operators who may approve a change, and the
//! one that the device signs its plans with. [`webauthn`] has the passkeys of operators.
//! [`provenance`] is the signed record of every confirm.
//!
//! All of it runs on simulated devices so far: the [simulated host](simulated_host) of the
//! tests, and the simulator mode of the daemon. Neither says anything about a real kernel.
//!
//! # Telemetry
//!
//! [`RouterdEngine::enable_telemetry`] adds [`telemetry`]: events and samples in bounded
//! buffers, sent as far as Core gives credit. The engine reports transactions, drift and
//! capabilities itself. Everything else comes from its caller.
//!
//! # What an adapter cannot do
//!
//! The engine checks the contract, the management policy and the cross-resource rules
//! itself. It also asks which port each management interface stands on, and refuses a
//! change of a resource that the adapter has no checker for. An adapter adds findings and
//! risk and cannot take any away.
//!
//! [`artifact`] checks the management policy again on a compiled nftables ruleset. That is
//! a library function so far: no adapter compiles one.

#![forbid(unsafe_code)]

pub mod adapter;
pub mod artifact;
pub mod canonical;
mod check;
pub mod confirm;
pub mod diff;
pub mod engine;
pub mod guard;
pub mod history;
pub mod host;
pub mod inspect;
pub mod keys;
mod net;
pub mod object;
pub mod policy;
pub mod provenance;
mod sections;
pub mod settle;
pub mod simulated_host;
pub mod simulator;
pub mod state_diff;
pub mod store;
pub mod taint;
pub mod telemetry;
pub mod webauthn;

/// A passkey for tests.
#[cfg(test)]
#[path = "../tests/common/authenticator.rs"]
mod authenticator;

pub use adapter::{Adapter, Context, Link, Probe, Shared, WriteAdapter};
pub use confirm::{CommitConfirm, ConfirmRules, Session};
pub use engine::{DevicePurpose, DeviceSigner, EngineConfig, ReplayLimits, RouterdEngine};
pub use guard::Guard;
pub use history::{History, StoredGeneration};
pub use host::Host;
pub use keys::{Approvers, PublicKey, SigningKey};
pub use policy::{LocalPolicy, ManagementPath};
pub use provenance::{Provenance, SignedProvenance};
pub use routerd_protocol::results;
pub use simulated_host::SimulatedHost;
pub use simulator::{Profile, SimulatorAdapter, SimulatorSigner};
pub use store::Store;
pub use telemetry::TelemetryStreams;
pub use webauthn::Passkey;
