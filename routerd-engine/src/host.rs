//! What routerd, the guard and the settle step share on one device: files, a lock, the
//! boot-scoped clock and the means to kill a stuck process.
//!
//! The engine, the guard and the settle step only call [`Host`]. An implementation does
//! the I/O. [`SimulatedHost`](crate::simulated_host::SimulatedHost) is the one for tests.

use std::fmt;
use std::time::Duration;

use routerd_protocol::common::{Generation, ResourceKind, Uuid};
use routerd_protocol::{ErrorCode, ProtocolError};

/// One of the two last-known-good records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    pub const ALL: [Self; 2] = [Self::A, Self::B];
}

/// Every file the commit-confirm code uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum File {
    /// `epoch` and `head`: the store epoch and the highest allocated generation.
    Head,
    Document(Generation),
    Artifact(Generation),
    /// Written last. A generation without it is incomplete.
    Manifest(Generation),
    /// Who confirmed it. Written after the confirm, see [`provenance`](crate::provenance).
    Provenance(Generation),
    Lkg(Slot),
    LkgCopy,
    /// The open transaction.
    Tx,
    /// The only file that is appended to.
    Journal,
    /// Space that is given up when the disk is full and a revert has to be recorded.
    Reserve,
    /// `/etc/config/<resource>` on OpenWrt, which the platform boots from.
    Uci(ResourceKind),

    // The rest is on tmpfs and gone after a reboot.
    /// The generation in use, or the recovery profile.
    Active,
    BootOk,
    GuardAck,
    /// Wakes the guard. It also carries a revert that the disk did not accept.
    RevertRequest,
    /// The live state was restored without the store. Blocks every write.
    Taint,
    /// The guard asks for a reset of the machine. See [`guard`](crate::guard).
    ResetRequest,
    /// The device runs: the network step of this boot has loaded something, or a change was
    /// acknowledged since. The settle step removes it. See [`settle`](crate::settle).
    Running,
}

impl File {
    /// Whether the file is on tmpfs.
    pub fn is_runtime(self) -> bool {
        matches!(
            self,
            Self::Active
                | Self::BootOk
                | Self::GuardAck
                | Self::RevertRequest
                | Self::Taint
                | Self::ResetRequest
                | Self::Running
        )
    }
}

/// Why a file operation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreFault {
    Full,
    ReadOnly,
    /// The operation did not return.
    ///
    /// The guard and the settle step do their I/O so that they can give up waiting.
    /// routerd cannot: it is in `D` state and runs no further instruction, so
    /// [`RouterdEngine`](crate::RouterdEngine) stops for good when it sees this.
    Hung,
    /// The content fails its checksum or does not decode.
    Corrupt,
    /// The calling process does not run any more.
    Dead,
}

impl StoreFault {
    /// Whether the process that got this fault cannot go on.
    pub(crate) fn is_fatal(self) -> bool {
        matches!(self, Self::Hung | Self::Dead)
    }
}

impl fmt::Display for StoreFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Full => "the store is full",
            Self::ReadOnly => "the store refuses access",
            Self::Hung => "the store does not answer",
            Self::Corrupt => "a stored record is damaged",
            Self::Dead => "the process has ended",
        })
    }
}

impl std::error::Error for StoreFault {}

impl From<StoreFault> for ProtocolError {
    fn from(fault: StoreFault) -> Self {
        Self::new(ErrorCode::StoreUnavailable, fault.to_string())
    }
}

/// Crash points of the design. Each one is right **after** the named write or action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CrashPoint {
    /// `head` has the new number.
    K1,
    /// The generation and its manifest.
    K2,
    /// Journal: `validated`.
    K3,
    /// `tx.json`, phase `applying`.
    K4,
    /// The guard has acknowledged.
    K5,
    /// An apply step, counted from 0.
    K6(usize),
    /// `tx.json`, phase `applied`.
    K7,
    /// The last-known-good slot names the candidate. This is the commit point.
    K8,
    /// Second artifact copy, journal `confirmed`, `tx.json` removed.
    K9,
}

/// Which way the device boots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Daemons read their configuration through the `active` link on tmpfs.
    Linux,
    /// The platform boots from `/etc/config`, so a pending candidate is written there.
    OpenWrt,
}

/// The device as one process sees it.
pub trait Host {
    fn target(&self) -> Target;

    /// Content of a file, `None` if there is none.
    ///
    /// An implementation returns only what is durable: it syncs a file and its
    /// directory before it reads, so that a value in the page cache decides nothing.
    fn read(&self, file: File) -> Result<Option<String>, StoreFault>;

    /// Replace a file in one step: temporary file, `fsync`, `rename`, `fsync` of the
    /// directory. A crash leaves the old content or the new one. The new content is
    /// durable when this returns `Ok`.
    fn replace(&mut self, file: File, content: &str) -> Result<(), StoreFault>;

    /// Append and sync. A crash can leave a part of `text`.
    fn append(&mut self, file: File, text: &str) -> Result<(), StoreFault>;

    /// Remove a file durably. A file that does not exist is no error.
    fn remove(&mut self, file: File) -> Result<(), StoreFault>;

    /// Persistent files that exist.
    fn list(&self) -> Result<Vec<File>, StoreFault>;

    /// `flock(LOCK_EX | LOCK_NB)` on the engine lock. `true` if this process holds it
    /// afterwards. The kernel releases it when the process has ended, and not before.
    fn try_lock(&mut self) -> bool;
    fn unlock(&mut self);
    fn holds_lock(&self) -> bool;

    /// `SIGKILL` for routerd and its children. A process in `D` state stays, with its
    /// lock, until its system call returns.
    fn kill_routerd(&mut self);

    fn boot_id(&self) -> Uuid;
    /// `CLOCK_BOOTTIME`. `None` if it cannot be read, and there is no other clock.
    fn boottime(&self) -> Option<Duration>;
    /// Wall time in milliseconds, for people who read the journal. The store writes it
    /// there and nothing else asks for it.
    fn wall_clock(&self) -> Option<i64>;

    /// The guard needs the store and may take longer for it than otherwise. It has the engine
    /// lock, and either no transaction is open, so no deadline can pass meanwhile, or a revert
    /// is due and nothing in memory could be restored sooner.
    fn needs_time(&mut self) {}

    /// Failpoint for tests. An error means that the process ended here.
    fn reached(&mut self, _point: CrashPoint) -> Result<(), StoreFault> {
        Ok(())
    }
}
