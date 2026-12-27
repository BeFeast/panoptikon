//! The Linux adapters on recorded output, on the host that runs the tests, and the write adapter
//! on a host in a temporary directory.
//!
//! The files in `tests/fixtures` are real output of `ip` 6.19 and `nft` 1.1.6 from an
//! unprivileged network namespace with documentation addresses.

mod core;
mod engine;
mod firewall;
mod live;
mod machine;
mod observe;
mod support;
mod write;
