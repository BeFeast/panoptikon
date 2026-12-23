//! Invariant I4: a write with a stale or foreign revision changes nothing and
//! allocates nothing. Checked over random sequences and against a model that knows
//! only what the engine answered before.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use routerd_engine::{Profile, ReplayLimits};
use routerd_protocol::common::{Actor, Label};
use routerd_protocol::desired_state::Resources;
use routerd_protocol::handshake::AuthContext;
use routerd_protocol::transaction::{ConfigPlan, ConfigStage, RiskClass, TransactionState};
use routerd_protocol::{ErrorCode, Revision};
use serde_json::{json, Value};

use crate::support::*;

const LIMITS: ReplayLimits = ReplayLimits {
    min_records: 3,
    min_age: Duration::from_secs(900),
    max_records: 6,
};

fn engine() -> Engine {
    let base = document(&linux_json());
    let mut device = device(Profile::Linux);
    device.apply(&base.resources).unwrap();
    let mut config = config(lan_policy(), confirmed(&base));
    config.replay = LIMITS;
    Engine::new(device, config).unwrap()
}

/// Documents that must never get further than a refusal, with the reason.
fn bad_document(random: &mut Random) -> (Value, ErrorCode) {
    let mut doc = variant(1);
    let resources = &mut doc["resources"];
    match random.below(6) {
        0 => {
            doc["requires"] = json!(["vpn.wireguard"]);
            return (doc, ErrorCode::CapabilityMissing);
        }
        1 => {
            let rule = resources["firewall.filter"]["rules"][3].clone();
            let rules = resources["firewall.filter"]["rules"]
                .as_array_mut()
                .unwrap();
            for n in 0..1000u64 {
                let mut rule = rule.clone();
                rule["id"] = json!(uuid(0x1000 + n));
                rules.push(rule);
            }
            return (doc, ErrorCode::CapabilityMissing);
        }
        2 => resources["interfaces"]["items"][1]["enabled"] = json!(false),
        3 => resources["interfaces"]["items"][1]["addresses"] = json!(["192.0.2.2/24"]),
        4 => resources["firewall.nat"]["port_forwards"][0]["from_zone"] = json!("lan"),
        _ => {
            resources["firewall.filter"]["rules"][0]["match"] =
                json!({"from_zone": "lan", "to_zone": "self"});
            resources["firewall.filter"]["rules"][0]["action"] = json!("drop");
        }
    }
    (doc, ErrorCode::LocalPolicyViolation)
}

fn stale(random: &mut Random, current: &Revision) -> Revision {
    let mut expected = current.clone();
    match random.below(4) {
        0 => expected.store_epoch = uuid(0xffff),
        1 => expected.head_generation = expected.head_generation.successor().unwrap(),
        2 => {
            expected.confirmed_generation = generation(0);
            expected.confirmed_digest = None;
        }
        _ => {
            expected.confirmed_digest =
                Some(routerd_engine::canonical::digest(&json!("other")).unwrap())
        }
    }
    expected
}

/// Another request under the same ID.
fn mutate(random: &mut Random, request: &ConfigStage) -> ConfigStage {
    let mut request = request.clone();
    match random.below(4) {
        0 => request.actor = Actor::new("someone-else").unwrap(),
        1 => request.comment = Some(Label::new("changed").unwrap()),
        2 => request.desired = source(&document(&variant(999_999))),
        // Not another number, which could happen to be the current one by now.
        _ => request.expected.store_epoch = uuid(0xffff),
    }
    request
}

struct Model {
    engine: Engine,
    now: Duration,
    /// What the device must run, whatever is requested.
    running: Resources,
    lkg: Revision,
    head: u64,
    allocated: BTreeSet<u64>,
    /// Every request that got a transaction, and the generation it got.
    staged: BTreeMap<u64, (ConfigStage, u64)>,
    next_id: u64,
    seen: BTreeMap<&'static str, usize>,
}

