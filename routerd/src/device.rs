//! The engine with its device, and in the simulator the guard and the boot.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use routerd_engine::confirm::{CommitConfirm, ConfirmRules, SimulatedSockets};
use routerd_engine::engine::commit::Progress;
use routerd_engine::engine::report::TelemetryConfig;
use routerd_engine::guard::IDLE_POLL;
use routerd_engine::settle::{load, settle, SafeState};
use routerd_engine::telemetry::{BufferLimits, SavedEvents};
use routerd_engine::{
    Approvers, DeviceSigner, EngineConfig, Guard, History, Host, LocalPolicy, Profile,
    ReplayLimits, RouterdEngine, Session, Shared, SigningKey, SimulatorAdapter, Store,
    TelemetryStreams, WriteAdapter,
};
use routerd_linux::{LinuxReadOnlyAdapter, Reading};
use routerd_protocol::capabilities::CapabilityReport;
use routerd_protocol::common::{IfName, SlotName, Text, Uuid};
use routerd_protocol::frame::{RequestEnvelope, Response};
use routerd_protocol::handshake::{ClockState, Hello, SUPPORTED_PROTOCOLS};
use routerd_protocol::telemetry::Status;
use routerd_protocol::{CoreFrame, ErrorCode, Operation, ProtocolError};

use crate::clock;
use crate::co_located::CoLocated;
use crate::process_host::ProcessHost;
use crate::random::{new_uuid, Challenges};
use crate::shared_device::SharedDevice;
use crate::state::{FileHost, StateDir};

/// Ports of the simulated device, and its secret slots that are filled before the first reset.
const PORTS: [&str; 2] = ["eth0", "eth1"];
const SECRETS: [&str; 2] = ["pppoe-user", "pppoe-password"];

/// Time between two looks at the platform for drift and changed capabilities.
pub(crate) const PLATFORM_CHECK: Duration = Duration::from_secs(5 * 60);
/// Time between two steps of an apply.
const APPLY_POLL: Duration = Duration::from_millis(10);
/// How long a start waits for a guard that has the engine lock.
const START_PATIENCE: Duration = Duration::from_secs(10);

/// The boot-scoped clock of the device.
enum Clock {
    /// The simulated device boots with this process.
    Simulated(FileHost),
    /// The one of the host.
    Host,
}

/// A platform whose state can come from a [`Reading`].
pub trait Platform: WriteAdapter {
    /// Take a new reading of the host. `None` means that the host did not answer.
    fn refresh(&mut self, reading: Option<Reading>);
}

/// Every look at this device reads its file.
impl Platform for SharedDevice {
    fn refresh(&mut self, _reading: Option<Reading>) {}
}

/// The simulated device is in memory and there is nothing to read.
impl Platform for Shared<SimulatorAdapter> {
    fn refresh(&mut self, _reading: Option<Reading>) {}
}

impl Platform for LinuxReadOnlyAdapter<Reading> {
    fn refresh(&mut self, reading: Option<Reading>) {
        let reading = reading.unwrap_or_else(|| self.system().clone().unanswered());
        *self = Self::new(reading);
    }
}

/// What the loop has to do after a [`tick`](Device::tick).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tick {
    pub progress: Progress,
    /// Call again after this time at the latest.
    pub next: Duration,
    /// It is time for [`check_platform`](Device::check_platform), after a
    /// [`refresh`](Device::refresh) if the device has a host. It is said once.
    pub check: bool,
}

pub struct Device<A> {
    engine: RouterdEngine<A>,
    /// The guard, if it is not a process of its own.
    guard: Option<Guard<A>>,
    /// Whether there is a write path. There is none without a guard somewhere.
    can_change: bool,
    clock: Clock,
    id: Uuid,
    boot_id: Uuid,
    checked: Option<Duration>,
}

fn telemetry(saved: Option<SavedEvents>) -> TelemetryConfig {
    TelemetryConfig {
        stream_ids: Box::new(new_uuid),
        max_events: BufferLimits::MAX_EVENTS,
        max_samples: BufferLimits::MAX_SAMPLES,
        saved,
    }
}

