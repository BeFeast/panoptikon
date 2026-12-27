//! The settle step: which configuration a device boots.
//!
//! It runs once, before the network and every daemon. It needs no clock, no network, no
//! Core and no boot ID. The only thing it asks is which generation the LKG slot names.
//!
//! An open transaction ends here. If the slot names its candidate, the power went after
//! the commit point and the change stays. Otherwise it is reverted.
//!
//! The [network step](network_step) loads the result. Somebody can also start it by hand, and
//! then the device already runs. What to do in doubt is different: at a boot nothing is loaded
//! yet and the recovery profile is the answer, and a running device is left as it is. Only
//! [`File::Running`] and the acknowledgement of the guard tell which one it is. The order of
//! the changes on tmpfs:
//!
//! 1. The settle step removes both, before anything else.
//! 2. The network step writes `Running` after it has loaded something. If it ends before
//!    that, the next one still is the one of the boot.
//! 3. The guard writes `Running` before each acknowledgement, and routerd changes nothing
//!    without that. So `Running` stays when the change has ended, also if step 2 was cut short.
//!    It also writes it when it has verified the boot.

use routerd_protocol::transaction::EndReason;
use routerd_protocol::ProtocolError;

use crate::adapter::WriteAdapter;
use crate::host::{File, Host, StoreFault, Target};
use crate::store::{Active, BootOk, BootTransition, Decision, Image, Store};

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
    /// The device runs, and a change is not decided, or nobody can tell.
    ChangeOpen,
    /// The device runs, and what the boot selected cannot be read any more.
    RunningInDoubt,
}

/// The two states a device can boot into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SafeState {
    /// S1: this image of the LKG is what the network step loads.
    Lkg(Box<Image>),
    /// S2: no forwarding and no WAN, only management access.
    Recovery(RecoveryReason),
}

