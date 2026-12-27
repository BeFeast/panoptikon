//! The binary as a child process, with Core on a real socket.

#[path = "../../../routerd-engine/tests/common/authenticator.rs"]
#[allow(dead_code)]
mod authenticator;
#[path = "../../../routerd-engine/tests/engine/support.rs"]
#[allow(dead_code, unused_imports)]
mod base;
#[path = "../common/fast_directory.rs"]
mod fast_directory;
#[path = "../../../routerd-transport/tests/transport/setup.rs"]
#[allow(dead_code, unused_imports)]
mod setup;
#[path = "../../../routerd-engine/tests/commit_confirm/support.rs"]
#[allow(dead_code, unused_imports)]
mod support;

mod admin;
mod conformance;
mod core;
mod daemon;
mod guarded;
mod linux;
mod p31;
mod p34;
mod probe;
mod process;
mod remote;
mod signer;
mod simulator;
mod site;
