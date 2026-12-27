use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use routerd_engine::{
    EngineConfig, History, LocalPolicy, ReplayLimits, RouterdEngine, SimulatorSigner,
};
use routerd_linux::{LinuxReadOnlyAdapter, ProbeError, ReadCommand, SystemFile, SystemProbe, Tool};
use routerd_protocol::common::Uuid;
use routerd_protocol::frame::{RequestEnvelope, Response};
use routerd_protocol::handshake::{AuthContext, Grant, Principal, Transport};
use serde_json::{json, Value};

pub const NOW: Duration = Duration::from_secs(1000);

/// A host that exists only as recorded output.
#[derive(Debug, Clone)]
pub struct Recorded {
    pub tools: BTreeSet<Tool>,
    pub commands: BTreeMap<ReadCommand, Result<String, ProbeError>>,
    pub files: BTreeMap<SystemFile, String>,
}

impl Recorded {
    /// A router with every tool, on which PPPoE does not run.
    pub fn router() -> Self {
        let text = str::to_owned;
        Self {
            tools: Tool::ALL.into_iter().collect(),
            commands: BTreeMap::from([
                (
                    ReadCommand::Addresses,
                    Ok(text(include_str!("../fixtures/addr.json"))),
                ),
                (
                    ReadCommand::RoutesV4,
                    Ok(text(include_str!("../fixtures/route4.json"))),
                ),
                (
                    ReadCommand::RoutesV6,
                    Ok(text(include_str!("../fixtures/route6.json"))),
                ),
                (
                    ReadCommand::Ruleset,
                    Ok(text(include_str!("../fixtures/nft.json"))),
                ),
                (
                    ReadCommand::Services,
                    Ok(text("active\nactive\nactive\nfailed\ninactive\n")),
                ),
            ]),
            files: BTreeMap::from([
                (SystemFile::ConntrackCount, text("3438\n")),
                (SystemFile::ConntrackMax, text("262144\n")),
                (SystemFile::Ipv6Addresses, String::new()),
                (SystemFile::KernelRelease, text("6.12.0-test\n")),
                (
                    SystemFile::OsRelease,
                    text("NAME=x\nPRETTY_NAME=\"Example Linux 13\"\n"),
                ),
            ]),
        }
    }

    pub fn without(mut self, tool: Tool) -> Self {
        self.tools.remove(&tool);
        self
    }

    pub fn answering(mut self, command: ReadCommand, answer: Result<&str, ProbeError>) -> Self {
        self.commands.insert(command, answer.map(str::to_owned));
        self
    }

    pub fn adapter(self) -> LinuxReadOnlyAdapter<Self> {
        LinuxReadOnlyAdapter::new(self)
    }
}

impl SystemProbe for Recorded {
    fn location(&self, tool: Tool) -> Option<&'static str> {
        self.tools.contains(&tool).then(|| tool.paths()[0])
    }

    fn run(&self, command: ReadCommand) -> Result<String, ProbeError> {
        if !self.installed(command.tool()) {
            return Err(ProbeError::Missing(command.tool().name()));
        }
        self.commands[&command].clone()
    }

    fn read(&self, file: SystemFile) -> Result<String, ProbeError> {
        let found = self.files.get(&file).cloned();
        found.ok_or(ProbeError::Missing(file.path()))
    }
}

pub fn uuid(n: u64) -> Uuid {
    Uuid::new(format!("00000000-0000-4000-8000-{n:012x}")).unwrap()
}

pub fn config() -> EngineConfig {
    EngineConfig {
        store_epoch: uuid(0xe),
        boot_id: uuid(0xb),
        policy: LocalPolicy {
            management: Vec::new(),
        },
        history: History::adopted(),
        replay: ReplayLimits::default(),
        signer: Box::new(SimulatorSigner),
    }
}

pub fn engine<P: SystemProbe>(
    adapter: LinuxReadOnlyAdapter<P>,
) -> RouterdEngine<LinuxReadOnlyAdapter<P>> {
    RouterdEngine::new(adapter, config()).unwrap()
}

/// Core with every grant.
pub fn core() -> AuthContext {
    AuthContext {
        principal: Principal::Core(uuid(1)),
        grants: BTreeSet::from([
            Grant::Observe,
            Grant::Plan,
            Grant::Change,
            Grant::Decide,
            Grant::Action,
            Grant::Identity,
        ]),
        transport: Transport::UnixSocket,
    }
}

pub fn ask<P: SystemProbe>(
    engine: &mut RouterdEngine<LinuxReadOnlyAdapter<P>>,
    op: &str,
    params: Value,
) -> Response {
    let envelope: RequestEnvelope =
        serde_json::from_value(json!({"id": 1, "op": op, "params": params})).unwrap();
    engine.handle(&core(), &envelope.into_request().unwrap(), NOW)
}