impl SafeState {
    /// Whether the device runs and has to stay as it is, so this is no state to load.
    pub fn is_refusal(&self) -> bool {
        matches!(
            self,
            Self::Recovery(
                RecoveryReason::ChangeOpen
                    | RecoveryReason::RunningInDoubt
                    | RecoveryReason::StaleSelection
            )
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settled {
    pub state: SafeState,
    /// Outcome of the transaction that was open, if there was one.
    pub decided: Option<Decision>,
    /// A slot is damaged. If it was the newer one, the device boots the LKG before.
    pub slot_damaged: bool,
    transition: Option<BootTransition>,
}

/// Run the settle step. It can be interrupted and repeated at any point.
///
/// `management_present` tells whether the interface for management was found by its
/// hardware identity.
pub fn settle(host: Box<dyn Host + Send>, management_present: bool) -> Settled {
    let mut store = Store::for_recovery(host);
    let mut settled = match select(&mut store, management_present) {
        Ok(settled) => settled,
        Err(reason) => Settled {
            state: SafeState::Recovery(reason),
            decided: None,
            slot_damaged: false,
            transition: None,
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

fn select(store: &mut Store, management_present: bool) -> Result<Settled, RecoveryReason> {
    let failed = RecoveryReason::Store;
    let previous = store
        .read::<BootOk>(File::BootOk)
        .ok()
        .flatten()
        .filter(|boot| boot.verify)
        .zip(store.read::<Active>(File::Active).ok().flatten());
    // tmpfs survives a restart of user space only, and nothing in it holds any more.
    for file in [
        File::Running,
        File::GuardAck,
        File::RevertRequest,
        File::Taint,
        File::ResetRequest,
    ] {
        store.remove(file).map_err(failed)?;
    }
    // A previous same-boot selection may be the only record left of a first takeover.
    // Keep it through a retry until its replacement is ready.
    if previous.is_none() {
        store.remove(File::BootOk).map_err(failed)?;
        store.remove(File::Active).map_err(failed)?;
    }
    let lkg = store.lkg().map_err(failed)?.ok_or(RecoveryReason::NoLkg)?;
    let previous = previous.and_then(|(boot, active)| {
        (active == Active::Generation(lkg.record.generation)).then_some(boot)
    });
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
        None => Ok(previous
            .as_ref()
            .map_or_else(Vec::new, |boot| boot.taken.clone())),
    };
    let image = match &taken {
        Ok(taken) => store.restore_image(&lkg, taken),
        Err(fault) => Err(*fault),
    };
    let verify = !edge || tx.is_some() || previous.is_some();
    let transition = match &tx {
        Some(tx) => {
            let known = match tx {
                Some(tx) => Some((tx.transaction_id.clone(), tx.generation)),
                None => store.journal().ok().and_then(|journal| {
                    journal
                        .undecided()
                        .map(|entry| (entry.transaction_id.clone(), entry.generation))
                }),
            };
            Some(match known {
                Some((id, generation)) if generation == lkg.record.generation => {
                    BootTransition::Confirm(id)
                }
                Some((id, _)) => BootTransition::Revert(Some(id)),
                None => BootTransition::Revert(None),
            })
        }
        None => previous.and_then(|boot| boot.transition),
    };
    let boot = BootOk {
        verify,
        taken: taken.unwrap_or_default(),
        transition,
    };
    let publish = |store: &mut Store| {
        store
            .replace(File::Active, &Active::Generation(lkg.record.generation))
            .and_then(|()| store.replace(File::BootOk, &boot))
            .map_err(failed)
    };
    let publish_before_close = !edge && tx.is_some() && image.is_ok() && management_present;
    if publish_before_close {
        // The image and its platform sections have been checked. Keep the selection on
        // tmpfs before close removes tx.json, also if close or settle is interrupted.
        publish(store)?;
    }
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
                    transition: None,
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
                transition: None,
            })
        }
    };
    if !publish_before_close && management_present {
        publish(store)?;
    }
    Ok(Settled {
        state: SafeState::Lkg(Box::new(image)),
        decided,
        slot_damaged: lkg.other_damaged,
        transition: boot.transition,
    })
}

/// What the last [`settle`] selected, for a network step in another process. It changes
/// nothing. The reason for a recovery profile is not stored, so that one is `NotSettled`.
///
/// Do not load anything if [`SafeState::is_refusal`] says so.
pub fn selected(host: Box<dyn Host + Send>) -> SafeState {
    selection(&Store::for_recovery(host))
}

fn selection(store: &Store) -> SafeState {
    match read_selection(store) {
        Ok(image) => SafeState::Lkg(Box::new(image)),
        Err(reason) => SafeState::Recovery(reason),
    }
}

/// The network step: load what [`settle`] has selected, unless the device runs and something
/// is open or in doubt. The caller has the engine lock, so that this stays true meanwhile.
///
/// Nothing was loaded if [`SafeState::is_refusal`] is true for the result.
pub fn network_step<A: WriteAdapter>(host: Box<dyn Host + Send>, adapter: &mut A) -> SafeState {
    let mut store = Store::for_recovery(host);
    let state = selection(&store);
    if !state.is_refusal() {
        let transition = store
            .read::<BootOk>(File::BootOk)
            .ok()
            .flatten()
            .filter(|boot| boot.verify)
            .and_then(|boot| boot.transition);
        put(&state, adapter, transition.as_ref());
        // Last, see the module. If this fails, the host says so and the guard makes up for it.
        let _ = store.replace(File::Running, &true);
    }
    state
}

fn read_selection(store: &Store) -> Result<Image, RecoveryReason> {
    let active = store.read::<Active>(File::Active).ok().flatten();
    if active == Some(Active::Recovery) {
        // Nothing starts in the recovery profile, and to load it again changes nothing.
        return Err(RecoveryReason::NotSettled);
    }
    // A file that cannot be read exists. The settle step could not have removed it.
    let is_acknowledged = store.exists(File::GuardAck);
    if !is_acknowledged && !store.exists(File::Running) {
        // A `tx.json` that is left could not be removed by the settle step, and the LKG
        // replaces that change.
        return read_image(store, active).map_err(|reason| match reason {
            // No change can be confirmed before that, so this is a boot and the slot is in
            // doubt. After it the device runs, and `Running` is what is missing.
            RecoveryReason::StaleSelection if is_unverified(store) => RecoveryReason::NotSettled,
            reason => reason,
        });
    }
    if is_acknowledged || store.tx() != Ok(None) {
        return Err(RecoveryReason::ChangeOpen);
    }
    read_image(store, active).map_err(|reason| match reason {
        RecoveryReason::StaleSelection => RecoveryReason::StaleSelection,
        _ => RecoveryReason::RunningInDoubt,
    })
}

/// Whether the guard still has to verify this boot.
fn is_unverified(store: &Store) -> bool {
    matches!(
        store.read::<BootOk>(File::BootOk),
        Ok(Some(BootOk { verify: true, .. }))
    )
}

/// The image of the LKG, if that is the one which was selected.
fn read_image(store: &Store, active: Option<Active>) -> Result<Image, RecoveryReason> {
    let boot = store.read::<BootOk>(File::BootOk).ok().flatten();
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

/// Leave the last-known-good configuration for the recovery profile now, on a device that runs.
/// It lasts until the next boot, and no change is accepted meanwhile. The caller has the engine
/// lock.
///
/// The guard looks at `active` before anything else, so from the first write on it restores
/// nothing any more. After an error the device may still run its configuration, and nothing may
/// be deleted that a boot needs to load it again.
pub fn enter_recovery<A: WriteAdapter>(
    host: Box<dyn Host + Send>,
    adapter: &mut A,
) -> Result<(), ProtocolError> {
    let mut store = Store::for_recovery(host);
    store.replace(File::Active, &Active::Recovery)?;
    store.remove(File::BootOk)?;
    adapter.enter_recovery()
}

/// Load what [`settle`] selected, in the same process. If this does not work, the guard sees
/// the difference and repeats it.
pub fn load<A: WriteAdapter>(settled: &Settled, adapter: &mut A) {
    put(&settled.state, adapter, settled.transition.as_ref());
}

fn put<A: WriteAdapter>(state: &SafeState, adapter: &mut A, transition: Option<&BootTransition>) {
    match state {
        SafeState::Lkg(image) => {
            match transition {
                Some(BootTransition::Revert(transaction)) => {
                    adapter.restore_transaction(image, transaction.as_ref())
                }
                Some(BootTransition::Confirm(transaction)) => {
                    adapter.transaction_committed(transaction);
                    adapter.restore(image)
                }
                None => adapter.restore(image),
            };
        }
        SafeState::Recovery(_) => {
            // The adapter reports an error. There is nothing else that could be loaded here.
            let _ = adapter.enter_recovery();
        }
    }
}
