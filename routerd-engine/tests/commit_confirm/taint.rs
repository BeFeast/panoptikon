//! A person decides which configuration is right after a store that hung.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use routerd_engine::confirm::ConfirmRules;
use routerd_engine::host::{CrashPoint, File, Host, Slot, StoreFault, Target};
use routerd_engine::inspect::{inspect, Inspection};
use routerd_engine::settle::{selected, settle, RecoveryReason, SafeState};
use routerd_engine::simulated_host::{DiskFault, Landed};
use routerd_engine::store::Event;
use routerd_engine::taint::{resolve, Keep, Refusal, Resolved};
use routerd_engine::{Guard, History, SimulatedHost, Store};
use routerd_protocol::common::{ResourceKind, Uuid};
use routerd_protocol::desired_state::Resources;
use routerd_protocol::telemetry::WriteBlock;
use routerd_protocol::transaction::{Phase, TransactionState};

use crate::storage::{confirm_at_the_console, first_change, hang_in_confirm, two_confirmed};
use crate::support::*;

const SIDES: [Keep; 2] = [Keep::Lkg, Keep::Running];

/// The store names the candidate as generation 2, the device runs generation 1, and routerd
/// is stopped.
fn landed(target: Target) -> World {
    let mut world = hang_in_confirm(target);
    world.host.recover(true);
    world.engine = None;
    world.converge();
    world.kill_routerd();
    assert_eq!(world.lkg(), 2);
    assert!(world.runs(&base_doc(target)));
    assert!(world.host.peek(File::Taint).is_some());
    world
}

fn choose(world: &World, keep: Keep) -> Result<Resolved, Refusal> {
    let host = world.host.start_process();
    let result = resolve(world.live.clone(), Box::new(host.clone()), keep);
    host.kill();
    result
}

fn look(world: &World) -> Inspection {
    let host = world.host.start_process();
    let found = inspect(
        &world.live,
        &Store::new(Box::new(host.clone())),
        &ConfirmRules::default(),
    );
    host.kill();
    found
}

fn unknown(found: &Inspection) -> Vec<&str> {
    found.unknown.iter().map(|unknown| unknown.what).collect()
}

/// Every file that decides something.
fn files(world: &World) -> Vec<Option<String>> {
    let mut files = vec![
        File::Head,
        File::Lkg(Slot::A),
        File::Lkg(Slot::B),
        File::LkgCopy,
        File::Tx,
        File::Journal,
        File::Reserve,
        File::Active,
        File::BootOk,
        File::Taint,
    ];
    for number in 0..5 {
        let number = generation(number);
        files.extend([
            File::Document(number),
            File::Artifact(number),
            File::Manifest(number),
        ]);
    }
    files.extend(ResourceKind::ALL.map(File::Uci));
    files
        .into_iter()
        .map(|file| world.host.peek(file))
        .collect()
}

/// What a network step would do now. `None` if it leaves the device alone.
fn selection(world: &World) -> Option<SafeState> {
    let host = world.host.start_process();
    let state = selected(Box::new(host.clone()));
    host.kill();
    (!state.is_refusal()).then_some(state)
}

/// A network step loads the LKG or nothing.
fn assert_selection(world: &World, what: &str) {
    let state = selection(world);
    assert!(matches!(state, None | Some(SafeState::Lkg(_))), "{what}");
}

/// Store, live state and marker agree, also after a boot, and the next change works.
fn assert_agreement(world: &mut World, what: &str) {
    assert_eq!(world.host.peek(File::Taint), None, "{what}");
    assert!(
        matches!(selection(world), Some(SafeState::Lkg(_))),
        "{what}: a network step loads the LKG"
    );
    assert!(world.journal().intact, "{what}");
    world.converge();
    world.assert_at_rest();
    let lkg = world.lkg();
    world.host.cut_power();
    world.converge();
    world.assert_at_rest();
    assert_eq!(world.lkg(), lkg, "{what}");
    let next = world.pending(110, &candidate(world.target, 2));
    assert_eq!(next.base_generation, generation(lkg), "{what}");
    world.confirm(&next).unwrap();
    world.converge();
    world.assert_at_rest();
    assert!(world.runs(&candidate(world.target, 2)), "{what}");
}

