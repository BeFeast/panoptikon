//! Decision engine of the **planned** `panoptikon-routerd`, with a simulated device.
//!
//! [`RouterdEngine`] owns generation numbers, replay protection and `config.plan`. It
//! performs no I/O: the caller passes requests and the device uptime, and an
//! [`Adapter`] describes the platform. Nothing here needs a privilege, and no daemon
//! uses the crate yet.
//!
//! # No write path
//!
//! A change needs the commit-confirm guard, which does not exist yet. Until it does:
//!
//! * [`RouterdEngine::handle`] refuses `tx.stage`, `tx.apply`, `tx.confirm` and
//!   `tx.revert` with `write_blocked`, and the capability report lists no `tx.*`.
//! * [`Adapter`] has no function that changes a device, so the engine cannot call one.
//! * No function moves the last-known-good generation. It comes from the [`History`]
//!   the engine starts with.
//!
//! [`RouterdEngine::stage`] and [`RouterdEngine::abandon`] are the in-process half of
//! a transaction, for the commit-confirm engine to build on. They allocate a number,
//! keep a candidate in memory and never touch the packet path.
//!
//! # What an adapter cannot do
//!
//! The engine checks the contract, the management policy and the cross-resource rules
//! itself. An adapter adds findings and risk and cannot take any away.

#![forbid(unsafe_code)]

pub mod adapter;
pub mod canonical;
mod check;
pub mod diff;
pub mod engine;
pub mod history;
mod net;
pub mod policy;
pub mod results;
mod sections;
pub mod simulator;

pub use adapter::{Adapter, Context, Probe};
pub use engine::{DeviceSigner, EngineConfig, ReplayLimits, RouterdEngine};
pub use history::{History, StoredGeneration};
pub use policy::{LocalPolicy, ManagementPath};
pub use simulator::{Profile, SimulatorAdapter, SimulatorSigner};
