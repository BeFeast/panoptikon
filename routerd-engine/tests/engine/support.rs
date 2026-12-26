use std::collections::BTreeSet;
use std::time::Duration;

use routerd_engine::canonical::digest;
use routerd_engine::{
    EngineConfig, History, LocalPolicy, ManagementPath, Profile, ReplayLimits, RouterdEngine,
    SigningKey, SimulatorAdapter, SimulatorSigner, StoredGeneration,
};
use routerd_protocol::common::{
    Actor, Generation, IfName, MacAddr, NonEmpty, Port, Prefix, SlotName, Uuid,
};
use routerd_protocol::desired_state::DesiredState;
use routerd_protocol::frame::{RequestEnvelope, Response};
use routerd_protocol::handshake::{AuthContext, Grant, Principal, Transport};
use routerd_protocol::transaction::{
    ConfigPlan, ConfigRevert, ConfigStage, DesiredSource, PlanReport, StageResult, TransactionState,
};
use routerd_protocol::{ErrorCode, ProtocolError, Revision, Wire};
use serde_json::{json, Value};

pub type Engine = RouterdEngine<SimulatorAdapter>;

pub const START: Duration = Duration::from_secs(1000);

pub fn uuid(n: u64) -> Uuid {
    Uuid::new(format!("00000000-0000-4000-8000-{n:012x}")).unwrap()
}

/// The key pair of an approver who is known by a word.
pub fn approver(name: &str) -> SigningKey {
    let mut seed = [0; 32];
    seed.copy_from_slice(&digest(&name).unwrap().as_str().as_bytes()[..32]);
    SigningKey::from_seed(&seed).unwrap()
}

pub fn generation(n: u64) -> Generation {
    Generation::new(n).unwrap()
}

/// A complete document that uses every section and most features.
pub fn linux_json() -> Value {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../routerd-protocol/tests/fixtures/valid/desired_state/linux-full.json"
    ))
    .unwrap();
    fixture["state"].clone()
}