#[test]
fn both_decisions_end_the_disagreement() {
    for target in TARGETS {
        for (keep, doc, lkg) in [
            (Keep::Lkg, candidate(target, 1), 2),
            (Keep::Running, base_doc(target), 3),
        ] {
            let mut world = landed(target);
            let resolved = choose(&world, keep).unwrap();
            assert!(resolved.finished);
            assert_eq!(resolved.generation, generation(lkg));
            assert_eq!(world.lkg(), lkg);
            assert!(!world.host.is_locked());
            // The guard that was there all the time has nothing left to do.
            for _ in 0..5 {
                world.tick(secs(1));
            }
            assert!(world.runs(&doc), "{target:?} {keep:?}");
            let events: Vec<Event> = world
                .journal()
                .entries
                .into_iter()
                .map(|e| e.event)
                .collect();
            assert!(matches!(
                &events[events.len() - 2..],
                [Event::TaintDecided(a), Event::TaintResolved(b)]
                    if a == b && a.keep == keep && a.transaction_id == Some(uuid(100))
            ));
            assert_agreement(&mut world, &format!("{target:?} {keep:?}"));
            // The new generation stays a confirmed one when it is not the LKG any more.
            let history = world.store().history().unwrap();
            let kept = history
                .generations
                .iter()
                .find(|g| g.generation == generation(lkg));
            assert_eq!(kept.unwrap().state, TransactionState::Confirmed);
        }
    }
}

/// A process with one fault.
pub struct Dying {
    host: SimulatedHost,
    /// It ends at the change with this number, on disk or on tmpfs.
    left: Option<usize>,
    /// Whether the last change still happens.
    after: bool,
    /// This file cannot be read once `since` was written, or from the start.
    unreadable: Option<(File, Option<File>)>,
    /// How often the guard asked for more time.
    more_time: Arc<AtomicUsize>,
    /// Stop before the first try to get the lock: say so, and wait.
    pause: Option<(Sender<()>, Receiver<()>)>,
}

impl Dying {
    /// It ends right before the change with this number.
    pub fn before(number: usize, host: SimulatedHost) -> Self {
        Self {
            left: Some(number),
            ..Self::new(host)
        }
    }

    fn new(host: SimulatedHost) -> Self {
        Self {
            host,
            left: None,
            after: false,
            unreadable: None,
            more_time: Arc::default(),
            pause: None,
        }
    }

    fn change(
        &mut self,
        change: impl FnOnce(&mut SimulatedHost) -> Result<(), StoreFault>,
    ) -> Result<(), StoreFault> {
        let Some(left) = &mut self.left else {
            return change(&mut self.host);
        };
        *left = left.saturating_sub(1);
        if *left > 0 {
            return change(&mut self.host);
        }
        if self.after {
            change(&mut self.host)?;
        }
        self.host.kill();
        Err(StoreFault::Dead)
    }
}

impl Host for Dying {
    fn target(&self) -> Target {
        self.host.target()
    }
    fn read(&self, file: File) -> Result<Option<String>, StoreFault> {
        if self.unreadable == Some((file, None)) {
            return Err(StoreFault::ReadOnly);
        }
        self.host.read(file)
    }
    fn replace(&mut self, file: File, content: &str) -> Result<(), StoreFault> {
        self.change(|host| host.replace(file, content))?;
        if let Some((_, since)) = &mut self.unreadable {
            if *since == Some(file) {
                *since = None;
            }
        }
        Ok(())
    }
    fn append(&mut self, file: File, text: &str) -> Result<(), StoreFault> {
        self.change(|host| host.append(file, text))
    }
    fn remove(&mut self, file: File) -> Result<(), StoreFault> {
        self.change(|host| host.remove(file))
    }
    fn list(&self) -> Result<Vec<File>, StoreFault> {
        self.host.list()
    }
    fn try_lock(&mut self) -> bool {
        if let Some((paused, go)) = self.pause.take() {
            paused.send(()).unwrap();
            go.recv().unwrap();
        }
        self.host.try_lock()
    }
    fn unlock(&mut self) {
        self.host.unlock();
    }
    fn holds_lock(&self) -> bool {
        self.host.holds_lock()
    }
    fn kill_routerd(&mut self) {
        self.host.kill_routerd();
    }
    fn boot_id(&self) -> Uuid {
        self.host.boot_id()
    }
    fn boottime(&self) -> Option<Duration> {
        self.host.boottime()
    }
    fn wall_clock(&self) -> Option<i64> {
        self.host.wall_clock()
    }
    fn needs_time(&mut self) {
        assert!(self.host.holds_lock(), "a change could start meanwhile");
        assert_eq!(self.host.peek(File::Tx), None, "a deadline could pass");
        self.more_time.fetch_add(1, Ordering::Relaxed);
    }
}

