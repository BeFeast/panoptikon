//! The engine with its device, and in the simulator the guard and the boot.

use std::fs;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use routerd_engine::confirm::{CommitConfirm, ConfirmRules, SimulatedApprovers, SimulatedSockets};
use routerd_engine::engine::commit::Progress;
use routerd_engine::engine::report::TelemetryConfig;
use routerd_engine::guard::IDLE_POLL;
use routerd_engine::settle::{load, settle, SafeState};
use routerd_engine::telemetry::{BufferLimits, SavedEvents};
use routerd_engine::{
    EngineConfig, Guard, History, Host, LocalPolicy, Profile, ReplayLimits, RouterdEngine, Session,
    Shared, SimulatorAdapter, SimulatorSigner, Store, TelemetryStreams, WriteAdapter,
};
use routerd_linux::LinuxReadOnlyAdapter;
use routerd_protocol::capabilities::CapabilityReport;
use routerd_protocol::common::{IfName, SlotName, Text, Uuid};
use routerd_protocol::frame::{RequestEnvelope, Response};
use routerd_protocol::handshake::{ClockState, Hello, SUPPORTED_PROTOCOLS};
use routerd_protocol::telemetry::Status;
use routerd_protocol::{ErrorCode, Operation, ProtocolError};

use crate::random::{new_uuid, Challenges};
use crate::state::{FileHost, StateDir};

/// Ports and filled secret slots of the simulated device.
const PORTS: [&str; 2] = ["eth0", "eth1"];
const SECRETS: [&str; 2] = ["pppoe-user", "pppoe-password"];

/// Time between two looks at the platform for drift and changed capabilities.
const PLATFORM_CHECK: Duration = Duration::from_secs(5 * 60);
/// Time between two steps of an apply.
const APPLY_POLL: Duration = Duration::from_millis(10);

/// The boot-scoped clock of the device.
enum Clock {
    /// The simulated device boots with this process.
    Simulated(FileHost),
    /// Uptime of the host at the start, and the time since then.
    Host { uptime: Duration, start: Instant },
}

/// What the loop has to do after a [`tick`](Device::tick).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tick {
    pub progress: Progress,
    /// Call again after this time at the latest.
    pub next: Duration,
}

pub struct Device<A> {
    engine: RouterdEngine<A>,
    /// Only the simulator has one, and only it can change something.
    guard: Option<Guard<A>>,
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

fn simulated_adapter() -> Result<SimulatorAdapter> {
    let ports = PORTS
        .into_iter()
        .map(IfName::new)
        .collect::<Result<Vec<_>, _>>()?;
    let mut adapter = SimulatorAdapter::new(Profile::Linux, ports);
    for slot in SECRETS {
        adapter.provision_secret(SlotName::new(slot)?);
    }
    Ok(adapter)
}

impl Device<Shared<SimulatorAdapter>> {
    /// Boot the simulated device. This closes a change that was open when the last process
    /// ended, like a reboot.
    pub fn simulator(state: &StateDir, id: Option<Uuid>, approver: Option<&str>) -> Result<Self> {
        let id = match id {
            Some(id) => id,
            None => state.device_id()?,
        };
        let host = state.host()?;
        let mut adapter = Shared::new(simulated_adapter()?);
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

        let store = Store::new(Box::new(host.routerd()));
        let mut approvals = SimulatedApprovers::default();
        if let Some(secret) = approver {
            approvals.enroll(secret)?;
        }
        let config = EngineConfig {
            store_epoch: store.epoch()?,
            boot_id: host.boot_id(),
            policy: LocalPolicy::default(),
            history: store.history()?,
            replay: ReplayLimits::default(),
            signer: Box::new(SimulatorSigner),
        };
        let commit = CommitConfirm {
            store,
            device_id: id.clone(),
            rules: ConfirmRules {
                // Nobody can open a connection to a simulated device, so there is none to
                // ask for. The signed approval is still required.
                co_located: false,
                ..ConfirmRules::default()
            },
            approvals: Box::new(approvals),
            sockets: Box::new(SimulatedSockets::default()),
            challenges: Box::new(Challenges),
        };
        let mut engine = RouterdEngine::with_commit_confirm(adapter, config, commit)
            .context("the engine does not start with this store")?;
        if let Some(saved) = state.take_events()? {
            engine.enable_telemetry(telemetry(Some(saved)))?;
        } else {
            engine.enable_telemetry(telemetry(None))?;
        }
        Ok(Self {
            engine,
            guard: Some(guard),
            boot_id: host.boot_id(),
            clock: Clock::Simulated(host),
            id,
            checked: None,
        })
    }
}

impl Device<LinuxReadOnlyAdapter> {
    /// The host this process runs on. There is no store, no guard and no write path.
    pub fn linux_read_only(id: Uuid) -> Result<Self> {
        let boot_id = fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .context("cannot read the boot ID")?;
        let boot_id = Uuid::new(boot_id.trim()).context("the boot ID is malformed")?;
        let uptime = fs::read_to_string("/proc/uptime").context("cannot read the uptime")?;
        let uptime = uptime
            .split_whitespace()
            .next()
            .and_then(|seconds| seconds.parse().ok())
            .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
            .context("the uptime is malformed")?;
        let config = EngineConfig {
            // Without a store there is nothing that could be lost. A constant keeps Core
            // from taking every restart for a replaced device.
            store_epoch: id.clone(),
            boot_id: boot_id.clone(),
            policy: LocalPolicy::default(),
            history: History::adopted(),
            replay: ReplayLimits::default(),
            signer: Box::new(SimulatorSigner),
        };
        let mut engine = RouterdEngine::new(LinuxReadOnlyAdapter::host(), config)?;
        engine.enable_telemetry(telemetry(None))?;
        Ok(Self {
            engine,
            guard: None,
            clock: Clock::Host {
                uptime,
                start: Instant::now(),
            },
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

impl<A: WriteAdapter> Device<A> {
    /// Boot-scoped time.
    pub fn now(&self) -> Duration {
        match &self.clock {
            Clock::Simulated(host) => host.boottime().unwrap_or_default(),
            Clock::Host { uptime, start } => *uptime + start.elapsed(),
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

    /// Answer a request. A device without a guard refuses everything that changes
    /// something before the engine sees it, whatever the grants are.
    pub fn answer(&mut self, session: Session<'_>, envelope: RequestEnvelope) -> Response {
        let id = envelope.id;
        let request = match envelope.into_request() {
            Ok(request) => request,
            Err(error) => return Response::failed(id, error),
        };
        if self.guard.is_none() && changes_something(&request.operation) {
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
        if due && progress == Progress::Idle {
            self.checked = Some(now);
            if let Err(error) = self.engine.check_platform(now) {
                tracing::warn!(code = error.code.as_str(), "cannot check the platform");
            }
        }
        // Zero would mean a loop without a pause.
        next = next.max(Duration::from_millis(1));
        Ok(Tick { progress, next })
    }

    pub fn streams(&mut self) -> Option<&mut TelemetryStreams> {
        self.engine.telemetry_mut()
    }

    /// Whether the device has a write path at all.
    pub fn can_change(&self) -> bool {
        self.guard.is_some()
    }
}
