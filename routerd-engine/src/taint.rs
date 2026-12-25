//! The decision that only a person can make: the store names one configuration and the
//! device runs another.
//!
//! This happens when the storage hangs in a confirm. The guard brings the old configuration
//! back from memory and leaves a marker, and later the write of the confirm turns out to have
//! reached the disk. See [`guard`](crate::guard).
//!
//! [`resolve`] works without routerd and must not run next to one, because a running engine
//! would not learn of a new generation. It only records what is right. The rest is the check
//! of the guard after a boot: compare the live state with the last-known-good generation
//! (LKG), restore it if it differs, and remove the marker. So if this process ends early,
//! the guard finishes the work.

use std::fmt;

use routerd_protocol::common::Generation;
use serde::{Deserialize, Serialize};

use crate::adapter::WriteAdapter;
use crate::guard::{Guard, GuardState};
use crate::host::{File, Host, StoreFault, Target};
use crate::store::{Active, BootOk, Event, Image, Store, Taint, TaintDecision};

/// The side that is right.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Keep {
    /// The LKG in the store. It is loaded, as a reboot would do.
    Lkg,
    /// What the device runs. It becomes the LKG under a new number, and the packet path does
    /// not change.
    Running,
}

/// Why nothing was decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Another process has the engine lock.
    Busy,
    /// There is no marker.
    NotTainted,
    /// The guard closes the open transaction first.
    Open,
    /// The recovery profile is active, or no settle step has run.
    NotBooted,
    /// The LKG was chosen before, and it is not completely loaded yet.
    Unfinished,
    /// The device does not run the configuration from before the confirm.
    UnknownRunning,
    /// On OpenWrt the confirm has overwritten sections of the platform in `/etc/config`.
    PlatformSections,
    Store(StoreFault),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Busy => "routerd, the guard or a write that does not end has the engine lock",
            Self::NotTainted => "there is nothing to decide, the device is not tainted",
            Self::Open => "a transaction is open, the guard has to close it first",
            Self::NotBooted => "the device has not booted a last-known-good configuration",
            Self::Unfinished => {
                "the configuration of the store was chosen before and is still being loaded"
            }
            Self::UnknownRunning => {
                "the device does not run the configuration from before the confirm, so there \
                 is no stored generation to keep"
            }
            Self::PlatformSections => {
                "the change replaced configuration of the platform on the disk, and only the \
                 configuration of the store is complete"
            }
            Self::Store(fault) => return fault.fmt(f),
        })
    }
}

impl std::error::Error for Refusal {}

impl From<StoreFault> for Refusal {
    fn from(fault: StoreFault) -> Self {
        Self::Store(fault)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resolved {
    /// The LKG now.
    pub generation: Generation,
    /// Whether the live state was compared with it and the marker is gone. If not, the
    /// decision stands and the guard goes on.
    pub finished: bool,
}

/// Decide which side is right. After a [`Refusal`] other than [`Refusal::Store`] nothing has
/// changed. After a fault of the store the marker is still there, and this can be repeated
/// with either side.
///
/// If the two sides agree by now, both choices only remove the marker.
pub fn resolve<A: WriteAdapter>(
    adapter: A,
    host: Box<dyn Host + Send>,
    keep: Keep,
) -> Result<Resolved, Refusal> {
    // Not with the reserve, which is for a revert.
    let mut store = Store::new(host);
    if !store.host_mut().try_lock() {
        return Err(Refusal::Busy);
    }
    let decided = decide(&adapter, &mut store, keep);
    if decided.is_err() {
        store.host_mut().unlock();
    }
    let generation = decided?;
    // This process still has the lock. The guard gives it back.
    let report = Guard::new(adapter, store.into_host()).idle();
    Ok(Resolved {
        generation,
        finished: report.state == GuardState::Idle,
    })
}

/// Record the decision under the lock. Returns the LKG after it.
fn decide<A: WriteAdapter>(
    adapter: &A,
    store: &mut Store,
    keep: Keep,
) -> Result<Generation, Refusal> {
    let transaction_id = match store.read::<Taint>(File::Taint) {
        Ok(None) => return Err(Refusal::NotTainted),
        Ok(Some(taint)) => Some(taint.transaction_id),
        // It is a marker whatever is in it.
        Err(StoreFault::Corrupt) => None,
        Err(fault) => return Err(fault.into()),
    };
    match store.tx() {
        Ok(None) => {}
        Ok(Some(_)) | Err(StoreFault::Corrupt) => return Err(Refusal::Open),
        Err(fault) => return Err(fault.into()),
    }
    let (Ok(Some(boot)), Ok(Some(Active::Generation(_)))) = (
        store.read::<BootOk>(File::BootOk),
        store.read::<Active>(File::Active),
    ) else {
        return Err(Refusal::NotBooted);
    };
    let lkg = store.lkg()?.ok_or(StoreFault::Corrupt)?;
    let image = match store.artifact(&lkg) {
        Err(fault) if fault != StoreFault::Corrupt => return Err(fault.into()),
        image => image,
    };
    let agrees = image.as_ref().is_ok_and(|image| adapter.verify(image));

    let mut generation = lkg.record.generation;
    let adopts = keep == Keep::Running && !agrees;
    if adopts {
        // Part of the LKG may be loaded, and nobody can tell that from an edit.
        if boot.verify {
            return Err(Refusal::Unfinished);
        }
        let (_, document) = store.before(generation)?;
        let running = Image::managed(&document.resources);
        if !adapter.verify(&running) {
            return Err(Refusal::UnknownRunning);
        }
        let replaced = |image: &Image| image.kinds.iter().any(|k| !running.kinds.contains(k));
        if store.host().target() == Target::OpenWrt && !image.as_ref().is_ok_and(|i| !replaced(i)) {
            return Err(Refusal::PlatformSections);
        }
        store.ensure_reserve()?;
        let next = store.next_generation()?;
        store.allocate(next)?;
        store.write_generation(next, generation, &document)?;
        generation = next;
    } else {
        // It would end in the recovery profile.
        image?;
    }
    store.append(Event::TaintDecided(TaintDecision {
        transaction_id,
        keep,
        generation,
    }))?;
    if adopts {
        store.adopt(generation)?;
    }
    // From here on the guard finishes this. The sections of an earlier boot do not count.
    store.replace(
        File::BootOk,
        &BootOk {
            verify: true,
            taken: Vec::new(),
        },
    )?;
    Ok(generation)
}
