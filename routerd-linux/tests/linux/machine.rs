//! A Linux host that exists only as files in a temporary directory: systemd, Unbound and
//! dnsmasq as far as the write adapter can see them.
//!
//! It reads what the real ones would read. A daemon starts with the file that its drop-in names,
//! and systemd knows a drop-in only after it was told to read its units again.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use routerd_engine::canonical::digest;
use routerd_engine::confirm::{CommitConfirm, ConfirmRules, SimulatedChallenges, SimulatedSockets};
use routerd_engine::engine::commit::Progress;
use routerd_engine::host::{File, Target};
use routerd_engine::settle::{network_step, settle, SafeState};
use routerd_engine::{
    Approvers, EngineConfig, Guard, History, Host, ReplayLimits, RouterdEngine, Session, Shared,
    SimulatedHost, SimulatorSigner, Store, StoredGeneration,
};
use routerd_linux::write::{
    check_on_host, CommandError, CommandRunner, Daemon, TargetRoot, WriteCommand, WritePoint,
};
use routerd_linux::{LinuxServiceAdapter, ProbeError, ReadCommand, SystemFile, SystemProbe, Tool};
use routerd_protocol::capabilities::RevertSurvives;
use routerd_protocol::common::{Actor, Generation};
use routerd_protocol::desired_state::DesiredState;
use routerd_protocol::handshake::{AuthContext, Principal};
use routerd_protocol::transaction::{
    ApprovalPurpose, ConfigApply, ConfigConfirm, ConfigStage, ConfirmEvidence,
    ConfirmWindowSeconds, DesiredSource, EvidenceType, TransactionState, TransactionStatus,
};
use routerd_protocol::{ProtocolError, Wire};
use serde_json::{json, Value};
use tempfile::TempDir;

use crate::support::{core, uuid, Recorded};

pub const PLATFORM: &str = "the configuration of the platform";

pub const TRUST_ANCHOR: &str = "/var/lib/unbound/root.key";

/// What the package of Unbound does at its first start: the public key of the DNS root.
pub fn add_trust_anchor(root: &Path) {
    let key = root.join(&TRUST_ANCHOR[1..]);
    fs::create_dir_all(key.parent().unwrap()).unwrap();
    let ds = "E06D44B80B8F1D39A95C0B0D7C65D08458E880409BBC683457104237C7F8EC8D";
    fs::write(key, format!(". IN DS 20326 8 2 {ds}\n")).unwrap();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    Active,
    Inactive,
    Failed,
    /// On its way up or down.
    Changing,
}

#[derive(Debug, Clone)]
pub struct Unit {
    pub health: Health,
    /// The text that the daemon has read at its last start.
    pub loaded: String,
    /// The drop-in as systemd knows it.
    drop_in: Option<String>,
}

