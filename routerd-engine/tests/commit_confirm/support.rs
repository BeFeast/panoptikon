//! A whole device: routerd, the guard, the boot and the disk, each of which can fail.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use routerd_engine::adapter::{Adapter, Context, Link, Probe, WriteAdapter};
use routerd_engine::confirm::{
    ApprovalVerifier, CommitConfirm, ConfirmRules, SimulatedChallenges, SocketTable,
};
use routerd_engine::diff::ResourcePlan;
use routerd_engine::engine::commit::Progress;
use routerd_engine::guard::Report;
use routerd_engine::host::{File, Target};
use routerd_engine::settle::{network_step, settle, SafeState, Settled};
use routerd_engine::store::{Image, Journal};
use routerd_engine::{
    Approvers, EngineConfig, Guard, Host, LocalPolicy, Profile, ReplayLimits, RouterdEngine,
    Session, Shared, SimulatedHost, SimulatorAdapter, Store,
};
use routerd_protocol::common::{Actor, Ip, Port, Prefix, ResourceKind};
use routerd_protocol::desired_state::{DesiredState, Resources};
use routerd_protocol::handshake::{AuthContext, Principal};
use routerd_protocol::transaction::{
    Approval, ApprovalPurpose, ConfigApply, ConfigConfirm, ConfigPlan, ConfirmEvidence,
    ConfirmWindowSeconds, EvidenceType, PathEvidence, PlanReport, TransactionState,
    TransactionStatus,
};
use routerd_protocol::{ErrorCode, ProtocolError, Wire};
use serde_json::{json, Value};

use crate::base::{approver, confirmed, device, lan_policy, linux_json, openwrt_json, source};
pub use crate::base::{core, document, generation, revert_request, stage_request, uuid, Random};

pub type Live = Shared<SimulatorAdapter>;
pub type Engine = RouterdEngine<SlowDevice>;

pub const TARGETS: [Target; 2] = [Target::Linux, Target::OpenWrt];
pub const WINDOW: u32 = 300;
/// The approver that the device knows, see [`approver`].
pub const OPERATOR: &str = "operator key";
/// The key that the device signs with, see [`approver`].
pub const DEVICE: &str = "the device";

pub const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

pub const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

pub fn local() -> AuthContext {
    AuthContext {
        principal: Principal::LocalAdmin,
        ..core(1)
    }
}

pub fn base_doc(target: Target) -> Value {
    match target {
        Target::Linux => linux_json(),
        Target::OpenWrt => openwrt_json(),
    }
}

/// A high-risk change of four resources that leaves management access alone.
pub fn candidate(target: Target, n: u64) -> Value {
    let mut doc = base_doc(target);
    let resources = &mut doc["resources"];
    resources["firewall.filter"]["rules"][1]["description"] = json!(format!("Guests {n}"));
    resources["firewall.nat"]["port_forwards"][0]["target_port"] = json!(9000 + n);
    resources["dhcp.v4"]["scopes"][0]["lease_seconds"] = json!(3600 + n);
    resources["dns.resolver"]["host_overrides"][0]["addresses"] =
        json!([format!("192.0.2.{}", 30 + n % 60)]);
    doc
}

/// Number of apply steps of [`candidate`].
pub const STEPS: usize = 4;

/// A low-risk change.
pub fn low_risk(target: Target, n: u64) -> Value {
    let mut doc = base_doc(target);
    doc["resources"]["dns.resolver"]["host_overrides"][0]["addresses"] =
        json!([format!("192.0.2.{}", 30 + n % 60)]);
    doc
}

#[derive(Clone)]
pub struct Sockets {
    connections: Arc<Mutex<Vec<PathEvidence>>>,
    /// `None` if the device cannot tell.
    own: Arc<Mutex<Option<Vec<Prefix>>>>,
}

impl Default for Sockets {
    fn default() -> Self {
        Self {
            connections: Arc::default(),
            own: Arc::new(Mutex::new(Some(Vec::new()))),
        }
    }
}

impl Sockets {
    pub fn add(&self, path: PathEvidence) {
        self.connections.lock().unwrap().push(path);
    }

    /// The addresses that the platform has assigned.
    pub fn set_own(&self, addresses: Option<&[&str]>) {
        let parse = |own: &[&str]| own.iter().map(|a| Prefix::new(*a).unwrap()).collect();
        *self.own.lock().unwrap() = addresses.map(parse);
    }
}

impl SocketTable for Sockets {
    fn is_established(&self, path: &PathEvidence) -> bool {
        self.connections.lock().unwrap().contains(path)
    }