/// End the process of a decision at the change with this number. `false` if it needed fewer.
fn die_at(world: &World, keep: Keep, number: usize, after: bool) -> bool {
    let host = world.host.start_process();
    let dying = Dying {
        left: Some(number),
        after,
        ..Dying::new(host.clone())
    };
    let _ = resolve(world.live.clone(), Box::new(dying), keep);
    let died = !host.is_running();
    host.kill();
    died
}

/// The process of the decision ends at every change that it makes. The guard goes on, and
/// the operator can repeat the decision or make the other one.
#[test]
fn a_decision_survives_a_crash_at_every_change() {
    for target in TARGETS {
        for keep in SIDES {
            for after in [false, true] {
                for again in SIDES {
                    let mut finished_by_guard = 0;
                    let mut changes = 0;
                    for number in 1.. {
                        let what = format!("{target:?} {keep:?} {after} {again:?} {number}");
                        let mut world = landed(target);
                        if !die_at(&world, keep, number, after) {
                            break;
                        }
                        changes += 1;
                        assert_selection(&world, &what);
                        for _ in 0..5 {
                            world.tick(secs(1));
                        }
                        if world.host.peek(File::Taint).is_some() {
                            // Nothing changed on the device that nobody asked for.
                            assert!(world.runs(&base_doc(target)), "{what}");
                            let resolved = choose(&world, again);
                            assert!(resolved.is_ok_and(|r| r.finished), "{what}");
                        } else {
                            finished_by_guard += 1;
                        }
                        if keep == again {
                            let doc = match keep {
                                Keep::Lkg => candidate(target, 1),
                                Keep::Running => base_doc(target),
                            };
                            assert!(world.runs(&doc), "{what}");
                        }
                        assert_agreement(&mut world, &what);
                    }
                    assert!(changes >= 5, "{changes} changes");
                    assert!(finished_by_guard >= 2, "{finished_by_guard}");
                }
            }
        }
    }
}

/// The power goes in every write to the disk. The boot follows the slot, as always.
#[test]
fn a_decision_survives_a_power_cut_in_every_write() {
    for target in TARGETS {
        for keep in SIDES {
            for torn in [Landed::Old, Landed::New, Landed::Torn] {
                let mut slots = Vec::new();
                for number in 1.. {
                    let what = format!("{target:?} {keep:?} {torn:?} {number}");
                    let mut world = landed(target);
                    world.host.cut_at_write(number, torn);
                    let _ = choose(&world, keep);
                    if world.host.is_powered() {
                        break;
                    }
                    world.converge();
                    world.assert_at_rest();
                    let lkg = world.lkg();
                    let doc = match lkg {
                        2 => candidate(target, 1),
                        3 => base_doc(target),
                        other => panic!("{what}: generation {other}"),
                    };
                    assert!(world.runs(&doc), "{what}");
                    // The journal names the side that took effect.
                    let events = world.journal().entries.into_iter().map(|entry| entry.event);
                    let decisions: Vec<Event> = events
                        .filter(|event| {
                            matches!(event, Event::TaintDecided(_) | Event::TaintResolved(_))
                        })
                        .collect();
                    if !decisions.is_empty() {
                        let side = if lkg == 3 { Keep::Running } else { Keep::Lkg };
                        assert!(
                            matches!(
                                decisions.last(),
                                Some(Event::TaintResolved(d))
                                    if d.keep == side && d.generation == generation(lkg)
                            ),
                            "{what}: {decisions:?}"
                        );
                    }
                    slots.push(lkg);
                    assert_agreement(&mut world, &what);
                }
                assert!(slots.is_sorted() && slots.contains(&2), "{slots:?}");
                assert_eq!(slots.contains(&3), keep == Keep::Running, "{slots:?}");
            }
        }
    }
}