impl Model {
    fn new() -> Self {
        let engine = engine();
        Self {
            now: START,
            running: engine.adapter().running().clone(),
            lkg: engine.revision(),
            head: engine.revision().head_generation.get(),
            allocated: BTreeSet::from([1]),
            staged: BTreeMap::new(),
            next_id: 100,
            seen: BTreeMap::new(),
            engine,
        }
    }

    fn count(&mut self, what: &'static str) {
        *self.seen.entry(what).or_default() += 1;
    }

    fn auth(&self) -> AuthContext {
        core(1)
    }

    fn is_open(&mut self) -> bool {
        self.engine
            .status(self.now)
            .unwrap()
            .open_transaction
            .is_some()
    }

    fn picked(&self, random: &mut Random) -> Option<(u64, ConfigStage, u64)> {
        let index = random.below(self.staged.len().max(1));
        let (id, (request, number)) = self.staged.iter().nth(index)?;
        Some((*id, request.clone(), *number))
    }

    fn plan(&mut self, random: &mut Random) {
        let current = self.engine.revision();
        let is_stale = random.below(4) == 0;
        let (doc, reason) = if random.below(3) == 0 {
            let (doc, reason) = bad_document(random);
            (doc, Some(reason))
        } else {
            (variant(random.below(5) as u64), None)
        };
        let params = ConfigPlan {
            expected: if is_stale {
                stale(random, &current)
            } else {
                current
            },
            desired: source(&document(&doc)),
        };
        let first = self.engine.plan(&self.auth(), &params, self.now);
        let again = self.engine.plan(&self.auth(), &params, self.now);
        assert_eq!(first, again, "a repeated plan must be the same");
        match first {
            Err(e) => {
                assert!(is_stale, "{e}");
                assert_eq!(e.code, ErrorCode::StaleGeneration);
                self.count("stale plan");
            }
            Ok(report) => {
                assert!(!is_stale);
                assert_eq!(report.valid, reason.is_none());
                if let Some(reason) = reason {
                    assert!(report.diagnostics.iter().any(|e| e.code == reason));
                    assert_eq!(report.risk, RiskClass::High);
                    self.count("invalid plan");
                } else {
                    self.count("valid plan");
                }
            }
        }
    }

    fn stage_new(&mut self, random: &mut Random) {
        let was_open = self.is_open();
        let current = self.engine.revision();
        let is_stale = random.below(4) == 0;
        let bad = (random.below(3) == 0).then(|| bad_document(random));
        let doc = bad
            .as_ref()
            .map_or_else(|| variant(self.next_id), |(doc, _)| doc.clone());
        let expected = if is_stale {
            stale(random, &current)
        } else {
            current
        };
        let id = self.next_id;
        self.next_id += 1;
        let request = stage_request(id, expected, &doc);
        let result = self.engine.stage(&self.auth(), &request, self.now);

        let refusal = if is_stale {
            Some(ErrorCode::StaleGeneration)
        } else if was_open {
            Some(ErrorCode::TransactionOpen)
        } else {
            // Unsupported content is refused before it gets a number. Everything that
            // is found later gets one and fails.
            bad.as_ref()
                .map(|(_, code)| code.clone())
                .filter(|code| *code == ErrorCode::CapabilityMissing)
        };
        match (result, refusal) {
            (Err(e), Some(code)) => {
                assert_eq!(e.code, code);
                self.count("refused stage");
            }
            (Ok(result), None) => {
                let transaction = result.transaction.unwrap();
                let number = transaction.generation.get();
                assert_eq!(number, self.head + 1, "numbers count up by one");
                assert!(self.allocated.insert(number), "{number} was used twice");
                self.head = number;
                let failed = transaction.state == TransactionState::Failed;
                assert_eq!(failed, bad.is_some());
                self.count(if failed { "failed stage" } else { "stage" });
                self.staged.insert(id, (request, number));
            }
            (result, refusal) => panic!("got {result:?}, expected {refusal:?}"),
        }
    }

