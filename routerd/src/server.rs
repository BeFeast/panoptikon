//! The loop of the daemon: connections, one session, and the clock of the device.
//!
//! Everything that uses the engine happens in this one task, one thing after another. A
//! device that is slow to read therefore delays the session and nothing else.

use std::future::{pending, Future};
use std::time::Duration;

use anyhow::{Context, Result};
use routerd_engine::engine::commit::Progress;
use routerd_engine::{Session, WriteAdapter};
use routerd_protocol::capabilities::Access;
use routerd_protocol::common::Text;
use routerd_protocol::frame::Response;
use routerd_protocol::handshake::{AuthContext, Close, CloseCode, ProtocolVersion};
use routerd_protocol::{CoreFrame, ProtocolError, RouterdFrame};
use routerd_transport::{Accepted, Admission, LinkEnd, PeerAudit, RouterdLink, RouterdListener};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::{sleep, sleep_until, timeout, Instant};

use crate::cli::{Config, DeviceConfig, Mode};
use crate::device::Device;
use crate::random::new_uuid;
use crate::remote::{dialer, Arrival, End};
use crate::state::StateDir;

/// Lowest protocol version that this device accepts.
const MINIMUM: ProtocolVersion = ProtocolVersion { major: 1, minor: 0 };
/// Time until the next look at a link that still writes.
const BUSY: Duration = Duration::from_millis(20);
/// Wait after an error of the listener, such as no file descriptors left.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);
/// Time for the last frames at a stop. A link itself takes no longer to close.
const STOP_TIMEOUT: Duration = Duration::from_secs(6);

fn close(code: CloseCode, message: &str) -> Close {
    Close {
        code,
        message: Text::new(message).ok(),
        protocols: Vec::new(),
    }
}

/// The session with Core.
struct Active {
    link: RouterdLink,
    auth: AuthContext,
    /// Device time at which the handshake finished.
    ready: Option<Duration>,
    /// Tells the dialer. `None` on the local socket.
    ended: Option<oneshot::Sender<End>>,
}

async fn next_frame(active: &mut Option<Active>) -> Result<CoreFrame, LinkEnd> {
    match active {
        Some(active) => active.link.next().await,
        None => pending().await,
    }
}

async fn next_local(listener: &Option<RouterdListener>) -> Admission {
    let Some(listener) = listener else {
        return pending().await;
    };
    loop {
        match listener.accept().await {
            Ok(admission) => return admission,
            Err(error) => {
                tracing::warn!("cannot accept a connection: {}", error.kind());
                sleep(ACCEPT_PAUSE).await;
            }
        }
    }
}

/// The audit record of a connection. It has IDs and pins, and no address.
fn audit(audit: &PeerAudit) {
    match serde_json::to_string(audit) {
        Ok(record) => tracing::info!(target: "audit", "{record}"),
        Err(error) => tracing::error!("cannot encode an audit record: {error}"),
    }
}

struct Server<A> {
    device: Device<A>,
    active: Option<Active>,
    /// Links that only have to say why they end.
    closing: JoinSet<()>,
}

impl<A: WriteAdapter> Server<A> {
    /// End the session and let the peer know why, without waiting for it.
    fn end_session(&mut self, reason: Close, end: End) {
        let Some(mut active) = self.active.take() else {
            return;
        };
        self.forget_session(active.ended.take(), end);
        // An error means that the link is closed already, and then `next` says so.
        let _ = active.link.close(reason);
        self.closing
            .spawn(async move { while active.link.next().await.is_ok() {} });
    }

    fn forget_session(&mut self, ended: Option<oneshot::Sender<End>>, end: End) {
        if let Some(streams) = self.device.streams() {
            streams.end_session();
        }
        if let Some(ended) = ended {
            let _ = ended.send(end);
        }
    }

    /// Core has one session. A new one replaces it, because the old one may be half open.
    fn arrive(&mut self, admission: Admission, ended: Option<oneshot::Sender<End>>) {
        audit(admission.audit());
        let Admission::Accepted(accepted) = admission else {
            return;
        };
        self.end_session(
            close(CloseCode::Superseded, "Core has opened another session"),
            End::Superseded,
        );
        if let Err(error) = self.start(accepted, ended) {
            tracing::error!(code = error.code.as_str(), "cannot start a session");
        }
    }

