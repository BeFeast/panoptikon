//! The Linux adapter on recorded output and on the host that runs the tests.
//!
//! The files in `tests/fixtures` are real output of `ip` 6.19 and `nft` 1.1.6 from an
//! unprivileged network namespace with documentation addresses.

mod core;
mod engine;
mod live;
mod observe;
mod support;