    fn replay(&mut self, random: &mut Random) {
        let Some((id, request, number)) = self.picked(random) else {
            return;
        };
        // Time may have passed. Let the engine forget and expire first.
        self.engine.status(self.now).unwrap();
        let known = self.engine.transaction(&uuid(id)).cloned();
        let first = self.engine.stage(&self.auth(), &request, self.now);
        let again = self.engine.stage(&self.auth(), &request, self.now);
        assert_eq!(first, again, "a replay must be answered the same way");
        match known {
            Ok(transaction) => {
                assert_eq!(transaction.generation.get(), number);
                // The window may have ended since the last call.
                let now = self.engine.transaction(&uuid(id)).unwrap();
                assert_eq!(first.unwrap().transaction.as_ref(), Some(now));
                self.count("replay");
            }
            Err(_) => {
                let code = first.unwrap_err().code;
                assert_eq!(code, ErrorCode::StaleGeneration);
                self.count("late copy");
            }
        }
    }

    fn replay_mutated(&mut self, random: &mut Random) {
        let Some((id, request, _)) = self.picked(random) else {
            return;
        };
        // Time may have passed. Let the engine forget and expire first.
        self.engine.status(self.now).unwrap();
        let known = self.engine.transaction(&uuid(id)).is_ok();
        let (auth, request) = if random.below(5) == 0 {
            (core(2), request)
        } else {
            (self.auth(), mutate(random, &request))
        };
        let e = self
            .engine
            .stage(&auth, &request, self.now)
            .expect_err("a changed request must not reuse an ID");
        if known {
            assert_eq!(e.code, ErrorCode::IdempotencyConflict);
            self.count("conflict");
        } else {
            assert_eq!(e.code, ErrorCode::StaleGeneration);
        }
    }

    fn write(&mut self, random: &mut Random) {
        let ops = ["tx.stage", "tx.apply", "tx.confirm", "tx.revert"];
        let (id, request, number) =
            self.picked(random)
                .unwrap_or((1, stage_request(1, self.lkg.clone(), &variant(1)), 2));
        let actor = json!("operator");
        let params = match random.below(ops.len()) {
            0 => ("tx.stage", serde_json::to_value(request).unwrap()),
            1 => (
                "tx.apply",
                json!({"transaction_id": uuid(id), "generation": number,
                    "plan_digest": "3".repeat(64), "confirm_window_seconds": 300,
                    "actor": actor}),
            ),
            2 => (
                "tx.confirm",
                json!({"transaction_id": uuid(id), "generation": number,
                    "confirm_challenge": "4".repeat(32), "evidence": [{"type": "local"}],
                    "actor": actor}),
            ),
            _ => (
                "tx.revert",
                json!({"transaction_id": uuid(id), "generation": number, "actor": actor}),
            ),
        };
        let before = self.engine.transaction(&uuid(id)).cloned();
        let auth = self.auth();
        let response = call(&mut self.engine, &auth, params.0, params.1);
        assert_eq!(response.error.unwrap().code, ErrorCode::WriteBlocked);
        assert_eq!(self.engine.transaction(&uuid(id)).cloned(), before);
        self.count("blocked write");
    }

    fn abandon(&mut self, random: &mut Random) {
        let Some((id, _, number)) = self.picked(random) else {
            return;
        };
        let request = revert_request(id, number);
        let result = self.engine.abandon(&self.auth(), &request, self.now);
        match result {
            Ok(transaction) => {
                assert_eq!(transaction.state, TransactionState::Reverted);
                let again = self.engine.abandon(&self.auth(), &request, self.now);
                assert_eq!(again.unwrap(), transaction);
                self.count("abandon");
            }
            Err(e) => assert!(
                [ErrorCode::TransactionUnknown, ErrorCode::TransactionDecided].contains(&e.code),
                "{e}"
            ),
        }
    }