    fn start(
        &mut self,
        accepted: Accepted,
        ended: Option<oneshot::Sender<End>>,
    ) -> Result<(), ProtocolError> {
        let auth = accepted.auth.clone();
        self.active = Some(Active {
            link: RouterdLink::new(accepted, self.device.hello()?, MINIMUM)?,
            auth,
            ready: None,
            ended,
        });
        Ok(())
    }

    /// The link has ended by itself.
    fn lost(&mut self, reason: &LinkEnd) {
        let Some(mut active) = self.active.take() else {
            return;
        };
        let ready_for = active
            .ready
            .map_or(Duration::ZERO, |at| self.device.now().saturating_sub(at));
        match reason {
            LinkEnd::Closed(reason) => tracing::info!("the session has ended: {reason:?}"),
            LinkEnd::Failed(error) => {
                tracing::warn!(code = error.code.as_str(), "the session has failed");
            }
            LinkEnd::Io(error) => tracing::warn!("the connection has failed: {}", error.kind()),
        }
        self.forget_session(active.ended.take(), End::of(reason, ready_for));
    }

    fn receive(&mut self, frame: CoreFrame) {
        if let Err(error) = self.handle(frame) {
            tracing::warn!(code = error.code.as_str(), "closing the session");
            let reason = close(CloseCode::BadFrame, &error.message);
            self.end_session(reason, End::Lost(Duration::ZERO));
        }
    }

    /// An error ends the session.
    fn handle(&mut self, frame: CoreFrame) -> Result<(), ProtocolError> {
        let Some(active) = &mut self.active else {
            return Ok(());
        };
        match frame {
            CoreFrame::HelloAck(_) => {
                let capabilities = self.device.capabilities()?;
                let status = self.device.status()?;
                active.link.send_ready(new_uuid(), capabilities, status)?;
                active.ready = Some(self.device.now());
                tracing::info!("a session is ready");
            }
            CoreFrame::Request(envelope) => {
                let id = envelope.id;
                let session = Session {
                    auth: &active.auth,
                    // Before `ready` there are no requests.
                    opened: active.ready.unwrap_or_default(),
                };
                let response = self.device.answer(session, envelope);
                if let Err(error) = active.link.send(&RouterdFrame::Response(response)) {
                    // Too long for the frames of Core, for example.
                    let failed = RouterdFrame::Response(Response::failed(id, error));
                    active.link.send(&failed)?;
                }
            }
            CoreFrame::Credit(credit) => {
                if let Some(streams) = self.device.streams() {
                    streams.credit(&credit);
                }
            }
            CoreFrame::Ack(ack) => {
                if let Some(streams) = self.device.streams() {
                    streams.ack(&ack)?;
                }
            }
            // The link answers `ping` itself, and this daemon asks Core for nothing.
            CoreFrame::Response(_)
            | CoreFrame::Ping(_)
            | CoreFrame::Pong(_)
            | CoreFrame::Close(_) => {}
        }
        Ok(())
    }

    /// Send a telemetry frame if there is room. Returns whether to look again soon.
    fn send_telemetry(&mut self) -> bool {
        let now = self.device.now();
        let Some(active) = self.active.as_mut().filter(|a| a.ready.is_some()) else {
            return false;
        };
        if !active.link.is_flushed() {
            return true;
        }
        let frame = self.device.streams().and_then(|s| s.next_frame(now));
        let Some(frame) = frame else {
            return false;
        };
        if let Err(error) = active.link.send(&frame) {
            tracing::warn!(code = error.code.as_str(), "cannot send telemetry");
        }
        true
    }