/// The process ends in the middle of loading the LKG. What runs then is neither side.
#[test]
fn a_half_loaded_configuration_is_finished_by_the_guard() {
    for target in TARGETS {
        let mut world = landed(target);
        world.kill_guard();
        world.live.lock().faults_mut().ignore = Some(ResourceKind::FirewallNat);
        let resolved = choose(&world, Keep::Lkg).unwrap();
        assert!(!resolved.finished);
        assert!(!world.runs(&base_doc(target)) && !world.runs(&candidate(target, 1)));
        let found = look(&world);
        assert_eq!(found.running.unwrap().generation, None);
        assert_eq!(found.write_block.unwrap().code, WriteBlock::RestoreFailed);
        assert_eq!(choose(&world, Keep::Running), Err(Refusal::Unfinished));
        world.live.lock().faults_mut().ignore = None;
        world.start_guard();
        world.poll_guard();
        assert!(world.runs(&candidate(target, 1)));
        assert_eq!(world.lkg(), 2);
        assert_agreement(&mut world, &format!("{target:?}"));
    }
}

/// A refusal changes nothing.
#[test]
fn a_decision_is_refused_while_it_makes_no_sense() {
    for target in TARGETS {
        for keep in SIDES {
            let refused = |world: &World, why: Refusal| {
                let before = files(world);
                assert_eq!(choose(world, keep), Err(why), "{target:?} {keep:?}");
                assert_eq!(files(world), before, "{target:?} {keep:?} {why:?}");
            };
            // routerd is in `D` state with the lock.
            refused(&hang_in_confirm(target), Refusal::Busy);
            // The store hangs again, and nobody has the lock.
            let world = landed(target);
            for (fault, why) in [
                (DiskFault::Hung, StoreFault::Hung),
                (DiskFault::ReadOnly, StoreFault::ReadOnly),
                (DiskFault::Full, StoreFault::Full),
            ] {
                world.host.set_fault(Some(fault));
                refused(&world, Refusal::Store(why));
                world.host.set_fault(None);
            }
            let mut other = world.host.start_process();
            assert!(other.try_lock());
            refused(&world, Refusal::Busy);
            other.kill();
            world.host.start_process().remove(File::BootOk).unwrap();
            refused(&world, Refusal::NotBooted);

            let mut world = World::new(target);
            refused(&world, Refusal::NotTainted);
            // Also with a marker that nobody can read.
            world.pending(100, &candidate(target, 1));
            world
                .host
                .start_process()
                .replace(File::Taint, "{}")
                .unwrap();
            refused(&world, Refusal::Open);
            world.host.corrupt(File::Tx);
            refused(&world, Refusal::Open);
        }
    }
}

/// Somebody has changed the device in the meantime. No stored generation describes it.
#[test]
fn an_unknown_configuration_cannot_be_kept() {
    let target = Target::Linux;
    let mut world = landed(target);
    let edited = document(&low_risk(target, 7)).resources.dns_resolver;
    world.live.lock().running_mut().dns_resolver = edited;
    let running = look(&world).running.unwrap();
    assert_eq!((running.generation, running.is_lkg), (None, false));
    let before = files(&world);
    assert_eq!(choose(&world, Keep::Running), Err(Refusal::UnknownRunning));
    assert_eq!(files(&world), before);
    assert!(choose(&world, Keep::Lkg).unwrap().finished);
    assert!(world.runs(&candidate(target, 1)));
    assert_agreement(&mut world, "edited");
}

