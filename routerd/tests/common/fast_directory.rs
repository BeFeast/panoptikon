//! Where the tests keep a store that somebody waits for.

use std::path::Path;

use tempfile::TempDir;

/// A temporary directory in memory if there is one. The guard takes a store for hung after a
/// second, and an ordinary `fsync` on the disk of a busy builder can need longer. A test that
/// wants a store to hang does that itself.
pub fn fast_directory() -> TempDir {
    let memory = Path::new("/dev/shm");
    tempfile::tempdir_in(memory).unwrap_or_else(|_| tempfile::tempdir().unwrap())
}