    fn own_addresses(&self) -> Result<Vec<Prefix>, ProtocolError> {
        let own = self.own.lock().unwrap().clone();
        own.ok_or_else(|| ProtocolError::new(ErrorCode::AdapterCheckFailed, "injected fault"))
    }
}

/// Time that passes inside one call which routerd makes while it holds the lock.
#[derive(Clone)]
pub struct Delay {
    host: SimulatedHost,
    time: Arc<Mutex<Duration>>,
    stops_clock: Arc<Mutex<bool>>,
}

impl Delay {
    fn new(host: &SimulatedHost) -> Self {
        Self {
            host: host.clone(),
            time: Arc::default(),
            stops_clock: Arc::default(),
        }
    }

    pub fn set(&self, time: Duration) {
        *self.time.lock().unwrap() = time;
    }

    /// Make the clock unreadable when the time passes.
    pub fn stop_clock(&self) {
        *self.stops_clock.lock().unwrap() = true;
    }

    /// Whether the time has passed.
    pub fn is_over(&self) -> bool {
        self.time.lock().unwrap().is_zero()
    }

    fn pass(&self) {
        if self.host.is_locked() {
            let time = std::mem::take(&mut *self.time.lock().unwrap());
            self.host.advance(time);
            if std::mem::take(&mut *self.stops_clock.lock().unwrap()) {
                self.host.set_clock_readable(false);
            }
        }
    }
}

struct SlowApprovers {
    keys: Approvers,
    delay: Delay,
}

impl ApprovalVerifier for SlowApprovers {
    fn verify(&self, message: &[u8], approval: &Approval) -> Result<(), ProtocolError> {
        self.delay.pass();
        self.keys.verify(message, approval)
    }
}

/// The device as routerd sees it: reading the live state can take time.
pub struct SlowDevice {
    live: Live,
    delay: Delay,
    /// A file that must not exist when the device is changed.
    not_yet: Option<File>,
}

impl SlowDevice {
    /// A device that is changed only before this file is written.
    pub fn before(file: File, world: &World) -> Self {
        Self {
            live: world.live.clone(),
            delay: Delay::new(&world.host),
            not_yet: Some(file),
        }
    }

    fn check(&self) {
        if let Some(file) = self.not_yet {
            assert_eq!(self.delay.host.peek(file), None, "it is changed too late");
        }
    }
}

impl Adapter for SlowDevice {
    fn probe(&self) -> Probe {
        self.live.probe()
    }

    fn observe(&self) -> Result<Resources, ProtocolError> {
        self.delay.pass();
        self.live.observe()
    }

    fn links(&self) -> Result<Vec<Link>, ProtocolError> {
        self.live.links()
    }

    fn checkers(&self) -> BTreeSet<ResourceKind> {
        self.live.checkers()
    }

    fn validate(&self, context: Context<'_>, desired: &DesiredState) -> Vec<ProtocolError> {
        self.live.validate(context, desired)
    }

    fn plan(
        &self,
        context: Context<'_>,
        current: &Resources,
        desired: &Resources,
    ) -> Result<ResourcePlan, ProtocolError> {
        self.live.plan(context, current, desired)
    }
}

impl WriteAdapter for SlowDevice {
    fn apply_step(
        &mut self,
        image: &Image,
        kind: ResourceKind,
        limit: Duration,
    ) -> Result<(), ProtocolError> {
        self.check();
        self.live.apply_step(image, kind, limit)
    }

    fn enter_recovery(&mut self) -> Result<(), ProtocolError> {
        self.check();
        self.live.enter_recovery()
    }
}

pub struct World {
    pub target: Target,
    pub host: SimulatedHost,
    pub live: Live,
    /// What the platform configures without routerd.
    pub platform: Resources,
    pub rules: ConfirmRules,
    pub policy: LocalPolicy,
    pub approvers: Approvers,
    pub sockets: Sockets,
    pub slow_approval: Delay,
    pub slow_observation: Delay,
    pub engine: Option<Engine>,
    pub routerd: SimulatedHost,
    pub guard: Option<Guard<Live>>,
    pub guard_process: SimulatedHost,
    starts: u64,
}

impl World {
    /// A booted device that runs its confirmed generation 1.
    pub fn new(target: Target) -> Self {
        let base = document(&base_doc(target));
        Self::with(target, confirmed(&base), base.resources)
    }