/// Both copies of the LKG are damaged, so only the other side is left.
#[test]
fn a_damaged_lkg_cannot_be_kept() {
    let target = Target::Linux;
    let mut world = landed(target);
    world.host.corrupt(File::Artifact(generation(2)));
    world.host.corrupt(File::LkgCopy);
    let before = files(&world);
    let damaged = Refusal::Store(StoreFault::Corrupt);
    assert_eq!(choose(&world, Keep::Lkg), Err(damaged));
    assert_eq!(files(&world), before);
    assert!(choose(&world, Keep::Running).unwrap().finished);
    assert!(world.runs(&base_doc(target)));
    assert_agreement(&mut world, "damaged");
}

/// Before the first change everything belonged to the platform, and it does again.
#[test]
fn the_configuration_of_the_platform_can_be_kept() {
    for target in TARGETS {
        let mut world = first_change(target);
        confirm_at_the_console(&mut world).unwrap();
        world.converge();
        world.kill_routerd();
        assert_eq!(world.lkg(), 1);
        // As the guard leaves it after a hang.
        *world.live.lock().running_mut() = document(&base_doc(target)).resources;
        world
            .host
            .start_process()
            .replace(File::Taint, "{}")
            .unwrap();
        assert_eq!(
            look(&world).running.unwrap().generation,
            Some(generation(0))
        );
        if target == Target::OpenWrt {
            let before = files(&world);
            assert_eq!(
                choose(&world, Keep::Running),
                Err(Refusal::PlatformSections)
            );
            assert_eq!(files(&world), before);
            assert!(choose(&world, Keep::Lkg).unwrap().finished);
            assert!(world.runs(&candidate(target, 1)));
        } else {
            assert!(choose(&world, Keep::Running).unwrap().finished);
            assert!(world.runs(&base_doc(target)));
            assert_eq!(world.lkg(), 2);
        }
        world.converge();
        world.assert_at_rest();
    }
}

#[test]
fn an_inspection_shows_the_taint_and_what_it_cannot_tell() {
    for target in TARGETS {
        let world = landed(target);
        let before = files(&world);
        let found = look(&world);
        assert_eq!(unknown(&found), [""; 0]);
        assert_eq!(found.lkg.as_ref().unwrap().generation, generation(2));
        let running = found.running.unwrap();
        assert_eq!(running.generation, Some(generation(1)));
        assert!(!running.is_lkg);
        assert_eq!(found.open_transaction, None);
        let taint = found.taint.unwrap();
        assert_eq!(taint.transaction_id, Some(uuid(100)));
        let block = found.write_block.unwrap();
        assert_eq!(block.code, WriteBlock::StoreUnavailable);
        assert!(matches!(
            &found.outcomes.last().unwrap().event,
            Event::Decided(decision) if decision.state == TransactionState::Confirmed
        ));

        world.host.set_fault(Some(DiskFault::Hung));
        let found = look(&world);
        assert_eq!(
            unknown(&found),
            ["head", "lkg", "open_transaction", "outcomes", "running"]
        );
        assert!(found.taint.is_some() && found.lkg.is_none());
        world.host.set_fault(None);
        assert_eq!(files(&world), before);
    }
}

#[test]
fn an_inspection_shows_an_open_change() {
    let target = Target::Linux;
    let mut world = two_confirmed(target);
    assert!(look(&world).running.unwrap().is_lkg);
    let transaction = world.stage(101, &candidate(target, 2));
    let open = look(&world).open_transaction.unwrap();
    assert_eq!(open.state, TransactionState::Validated);
    assert_eq!((open.phase, open.remaining_ms), (None, None));
    world.start_apply(&transaction);
    assert!(world.host.reached().contains(&CrashPoint::K7));
    let found = look(&world);
    let open = found.open_transaction.unwrap();
    assert_eq!(open.transaction_id, uuid(101));
    assert_eq!(open.phase, Some(Phase::Applied));
    assert!(open.remaining_ms.is_some_and(|left| left > 0));
    assert_eq!(found.running.unwrap().generation, Some(generation(3)));
    assert_eq!(found.write_block, None, "an open change is no fault");
    world.host.set_clock_readable(false);
    assert_eq!(look(&world).open_transaction.unwrap().remaining_ms, None);
    world.host.set_clock_readable(true);
    world.host.corrupt(File::Tx);
    let found = look(&world);
    assert!(unknown(&found).contains(&"open_transaction"));
    assert_eq!(
        found.write_block.unwrap().code,
        WriteBlock::StoreUnavailable
    );
}