#[derive(Debug)]
pub struct State {
    root: PathBuf,
    pub units: BTreeMap<Daemon, Unit>,
    pub tools: BTreeSet<Tool>,
    pub addresses: Value,
    pub forwards: bool,
    /// The distribution has its programs in `/usr/bin`.
    pub in_usr_bin: bool,
    /// Commands in their order, without paths.
    pub log: Vec<String>,
    /// The checker of this daemon refuses a file with this text.
    pub check_refuses: Option<(Daemon, &'static str)>,
    /// The daemon does not start with a file that has this text, which its checker accepts.
    pub load_refuses: Option<(Daemon, &'static str)>,
    /// The start of this daemon is a success, and then it ends.
    pub ends_at_once: Option<Daemon>,
    /// Fails once, right after this step.
    pub fails_after: Option<(Daemon, WritePoint)>,
    /// Ask the checkers of the host that runs the tests.
    pub real_checkers: bool,
}

/// Handle of the host. Clones belong to the same one.
#[derive(Debug, Clone)]
pub struct Machine(Arc<Mutex<State>>);

fn refused(tool: Tool, text: &str) -> CommandError {
    CommandError::Refused {
        tool: tool.name(),
        diagnostics: text.to_owned(),
    }
}

impl Machine {
    /// Unbound of the platform runs, and dnsmasq does not.
    fn new(root: &Path) -> Self {
        let unit = |health| Unit {
            health,
            loaded: PLATFORM.to_owned(),
            drop_in: None,
        };
        Self(Arc::new(Mutex::new(State {
            root: root.to_owned(),
            units: BTreeMap::from([
                (Daemon::Dns, unit(Health::Active)),
                (Daemon::Dhcp, unit(Health::Inactive)),
            ]),
            tools: Tool::ALL.into_iter().collect(),
            addresses: addresses(),
            forwards: false,
            in_usr_bin: false,
            log: Vec::new(),
            check_refuses: None,
            load_refuses: None,
            ends_at_once: None,
            fails_after: None,
            real_checkers: false,
        })))
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    /// What the daemon runs, `None` if it does not run.
    pub fn runs(&self, daemon: Daemon) -> Option<String> {
        let unit = self.state().units[&daemon].clone();
        (unit.health == Health::Active).then_some(unit.loaded)
    }
}

impl State {
    /// The unit starts with what its drop-in names.
    fn start(&mut self, daemon: Daemon) -> Result<(), CommandError> {
        let unit = self.units.get_mut(&daemon).unwrap();
        let text = match &unit.drop_in {
            None => Some(PLATFORM.to_owned()),
            Some(drop_in) => {
                let mut start = drop_in.lines().filter(|l| l.starts_with("ExecStart=/"));
                let words = start.next_back().unwrap().split(' ');
                let file = words
                    .map(|word| word.trim_start_matches("--conf-file="))
                    .find(|word| word.ends_with(".conf"))
                    .unwrap();
                fs::read_to_string(self.root.join(&file[1..])).ok()
            }
        };
        let refuses = |text: &String| {
            let bad = self.load_refuses.filter(|(bad, _)| *bad == daemon);
            bad.is_some_and(|(_, bad)| text.contains(bad))
        };
        match text.filter(|text| !refuses(text)) {
            Some(text) => {
                let health = if self.ends_at_once == Some(daemon) {
                    Health::Failed
                } else {
                    Health::Active
                };
                (unit.health, unit.loaded) = (health, text);
                Ok(())
            }
            None => {
                unit.health = Health::Failed;
                Err(refused(Tool::Systemctl, "Job failed, see the journal"))
            }
        }
    }
}

impl SystemProbe for Machine {
    fn location(&self, tool: Tool) -> Option<&'static str> {
        let state = self.state();
        let paths = tool.paths();
        let path = if state.in_usr_bin {
            paths.last()
        } else {
            paths.first()
        };
        path.copied().filter(|_| state.tools.contains(&tool))
    }

    fn run(&self, command: ReadCommand) -> Result<String, ProbeError> {
        let state = self.state();
        match command {
            ReadCommand::Addresses => Ok(state.addresses.to_string()),
            ReadCommand::Services => {
                let word = |daemon| match state.units[&daemon].health {
                    Health::Active => "active",
                    Health::Inactive => "inactive",
                    Health::Failed => "failed",
                    Health::Changing => "activating",
                };
                let (dns, dhcp) = (word(Daemon::Dns), word(Daemon::Dhcp));
                Ok(format!("active\n{dns}\n{dhcp}\nactive\ninactive\n"))
            }
            other => Recorded::router().run(other),
        }
    }

    fn read(&self, file: SystemFile) -> Result<String, ProbeError> {
        match file {
            SystemFile::Ipv4Forwarding | SystemFile::Ipv6Forwarding => {
                Ok(format!("{}\n", u8::from(self.state().forwards)))
            }
            other => Recorded::router().read(other),
        }
    }
}

impl CommandRunner for Machine {
    fn run(&self, command: WriteCommand<'_>, limit: Duration) -> Result<(), CommandError> {
        let mut state = self.state();
        let tool = command.tool();
        if !state.tools.contains(&tool) {
            return Err(ProbeError::Missing(tool.name()).into());
        }
        if limit.is_zero() {
            return Err(ProbeError::Timeout(tool.name()).into());
        }
        let log = |state: &mut State, verb: &str, daemon: Daemon| {
            state.log.push(format!("{verb} {}", daemon.unit()));
        };
        match command {
            WriteCommand::Check(daemon, config) => {
                assert!(config.as_path().starts_with(&state.root), "{config:?}");
                log(&mut state, "check", daemon);
                if state.real_checkers {
                    // The root key of this host may not be there. The rest is as rendered.
                    let text = fs::read_to_string(config.as_path()).unwrap();
                    let key = state.root.join(&TRUST_ANCHOR[1..]);
                    let text = text.replace(TRUST_ANCHOR, key.to_str().unwrap());
                    fs::write(config.as_path(), text).unwrap();
                    drop(state);
                    return check_on_host(daemon, config, limit);
                }
                let text = fs::read_to_string(config.as_path()).unwrap();
                let bad = state.check_refuses.filter(|(bad, _)| *bad == daemon);
                if bad.is_some_and(|(_, bad)| text.contains(bad)) {
                    let file = config.as_path().display();
                    return Err(refused(tool, &format!("{file}:1: error\n")));
                }
            }
            WriteCommand::ReloadUnits => {
                state.log.push("daemon-reload".to_owned());
                let root = TargetRoot::new(&state.root).unwrap();
                for (daemon, unit) in &mut state.units {
                    unit.drop_in = fs::read_to_string(root.switch_path(*daemon)).ok();
                }
            }
            WriteCommand::ForgetFailures(_) => {}
            WriteCommand::Restart(daemon) => {
                log(&mut state, "restart", daemon);
                return state.start(daemon);
            }
            WriteCommand::Stop(daemon) => {
                log(&mut state, "stop", daemon);
                state.units.get_mut(&daemon).unwrap().health = Health::Inactive;
            }
        }
        Ok(())
    }

    fn reached(&self, daemon: Daemon, point: WritePoint) -> Result<(), CommandError> {
        let mut state = self.state();
        if state.fails_after != Some((daemon, point)) {
            return Ok(());
        }
        state.fails_after = None;
        Err(refused(Tool::Systemctl, "injected fault"))
    }
}

/// `lo`, the WAN port with an address of DHCP, the LAN port and a port without an address.
fn addresses() -> Value {
    let link = |name: &str, own: &[(&str, u8)]| {
        let own: Vec<Value> = own
            .iter()
            .map(|(ip, length)| json!({"local": ip, "prefixlen": length}))
            .collect();
        json!({"ifname": name, "flags": ["UP"], "mtu": 1500, "link_type": "ether",
            "address": "02:00:00:00:00:02", "addr_info": own})
    };
    json!([
        link("lo", &[("127.0.0.1", 8), ("::1", 128)]),
        link("eth0", &[("203.0.113.7", 24)]),
        link("eth1", &[("192.0.2.1", 24), ("2001:db8::1", 64)]),
        link("eth2", &[("198.51.100.1", 25)]),
        link("eth3", &[]),
    ])
}

/// Every file below a directory with its content, and every directory with none.
pub fn tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut open = vec![root.to_owned()];
    while let Some(directory) = open.pop() {
        for entry in fs::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            let content = if path.is_dir() {
                open.push(path.clone());
                None
            } else {
                Some(fs::read(&path).unwrap())
            };
            found.insert(path, content);
        }
    }
    found
}