/// The keys in the state directory.
pub struct Keys {
    pub approvers: Approvers,
    pub device: SigningKey,
}

/// The secret slots that are filled, as the state directory tells, see
/// [`secret_slots`](crate::state).
pub(crate) fn filled_slots(stored: Option<BTreeSet<SlotName>>) -> Result<BTreeSet<SlotName>> {
    match stored {
        Some(stored) => Ok(stored),
        None => Ok(SECRETS
            .into_iter()
            .map(SlotName::new)
            .collect::<Result<_, _>>()?),
    }
}

/// The simulated device with nothing configured, and with the slots of one that was never
/// reset. Only the check of a document looks at the slots.
pub fn simulated_adapter() -> Result<SimulatorAdapter> {
    simulated_adapter_with(filled_slots(None)?)
}

/// The same with these secret slots filled.
pub(crate) fn simulated_adapter_with(filled: BTreeSet<SlotName>) -> Result<SimulatorAdapter> {
    let ports = PORTS
        .into_iter()
        .map(IfName::new)
        .collect::<Result<Vec<_>, _>>()?;
    let mut adapter = SimulatorAdapter::new(Profile::Linux, ports);
    for slot in filled {
        adapter.provision_secret(slot);
    }
    Ok(adapter)
}

/// The engine of a simulated device, with everything that a change needs but a guard.
pub fn simulated_engine<A: WriteAdapter>(
    adapter: A,
    host: Box<dyn Host + Send>,
    id: &Uuid,
    keys: Keys,
    saved: Option<SavedEvents>,
    co_located: Option<CoLocated>,
) -> Result<RouterdEngine<A>> {
    let start = RouterdEngine::with_commit_confirm;
    start_engine(start, adapter, host, id, keys, saved, co_located)
}

/// The same for `ctl`. `host` has the engine lock, and it is kept until the engine is dropped.
pub(crate) fn simulated_engine_with_lock<A: WriteAdapter>(
    adapter: A,
    host: Box<dyn Host + Send>,
    id: &Uuid,
    keys: Keys,
    co_located: Option<CoLocated>,
) -> Result<RouterdEngine<A>> {
    let start = RouterdEngine::with_lock_kept;
    start_engine(start, adapter, host, id, keys, None, co_located)
}

fn start_engine<A: WriteAdapter>(
    start: fn(A, EngineConfig, CommitConfirm) -> Result<RouterdEngine<A>, ProtocolError>,
    adapter: A,
    host: Box<dyn Host + Send>,
    id: &Uuid,
    keys: Keys,
    saved: Option<SavedEvents>,
    co_located: Option<CoLocated>,
) -> Result<RouterdEngine<A>> {
    let rules = ConfirmRules {
        // Nobody can open a connection to a simulated device, so without a policy there is
        // none to ask for. The signed approval is always required.
        co_located: co_located.is_some(),
        ..ConfirmRules::default()
    };
    let CoLocated { policy, sockets } = co_located.unwrap_or_else(|| CoLocated {
        policy: LocalPolicy::default(),
        sockets: Box::new(SimulatedSockets::default()),
    });
    let boot_id = host.boot_id();
    let store = Store::new(host);
    let config = EngineConfig {
        store_epoch: store.epoch()?,
        boot_id,
        policy,
        history: store.history()?,
        replay: ReplayLimits::default(),
        signer: Box::new(keys.device),
    };
    let commit = CommitConfirm {
        store,
        device_id: id.clone(),
        rules,
        approvals: Box::new(keys.approvers),
        sockets,
        challenges: Box::new(Challenges),
    };
    let mut engine =
        start(adapter, config, commit).context("the engine does not start with this store")?;
    engine.enable_telemetry(telemetry(saved))?;
    Ok(engine)
}

