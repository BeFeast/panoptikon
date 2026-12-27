//! The **planned** `panoptikon-routerd` daemon with transports, sessions and engine, and
//! the **planned** `panoptikon-guard` that reverts what it does.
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
//! * [`co_located`] has what a confirm needs in addition if Core runs on the device.
//!
//! With `--runtime-dir` the simulated device belongs to several processes, as a real one
//! would. The guard then works without routerd and against a routerd that is stuck:
//!
//! * [`guard_process`] has the steps of `panoptikon-guard`: `settle`, `net`, `run` and
//!   `check`.
//! * [`process_host`] has the files, the lock, the clock and the boot of the kernel.
//! * [`store_io`] gives up on storage that hangs, and [`fence`] kills the right routerd.
//! * [`shared_device`] is the simulated device in a file.
//! * [`ctl`] shows such a device and decides about a tainted one while routerd is stopped. With
//!   a running routerd it is the console of any device, see [`online`]: it shows the open change
//!   and confirms or reverts it over `admin.sock`, which only UID 0 can use. It also has the keys of the approvers, with or without `--runtime-dir`, and it makes and
//!   imports a [`backup`] and resets the device to nothing.
//!
//! `panoptikon-signer` is a program for the operator and not for the device: [`signer`] checks a
//! plan that a device has signed, shows it and signs an approval. It opens no connection.
//!
//! # What is not here
//!
//! * Without `--runtime-dir` the guard is part of the daemon, and a restart of the daemon is
//!   a reboot of the device. That says nothing about a separate guard.
//! * A watchdog. If the guard cannot restore the live state, it says so in its log.
//! * Proof on storage that really hangs. The tests of this crate let the I/O thread wait in
//!   the kernel and keep the lock taken. `tests/lab/p35_stalled_store.sh` is for a routerd
//!   in `D` state, in a VM that can be thrown away.
//! * The keys, the local policy and `resolve` over `admin.sock`. They need `ctl --offline` still.
//! * Enrollment and renewal of certificates, and `core_instance_conflict`.
//! * The page that asks for a passkey, and anything that carries a request from Core to the
//!   signer and the approval back. For now an operator copies the files.
//! * A command that stores the local policy or fills a secret slot. [`co_located`] takes a policy
//!   from a file, for the simulator, and [`state`] says which files `ctl` looks at.
//! * An apply of an imported document by `ctl`. Core stages it by its number.
//! * A device key without `--state-dir`. The plans of `linux-readonly` then have the label of
//!   the simulator in place of a signature.
//! * The clock state in `hello` is always `synced`. A device without a valid clock
//!   therefore refuses the certificate of Core. It never skips the check.

#![forbid(unsafe_code)]

pub mod backup;
pub mod cli;
pub mod clock;
pub mod co_located;
pub mod ctl;
pub mod device;
pub mod exact;
pub mod fence;
pub mod files;
pub mod guard_process;
pub mod online;
pub mod process_host;
pub mod random;
pub mod reader;
pub mod remote;
pub mod server;
pub mod shared_device;
pub mod signer;
pub mod state;
pub mod store_io;

#[cfg(test)]
#[path = "../tests/common/fast_directory.rs"]
mod fast_directory;

/// Documents and requests of the engine tests.
#[cfg(test)]
#[path = "../../routerd-engine/tests/engine/support.rs"]
#[allow(dead_code, unused_imports)]
mod base;

/// Certificates and connections of the transport tests.
#[cfg(test)]
#[path = "../../routerd-transport/tests/transport/setup.rs"]
#[allow(dead_code, unused_imports)]
mod setup;

/// Where [`setup`] looks for the IDs.
#[cfg(test)]
mod support {
    pub use crate::base::uuid;
}

/// A passkey of the engine tests.
#[cfg(test)]
#[path = "../../routerd-engine/tests/common/authenticator.rs"]
#[allow(dead_code)]
mod authenticator;
