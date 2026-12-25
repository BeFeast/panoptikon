//! The **planned** `panoptikon-routerd` daemon: transports, sessions and engine in one
//! process.
//!
//! **It cannot change a host.** It runs with one of two devices, see [`cli::Mode`]:
//!
//! * `simulator` is a device in memory with commit-confirm. Only its store is real: files
//!   in the state directory.
//! * `linux-readonly` reads the host it runs on. It has no write path, and it answers
//!   every operation that changes something with `operation_unsupported`.
//!
//! The parts:
//!
//! * [`cli`] turns the command line into a checked [`cli::Config`].
//! * [`state`] has the state directory and the files of the commit-confirm store, and
//!   [`files`] is how it opens them.
//! * [`device`] has the engine, and in the simulator the guard too.
//! * [`server`] runs the sessions and the clock of the device.
//! * [`reader`] reads the host in a thread of its own, within a deadline.
//! * [`remote`] dials Core over mutual TLS.
//!
//! # What is not here
//!
//! * In the simulator the guard is part of this process, and a restart of the process is
//!   a reboot of the device. Neither says anything about the separate guard and the boot
//!   units that a real device needs.
//! * `admin.sock` and `ctl`, enrollment and renewal of certificates, a device key (plans
//!   have the label of the simulator in place of a signature) and
//!   `core_instance_conflict`.
//! * The clock state in `hello` is always `synced`. A device without a valid clock
//!   therefore refuses the certificate of Core. It never skips the check.

#![forbid(unsafe_code)]

pub mod cli;
pub mod clock;
pub mod device;
pub mod files;
pub mod random;
pub mod reader;
pub mod remote;
pub mod server;
pub mod state;

/// Documents and requests of the engine tests.
#[cfg(test)]
#[path = "../../routerd-engine/tests/engine/support.rs"]
#[allow(dead_code, unused_imports)]
mod base;