impl Device<Shared<SimulatorAdapter>> {
    /// Boot the simulated device. This closes a change that was open when the last process
    /// ended, like a reboot.
    ///
    /// The device continues the stream of the `saved` events.
    pub fn simulator(
        state: &StateDir,
        id: Uuid,
        keys: Keys,
        saved: Option<SavedEvents>,
    ) -> Result<Self> {
        let host = state.host()?;
        let slots = filled_slots(state.secret_slots()?)?;
        let mut adapter = Shared::new(simulated_adapter_with(slots)?);
        let settled = settle(Box::new(host.clone()), true);
        if let SafeState::Recovery(reason) = settled.state {
            bail!("the store has no usable configuration ({reason:?}), it was left as it is");
        }
        if let Some(decision) = &settled.decided {
            tracing::warn!(
                transaction = %decision.transaction_id,
                state = ?decision.state,
                "closed a change that was open at the last stop"
            );
        }
        load(&settled, &mut adapter);
        let mut guard = Guard::new(adapter.clone(), Box::new(host.clone()));
        // It compares the device with the store. Changes are blocked until then.
        guard.poll();

        let engine = simulated_engine(adapter, Box::new(host.routerd()), &id, keys, saved, None)?;
        Ok(Self {
            engine,
            guard: Some(guard),
            can_change: true,
            boot_id: host.boot_id(),
            clock: Clock::Simulated(host),
            id,
            checked: None,
        })
    }
}

impl Device<SharedDevice> {
    /// The simulated device whose guard is another process. `panoptikon-guard settle` has
    /// booted it. An open change goes on, because a restart of routerd is no reboot.
    pub fn guarded(
        state: &StateDir,
        runtime: &Path,
        id: Uuid,
        keys: Keys,
        saved: Option<SavedEvents>,
        co_located: Option<CoLocated>,
    ) -> Result<Self> {
        let store = state.existing_store()?;
        let mut host = ProcessHost::routerd(Box::new(store), runtime)?;
        // The engine gives the lock back when it has read the store.
        ensure!(
            host.wait_for_lock(START_PATIENCE),
            "the guard is working on the device"
        );
        let boot_id = host.boot_id();
        let slots = filled_slots(state.secret_slots()?)?;
        let adapter = SharedDevice::open(simulated_adapter_with(slots)?, runtime)?;
        Ok(Self {
            engine: simulated_engine(adapter, Box::new(host), &id, keys, saved, co_located)?,
            guard: None,
            can_change: true,
            clock: Clock::Host,
            id,
            boot_id,
            checked: None,
        })
    }
}

impl Device<LinuxReadOnlyAdapter<Reading>> {
    /// The host this process runs on. There is no store, no guard and no write path.
    pub fn linux_read_only(
        id: Uuid,
        signer: Box<dyn DeviceSigner + Send + Sync>,
        reading: Reading,
    ) -> Result<Self> {
        let boot_id = clock::boot_id()?;
        let config = EngineConfig {
            // Without a store there is nothing that could be lost. A constant keeps Core
            // from taking every restart for a replaced device.
            store_epoch: id.clone(),
            boot_id: boot_id.clone(),
            policy: LocalPolicy::default(),
            history: History::adopted(),
            replay: ReplayLimits::default(),
            signer,
        };
        let mut engine = RouterdEngine::new(LinuxReadOnlyAdapter::new(reading), config)?;
        engine.enable_telemetry(telemetry(None))?;
        Ok(Self {
            engine,
            guard: None,
            can_change: false,
            clock: Clock::Host,
            id,
            boot_id,
            checked: None,
        })
    }
}

/// Operations that change the device or decide about a change.
fn changes_something(operation: &Operation) -> bool {
    match operation {
        Operation::TxStage(_)
        | Operation::TxApply(_)
        | Operation::TxConfirm(_)
        | Operation::TxRevert(_)
        | Operation::ExposureReset(_)
        | Operation::ActionRun(_)
        | Operation::IdentityCorePin(_) => true,
        Operation::CapabilitiesGet(_)
        | Operation::StatusGet(_)
        | Operation::StateObserve(_)
        | Operation::GenerationGet(_)
        | Operation::GenerationList(_)
        | Operation::LogsRead(_)
        | Operation::ConfigPlan(_)
        | Operation::TxGet(_)
        | Operation::TelemetrySubscribe(_) => false,
    }
}

