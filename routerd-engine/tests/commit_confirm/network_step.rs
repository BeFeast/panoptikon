//! The network step at a boot and by hand. In doubt a boot ends in the recovery profile, and a
//! running device stays as it is.

use routerd_engine::guard::GuardState;
use routerd_engine::host::{File, Slot, Target};
use routerd_engine::settle::{network_step, settle, RecoveryReason, SafeState};
use routerd_engine::simulated_host::DiskFault;
use routerd_engine::{Guard, Host};
use routerd_protocol::desired_state::Resources;

use crate::support::*;
use crate::taint::Dying;

/// What can go wrong between the settle step and the network step, or on a running device.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Doubt {
    Hung,
    Unreadable,
    /// `tx.json` is there and nobody can read it.
    DamagedTx,
    BrokenTx,
    /// Both slots.
    DamagedSlots,
    /// The files of the settle step on tmpfs.
    NoSelection,
}

const DOUBTS: [Doubt; 6] = [
    Doubt::Hung,
    Doubt::Unreadable,
    Doubt::DamagedTx,
    Doubt::BrokenTx,
    Doubt::DamagedSlots,
    Doubt::NoSelection,
];

impl Doubt {
    fn cause(self, world: &World) {
        match self {
            Self::Hung => world.host.set_fault(Some(DiskFault::Hung)),
            Self::Unreadable => world.host.set_fault(Some(DiskFault::Unreadable)),
            Self::DamagedTx => world.host.edit(File::Tx, Some("damaged".to_owned())),
            Self::BrokenTx => world.host.break_file(Some(File::Tx)),
            Self::DamagedSlots => {
                for slot in Slot::ALL {
                    world.host.corrupt(File::Lkg(slot));
                }
            }
            Self::NoSelection => {
                let mut host = world.host.start_process();
                host.remove(File::BootOk).unwrap();
                host.remove(File::Active).unwrap();
            }
        }
    }
}

fn step(world: &mut World) -> SafeState {
    network_step(Box::new(world.host.start_process()), &mut world.live)
}

/// A boot up to the settle step. Nothing is configured yet.
fn settled(target: Target, open: bool) -> World {
    let mut world = World::new(target);
    if open {
        world.pending(100, &candidate(target, 1));
    }
    world.host.power_on();
    world.engine = None;
    world.guard = None;
    world.live.lock().reboot(Resources::default());
    let state = settle(Box::new(world.host.start_process()), true).state;
    assert!(matches!(state, SafeState::Lkg(_)));
    assert_eq!(world.host.peek(File::Running), None);
    world
}

#[test]
fn any_doubt_at_a_boot_ends_in_the_recovery_profile() {
    for target in TARGETS {
        for open in [false, true] {
            for doubt in DOUBTS {
                let what = format!("{target:?} {open} {doubt:?}");
                let mut world = settled(target, open);
                doubt.cause(&world);
                let state = step(&mut world);
                assert!(!state.is_refusal(), "{what}: {state:?}");
                // The settle step has closed every change, so `tx.json` says nothing here.
                if matches!(doubt, Doubt::DamagedTx | Doubt::BrokenTx) {
                    assert!(matches!(state, SafeState::Lkg(_)), "{what}: {state:?}");
                    assert!(world.runs(&base_doc(target)), "{what}");
                } else {
                    assert!(matches!(state, SafeState::Recovery(_)), "{what}");
                    assert!(world.live.lock().in_recovery(), "{what}");
                }
            }
        }
    }
}

#[test]
fn any_doubt_on_a_running_device_changes_nothing() {
    for target in TARGETS {
        for doubt in DOUBTS {
            // Right after the boot, after a change that has ended, and in one.
            for changes in 0..3 {
                let what = format!("{target:?} {doubt:?} {changes}");
                let mut world = World::new(target);
                if changes > 0 {
                    world.pending(100, &candidate(target, 1));
                }
                if changes == 1 {
                    world.tick(secs(WINDOW.into()));
                    world.converge();
                }
                let runs = if changes == 2 {
                    candidate(target, 1)
                } else {
                    base_doc(target)
                };
                assert!(world.runs(&runs));
                doubt.cause(&world);
                let state = step(&mut world);
                assert!(state.is_refusal(), "{what}: {state:?}");
                assert!(world.runs(&runs), "{what}");
                assert!(!world.live.lock().in_recovery(), "{what}");
            }
        }
    }
}

/// The device gets its configuration first, also if that is the recovery profile.
#[test]
fn the_running_file_is_written_after_the_load() {
    for target in TARGETS {
        for fault in [None, Some(DiskFault::Hung)] {
            let world = settled(target, false);
            world.host.set_fault(fault);
            let mut device = SlowDevice::before(File::Running, &world);
            network_step(Box::new(world.host.start_process()), &mut device);
            assert_eq!(world.live.lock().in_recovery(), fault.is_some());
            assert!(fault.is_some() || world.runs(&base_doc(target)));
            assert!(world.host.peek(File::Running).is_some());
        }
    }
}

/// The network step ends right before it writes that the device runs. The configuration is
/// loaded, and the next step still is the one of the boot. The first acknowledgement of a
/// change makes up for the missing file.
#[test]
fn a_network_step_that_ends_early_still_is_the_one_of_the_boot() {
    for target in TARGETS {
        let mut world = settled(target, false);
        let dying = Dying::before(1, world.host.start_process());
        network_step(Box::new(dying), &mut world.live);
        assert!(world.runs(&base_doc(target)), "loaded before it says so");
        assert_eq!(world.host.peek(File::Running), None);

        world.host.set_fault(Some(DiskFault::Hung));
        let state = step(&mut world);
        let hung = RecoveryReason::Store(routerd_engine::host::StoreFault::Hung);
        assert_eq!(state, SafeState::Recovery(hung), "{target:?}");
        assert!(world.live.lock().in_recovery());

        let mut world = settled(target, false);
        let dying = Dying::before(1, world.host.start_process());
        network_step(Box::new(dying), &mut world.live);
        world.start_guard();
        world.poll_guard();
        world.start_routerd().unwrap();
        world.pending(100, &candidate(target, 1));
        assert!(world.host.peek(File::Running).is_some());
        world.tick(secs(WINDOW.into()));
        world.converge();
        world.host.set_fault(Some(DiskFault::Hung));
        assert!(step(&mut world).is_refusal());
        assert!(world.runs(&base_doc(target)));
    }
}

/// The guard says that the device runs before it acknowledges, not after it.
#[test]
fn an_acknowledgement_is_never_there_without_the_running_file() {
    for target in TARGETS {
        for (left, running) in [(1, false), (2, true)] {
            let mut world = settled(target, false);
            let state = network_step(
                Box::new(Dying::before(1, world.host.start_process())),
                &mut world.live,
            );
            assert!(matches!(state, SafeState::Lkg(_)));
            world.start_guard();
            world.poll_guard();
            world.start_routerd().unwrap();
            let transaction = world.stage(100, &candidate(target, 1));
            let params = world.apply_request(&transaction);
            world.try_apply(&core(1), &params).unwrap();
            let host = world.host.start_process();
            let mut guard = Guard::new(
                world.live.clone(),
                Box::new(Dying::before(left, host.clone())),
            );
            assert_eq!(guard.poll().state, GuardState::Unready);
            assert!(!host.is_running());
            assert_eq!(world.host.peek(File::GuardAck), None);
            assert_eq!(world.host.peek(File::Running).is_some(), running);
        }
    }
}
