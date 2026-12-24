//! The local transport: who is let in, the socket file, sessions over real sockets, and a
//! whole change from Core to the engine.

#[path = "../../../routerd-engine/tests/engine/support.rs"]
#[allow(dead_code, unused_imports)]
mod base;
#[path = "../../../routerd-engine/tests/commit_confirm/support.rs"]
#[allow(dead_code, unused_imports)]
mod support;

mod change;
mod policy;
mod session;
mod setup;
mod socket;