/// Whether the answer to a frame depends on the state of the host.
pub fn reads_host(frame: &CoreFrame) -> bool {
    match frame {
        // The answer is `ready`, with the capabilities and the status.
        CoreFrame::HelloAck(_) => true,
        CoreFrame::Request(request) => matches!(
            request.op.as_str(),
            "capabilities.get" | "status.get" | "state.observe" | "config.plan"
        ),
        _ => false,
    }
}

impl<A: Platform> Device<A> {
    /// Take a new reading of the host, which everything uses until the next one.
    pub fn refresh(&mut self, reading: Option<Reading>) {
        self.engine.adapter_mut().refresh(reading);
    }

    /// Boot-scoped time.
    pub fn now(&self) -> Duration {
        match &self.clock {
            Clock::Simulated(host) => host.boottime().unwrap_or_default(),
            Clock::Host => clock::boottime(),
        }
    }

    pub fn hello(&self) -> Result<Hello, ProtocolError> {
        Ok(Hello {
            device_id: self.id.clone(),
            boot_id: self.boot_id.clone(),
            protocols: SUPPORTED_PROTOCOLS.to_vec(),
            max_frame_bytes: routerd_protocol::common::FrameLimit::MAX,
            clock_state: ClockState::Synced,
            software: Text::new(concat!("panoptikon-routerd ", env!("CARGO_PKG_VERSION")))?,
            revision: self.engine.revision(),
        })
    }

    pub fn capabilities(&self) -> Result<CapabilityReport, ProtocolError> {
        self.engine.capabilities()
    }

    pub fn status(&mut self) -> Result<Status, ProtocolError> {
        let now = self.now();
        self.engine.status(now)
    }

    /// Answer a request. A device without a write path refuses everything that changes
    /// something before the engine sees it, whatever the grants are.
    pub fn answer(&mut self, session: Session<'_>, envelope: RequestEnvelope) -> Response {
        let id = envelope.id;
        let request = match envelope.into_request() {
            Ok(request) => request,
            Err(error) => return Response::failed(id, error),
        };
        if !self.can_change && changes_something(&request.operation) {
            let error = ProtocolError::new(
                ErrorCode::OperationUnsupported,
                "this device is read-only, see its capabilities",
            );
            return Response::failed(id, error);
        }
        let now = self.now();
        self.engine.handle_session(session, &request, now)
    }

    /// Do what is due: first the guard, then one step of an apply. An error means that
    /// the process has to end.
    pub fn tick(&mut self) -> Result<Tick> {
        let mut next = IDLE_POLL;
        if let Some(guard) = &mut self.guard {
            let report = guard.poll();
            if let Some(decision) = &report.decided {
                tracing::info!(
                    transaction = %decision.transaction_id,
                    state = ?decision.state,
                    reason = ?decision.reason,
                    "the guard closed a change"
                );
            }
            if report.reset {
                bail!("the guard asks for a reset of the simulated device");
            }
            next = report.next;
        }
        let now = self.now();
        let progress = self.engine.poll(now);
        match progress {
            Progress::Halted => bail!("the guard has stopped the engine, or its store is gone"),
            Progress::Applying => next = next.min(APPLY_POLL),
            Progress::Idle | Progress::CloseSessions | Progress::Pending => {}
        }
        let due = self
            .checked
            .is_none_or(|last| now.saturating_sub(last) >= PLATFORM_CHECK);
        let check = due && progress == Progress::Idle;
        if check {
            self.checked = Some(now);
        }
        // Zero would mean a loop without a pause.
        next = next.max(Duration::from_millis(1));
        Ok(Tick {
            progress,
            next,
            check,
        })
    }

    /// Report drift and changed capabilities as events.
    pub fn check_platform(&mut self) {
        if let Err(error) = self.engine.check_platform(self.now()) {
            tracing::warn!(code = error.code.as_str(), "cannot check the platform");
        }
    }