    pub fn with(target: Target, history: routerd_engine::History, running: Resources) -> Self {
        let profile = match target {
            Target::Linux => Profile::Linux,
            Target::OpenWrt => Profile::OpenWrt,
        };
        let host = SimulatedHost::new(target);
        let mut store = Store::new(Box::new(host.start_process()));
        store.create(&uuid(0xe), &history).unwrap();
        let mut world = Self {
            target,
            live: Shared::new(device(profile)),
            platform: running.clone(),
            rules: ConfirmRules::default(),
            policy: lan_policy(),
            approvers: Approvers::default(),
            sockets: Sockets::default(),
            slow_approval: Delay::new(&host),
            slow_observation: Delay::new(&host),
            engine: None,
            routerd: host.clone(),
            guard: None,
            guard_process: host.clone(),
            starts: 0,
            host,
        };
        assert!(world.approvers.enroll(approver(OPERATOR).public().clone()));
        world.write_boot_config(&running);
        let settled = world.boot();
        assert!(matches!(settled.state, SafeState::Lkg(_)), "{settled:?}");
        world.start_routerd().unwrap();
        assert!(!world.guard.as_mut().unwrap().poll().reset);
        world
    }

    fn write_boot_config(&self, resources: &Resources) {
        if self.target == Target::OpenWrt {
            let map = serde_json::to_value(resources).unwrap();
            for kind in ResourceKind::ALL {
                let text = map
                    .get(kind.as_str())
                    .map(|v| routerd_engine::canonical::to_canonical(v).unwrap());
                self.host.edit(File::Uci(kind), text);
            }
        }
    }

    /// Start the device after a power cut, up to the guard. routerd is not started.
    pub fn boot(&mut self) -> Settled {
        self.engine = None;
        self.guard = None;
        self.host.power_on();
        // On OpenWrt everything comes from `/etc/config`.
        let platform = match self.target {
            Target::Linux => self.platform.clone(),
            Target::OpenWrt => Resources::default(),
        };
        self.live.lock().reboot(platform);
        self.finish_boot()
    }

    pub fn finish_boot(&mut self) -> Settled {
        let settled = settle(Box::new(self.host.start_process()), true);
        if self.host.is_powered() {
            // On OpenWrt the platform loads its files itself, without this adapter.
            let ignored = self.live.lock().faults_mut().ignore;
            if self.target == Target::OpenWrt {
                self.live.lock().faults_mut().ignore = None;
            }
            network_step(Box::new(self.host.start_process()), &mut self.live);
            self.live.lock().faults_mut().ignore = ignored;
            self.start_guard();
        }
        settled
    }

    pub fn start_guard(&mut self) {
        self.guard_process = self.host.start_process();
        self.guard = Some(Guard::new(
            self.live.clone(),
            Box::new(self.guard_process.clone()),
        ));
    }

    pub fn start_routerd(&mut self) -> Result<(), ProtocolError> {
        self.start_engine(false, Engine::with_commit_confirm)
    }

    /// Start an engine that keeps the lock, which its process has if `locks`.
    pub fn start_with_lock_kept(&mut self, locks: bool) -> Result<(), ProtocolError> {
        self.start_engine(locks, Engine::with_lock_kept)
    }

    fn start_engine(
        &mut self,
        locks: bool,
        start: fn(SlowDevice, EngineConfig, CommitConfirm) -> Result<Engine, ProtocolError>,
    ) -> Result<(), ProtocolError> {
        self.engine = None;
        self.starts += 1;
        self.routerd = self.host.start_routerd();
        assert!(!locks || self.routerd.try_lock());
        let store = Store::new(Box::new(self.routerd.clone()));
        let config = EngineConfig {
            store_epoch: store.epoch()?,
            boot_id: self.host.boot_id(),
            policy: self.policy.clone(),
            history: store.history()?,
            replay: ReplayLimits::default(),
            signer: Box::new(approver(DEVICE)),
        };
        let commit = CommitConfirm {
            store,
            device_id: uuid(0xd),
            rules: self.rules,
            approvals: Box::new(SlowApprovers {
                keys: self.approvers.clone(),
                delay: self.slow_approval.clone(),
            }),
            sockets: Box::new(self.sockets.clone()),
            challenges: Box::new(SimulatedChallenges::new(ms(self.starts))),
        };
        let device = SlowDevice {
            live: self.live.clone(),
            delay: self.slow_observation.clone(),
            not_yet: None,
        };
        let started = start(device, config, commit);
        if started.is_err() {
            self.routerd.kill();
        }
        self.engine = Some(started?);
        Ok(())
    }

    pub fn kill_routerd(&mut self) {
        self.routerd.kill();
        self.engine = None;
    }

    pub fn kill_guard(&mut self) {
        self.guard_process.kill();
        self.guard = None;
    }

    pub fn now(&self) -> Duration {
        self.host.boottime().unwrap_or_default()
    }

