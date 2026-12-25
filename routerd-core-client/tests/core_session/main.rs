//! Core against the real engine on a simulated device, over framed sessions in memory.

#[path = "../../../routerd-engine/tests/engine/support.rs"]
#[allow(dead_code, unused_imports)]
mod base;
#[path = "../../../routerd-engine/tests/commit_confirm/support.rs"]
#[allow(dead_code, unused_imports)]
mod support;

mod link;
mod reconciliation;
mod sessions;
mod telemetry;
mod transactions;