    async fn serve(
        &mut self,
        listener: Option<RouterdListener>,
        mut arrivals: mpsc::Receiver<Arrival>,
        stop: impl Future<Output = ()>,
    ) -> Result<()> {
        tokio::pin!(stop);
        let mut due = Instant::now();
        loop {
            tokio::select! {
                biased;
                () = &mut stop => return Ok(()),
                () = sleep_until(due) => {}
                admission = next_local(&listener) => {
                    self.arrive(admission, None);
                    continue;
                }
                Some((admission, ended)) = arrivals.recv() => {
                    self.arrive(admission, Some(ended));
                    continue;
                }
                frame = next_frame(&mut self.active) => match frame {
                    Ok(frame) => self.receive(frame),
                    Err(end) => self.lost(&end),
                },
                Some(_) = self.closing.join_next() => continue,
            }
            // A request can have started or ended a change.
            let tick = self.device.tick()?;
            if tick.progress == Progress::CloseSessions {
                self.end_session(
                    close(CloseCode::PostApply, "the change waits for a confirm"),
                    End::PostApply,
                );
                // Times count in milliseconds, and only a session that is opened later
                // than the apply can confirm.
                sleep(Duration::from_millis(2)).await;
            }
            let next = if self.send_telemetry() {
                tick.next.min(BUSY)
            } else {
                tick.next
            };
            due = Instant::now() + next;
        }
    }

    async fn stop(&mut self) {
        self.end_session(
            close(CloseCode::Shutdown, "routerd stops"),
            End::Lost(Duration::ZERO),
        );
        let closing = async { while self.closing.join_next().await.is_some() {} };
        let _ = timeout(STOP_TIMEOUT, closing).await;
    }
}

/// What the device can do, without a name or an address of the host.
fn log_start<A: WriteAdapter>(mode: Mode, device: &Device<A>, config: &Transports) -> Result<()> {
    let report = device.capabilities()?;
    let count = |access| {
        let resources = report.resources.iter();
        resources.filter(|r| r.access == access).count()
    };
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        mode = mode.as_str(),
        changes_host = false,
        read_only = !device.can_change(),
        unix_socket = config.local.is_some(),
        mtls = config.remote.is_some(),
        operations = report.operations.join(","),
        resources_write = count(Access::Write),
        resources_read = count(Access::Read),
        resources_none = count(Access::None),
        "panoptikon-routerd starts"
    );
    Ok(())
}

struct Transports {
    local: Option<(
        routerd_transport::SocketConfig,
        routerd_transport::LocalSocketPolicy,
    )>,
    remote: Option<crate::cli::RemoteConfig>,
}

async fn run_device<A: WriteAdapter>(
    mode: Mode,
    device: Device<A>,
    transports: Transports,
    stop: impl Future<Output = ()>,
) -> Result<Device<A>> {
    log_start(mode, &device, &transports)?;
    let (sender, arrivals) = mpsc::channel(1);
    let mut dialing = JoinSet::new();
    if let Some(remote) = transports.remote {
        dialing.spawn(dialer(remote, sender)?);
    }
    let listener = match transports.local {
        Some((socket, policy)) => Some(
            RouterdListener::bind(&socket, policy)
                .await
                .context("cannot listen on the socket")?,
        ),
        None => None,
    };
    let mut server = Server {
        device,
        active: None,
        closing: JoinSet::new(),
    };
    tracing::info!("ready for Core");
    // This drops the listener, which removes the socket if it is still the own one.
    let result = server.serve(listener, arrivals, stop).await;
    dialing.abort_all();
    server.stop().await;
    result.map(|()| server.device)
}

/// Run until `stop`. The caller has checked the command line.
pub async fn run(mode: Mode, config: Config, stop: impl Future<Output = ()>) -> Result<()> {
    let transports = Transports {
        local: config.local,
        remote: config.remote,
    };
    match config.device {
        DeviceConfig::Simulator {
            state_dir,
            device_id,
            approver,
        } => {
            let state = StateDir::open(&state_dir)?;
            if approver.is_none() {
                tracing::warn!("no approver is enrolled, so no change can be confirmed");
            }
            let device = Device::simulator(&state, device_id, approver.as_deref())?;
            let mut device = run_device(mode, device, transports, stop).await?;
            // Every other record was durable before anybody heard of it.
            if let Some(streams) = device.streams() {
                state.save_events(&streams.save())?;
            }
        }
        DeviceConfig::LinuxReadOnly {
            state_dir,
            device_id,
        } => {
            let state = state_dir.as_deref().map(StateDir::open).transpose()?;
            let id = match (device_id, &state) {
                (Some(id), _) => id,
                (None, Some(state)) => state.device_id()?,
                (None, None) => anyhow::bail!("the device has no ID"),
            };
            run_device(mode, Device::linux_read_only(id)?, transports, stop).await?;
        }
    }
    tracing::info!("panoptikon-routerd has stopped");
    Ok(())
}