/// A device that was just adopted runs generation 0, which manages nothing.
#[test]
fn an_inspection_of_a_new_device() {
    let own = document(&base_doc(Target::Linux)).resources;
    let world = World::with(Target::Linux, History::adopted(), own);
    let found = look(&world);
    assert_eq!(unknown(&found), [""; 0]);
    assert_eq!(found.outcomes, []);
    assert!(found.running.unwrap().is_lkg);
    assert_eq!(found.write_block, None);
}

/// A guard that stands still between its look at `boot-ok` and the lock. Meanwhile somebody
/// else does its work and routerd starts a change, which it must leave alone.
#[test]
fn a_delayed_guard_does_not_touch_a_later_change() {
    for target in TARGETS {
        for operator in [false, true] {
            let what = format!("{target:?} {operator}");
            let mut world = if operator {
                // The operator's process ended when the guard had to go on.
                (1..)
                    .map(|number| {
                        let world = landed(target);
                        assert!(die_at(&world, Keep::Lkg, number, true), "{what}");
                        world
                    })
                    .find(|world| {
                        let block = look(world).write_block;
                        block.is_some_and(|block| block.code == WriteBlock::RestoreFailed)
                    })
                    .unwrap()
            } else {
                // An ordinary boot, and a second guard that was started next to this one.
                let mut world = World::new(target);
                world.pending(99, &candidate(target, 3));
                world.host.cut_power();
                world.boot();
                world
            };
            let (say, paused) = channel();
            let (go, wait) = channel();
            let host = Dying {
                pause: Some((say, wait)),
                ..Dying::new(world.host.start_process())
            };
            let live = world.live.clone();
            let delayed = thread::spawn(move || Guard::new(live, Box::new(host)).poll());
            paused.recv().unwrap();
            if operator {
                assert!(choose(&world, Keep::Lkg).unwrap().finished, "{what}");
            } else {
                world.poll_guard();
            }
            world.start_routerd().unwrap();
            let transaction = world.pending(110, &candidate(target, 2));
            let before = files(&world);
            go.send(()).unwrap();
            let report = delayed.join().unwrap();
            assert_eq!(report.decided, None, "{what}");
            assert!(world.runs(&candidate(target, 2)), "{what}");
            assert_eq!(files(&world), before, "{what}");
            world.confirm(&transaction).unwrap();
            world.converge();
            world.assert_at_rest();
            assert!(world.runs(&candidate(target, 2)), "{what}");
        }
    }
}

/// The journal cannot be read after the slot was written. Nobody can tell what was decided,
/// so the marker stays until it can be read again.
#[test]
fn an_unreadable_journal_does_not_end_a_live_decision() {
    for target in TARGETS {
        for keep in SIDES {
            let what = format!("{target:?} {keep:?}");
            let mut world = landed(target);
            let host = world.host.start_process();
            let faulty = Dying {
                unreadable: Some((File::Journal, Some(File::BootOk))),
                ..Dying::new(host.clone())
            };
            let resolved = resolve(world.live.clone(), Box::new(faulty), keep).unwrap();
            host.kill();
            assert!(!resolved.finished, "{what}");
            assert!(world.host.peek(File::Taint).is_some(), "{what}");
            let block = look(&world).write_block.unwrap();
            assert_eq!(block.code, WriteBlock::RestoreFailed, "{what}");
            for _ in 0..5 {
                world.tick(secs(1));
            }
            assert_agreement(&mut world, &what);
        }
    }
}