pub fn document(value: &Value) -> DesiredState {
    DesiredState::from_value(value.clone()).unwrap()
}

/// DNS and DHCP on the LAN port, and nothing else is managed.
pub fn base_doc() -> Value {
    let unmanaged = json!({"managed": false});
    json!({
        "schema": "panoptikon.routerd/v1",
        "requires": [],
        "resources": {
            "interfaces": unmanaged, "routes": unmanaged, "wan.pppoe": unmanaged,
            "firewall.filter": unmanaged, "firewall.nat": unmanaged,
            "dns.resolver": {
                "managed": true,
                "listen": ["eth1"],
                "upstreams": [{"address": "203.0.113.53"}],
                "host_overrides":
                    [{"name": "web.home.example.test", "addresses": ["192.0.2.20"]}],
                "domain_overrides": [],
            },
            "dhcp.v4": {
                "managed": true,
                "scopes": [{
                    "interface": "eth1",
                    "range_start": "192.0.2.100", "range_end": "192.0.2.199",
                    "lease_seconds": 3600, "gateway": "192.0.2.1",
                    "dns_servers": ["192.0.2.1"], "domain": "home.example.test",
                    "reservations":
                        [{"mac": "02:00:00:00:00:01", "ip": "192.0.2.20", "hostname": "web"}],
                }],
            },
        },
    })
}