    /// routerd stops and starts with what a store would have kept.
    fn restart(&mut self) {
        let history = self.engine.history();
        let mut config = config(lan_policy(), history.clone());
        config.replay = LIMITS;
        self.engine = Engine::new(self.engine.adapter().clone(), config).unwrap();
        assert_eq!(self.engine.history(), history);
        self.count("restart");
    }

    fn check(&mut self) {
        let revision = self.engine.revision();
        assert_eq!(revision.head_generation.get(), self.head);
        assert_eq!(
            Revision {
                head_generation: self.lkg.head_generation,
                ..revision
            },
            self.lkg,
            "the last-known-good generation moved"
        );
        assert_eq!(*self.engine.adapter().running(), self.running);
        let history = self.engine.history();
        assert!(history
            .generations
            .iter()
            .any(|g| g.generation == history.confirmed));
        assert!(history.generations.len() <= 12, "retention has no bound");
        let known = self
            .staged
            .keys()
            .filter(|id| self.engine.transaction(&uuid(**id)).is_ok());
        assert!(known.count() <= LIMITS.max_records);
    }
}

/// Returns how often each case came up.
fn random_sequence(seed: u64) -> BTreeMap<&'static str, usize> {
    // Shown by the test harness only if the run fails.
    println!("seed {seed}");
    let mut random = Random::new(seed);
    let mut model = Model::new();
    for _ in 0..200 {
        match random.below(16) {
            0..=2 => model.plan(&mut random),
            3..=6 => model.stage_new(&mut random),
            7..=8 => model.replay(&mut random),
            9..=10 => model.replay_mutated(&mut random),
            11 => model.write(&mut random),
            12..=13 => model.abandon(&mut random),
            14 => model.now += Duration::from_secs(random.below(400) as u64),
            _ if random.below(4) == 0 => model.restart(),
            _ => {}
        }
        model.check();
    }
    model.seen
}

#[test]
fn i4_holds_over_random_sequences() {
    const SEEDS: u64 = 24;
    const THREADS: u64 = 4;
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..THREADS)
            .map(|first| {
                scope.spawn(move || {
                    let seeds = (first..SEEDS).step_by(THREADS as usize);
                    seeds.flat_map(random_sequence).collect::<Vec<_>>()
                })
            })
            .collect();
        for worker in workers {
            for (what, count) in worker.join().expect("see the failed sequence above") {
                *seen.entry(what).or_default() += count;
            }
        }
    });
    // The sequences are worth nothing if they never reach one of the cases.
    for what in [
        "stale plan",
        "invalid plan",
        "valid plan",
        "refused stage",
        "failed stage",
        "stage",
        "replay",
        "late copy",
        "conflict",
        "blocked write",
        "abandon",
        "restart",
    ] {
        assert!(seen.get(what).is_some_and(|n| *n >= 10), "{what}: {seen:?}");
    }
}

/// Requests prepared against one revision, delivered in every order.
#[test]
fn i4_only_one_of_several_writers_gets_a_number() {
    let orders = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    for order in orders {
        for abandon_between in [false, true] {
            let mut engine = engine();
            let revision = engine.revision();
            let mut winners = Vec::new();
            for n in order {
                let id = 100 + n;
                let request = stage_request(id, revision.clone(), &variant(id));
                match engine.stage(&core(n + 1), &request, START) {
                    Ok(result) => {
                        let number = result.transaction.unwrap().generation.get();
                        winners.push((n, number));
                        if abandon_between {
                            let request = revert_request(id, number);
                            engine.abandon(&core(n + 1), &request, START).unwrap();
                        }
                    }
                    Err(e) => assert_eq!(e.code, ErrorCode::StaleGeneration),
                }
            }
            assert_eq!(winners, [(order[0], 2)], "{order:?}");
            assert_eq!(engine.revision().head_generation, generation(2));
            assert_eq!(engine.revision().confirmed_generation, generation(1));
        }
    }
}