/// The same at a boot. On OpenWrt the platform would load the side that was not chosen.
#[test]
fn an_unreadable_journal_at_boot_starts_nothing_that_was_not_chosen() {
    for target in TARGETS {
        let mut interrupted = 0;
        for number in 1.. {
            let what = format!("{target:?} {number}");
            let mut world = landed(target);
            world.host.cut_at_write(number, Landed::New);
            let _ = choose(&world, Keep::Running);
            if world.host.is_powered() {
                break;
            }
            world.host.power_on();
            world.live.lock().reboot(Resources::default());
            let host = Dying {
                unreadable: Some((File::Journal, None)),
                ..Dying::new(world.host.start_process())
            };
            let settled = settle(Box::new(host), true);
            let SafeState::Lkg(image) = settled.state else {
                panic!("{what}: {settled:?}");
            };
            let adopted = world.lkg() == 3;
            let doc = if adopted {
                base_doc(target)
            } else {
                candidate(target, 1)
            };
            let resources = document(&doc).resources;
            assert_eq!(image.differences(&resources).unwrap(), [], "{what}");
            interrupted += usize::from(adopted);
            // With a journal that can be read again the slot decides.
            world.host.cut_power();
            world.converge();
            world.assert_at_rest();
            assert_agreement(&mut world, &what);
        }
        assert!(interrupted > 1, "{interrupted}");
    }
}

/// Without a decision nobody needs the journal to boot.
#[test]
fn an_unreadable_journal_does_not_stop_an_ordinary_boot() {
    for target in TARGETS {
        let mut world = two_confirmed(target);
        world.host.power_on();
        let host = Dying {
            unreadable: Some((File::Journal, None)),
            ..Dying::new(world.host.start_process())
        };
        let settled = settle(Box::new(host), true);
        assert!(matches!(settled.state, SafeState::Lkg(_)), "{settled:?}");
    }
}

/// Success means that somebody has read it.
#[test]
fn a_decision_without_a_readable_result_is_not_finished() {
    for file in [File::BootOk, File::Taint] {
        let world = landed(Target::Linux);
        let host = world.host.start_process();
        let faulty = Dying {
            unreadable: Some((file, Some(File::BootOk))),
            ..Dying::new(host.clone())
        };
        let resolved = resolve(world.live.clone(), Box::new(faulty), Keep::Lkg).unwrap();
        host.kill();
        assert!(!resolved.finished, "{file:?}");
    }
}

/// Every confirm makes the selection of the boot an old one. That is no reason to load the
/// recovery profile on a device that runs.
#[test]
fn a_selection_is_stale_after_a_confirm() {
    for target in TARGETS {
        let world = two_confirmed(target);
        assert_eq!(selection(&world), None);
    }
}

#[test]
fn an_inspection_does_not_take_damage_for_an_answer() {
    let target = Target::Linux;
    let world = landed(target);
    world.host.corrupt(File::Document(generation(1)));
    let found = look(&world);
    assert_eq!(unknown(&found), ["running"]);
    let running = found.running.unwrap();
    assert_eq!((running.generation, running.is_lkg), (None, false));
    world.host.corrupt(File::Head);
    assert_eq!(unknown(&look(&world)), ["head", "running"]);
    world.host.edit(File::Head, None);
    assert_eq!(unknown(&look(&world)), ["head", "running"]);
}

/// Damage the last entry of the journal, which has to be this one, and leave its line whole.
fn damage_last_entry(world: &World, kind: &str) {
    let journal = world.host.peek(File::Journal).unwrap();
    let start = journal.trim_end().rfind('\n').unwrap() + 1;
    let (before, last) = journal.split_at(start);
    assert!(last.contains(kind) && last.ends_with('\n'), "{last}");
    let last = last.replacen("boot_ms", "boot_mt", 1);
    world
        .host
        .edit(File::Journal, Some(format!("{before}{last}")));
    assert!(world.journal().end_damaged);
}