/// A change of both sections.
pub fn both_changed() -> Value {
    let mut doc = base_doc();
    doc["resources"]["dns.resolver"]["host_overrides"][0]["addresses"] = json!(["192.0.2.66"]);
    doc["resources"]["dhcp.v4"]["scopes"][0]["reservations"][0]["ip"] = json!("192.0.2.66");
    doc
}

pub type Adapter = LinuxServiceAdapter<Machine, Machine>;
type Live = Shared<Adapter>;

/// The host with routerd and the guard.
pub struct World {
    // Removed at the end.
    root: TempDir,
    pub machine: Machine,
    pub live: Live,
    pub host: SimulatedHost,
    /// The process of routerd.
    pub routerd: SimulatedHost,
    pub engine: RouterdEngine<Live>,
    guard: Guard<Live>,
}

pub fn adapter(machine: &Machine, root: &Path) -> Adapter {
    let root = TargetRoot::new(root).unwrap();
    LinuxServiceAdapter::new(root, machine.clone(), machine.clone())
}

pub fn armed(machine: &Machine, root: &Path) -> Adapter {
    adapter(machine, root).with_revert_guard(RevertSurvives::ALL.to_vec())
}

/// A host without routerd.
pub fn bare() -> (TempDir, Machine) {
    let root = tempfile::tempdir().unwrap();
    let machine = Machine::new(root.path());
    (root, machine)
}

fn local() -> AuthContext {
    AuthContext {
        principal: Principal::LocalAdmin,
        ..core()
    }
}

impl World {
    /// The platform still has everything.
    pub fn adopted() -> Self {
        Self::with(History::adopted())
    }

    /// The host runs this document as its confirmed generation 1.
    pub fn running(doc: &Value) -> Self {
        let number = |n| Generation::new(n).unwrap();
        Self::with(History {
            adopted: true,
            head: number(1),
            confirmed: number(1),
            generations: vec![StoredGeneration {
                generation: number(1),
                base_generation: number(0),
                state: TransactionState::Confirmed,
                document: document(doc),
            }],
        })
    }

    fn with(history: History) -> Self {
        let (root, machine) = bare();
        let mut live = Shared::new(armed(&machine, root.path()));
        let host = SimulatedHost::new(Target::Linux);
        let mut store = Store::new(Box::new(host.start_process()));
        store.create(&uuid(0xe), &history).unwrap();
        let settled = settle(Box::new(host.start_process()), true);
        assert!(matches!(settled.state, SafeState::Lkg(_)), "{settled:?}");
        network_step(Box::new(host.start_process()), &mut live);
        let guard = Guard::new(live.clone(), Box::new(host.start_process()));

        let routerd = host.start_routerd();
        let store = Store::new(Box::new(routerd.clone()));
        let config = EngineConfig {
            store_epoch: uuid(0xe),
            boot_id: host.boot_id(),
            policy: Default::default(),
            history: store.history().unwrap(),
            replay: ReplayLimits::default(),
            signer: Box::new(SimulatorSigner),
        };
        let commit = CommitConfirm {
            store,
            device_id: uuid(0xd),
            rules: ConfirmRules::default(),
            approvals: Box::new(Approvers::default()),
            sockets: Box::new(SimulatedSockets::default()),
            challenges: Box::new(SimulatedChallenges::new(Duration::from_millis(1))),
        };
        let engine = RouterdEngine::with_commit_confirm(live.clone(), config, commit).unwrap();
        let mut world = Self {
            root,
            machine,
            live,
            host,
            routerd,
            engine,
            guard,
        };
        world.guard.poll();
        world.machine.state().log.clear();
        world
    }

