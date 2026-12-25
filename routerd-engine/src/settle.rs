//! The settle step: which configuration a device boots.
//!
//! It runs once, before the network and every daemon. It needs no clock, no network, no
//! Core and no boot ID. The only thing it asks is which generation the LKG slot names.
//!
//! An open transaction ends here. If the slot names its candidate, the power went after
//! the commit point and the change stays. Otherwise it is reverted.

use routerd_protocol::transaction::EndReason;

use crate::adapter::WriteAdapter;
use crate::host::{File, Host, StoreFault, Target};
use crate::store::{Active, BootOk, Decision, Image, Store};

/// Why the device starts with the recovery profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryReason {
    /// Neither slot is usable.
    NoLkg,
    /// The LKG artifact and its copy are both damaged, or the copy is and only it had the
    /// platform sections that an open candidate took over.
    ArtifactDamaged,
    /// The store failed in a way that leaves the boot configuration in doubt.
    Store(StoreFault),
    /// The management interface is not the one local policy names.
    ManagementMissing,
    /// No settle step of this boot has selected a configuration.
    NotSettled,
    /// A newer generation is the LKG by now, so this is no boot.
    StaleSelection,
    /// A change was started since the boot and is not decided, or nobody can tell.
    ChangeOpen,
}

/// The two states a device can boot into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SafeState {
    /// S1: this image of the LKG is what the network step loads.
    Lkg(Box<Image>),
    /// S2: no forwarding and no WAN, only management access.
    Recovery(RecoveryReason),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settled {
    pub state: SafeState,
    /// Outcome of the transaction that was open, if there was one.
    pub decided: Option<Decision>,
    /// A slot is damaged. If it was the newer one, the device boots the LKG before.
    pub slot_damaged: bool,
}

/// Run the settle step. It can be interrupted and repeated at any point.
///
/// `management_present` tells whether the interface for management was found by its
/// hardware identity.
pub fn settle(host: Box<dyn Host + Send>, management_present: bool) -> Settled {
    let mut store = Store::for_recovery(host);
    let mut settled = match select(&mut store) {
        Ok(settled) => settled,
        Err(reason) => Settled {
            state: SafeState::Recovery(reason),
            decided: None,
            slot_damaged: false,
        },
    };
    if !management_present && matches!(settled.state, SafeState::Lkg(_)) {
        settled.state = SafeState::Recovery(RecoveryReason::ManagementMissing);
    }
    if matches!(settled.state, SafeState::Recovery(_)) {
        // Without `boot-ok` the gated daemons do not start, so an error changes nothing.
        let _ = store.remove(File::BootOk);
        let _ = store.replace(File::Active, &Active::Recovery);
    }
    settled
}

fn select(store: &mut Store) -> Result<Settled, RecoveryReason> {
    let failed = RecoveryReason::Store;
    // tmpfs survives a restart of user space only, and nothing in it holds any more.
    for file in [
        File::BootOk,
        File::Active,
        File::GuardAck,
        File::RevertRequest,
        File::Taint,
        File::ResetRequest,
    ] {
        store.remove(file).map_err(failed)?;
    }
    let lkg = store.lkg().map_err(failed)?.ok_or(RecoveryReason::NoLkg)?;
    let tx = match store.tx() {
        Ok(None) => None,
        Ok(Some(tx)) => Some(Some(tx)),
        Err(StoreFault::Corrupt) => Some(None),
        Err(fault) => return Err(failed(fault)),
    };

    let edge = store.host().target() == Target::OpenWrt;
    // Before the transaction is closed, because this needs its copy of the sections
    // that the candidate took over.
    let taken = match &tx {
        Some(tx) => store.taken(tx.as_ref(), &lkg),
        None => Ok(Vec::new()),
    };
    let image = match &taken {
        Ok(taken) => store.restore_image(&lkg, taken),
        Err(fault) => Err(*fault),
    };
    let damaged = matches!(image, Err(StoreFault::Corrupt));
    let mut decided = None;
    if let Some(tx) = &tx {
        match store.close(tx.as_ref(), &lkg, EndReason::Reboot) {
            Ok(decision) => decided = decision,
            // `/etc/config` may still have the candidate, and the platform would load
            // it. On Linux the image below is all that gets loaded.
            Err(StoreFault::Corrupt) if damaged => {
                let decided = tx.as_ref().and_then(|tx| store.fail(tx).ok());
                return Ok(Settled {
                    state: SafeState::Recovery(RecoveryReason::ArtifactDamaged),
                    decided,
                    slot_damaged: lkg.other_damaged,
                });
            }
            Err(fault) if edge => return Err(failed(fault)),
            Err(_) => {}
        }
    }
    if image.is_ok() {
        // The machine was reset while an operator's decision was carried out.
        if let Err(fault) = store.finish_decision(&lkg) {
            // On Linux the image below is all that gets loaded. `/etc/config` may still have
            // what the decision was against, and then the LKG would not be what runs.
            if edge && !store.has_copy(&lkg).map_err(failed)? {
                return Err(failed(fault));
            }
        }
    }
    let image = image.map_err(|fault| match fault {
        StoreFault::Corrupt => RecoveryReason::ArtifactDamaged,
        fault => failed(fault),
    });
    let image = match image {
        // Without an open transaction `/etc/config` stays as it is. A difference may be
        // an emergency fix made on the console. routerd reports it as drift.
        Ok(_) if edge => store.boot_config().map_err(failed)?,
        Ok(image) => image,
        Err(reason) => {
            return Ok(Settled {
                state: SafeState::Recovery(reason),
                decided,
                slot_damaged: lkg.other_damaged,
            })
        }
    };
    let boot = BootOk {
        verify: !edge || tx.is_some(),
        taken: taken.unwrap_or_default(),
    };
    store
        .replace(File::Active, &Active::Generation(lkg.record.generation))
        .and_then(|()| store.replace(File::BootOk, &boot))
        .map_err(failed)?;
    Ok(Settled {
        state: SafeState::Lkg(Box::new(image)),
        decided,
        slot_damaged: lkg.other_damaged,
    })
}