    pub fn engine(&mut self) -> &mut Engine {
        self.engine.as_mut().expect("routerd runs")
    }

    pub fn poll_guard(&mut self) -> Option<Report> {
        let report = self.guard.as_mut().map(Guard::poll);
        if !self.guard_process.is_running() {
            self.guard = None;
        }
        report
    }

    /// One call of routerd. A process that has ended is dropped.
    pub fn poll_routerd(&mut self) -> Option<Progress> {
        let now = self.now();
        let progress = self.engine.as_mut().map(|engine| engine.poll(now));
        if !self.routerd.is_running() {
            self.engine = None;
        }
        progress
    }

    pub fn tick(&mut self, time: Duration) -> (Option<Report>, Option<Progress>) {
        self.host.advance(time);
        (self.poll_guard(), self.poll_routerd())
    }

    /// Ask for a plan against the current revision.
    pub fn plan(&mut self, doc: &Value) -> Result<PlanReport, ProtocolError> {
        let now = self.now();
        let engine = self.engine();
        let params = ConfigPlan {
            expected: engine.revision(),
            desired: source(&document(doc)),
        };
        engine.plan(&core(1), &params, now)
    }

    pub fn try_stage(&mut self, id: u64, doc: &Value) -> Result<TransactionStatus, ProtocolError> {
        let now = self.now();
        let engine = self.engine();
        let mut params = stage_request(id, engine.revision(), doc);
        params.drift_digest = engine.status(now)?.drift.digest;
        let result = engine.stage(&core(1), &params, now)?;
        result.validate().unwrap();
        Ok(result.transaction.expect("the document changes something"))
    }

    pub fn stage(&mut self, id: u64, doc: &Value) -> TransactionStatus {
        let transaction = self.try_stage(id, doc).unwrap();
        assert_eq!(
            transaction.state,
            TransactionState::Validated,
            "{:?}",
            transaction.error
        );
        transaction
    }

    pub fn apply_request(&self, transaction: &TransactionStatus) -> ConfigApply {
        ConfigApply {
            transaction_id: transaction.transaction_id.clone(),
            generation: transaction.generation,
            plan_digest: transaction.plan_digest.clone().unwrap(),
            confirm_window_seconds: ConfirmWindowSeconds::new(WINDOW).unwrap(),
            actor: Actor::new("operator@example.test").unwrap(),
            approval: None,
        }
    }

    pub fn try_apply(
        &mut self,
        auth: &AuthContext,
        params: &ConfigApply,
    ) -> Result<TransactionStatus, ProtocolError> {
        let now = self.now();
        let transaction = self.engine().apply(auth, params, now)?;
        transaction.validate().unwrap();
        Ok(transaction)
    }

    /// Start an apply and let it finish, or stop where a process ended.
    pub fn start_apply(&mut self, transaction: &TransactionStatus) -> Option<Progress> {
        let params = self.apply_request(transaction);
        let started = self.try_apply(&core(1), &params);
        if !self.routerd.is_running() {
            self.engine = None;
            return None;
        }
        started.unwrap();
        self.finish_apply()
    }

    pub fn finish_apply(&mut self) -> Option<Progress> {
        for _ in 0..200 {
            match self.tick(ms(50)).1 {
                Some(Progress::Applying) => {}
                progress => return progress,
            }
        }
        panic!("the apply does not end");
    }

    /// Stage and apply a document that is not confirmed yet.
    pub fn pending(&mut self, id: u64, doc: &Value) -> TransactionStatus {
        let transaction = self.stage(id, doc);
        assert_eq!(
            self.start_apply(&transaction),
            Some(Progress::CloseSessions)
        );
        self.host.advance(ms(10));
        transaction
    }

    /// The operator opens a connection over the LAN.
    pub fn connect(&self) -> PathEvidence {
        self.connect_from("192.0.2.50", "192.0.2.1", 443)
    }

    /// Somebody opens a connection, and the device has it from then on.
    pub fn connect_from(&self, peer: &str, local: &str, port: u16) -> PathEvidence {
        let path = PathEvidence {
            local_address: Ip::new(local).unwrap(),
            local_port: Port::new(port).unwrap(),
            peer_address: Ip::new(peer).unwrap(),
            accepted_boot_ms: u64::try_from(self.now().as_millis()).unwrap(),
        };
        self.sockets.add(path.clone());
        path
    }

    pub fn sign(&mut self, name: &str, purpose: ApprovalPurpose) -> Approval {
        let statement = self.engine().approval_statement(purpose).unwrap();
        approver(name).approve(&statement).unwrap()
    }

