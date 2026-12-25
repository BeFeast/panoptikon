use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use routerd_engine::{
    EngineConfig, History, LocalPolicy, ReplayLimits, RouterdEngine, SimulatorSigner,
};
use routerd_openwrt::{
    OpenWrtHost, OpenWrtReadOnlyAdapter, ProbeError, ReadCommand, SystemFile, Tool,
};
use routerd_protocol::common::Uuid;
use routerd_protocol::frame::{RequestEnvelope, Response};
use routerd_protocol::handshake::{AuthContext, Grant, Principal, Transport};
use serde_json::{json, Value};

pub const NOW: Duration = Duration::from_secs(1000);

/// A router that exists only as recorded output.
#[derive(Debug, Clone)]
pub struct Recorded {
    pub tools: BTreeSet<Tool>,
    pub commands: BTreeMap<ReadCommand, Result<String, ProbeError>>,
    pub files: BTreeMap<SystemFile, String>,
}

macro_rules! recorded {
    ($target:literal) => {{
        macro_rules! file {
            ($name:literal) => {
                include_str!(concat!("../fixtures/", $target, "/", $name)).to_owned()
            };
        }
        Recorded {
            tools: Tool::ALL.into_iter().collect(),
            commands: BTreeMap::from([
                (ReadCommand::Board, Ok(file!("board.json"))),
                (ReadCommand::Info, Ok(file!("info.json"))),
                (ReadCommand::Interfaces, Ok(file!("interfaces.json"))),
                (ReadCommand::Devices, Ok(file!("devices.json"))),
                (ReadCommand::Services, Ok(file!("services.json"))),
                (ReadCommand::UciNetwork, Ok(file!("network.uci"))),
                (ReadCommand::UciFirewall, Ok(file!("firewall.uci"))),
                (ReadCommand::UciDhcp, Ok(file!("dhcp.uci"))),
                (ReadCommand::Overlay, Ok(file!("df.txt"))),
            ]),
            files: BTreeMap::from([
                (SystemFile::Release, file!("openwrt_release")),
                (SystemFile::MemInfo, file!("meminfo")),
                (SystemFile::Modules, file!("modules")),
                (SystemFile::Mounts, file!("mounts")),
                (SystemFile::Resolvers, file!("resolv.conf.auto")),
            ]),
        }
    }};
}

impl Recorded {
    /// 16 MiB of flash and 128 MiB of RAM, with the default configuration.
    pub fn er605_v1() -> Self {
        recorded!("er605-v1")
    }

    /// 1 GiB of RAM and NAND, with a larger configuration.
    pub fn arm64() -> Self {
        recorded!("arm64")
    }

    pub fn without(mut self, tool: Tool) -> Self {
        self.tools.remove(&tool);
        self
    }

    pub fn answering(mut self, command: ReadCommand, answer: Result<&str, ProbeError>) -> Self {
        self.commands.insert(command, answer.map(str::to_owned));
        self
    }

    /// Replace text in the output of a command. It has to be there.
    pub fn edited(mut self, command: ReadCommand, from: &str, to: &str) -> Self {
        let text = self.commands[&command].clone().unwrap();
        assert!(text.contains(from), "{from}");
        self.commands.insert(command, Ok(text.replace(from, to)));
        self
    }

    /// Lines after the output of a command.
    pub fn with(mut self, command: ReadCommand, lines: &str) -> Self {
        let text = self.commands[&command].clone().unwrap();
        self.commands.insert(command, Ok(text + lines));
        self
    }

    pub fn adapter(self) -> OpenWrtReadOnlyAdapter<Self> {
        OpenWrtReadOnlyAdapter::new(self)
    }
}

impl OpenWrtHost for Recorded {
    fn installed(&self, tool: Tool) -> bool {
        self.tools.contains(&tool)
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

pub fn engine<H: OpenWrtHost>(
    adapter: OpenWrtReadOnlyAdapter<H>,
) -> RouterdEngine<OpenWrtReadOnlyAdapter<H>> {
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

pub fn ask<H: OpenWrtHost>(
    engine: &mut RouterdEngine<OpenWrtReadOnlyAdapter<H>>,
    op: &str,
    params: Value,
) -> Response {
    let envelope: RequestEnvelope =
        serde_json::from_value(json!({"id": 1, "op": op, "params": params})).unwrap();
    engine.handle(&core(), &envelope.into_request().unwrap(), NOW)
}
