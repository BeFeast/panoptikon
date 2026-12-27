//! A Linux host in a temporary directory: nftables, conntrack, systemd, Unbound and dnsmasq as
//! far as the write adapter can see them.
//!
//! It reads what the real ones would read. A daemon starts with the file that its drop-in names,
//! and systemd knows a drop-in only after it was told to read its units again.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use routerd_engine::canonical::digest;
use routerd_engine::confirm::{CommitConfirm, ConfirmRules, SimulatedChallenges, SocketTable};
use routerd_engine::engine::commit::Progress;
use routerd_engine::host::{File, Target};
use routerd_engine::settle::{network_step, settle, SafeState};
use routerd_engine::{
    Approvers, EngineConfig, Guard, History, Host, LocalPolicy, ManagementPath, ReplayLimits,
    RouterdEngine, Session, Shared, SigningKey, SimulatedHost, SimulatorSigner, Store,
    StoredGeneration,
};
use routerd_linux::write::{
    check_on_host, CommandError, CommandRunner, ConntrackFamily, Daemon, TargetRoot, WriteCommand,
    WritePoint,
};
use routerd_linux::{LinuxServiceAdapter, ProbeError, ReadCommand, SystemFile, SystemProbe, Tool};
use routerd_protocol::capabilities::RevertSurvives;
use routerd_protocol::common::{
    Actor, Generation, IfName, Ip, MacAddr, NonEmpty, Port, Prefix, ZoneName,
};
use routerd_protocol::desired_state::DesiredState;
use routerd_protocol::handshake::{AuthContext, Principal};
use routerd_protocol::transaction::{
    ApprovalPurpose, ConfigApply, ConfigConfirm, ConfigStage, ConfirmEvidence,
    ConfirmWindowSeconds, DesiredSource, EvidenceType, PathEvidence, TransactionState,
    TransactionStatus,
};
use routerd_protocol::{ProtocolError, Wire};
use serde_json::{json, Value};
use tempfile::TempDir;

use crate::support::{core, uuid, Recorded};

pub const PLATFORM: &str = "the configuration of the platform";

pub const TRUST_ANCHOR: &str = "/var/lib/unbound/root.key";

pub const APPLY_REALTIME_NS: u64 = 1_800_000_000_000_000_000;
const APPLY_BOOTTIME_NS: u64 = 1_000_000_000;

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