    /// The transaction as a session opened now sees it.
    pub fn look(&mut self, id: u64) -> TransactionStatus {
        let (auth, now) = (core(1), self.now());
        let request = serde_json::from_value::<routerd_protocol::RequestEnvelope>(json!({
            "id": 1, "op": "tx.get", "params": {"transaction_id": uuid(id)}
        }))
        .unwrap()
        .into_request()
        .unwrap();
        let session = Session {
            auth: &auth,
            opened: now,
        };
        self.engine()
            .handle_session(session, &request, now)
            .into_result()
            .unwrap()
    }

    pub fn signed(&mut self) -> ConfirmEvidence {
        ConfirmEvidence {
            kind: EvidenceType::OperatorSigned,
            policy_id: None,
            approval: Some(self.sign(OPERATOR, ApprovalPurpose::Confirm)),
            path: Some(self.connect()),
        }
    }

    pub fn confirm_request(
        &mut self,
        transaction: &TransactionStatus,
        evidence: ConfirmEvidence,
    ) -> ConfigConfirm {
        let statement = self.engine().approval_statement(ApprovalPurpose::Confirm);
        ConfigConfirm {
            transaction_id: transaction.transaction_id.clone(),
            generation: transaction.generation,
            confirm_challenge: statement.unwrap().challenge,
            evidence: vec![evidence],
            actor: Actor::new("operator@example.test").unwrap(),
        }
    }

    /// Confirm in a session opened now.
    pub fn send_confirm(
        &mut self,
        auth: &AuthContext,
        params: &ConfigConfirm,
    ) -> Result<TransactionStatus, ProtocolError> {
        let now = self.now();
        let session = Session { auth, opened: now };
        let result = self.engine().confirm(session, params, now);
        if !self.routerd.is_running() {
            self.engine = None;
        }
        result
    }

    /// Confirm as Core does, with a signed approval and a new connection.
    pub fn confirm(
        &mut self,
        transaction: &TransactionStatus,
    ) -> Result<TransactionStatus, ProtocolError> {
        let evidence = self.signed();
        let params = self.confirm_request(transaction, evidence);
        self.send_confirm(&core(1), &params)
    }

    /// The store as it is on disk, whatever runs.
    pub fn store(&self) -> Store {
        Store::new(Box::new(self.host.inspect()))
    }

    pub fn lkg(&self) -> u64 {
        self.store().lkg().unwrap().unwrap().record.generation.get()
    }

    pub fn journal(&self) -> Journal {
        self.store().journal().unwrap()
    }

    pub fn outcome(&self, id: u64) -> Option<TransactionState> {
        self.journal().decision(&uuid(id)).map(|d| d.state)
    }

    pub fn runs(&self, doc: &Value) -> bool {
        let image = Image::managed(&document(doc).resources);
        let live = self.live.lock();
        image.differences(live.running()).unwrap().is_empty()
    }

    /// Let everything run until nothing is open. Starts what is not running, as a
    /// service manager does.
    pub fn converge(&mut self) {
        for _ in 0..1000 {
            if !self.host.is_powered() {
                self.boot();
                continue;
            }
            if self.guard.is_none() {
                self.start_guard();
            }
            if self.engine.is_none() {
                let _ = self.start_routerd();
            }
            self.tick(secs(1));
            let now = self.now();
            let Some(engine) = &mut self.engine else {
                continue;
            };
            let status = engine.status(now).unwrap();
            if status.open_transaction.is_none() && self.host.peek(File::Tx).is_none() {
                return;
            }
        }
        panic!("the device does not come to rest");
    }

    /// S1: the LKG is what runs, what boots and what routerd reports.
    pub fn assert_at_rest(&mut self) {
        let store = self.store();
        let lkg = store.lkg().unwrap().unwrap();
        let image = store.artifact(&lkg).unwrap();
        let running = self.live.lock().running().clone();
        assert_eq!(image.differences(&running).unwrap(), [], "the LKG runs");
        if self.target == Target::OpenWrt {
            let boots = store.boot_config().unwrap();
            assert_eq!(image.differences(&boots.resources).unwrap(), []);
        }
        assert_eq!(self.host.peek(File::Tx), None);
        assert!(!self.live.lock().in_recovery());
        assert!(!self.host.is_locked());
        let now = self.now();
        let status = self.engine().status(now).unwrap();
        status.validate().unwrap();
        assert_eq!(status.revision.confirmed_generation, lkg.record.generation);
        assert_eq!(status.applied_generation, lkg.record.generation);
        assert_eq!(status.drift.items, []);
        assert_eq!(status.write_block, None);
    }
}