/// What the last [`settle`] selected, for a network step in another process. It changes
/// nothing. The reason for a recovery profile is not stored, so that one is `NotSettled`.
///
/// Do not load anything for [`RecoveryReason::StaleSelection`] and
/// [`RecoveryReason::ChangeOpen`]: the device is running, and since the boot a confirm or an
/// operator has changed the LKG, or a change was started. The caller has the engine lock, so
/// that this stays true until it has loaded the image.
pub fn selected(host: Box<dyn Host + Send>) -> SafeState {
    let store = Store::for_recovery(host);
    match read_selection(&store) {
        Ok(image) => SafeState::Lkg(Box::new(image)),
        Err(reason) => SafeState::Recovery(reason),
    }
}

/// Whether a change may have been started since the last settle step. That step removes the
/// acknowledgement, and routerd changes nothing without a new one, so at a boot there is none.
///
/// `tx.json` alone does not tell: on a disk that takes no writes it can outlast the settle
/// step. But no change starts before the guard has compared the device with the LKG. So
/// before that it is an old one, which the LKG replaces, and after that it is a new one, also
/// if it cannot be read.
fn is_change_open(store: &Store, boot: Option<&BootOk>) -> bool {
    store.exists(File::GuardAck)
        || (boot.is_some_and(|boot| !boot.verify) && store.tx() != Ok(None))
}

fn read_selection(store: &Store) -> Result<Image, RecoveryReason> {
    let boot = store.read::<BootOk>(File::BootOk).ok().flatten();
    let active = store.read::<Active>(File::Active).ok().flatten();
    // Nothing starts in the recovery profile, and to load it again changes nothing.
    if active != Some(Active::Recovery) && is_change_open(store, boot.as_ref()) {
        return Err(RecoveryReason::ChangeOpen);
    }
    let (Some(boot), Some(Active::Generation(active))) = (boot, active) else {
        return Err(RecoveryReason::NotSettled);
    };
    let failed = |fault| match fault {
        StoreFault::Corrupt => RecoveryReason::ArtifactDamaged,
        fault => RecoveryReason::Store(fault),
    };
    let lkg = store.lkg().map_err(failed)?.ok_or(RecoveryReason::NoLkg)?;
    if lkg.record.generation != active {
        // A confirm or an operator can only bring a higher number. A lower one means that the
        // slot which was selected cannot be read any more.
        return Err(if lkg.record.generation > active {
            RecoveryReason::StaleSelection
        } else {
            RecoveryReason::NotSettled
        });
    }
    if store.host().target() == Target::OpenWrt {
        return store.boot_config().map_err(failed);
    }
    store.restore_image(&lkg, &boot.taken).map_err(failed)
}

/// The network step after [`settle`]: load what it selected. If this does not work, the
/// guard sees the difference and repeats it.
pub fn load<A: WriteAdapter>(settled: &Settled, adapter: &mut A) {
    match &settled.state {
        SafeState::Lkg(image) => {
            adapter.restore(image);
        }
        SafeState::Recovery(_) => adapter.enter_recovery(),
    }
}
