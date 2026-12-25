//! routerd and the guard as real processes, without a privilege.
//!
//! The guard is the binary, or the same code over a store that blocks its I/O thread in the
//! kernel. routerd is this test program again, see [`worker`], because it has to stop at an
//! exact point. The daemon itself runs with a guard in the `daemon` tests.
//!
//! What this cannot show is `D` state: here `SIGKILL` always works at once. In its place a
//! foreign process keeps a handle of the lock. `tests/lab/p35_stalled_store.sh` is for the
//! real thing.

#[path = "../../../routerd-engine/tests/engine/support.rs"]
#[allow(dead_code, unused_imports)]
mod base;
#[path = "../common/fast_directory.rs"]
mod fast_directory;

mod lab;
mod place;
mod scenarios;
mod worker;