/// The slot names the adopted generation, `/etc/config` and the copy have the one before, and
/// the only entry that says so is damaged.
#[test]
fn a_damaged_decision_does_not_hide_an_unfinished_adoption() {
    for target in [Target::OpenWrt, Target::Linux] {
        for power in [true, false] {
            let what = format!("{target:?} {power}");
            // The process ends right after the slot or right after the request to the guard.
            let mut world = (1..)
                .map(|number| {
                    let world = landed(target);
                    assert!(die_at(&world, Keep::Running, number, true), "{what}");
                    world
                })
                .find(|world| {
                    let asked = look(world)
                        .write_block
                        .is_some_and(|block| block.code == WriteBlock::RestoreFailed);
                    world.lkg() == 3 && (power || asked)
                })
                .unwrap();
            damage_last_entry(&world, "taint_decided");
            assert_eq!(unknown(&look(&world)), ["outcomes"], "{what}");
            if power {
                world.host.cut_power();
                let settled = world.boot();
                assert!(matches!(settled.state, SafeState::Lkg(_)), "{what}");
                assert!(world.runs(&base_doc(target)), "{what}");
            }
            for _ in 0..5 {
                world.tick(secs(1));
            }
            assert_eq!(world.lkg(), 3);
            assert!(world.runs(&base_doc(target)), "{what}");
            assert!(matches!(
                world.journal().entries.last().unwrap().event,
                Event::TaintResolved(ref d) if d.keep == Keep::Running
            ));
            assert_agreement(&mut world, &what);
        }
    }
}

/// Without the copy nothing proves what `/etc/config` has.
#[test]
fn a_damaged_decision_and_copy_start_the_recovery_profile() {
    let target = Target::OpenWrt;
    let mut world = (1..)
        .map(|number| {
            let world = landed(target);
            assert!(die_at(&world, Keep::Running, number, true));
            world
        })
        .find(|world| world.lkg() == 3)
        .unwrap();
    damage_last_entry(&world, "taint_decided");
    world.host.corrupt(File::LkgCopy);
    world.host.cut_power();
    let damaged = RecoveryReason::Store(StoreFault::Corrupt);
    assert_eq!(world.boot().state, SafeState::Recovery(damaged));

    // Damage alone is no reason, and neither is an append that was cut short.
    let mut world = two_confirmed(target);
    damage_last_entry(&world, "decided");
    world.host.cut_power();
    assert!(matches!(world.boot().state, SafeState::Lkg(_)));
    let mut world = two_confirmed(target);
    let journal = world.host.peek(File::Journal).unwrap();
    world
        .host
        .edit(File::Journal, Some(format!("{journal}{{\"rec")));
    assert!(!world.journal().end_damaged);
    world.host.corrupt(File::LkgCopy);
    world.host.cut_power();
    assert!(matches!(world.boot().state, SafeState::Lkg(_)));
}

/// The selected slot is damaged after the settle step, and the other one names an older
/// generation.
#[test]
fn a_selection_that_cannot_be_read_is_not_a_stale_one() {
    let mut world = two_confirmed(Target::Linux);
    world.host.power_on();
    settle(Box::new(world.host.start_process()), true);
    assert!(matches!(selection(&world), Some(SafeState::Lkg(_))));
    world.host.corrupt(File::Lkg(Slot::B));
    assert_eq!(world.lkg(), 1);
    let closed = SafeState::Recovery(RecoveryReason::NotSettled);
    assert_eq!(selection(&world), Some(closed));
}

/// The guard takes more time only for the comparison after a boot. The host of this test
/// checks that no change is open and none can start.
#[test]
fn a_guard_with_an_open_change_takes_no_more_time() {
    for target in TARGETS {
        let mut world = World::new(target);
        world.pending(99, &candidate(target, 3));
        world.host.cut_power();
        world.boot();
        let host = Dying::new(world.host.start_process());
        let more_time = Arc::clone(&host.more_time);
        world.guard = Some(Guard::new(world.live.clone(), Box::new(host)));
        world.poll_guard();
        assert_eq!(more_time.load(Ordering::Relaxed), 1);
        world.start_routerd().unwrap();
        world.pending(100, &candidate(target, 1));
        world.converge();
        world.assert_at_rest();
        assert!(world.runs(&base_doc(target)));
        assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
        assert_eq!(more_time.load(Ordering::Relaxed), 1);
    }
}