    pub fn streams(&mut self) -> Option<&mut TelemetryStreams> {
        self.engine.telemetry_mut()
    }

    /// Whether the device has a write path at all.
    pub fn can_change(&self) -> bool {
        self.can_change
    }
}

#[cfg(test)]
mod tests {
    use routerd_protocol::common::RequestId;
    use routerd_protocol::frame::Request;
    use routerd_protocol::transaction::{
        ConfigApply, ConfirmWindowSeconds, EndReason, StageResult, TransactionState,
        TransactionStatus,
    };

    use super::*;
    use crate::base::{core, linux_json, stage_request, uuid};

    type Simulated = Device<Shared<SimulatorAdapter>>;

    fn ask(device: &mut Simulated, operation: Operation) -> Response {
        let request = Request {
            id: RequestId::new(1).unwrap(),
            operation,
        };
        let auth = core(1);
        let session = Session {
            auth: &auth,
            opened: Duration::ZERO,
        };
        device.answer(session, request.to_envelope().unwrap())
    }

    /// Let the device work until nothing happens any more.
    fn run(device: &mut Simulated) {
        for _ in 0..1000 {
            if matches!(
                device.tick().unwrap().progress,
                Progress::Idle | Progress::Pending
            ) {
                return;
            }
        }
        panic!("the apply does not end");
    }

    #[test]
    fn a_suspend_does_not_extend_the_confirm_window_or_the_life_of_a_candidate() {
        let place = tempfile::tempdir().unwrap();
        let state = StateDir::open(&place.path().join("state")).unwrap();
        let keys = Keys {
            approvers: Approvers::default(),
            device: state.identity(None).unwrap().key,
        };
        let mut device = Device::simulator(&state, uuid(0xd), keys, None).unwrap();
        let Clock::Simulated(host) = &device.clock else {
            panic!("a simulated device has its own clock");
        };
        let host = host.clone();
        // The guard has a limited time to arm, and the disk of a busy machine can need longer.
        host.stop_clock();
        run(&mut device);

        let stage = stage_request(100, device.engine.revision(), &linux_json());
        let staged: StageResult = ask(&mut device, Operation::TxStage(stage))
            .into_result()
            .unwrap();
        let staged = staged.transaction.unwrap();
        let apply = ConfigApply {
            transaction_id: staged.transaction_id,
            generation: staged.generation,
            plan_digest: staged.plan_digest.unwrap(),
            confirm_window_seconds: ConfirmWindowSeconds::new(300).unwrap(),
            actor: staged.actor,
            approval: None,
        };
        ask(&mut device, Operation::TxApply(apply))
            .into_result::<TransactionStatus>()
            .unwrap();
        run(&mut device);
        let shown = |device: &Simulated| device.engine.transaction(&uuid(100)).unwrap();
        host.suspend(Duration::from_secs(200));
        run(&mut device);
        assert_eq!(shown(&device).state, TransactionState::AppliedPending);

        // Only the suspends have used up the window.
        host.suspend(Duration::from_secs(101));
        run(&mut device);
        let ended = shown(&device);
        assert_eq!(ended.state, TransactionState::Reverted);
        assert_eq!(ended.reason, Some(EndReason::Deadline));

        // P-10: Core is cut off between the stage and the apply.
        let stage = stage_request(101, device.engine.revision(), &linux_json());
        ask(&mut device, Operation::TxStage(stage))
            .into_result::<StageResult>()
            .unwrap();
        let shown = |device: &Simulated| device.engine.transaction(&uuid(101)).unwrap();
        host.suspend(Duration::from_secs(299));
        run(&mut device);
        assert_eq!(shown(&device).state, TransactionState::Validated);
        host.suspend(Duration::from_secs(1));
        run(&mut device);
        let ended = shown(&device);
        assert_eq!(ended.state, TransactionState::Reverted);
        assert_eq!(ended.reason, Some(EndReason::StageExpired));
    }
}