/// The same network without what the OpenWrt profile lacks.
pub fn openwrt_json() -> Value {
    let mut doc = linux_json();
    doc["requires"] = json!(["interfaces.vlan", "firewall.nat"]);
    let resources = doc["resources"].as_object_mut().unwrap();
    resources.remove("wan.pppoe");
    resources["routes"]["items"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    let dns = resources["dns.resolver"].as_object_mut().unwrap();
    dns.remove("dnssec");
    dns.insert("upstreams".into(), json!([{"address": "203.0.113.53"}]));
    doc
}

pub fn document(value: &Value) -> DesiredState {
    DesiredState::from_value(value.clone()).unwrap_or_else(|e| panic!("{e} {:?}", e.details))
}

/// The base document with one more low-risk DNS record per number.
pub fn variant(n: u64) -> Value {
    let mut doc = linux_json();
    let hosts = doc["resources"]["dns.resolver"]["host_overrides"]
        .as_array_mut()
        .unwrap();
    hosts.push(json!({"name": format!("host-{n}.example.test"), "addresses": ["192.0.2.30"]}));
    doc
}

pub fn source(doc: &DesiredState) -> DesiredSource {
    DesiredSource::Document {
        state: Box::new(doc.clone()),
        digest: digest(doc).unwrap(),
    }
}

/// Hardware address of the n-th port of [`device`]: 1 is eth0, 2 is eth1.
pub fn port_address(n: u8) -> MacAddr {
    MacAddr::new(format!("02:00:00:00:00:{n:02x}")).unwrap()
}

/// Management on the LAN: SSH and HTTPS on eth1.
pub fn lan_policy() -> LocalPolicy {
    LocalPolicy {
        management: vec![ManagementPath {
            interface: IfName::new("eth1").unwrap(),
            hardware: port_address(2),
            address: Some(Prefix::new("192.0.2.1/24").unwrap()),
            ports: vec![Port::new(22).unwrap(), Port::new(443).unwrap()],
            peers: NonEmpty::new(vec![Prefix::new("192.0.2.0/24").unwrap()]).unwrap(),
        }],
    }
}

pub fn device(profile: Profile) -> SimulatorAdapter {
    let ports = ["eth0", "eth1"].map(|name| IfName::new(name).unwrap());
    let mut device = SimulatorAdapter::new(profile, ports);
    for slot in ["pppoe-user", "pppoe-password"] {
        device.provision_secret(SlotName::new(slot).unwrap());
    }
    device
}

/// History with `doc` as confirmed generation 1.
pub fn confirmed(doc: &DesiredState) -> History {
    History {
        adopted: true,
        head: generation(1),
        confirmed: generation(1),
        generations: vec![StoredGeneration {
            generation: generation(1),
            base_generation: generation(0),
            state: TransactionState::Confirmed,
            document: doc.clone(),
        }],
    }
}

pub fn config(policy: LocalPolicy, history: History) -> EngineConfig {
    EngineConfig {
        store_epoch: uuid(0xe),
        boot_id: uuid(0xb),
        policy,
        history,
        replay: ReplayLimits::default(),
        signer: Box::new(SimulatorSigner),
    }
}

/// A device that runs `doc` as its confirmed generation 1.
pub fn running(profile: Profile, doc: &Value) -> Engine {
    let doc = document(doc);
    let mut device = device(profile);
    device.apply(&doc.resources).unwrap();
    Engine::new(device, config(lan_policy(), confirmed(&doc))).unwrap()
}

pub fn linux() -> Engine {
    running(Profile::Linux, &linux_json())
}

pub fn core(n: u64) -> AuthContext {
    AuthContext {
        principal: Principal::Core(uuid(n)),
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

pub fn stage_request(id: u64, expected: Revision, doc: &Value) -> ConfigStage {
    ConfigStage {
        transaction_id: uuid(id),
        expected,
        desired: source(&document(doc)),
        drift_digest: None,
        actor: Actor::new("operator@example.test").unwrap(),
        comment: None,
    }
}

pub fn revert_request(id: u64, number: u64) -> ConfigRevert {
    ConfigRevert {
        transaction_id: uuid(id),
        generation: generation(number),
        comment: None,
        actor: Actor::new("operator@example.test").unwrap(),
    }
}

/// Plan a document against the current revision.
pub fn plan(engine: &mut Engine, doc: &Value) -> PlanReport {
    let params = ConfigPlan {
        expected: engine.revision(),
        desired: source(&document(doc)),
    };
    let report = engine.plan(&core(1), &params, START).unwrap();
    let encoded = serde_json::to_value(&report).unwrap();
    assert_eq!(PlanReport::from_value(encoded).unwrap(), report);
    report
}

/// Stage a document against the current revision.
pub fn stage(engine: &mut Engine, id: u64, doc: &Value) -> Result<StageResult, ProtocolError> {
    let params = stage_request(id, engine.revision(), doc);
    let result = engine.stage(&core(1), &params, START)?;
    result.validate().unwrap();
    Ok(result)
}

pub fn call(engine: &mut Engine, auth: &AuthContext, op: &str, params: Value) -> Response {
    let envelope: RequestEnvelope =
        serde_json::from_value(json!({"id": 7, "op": op, "params": params})).unwrap();
    let response = engine.handle(auth, &envelope.into_request().unwrap(), START);
    response.validate().unwrap();
    response
}

pub fn codes(report: &PlanReport) -> Vec<(ErrorCode, String)> {
    report
        .diagnostics
        .iter()
        .map(|e| (e.code.clone(), e.path().unwrap_or_default().to_owned()))
        .collect()
}

/// Seeded xorshift64*, so that a failure can be repeated.
pub struct Random(u64);

impl Random {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    pub fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let value = self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33;
        usize::try_from(value).unwrap() % bound
    }
}
