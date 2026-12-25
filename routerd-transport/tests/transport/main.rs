//! Both transports: who is let in, sessions over real sockets and a whole change from Core
//! to the engine. `conformance` lists what has to be the same for both.

#[path = "../../../routerd-engine/tests/engine/support.rs"]
#[allow(dead_code, unused_imports)]
mod base;
#[path = "../../../routerd-engine/tests/commit_confirm/support.rs"]
#[allow(dead_code, unused_imports)]
mod support;

mod change;
mod conformance;
mod enroll;
mod policy;
mod remote;
mod renew;
mod session;
mod setup;
mod site;
mod socket;