    pub fn root(&self) -> &Path {
        self.root.path()
    }

    fn now(&self) -> Duration {
        self.host.boottime().unwrap()
    }

    pub fn stage(&mut self, id: u64, doc: &Value) -> TransactionStatus {
        self.try_stage(id, doc).unwrap()
    }

    pub fn try_stage(&mut self, id: u64, doc: &Value) -> Result<TransactionStatus, ProtocolError> {
        let now = self.now();
        let state = document(doc);
        let params = ConfigStage {
            transaction_id: uuid(id),
            expected: self.engine.revision(),
            desired: DesiredSource::Document {
                digest: digest(&state).unwrap(),
                state: Box::new(state),
            },
            drift_digest: self.engine.status(now).unwrap().drift.digest,
            actor: Actor::new("operator@example.test").unwrap(),
            comment: None,
        };
        let staged = self.engine.stage(&core(), &params, now)?;
        Ok(staged.transaction.expect("the document changes something"))
    }

    /// Stage a document that is valid and apply it, until there is nothing more to do now.
    pub fn apply(&mut self, id: u64, doc: &Value) -> Progress {
        self.apply_until(id, doc, |_| false)
    }

    /// The same, but stop as soon as this is true.
    pub fn apply_until(&mut self, id: u64, doc: &Value, stop: fn(&Machine) -> bool) -> Progress {
        let transaction = self.stage(id, doc);
        let state = transaction.state;
        assert_eq!(
            state,
            TransactionState::Validated,
            "{:?}",
            transaction.error
        );
        let params = ConfigApply {
            transaction_id: transaction.transaction_id,
            generation: transaction.generation,
            plan_digest: transaction.plan_digest.unwrap(),
            confirm_window_seconds: ConfirmWindowSeconds::new(300).unwrap(),
            actor: Actor::new("operator@example.test").unwrap(),
            approval: None,
        };
        let now = self.now();
        self.engine.apply(&core(), &params, now).unwrap();
        for _ in 0..50 {
            self.guard.poll();
            match self.tick(Duration::from_millis(50)) {
                Progress::Applying if !stop(&self.machine) => {}
                progress => return progress,
            }
        }
        panic!("the apply does not end");
    }

    fn tick(&mut self, time: Duration) -> Progress {
        self.host.advance(time);
        let now = self.now();
        self.engine.poll(now)
    }

    /// Confirm on the console.
    pub fn confirm(&mut self, id: u64) -> Result<TransactionStatus, ProtocolError> {
        self.host.advance(Duration::from_secs(1));
        let now = self.now();
        let statement = self.engine.approval_statement(ApprovalPurpose::Confirm)?;
        let params = ConfigConfirm {
            transaction_id: uuid(id),
            generation: statement.generation,
            confirm_challenge: statement.challenge,
            evidence: vec![ConfirmEvidence {
                kind: EvidenceType::Local,
                policy_id: None,
                approval: None,
                path: None,
            }],
            actor: Actor::new("root").unwrap(),
        };
        let auth = local();
        let session = Session {
            auth: &auth,
            opened: now,
        };
        self.engine.confirm(session, &params, now)
    }

    /// Let the guard and routerd run for a while, and past the deadline.
    pub fn wait(&mut self) {
        for _ in 0..400 {
            self.step();
        }
    }

    /// One second.
    pub fn step(&mut self) {
        self.guard.poll();
        self.tick(Duration::from_secs(1));
    }

    pub fn outcome(&self, id: u64) -> Option<TransactionState> {
        let store = Store::new(Box::new(self.host.inspect()));
        let journal = store.journal().unwrap();
        journal.decision(&uuid(id)).map(|decision| decision.state)
    }

    pub fn is_open(&self) -> bool {
        self.host.peek(File::Tx).is_some()
    }

    /// Resources that differ from the last-known-good generation.
    pub fn drift(&mut self) -> Vec<String> {
        let now = self.now();
        let drift = self.engine.status(now).unwrap().drift;
        let items = drift.items.iter();
        items
            .map(|item| item.resource.as_str().to_owned())
            .collect()
    }
}
