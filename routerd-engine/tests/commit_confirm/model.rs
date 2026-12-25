//! Random orders of requests, crashes, faults and time. The store has to agree with
//! itself after every step, and the device has to come to rest at the end.

use std::collections::BTreeMap;

use routerd_engine::host::{CrashPoint, File, Target};
use routerd_engine::simulated_host::{Crash, DiskFault, Landed};
use routerd_engine::store::Event;
use routerd_protocol::common::ResourceKind;
use routerd_protocol::transaction::TransactionState;
use serde_json::Value;

use crate::support::*;

struct Model {
    world: World,
    random: Random,
    next: u64,
    /// The transaction that was staged last, and its document.
    last: Option<(u64, routerd_protocol::transaction::TransactionStatus)>,
    docs: BTreeMap<u64, Value>,
    log: Vec<String>,
}

impl Model {
    fn new(target: Target, seed: u64) -> Self {
        let mut world = World::new(target);
        // The limit would end most runs early. It has its own tests.
        world.rules.max_reverted = u32::MAX;
        world.rules.max_pending = secs(1 << 30);
        world.kill_routerd();
        world.start_routerd().unwrap();
        Self {
            world,
            random: Random::new(seed),
            next: 100,
            last: None,
            docs: BTreeMap::from([(1, base_doc(target))]),
            log: Vec::new(),
        }
    }

    fn action(&mut self) {
        let choice = self.random.below(20);
        self.log.push(choice.to_string());
        let world = &mut self.world;
        if !world.host.is_powered() {
            world.boot();
            return;
        }
        match choice {
            0..=3 if world.engine.is_some() => {
                let doc = candidate(world.target, self.next);
                if let Ok(transaction) = world.try_stage(self.next, &doc) {
                    self.docs.insert(transaction.generation.get(), doc);
                    let params = world.apply_request(&transaction);
                    let _ = world.try_apply(&core(1), &params);
                    self.last = Some((self.next, transaction));
                }
                self.next += 1;
            }
            4..=6 if world.engine.is_some() => {
                let Some((_, transaction)) = &self.last else {
                    return;
                };
                let purpose = routerd_protocol::transaction::ApprovalPurpose::Confirm;
                if world.engine().approval_statement(purpose).is_ok() {
                    world.host.advance(ms(1));
                    let _ = world.confirm(&transaction.clone());
                }
            }
            7 if world.engine.is_some() => {
                if let Some((id, transaction)) = &self.last {
                    let request = revert_request(*id, transaction.generation.get());
                    let now = world.now();
                    let _ = world.engine().revert(&core(1), &request, now);
                }
            }
            8 => world.kill_routerd(),
            9 => world.kill_guard(),
            10 => world.host.cut_power(),
            11 => {
                let number = 1 + self.random.below(12);
                let landed = [Landed::Old, Landed::New, Landed::Torn][self.random.below(3)];
                world.host.cut_at_write(number, landed);
            }
            12 => {
                let points = [
                    CrashPoint::K1,
                    CrashPoint::K2,
                    CrashPoint::K3,
                    CrashPoint::K4,
                    CrashPoint::K5,
                    CrashPoint::K6(self.random.below(STEPS)),
                    CrashPoint::K7,
                    CrashPoint::K8,
                    CrashPoint::K9,
                ];
                let crash = [Crash::Process, Crash::Power][self.random.below(2)];
                world
                    .host
                    .crash_at(points[self.random.below(points.len())], crash);
            }
            13 => {
                let faults = [DiskFault::Full, DiskFault::ReadOnly, DiskFault::Hung];
                world.host.set_fault(Some(faults[self.random.below(3)]));
            }
            14 => world.host.recover(self.random.below(2) == 0),
            15 => {
                let kinds = [ResourceKind::DnsResolver, ResourceKind::FirewallNat];
                let kind = kinds[self.random.below(2)];
                let mut live = world.live.lock();
                let on = live.faults_mut().ignore.is_none();
                live.faults_mut().ignore = on.then_some(kind);
            }
            16 => world.host.step_wall_clock(-300_000_000_000),
            17 => {
                world.tick(secs(400));
            }
            _ => {
                if world.guard.is_none() {
                    world.start_guard();
                }
                if world.engine.is_none() {
                    let _ = world.start_routerd();
                }
            }
        }
        // Time passes, and the processes that run do something.
        for _ in 0..self.random.below(12) {
            self.world.tick(ms(50));
        }
        if !self.world.routerd.is_running() {
            self.world.engine = None;
        }
    }

    /// V1 and V4, on the disk as it is.
    fn check(&self) {
        let context = || self.log.join(" ");
        let (Ok(Some(lkg)), Ok(journal)) = (self.world.store().lkg(), self.world.store().journal())
        else {
            return;
        };
        assert!(journal.intact, "{}", context());
        let mut decided = BTreeMap::new();
        for entry in &journal.entries {
            if let Event::Decided(decision) = &entry.event {
                let earlier = decided.insert(decision.transaction_id.clone(), decision.state);
                assert_eq!(earlier, None, "decided twice: {}", context());
                if decision.state == TransactionState::Confirmed {
                    assert!(decision.generation <= lkg.record.generation);
                } else {
                    assert_ne!(decision.generation, lkg.record.generation, "{}", context());
                }
            }
        }
    }

    fn finish(mut self, seed: u64) -> u64 {
        let world = &mut self.world;
        world.live.lock().faults_mut().ignore = None;
        world.host.recover(false);
        eprintln!("seed {seed}: {}", self.log.join(" "));
        // A boot with a broken disk ends in the recovery profile, until the next boot.
        if world.live.lock().in_recovery() {
            world.host.cut_power();
        }
        world.converge();
        // After a hang the store and the live state can disagree. A boot ends that.
        if world.host.peek(File::Taint).is_some() {
            world.host.cut_power();
            world.converge();
        }
        for _ in 0..70 {
            world.tick(secs(1));
        }
        world.assert_at_rest();
        let lkg = world.lkg();
        assert!(world.runs(&self.docs[&lkg]), "seed {seed}");
        lkg
    }
}

fn explore(target: Target, seeds: std::ops::Range<u64>) {
    let mut confirmed = 0;
    for seed in seeds {
        let mut model = Model::new(target, seed);
        for _ in 0..30 {
            model.action();
            model.check();
        }
        confirmed += usize::from(model.finish(seed) > 1);
    }
    assert!(confirmed > 10, "{confirmed} runs confirmed something");
}

#[test]
fn random_orders_converge_on_linux() {
    explore(Target::Linux, 0..150);
}

#[test]
fn random_orders_converge_on_openwrt() {
    explore(Target::OpenWrt, 1000..1150);
}