/// An interruption or an unexpected readback of the nft batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirewallFault {
    Before,
    After,
    Ignored,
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
    pub service_reads: usize,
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
    pub nft: Value,
    pub nft_check_refuses: bool,
    pub nft_apply_fault: Option<FirewallFault>,
    pub conntrack: BTreeMap<(ConntrackFamily, u32), Option<u64>>,
    pub conntrack_expire_on_delete: Option<(ConntrackFamily, u32)>,
    pub conntrack_timestamps: Option<bool>,
    pub conntrack_clock: (u64, u64),
    pub conntrack_cleanup_refuses: bool,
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
            service_reads: 0,
            check_refuses: None,
            load_refuses: None,
            ends_at_once: None,
            fails_after: None,
            real_checkers: false,
            nft: json!({"nftables": []}),
            nft_check_refuses: false,
            nft_apply_fault: None,
            conntrack: BTreeMap::new(),
            conntrack_expire_on_delete: None,
            conntrack_timestamps: Some(true),
            conntrack_clock: (APPLY_REALTIME_NS, APPLY_BOOTTIME_NS),
            conntrack_cleanup_refuses: false,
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
    fn conntrack_xml(&self, family: ConntrackFamily) -> String {
        let (name, protocol, src, dst) = match family {
            ConntrackFamily::V4 => ("ipv4", 2, "192.0.2.50", "203.0.113.7"),
            ConntrackFamily::V6 => ("ipv6", 10, "2001:db8::50", "2001:db8:1::7"),
        };
        let mut xml = "<conntrack>".to_owned();
        let mut any = false;
        for ((_, id), started) in self
            .conntrack
            .iter()
            .filter(|((found, _), _)| *found == family)
        {
            any = true;
            xml.push_str("<flow>");
            for (direction, src, dst, sport, dport) in [
                ("original", src, dst, 49152, 8443),
                ("reply", dst, src, 8443, 49152),
            ] {
                write!(
                    xml,
                    concat!(
                    "<meta direction=\"{}\"><layer3 protonum=\"{}\" protoname=\"{}\">",
                    "<src>{}</src><dst>{}</dst></layer3><layer4 protonum=\"6\" protoname=\"tcp\">",
                    "<sport>{}</sport><dport>{}</dport></layer4></meta>"
                ),
                    direction, protocol, name, src, dst, sport, dport
                )
                .unwrap();
            }
            write!(xml, "<meta direction=\"independent\"><id>{id}</id>").unwrap();
            if let Some(started) = started {
                write!(xml, "<timestamp><start>{started}</start></timestamp>").unwrap();
            }
            xml.push_str("</meta></flow>");
        }
        if any {
            xml.push_str("</conntrack>");
            xml
        } else {
            String::new()
        }
    }

    /// Evaluate the closed nft transaction forms on a copy, then replace the old ruleset.
    fn nft_batch(&self, path: &Path) -> Value {
        assert!(path.starts_with(&self.root), "{path:?}");
        let batch: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        let mut next = self.nft.clone();
        let objects = next["nftables"].as_array_mut().unwrap();
        for operation in batch["nftables"].as_array().unwrap() {
            if operation.get("metainfo").is_some() {
                continue;
            }
            if let Some(delete) = operation.get("delete") {
                let table = &delete["table"];
                objects.retain(|object| {
                    let (kind, body) = object.as_object().unwrap().iter().next().unwrap();
                    let name = if kind == "table" {
                        &body["name"]
                    } else {
                        &body["table"]
                    };
                    body["family"] != table["family"] || name != &table["name"]
                });
                continue;
            }
            let add = operation.get("add").expect("a closed nft add/delete batch");
            if let Some(table) = add.get("table") {
                if objects.iter().any(|object| {
                    object["table"]["family"] == table["family"]
                        && object["table"]["name"] == table["name"]
                }) {
                    continue;
                }
            }
            objects.push(add.clone());
        }
        next
    }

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
        let mut state = self.state();
        match command {
            ReadCommand::Addresses => Ok(state.addresses.to_string()),
            ReadCommand::FullRuleset => Ok(state.nft.to_string()),
            ReadCommand::ConntrackV4 => Ok(state.conntrack_xml(ConntrackFamily::V4)),
            ReadCommand::ConntrackV6 => Ok(state.conntrack_xml(ConntrackFamily::V6)),
            ReadCommand::Services => {
                state.service_reads += 1;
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
            SystemFile::ConntrackTimestamp => self
                .state()
                .conntrack_timestamps
                .map(|enabled| format!("{}\n", u8::from(enabled)))
                .ok_or(ProbeError::Missing(file.path())),
            other => Recorded::router().read(other),
        }
    }

    fn conntrack_clock(&self) -> Option<(u64, u64)> {
        Some(self.state().conntrack_clock)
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
            WriteCommand::CheckFirewall(config) => {
                state.log.push("check firewall".to_owned());
                if state.nft_check_refuses {
                    return Err(refused(tool, "injected checker failure"));
                }
                state.nft_batch(config.as_path());
            }
            WriteCommand::ApplyFirewall(config) => {
                state.log.push("apply firewall".to_owned());
                let fault = state.nft_apply_fault.take();
                if fault == Some(FirewallFault::Before) {
                    return Err(refused(tool, "injected failure before nft commit"));
                }
                if fault == Some(FirewallFault::Ignored) {
                    return Ok(());
                }
                state.nft = state.nft_batch(config.as_path());
                if fault == Some(FirewallFault::After) {
                    return Err(ProbeError::Timeout(tool.name()).into());
                }
            }
            WriteCommand::DeleteConntrack(family, id) => {
                state.log.push(format!("delete conntrack {family:?} {id}"));
                if state.conntrack_cleanup_refuses {
                    return Err(refused(tool, "injected conntrack cleanup failure"));
                }
                let key = (family, id);
                if state.conntrack_expire_on_delete == Some(key) {
                    state.conntrack_expire_on_delete = None;
                    assert!(
                        state.conntrack.remove(&key).is_some(),
                        "entry was never listed"
                    );
                }
                // An expired entry is already gone, so deletion succeeds either way.
                state.conntrack.remove(&key);
            }
            WriteCommand::FlushConntrack => {
                state.log.push("flush conntrack".to_owned());
                if state.conntrack_cleanup_refuses {
                    return Err(refused(tool, "injected conntrack cleanup failure"));
                }
                state.conntrack.clear();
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
    let link = |name: &str, index: u8, own: &[(&str, u8)]| {
        let own: Vec<Value> = own
            .iter()
            .map(|(ip, length)| json!({"local": ip, "prefixlen": length}))
            .collect();
        json!({"ifname": name, "flags": ["UP"], "mtu": 1500, "link_type": "ether",
            "address": format!("02:00:00:00:00:{index:02x}"), "addr_info": own})
    };
    json!([
        link("lo", 0, &[("127.0.0.1", 8), ("::1", 128)]),
        link("eth0", 1, &[("203.0.113.7", 24)]),
        link("eth1", 2, &[("192.0.2.1", 24), ("2001:db8::1", 64)]),
        link("eth2", 3, &[("198.51.100.1", 25)]),
        link("eth3", 4, &[]),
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

pub fn firewall_policy() -> LocalPolicy {
    let path = |address: &str, peer: &str| ManagementPath {
        interface: IfName::new("eth1").unwrap(),
        hardware: MacAddr::new("02:00:00:00:00:02").unwrap(),
        address: Some(Prefix::new(address).unwrap()),
        peers: NonEmpty::new(vec![Prefix::new(peer).unwrap()]).unwrap(),
        ports: vec![Port::new(443).unwrap()],
    };
    LocalPolicy {
        management: vec![
            path("192.0.2.1/24", "192.0.2.0/24"),
            path("2001:db8::1/64", "2001:db8::/64"),
            ManagementPath {
                interface: IfName::new("eth0").unwrap(),
                hardware: MacAddr::new("02:00:00:00:00:01").unwrap(),
                address: Some(Prefix::new("203.0.113.7/24").unwrap()),
                peers: NonEmpty::new(vec![Prefix::new("203.0.113.9/32").unwrap()]).unwrap(),
                ports: Vec::new(),
            },
        ],
    }
}

pub fn firewall_zones() -> BTreeMap<ZoneName, Vec<IfName>> {
    [("wan", "eth0"), ("lan", "eth1"), ("guest", "eth2")]
        .into_iter()
        .map(|(zone, link)| {
            (
                ZoneName::new(zone).unwrap(),
                vec![IfName::new(link).unwrap()],
            )
        })
        .collect()
}

#[derive(Clone, Default)]
struct Sockets(Arc<Mutex<Vec<PathEvidence>>>);

impl SocketTable for Sockets {
    fn is_established(&self, path: &PathEvidence) -> bool {
        self.0.lock().unwrap().contains(path)
    }

    fn own_addresses(&self) -> Result<Vec<Prefix>, ProtocolError> {
        Ok(Vec::new())
    }
}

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
    sockets: Sockets,
    firewall: bool,
}

pub fn adapter(machine: &Machine, root: &Path) -> Adapter {
    let root = TargetRoot::new(root).unwrap();
    LinuxServiceAdapter::new(root, machine.clone(), machine.clone())
}

pub fn armed(machine: &Machine, root: &Path) -> Adapter {
    adapter(machine, root).with_revert_guard(RevertSurvives::ALL.to_vec())
}

pub fn armed_firewall(machine: &Machine, root: &Path) -> Adapter {
    armed(machine, root).with_firewall(firewall_policy(), firewall_zones())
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
        Self::with(History::adopted(), false)
    }

    /// The host runs this document as its confirmed generation 1.
    pub fn running(doc: &Value) -> Self {
        Self::running_with(doc, false)
    }

    pub fn firewall(doc: &Value) -> Self {
        Self::running_with(doc, true)
    }

    pub fn firewall_adopted() -> Self {
        Self::with(History::adopted(), true)
    }

    fn running_with(doc: &Value, firewall: bool) -> Self {
        let number = |n| Generation::new(n).unwrap();
        Self::with(
            History {
                adopted: true,
                head: number(1),
                confirmed: number(1),
                generations: vec![StoredGeneration {
                    generation: number(1),
                    base_generation: number(0),
                    state: TransactionState::Confirmed,
                    document: document(doc),
                }],
            },
            firewall,
        )
    }

    fn with(history: History, firewall: bool) -> Self {
        let (root, machine) = bare();
        let adapter = if firewall { armed_firewall } else { armed };
        let mut live = Shared::new(adapter(&machine, root.path()));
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
            policy: if firewall {
                firewall_policy()
            } else {
                LocalPolicy::default()
            },
            history: store.history().unwrap(),
            replay: ReplayLimits::default(),
            signer: Box::new(SimulatorSigner),
        };
        let sockets = Sockets::default();
        let mut approvers = Approvers::default();
        if firewall {
            approvers.enroll(test_approver().public().clone());
        }
        let commit = CommitConfirm {
            store,
            device_id: uuid(0xd),
            rules: ConfirmRules::default(),
            approvals: Box::new(approvers),
            sockets: Box::new(sockets.clone()),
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
            sockets,
            firewall,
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
        let state = document(doc);
        let desired = DesiredSource::Document {
            digest: digest(&state).unwrap(),
            state: Box::new(state),
        };
        self.stage_source(id, desired, &core())
    }

    fn stage_source(
        &mut self,
        id: u64,
        desired: DesiredSource,
        actor: &AuthContext,
    ) -> Result<TransactionStatus, ProtocolError> {
        let now = self.now();
        let params = ConfigStage {
            transaction_id: uuid(id),
            expected: self.engine.revision(),
            desired,
            drift_digest: self.engine.status(now).unwrap().drift.digest,
            actor: Actor::new("operator@example.test").unwrap(),
            comment: None,
        };
        let staged = self.engine.stage(actor, &params, now)?;
        Ok(staged.transaction.expect("the document changes something"))
    }

    /// Stage a document that is valid and apply it, until there is nothing more to do now.
    pub fn apply(&mut self, id: u64, doc: &Value) -> Progress {
        self.apply_until(id, doc, |_| false)
    }

    /// The same, but stop as soon as this is true.
    pub fn apply_until(&mut self, id: u64, doc: &Value, stop: fn(&Machine) -> bool) -> Progress {
        let transaction = self.stage(id, doc);
        self.begin_apply(transaction, &core()).unwrap();
        self.poll_apply(stop)
    }

    fn begin_apply(
        &mut self,
        transaction: TransactionStatus,
        actor: &AuthContext,
    ) -> Result<(), ProtocolError> {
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
        self.engine.apply(actor, &params, now)?;
        Ok(())
    }

    fn poll_apply(&mut self, stop: fn(&Machine) -> bool) -> Progress {
        for _ in 0..50 {
            self.guard.poll();
            match self.tick(Duration::from_millis(50)) {
                Progress::Applying if !stop(&self.machine) => {}
                progress => return progress,
            }
        }
        panic!("the apply does not end");
    }

    /// Stage and apply the chosen generation on the local console.
    pub fn restore_generation(&mut self, id: u64, generation: u64) -> Progress {
        let caller = local();
        let previous = DesiredSource::Restore(Generation::new(generation).unwrap());
        let transaction = self.stage_source(id, previous, &caller).unwrap();
        self.begin_apply(transaction, &caller).unwrap();
        self.poll_apply(|_| false)
    }

    pub fn begin_apply_as_core(
        &mut self,
        transaction: TransactionStatus,
    ) -> Result<(), ProtocolError> {
        self.begin_apply(transaction, &core())
    }

    pub fn connect(&self, peer: &str, port: u16) -> PathEvidence {
        let path = PathEvidence {
            local_address: Ip::new("192.0.2.1").unwrap(),
            local_port: Port::new(port).unwrap(),
            peer_address: Ip::new(peer).unwrap(),
            accepted_boot_ms: self.now().as_millis().try_into().unwrap(),
        };
        self.sockets.0.lock().unwrap().push(path.clone());
        path
    }

    pub fn confirm_from_core(
        &mut self,
        id: u64,
        path: PathEvidence,
        old_session: bool,
    ) -> Result<TransactionStatus, ProtocolError> {
        let statement = self.engine.approval_statement(ApprovalPurpose::Confirm)?;
        let params = ConfigConfirm {
            transaction_id: uuid(id),
            generation: statement.generation,
            confirm_challenge: statement.challenge.clone(),
            evidence: vec![ConfirmEvidence {
                kind: EvidenceType::OperatorSigned,
                policy_id: None,
                approval: Some(test_approver().approve(&statement).unwrap()),
                path: Some(path),
            }],
            actor: Actor::new("operator@example.test").unwrap(),
        };
        let now = self.now();
        let opened = if old_session { Duration::ZERO } else { now };
        let session = Session {
            auth: &core(),
            opened,
        };
        self.engine.confirm(session, &params, now)
    }

    /// The guard starts in a separate process and uses only the store and the target files.
    pub fn restart_guard(&mut self) {
        assert!(self.firewall);
        let live = Shared::new(armed_firewall(&self.machine, self.root()));
        self.guard = Guard::new(live, Box::new(self.host.start_process()));
    }

    /// Restart the user-space settle, network and guard steps of the same kernel boot.
    pub fn reload_network(&mut self) {
        self.routerd.kill();
        let selected = settle(Box::new(self.host.start_process()), true);
        assert!(matches!(selected.state, SafeState::Lkg(_)), "{selected:?}");
        let mut adapter = armed_firewall(&self.machine, self.root());
        let loaded = network_step(Box::new(self.host.start_process()), &mut adapter);
        assert_eq!(loaded, selected.state);
        self.restart_guard();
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

fn test_approver() -> SigningKey {
    SigningKey::from_seed(&[77; 32]).unwrap()
}
