//! The loop of the daemon: connections, sessions, and the clock of the device.
//!
//! There are two kinds of peer, see [`Who`]: Core, and the local administrator on `admin.sock`.
//! Each has a [`Lane`] with one session of its own.
//!
//! Everything that uses the engine happens in this one task, one thing after another. The
//! host is read in another thread, see [`reader`](crate::reader). What needs a reading
//! waits for it, and signals, new connections and the clock do not.

use std::future::{pending, Future};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use routerd_engine::engine::commit::Progress;
use routerd_engine::{DeviceSigner, Session, SimulatorSigner};
use routerd_linux::Reading;
use routerd_protocol::capabilities::Access;
use routerd_protocol::common::{Text, Uuid};
use routerd_protocol::frame::Response;
use routerd_protocol::handshake::{AuthContext, Close, CloseCode, ProtocolVersion};
use routerd_protocol::session::CloseReason;
use routerd_protocol::{CoreFrame, ProtocolError, RouterdFrame};
use routerd_transport::policy::PeerPolicy;
use routerd_transport::{
    Accepted, AdminListener, AdminSocketPolicy, Admission, LinkEnd, LocalSocketPolicy, PeerAudit,
    RouterdLink, RouterdListener, SocketConfig,
};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::{sleep, sleep_until, timeout, Instant};

use crate::cli::{Config, DeviceConfig, Mode, RemoteConfig};
use crate::device::{reads_host, Device, Keys, Platform};
use crate::random::new_uuid;
use crate::reader::{HostReader, Worker};
use crate::remote::{Arrival, Dialer, End};
use crate::state::StateDir;

/// Lowest protocol version that this device accepts.
const MINIMUM: ProtocolVersion = ProtocolVersion { major: 1, minor: 0 };
/// Time until the next look at a link that still writes.
const BUSY: Duration = Duration::from_millis(20);
/// Wait after an error of the listener, such as no file descriptors left.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);
/// Time for the last frames at a stop. A link itself takes no longer to close.
const STOP_TIMEOUT: Duration = Duration::from_secs(6);
/// Links that say why they end at the same time. Beyond that a connection just ends.
const MAX_CLOSING: usize = 8;

fn close(code: CloseCode, message: &str) -> Close {
    Close {
        code,
        message: Text::new(message).ok(),
        protocols: Vec::new(),
    }
}

fn post_apply() -> Close {
    close(CloseCode::PostApply, "the change waits for a confirm")
}

/// Whose session it is. Nobody can end, replace or hold up a session of the other one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Who {
    /// Over its Unix socket or mutual TLS.
    Core,
    /// `ctl` on `admin.sock`.
    Admin,
}

impl Who {
    fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Admin => "admin",
        }
    }
}

/// A session.
struct Active {
    link: RouterdLink,
    auth: AuthContext,
    /// Device time at which the handshake finished.
    ready: Option<Duration>,
    /// Tells the dialer. `None` on a local socket.
    ended: Option<oneshot::Sender<End>>,
}

async fn next_frame(active: &mut Option<Active>) -> Result<CoreFrame, LinkEnd> {
    match active {
        Some(active) => active.link.next().await,
        None => pending().await,
    }
}

async fn next_local<P>(listener: &Option<RouterdListener<P>>) -> Admission
where
    P: PeerPolicy<Granted = AuthContext>,
{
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

/// Links that only have to say why they end. Each one takes some seconds at most.
#[derive(Default)]
struct Closing(JoinSet<()>);

impl Closing {
    /// Finish this next to the others, or drop it if there are too many.
    fn add(&mut self, last_words: impl Future<Output = ()> + Send + 'static) {
        while self.0.try_join_next().is_some() {}
        if self.0.len() < MAX_CLOSING {
            self.0.spawn(last_words);
        } else {
            tracing::warn!("too many sessions are closing, so this one ends without a reason");
        }
    }

    /// Wait until one is done. `None` if there is none.
    async fn next(&mut self) -> Option<()> {
        self.0.join_next().await.map(drop)
    }
}

/// Waits for ever if nothing is read.
async fn next_reading(worker: &mut Option<Worker>) -> Option<Reading> {
    match worker {
        Some(worker) => worker.next().await,
        None => pending().await,
    }
}

/// What belongs to one kind of peer.
#[derive(Default)]
struct Lane {
    active: Option<Active>,
    /// Its own, so that sessions of the other one cannot take the room.
    closing: Closing,
}

struct Server<A> {
    device: Device<A>,
    core: Lane,
    admin: Lane,
    /// `None` if the device has no host.
    worker: Option<Worker>,
    /// A frame of Core whose answer needs a reading. The next frame of Core is not read before
    /// it is answered. The administrator never waits for the host, see
    /// [`receive`](Self::receive).
    waiting: Option<CoreFrame>,
    /// The check of the platform needs a reading.
    check: bool,
    /// When the last apply was over.
    applied: Option<Instant>,
}

impl<A: Platform> Server<A> {
    fn lane(&mut self, who: Who) -> &mut Lane {
        match who {
            Who::Core => &mut self.core,
            Who::Admin => &mut self.admin,
        }
    }

    /// End a session and let the peer know why, without waiting for it.
    fn end_session(&mut self, who: Who, reason: Close, end: End) {
        let Some(active) = self.lane(who).active.take() else {
            return;
        };
        self.forget_session(who, active.ended, end);
        self.say_goodbye(who, active.link, reason);
    }

    fn say_goodbye(&mut self, who: Who, mut link: RouterdLink, reason: Close) {
        // An error means that the link is closed already, and then `next` says so.
        let _ = link.close(reason);
        self.lane(who)
            .closing
            .add(async move { while link.next().await.is_ok() {} });
    }

    /// The session is not in its lane any more.
    fn forget_session(&mut self, who: Who, ended: Option<oneshot::Sender<End>>, end: End) {
        // Only Core has streams and waits for the host.
        if who == Who::Core {
            if let Some(streams) = self.device.streams() {
                streams.end_session();
            }
            self.waiting = None;
            if let Some(worker) = self.worker.as_mut().filter(|_| !self.check) {
                worker.forget();
            }
        }
        if let Some(ended) = ended {
            let _ = ended.send(end);
        }
    }

    /// Each peer has one session. A new one replaces it, because the old one may be half open.
    ///
    /// `made` is when the connection began, or later if nobody can tell.
    fn arrive(
        &mut self,
        who: Who,
        admission: Admission,
        made: Instant,
        ended: Option<oneshot::Sender<End>>,
    ) {
        audit(admission.audit());
        let Admission::Accepted(accepted) = admission else {
            return;
        };
        // The new rules can let a connection live that they would not let begin. So this one
        // does not show that Core can still be reached, and a challenge in it would. It also
        // replaces nothing, because the session that is there can be from after the apply.
        if self.applied.is_some_and(|applied| made <= applied) {
            tracing::info!("the connection is from before the end of the apply");
            self.turn_away(who, accepted, ended);
            return;
        }
        let superseded = match who {
            Who::Core => "Core has opened another session",
            Who::Admin => "another `ctl` has connected",
        };
        self.end_session(
            who,
            close(CloseCode::Superseded, superseded),
            End::Superseded,
        );
        if let Err(error) = self.start(who, accepted, ended) {
            tracing::error!(code = error.code.as_str(), "cannot start a session");
        }
    }

    /// Tell a connection from before the end of the apply to come back. The session stays as
    /// it is.
    fn turn_away(&mut self, who: Who, accepted: Accepted, ended: Option<oneshot::Sender<End>>) {
        if let Some(ended) = ended {
            let _ = ended.send(End::PostApply);
        }
        match self.link(accepted) {
            Ok(link) => self.say_goodbye(who, link, post_apply()),
            Err(error) => {
                tracing::error!(code = error.code.as_str(), "cannot say why a session ends");
            }
        }
    }

    /// The apply is over, and every session from before it ends.
    fn end_after_apply(&mut self) {
        // First the time and then the word to the dialer, which can dial at once in another
        // thread. That connection is from after the apply.
        self.applied = Some(Instant::now());
        for who in [Who::Core, Who::Admin] {
            self.end_session(who, post_apply(), End::PostApply);
        }
    }

    fn link(&self, accepted: Accepted) -> Result<RouterdLink, ProtocolError> {
        RouterdLink::new(accepted, self.device.hello()?, MINIMUM)
    }

    fn start(
        &mut self,
        who: Who,
        accepted: Accepted,
        ended: Option<oneshot::Sender<End>>,
    ) -> Result<(), ProtocolError> {
        let auth = accepted.auth.clone();
        let active = Active {
            link: self.link(accepted)?,
            auth,
            ready: None,
            ended,
        };
        self.lane(who).active = Some(active);
        Ok(())
    }

    /// The link has ended by itself.
    fn lost(&mut self, who: Who, reason: &LinkEnd) {
        let Some(active) = self.lane(who).active.take() else {
            return;
        };
        let ready_for = active
            .ready
            .map_or(Duration::ZERO, |at| self.device.now().saturating_sub(at));
        match reason {
            // Without the message, which is up to the peer.
            LinkEnd::Closed(CloseReason::Local(close)) => {
                tracing::info!(by = "routerd", code = ?close.code, "the session has ended");
            }
            LinkEnd::Closed(CloseReason::Peer(close)) => {
                tracing::info!(by = who.as_str(), code = ?close.code, "the session has ended");
            }
            LinkEnd::Closed(CloseReason::Disconnected) => {
                tracing::info!("the session has ended without a reason");
            }
            LinkEnd::Failed(error) => {
                tracing::warn!(code = error.code.as_str(), "the session has failed");
            }
            LinkEnd::Io(error) => tracing::warn!("the connection has failed: {}", error.kind()),
        }
        self.forget_session(who, active.ended, End::of(reason, ready_for));
    }

    /// Answer a frame, or first ask for the reading that the answer needs.
    ///
    /// The administrator gets an answer from the last reading. The console is for a device that
    /// is in trouble, and a host that hangs must not keep anybody from a confirm or a revert.
    /// These look for the open change first, which is in the store and not in a reading. Only
    /// drift and capabilities can be from before: by [`PLATFORM_CHECK`] at most, while the host
    /// answers and no change is open.
    ///
    /// [`PLATFORM_CHECK`]: crate::device::PLATFORM_CHECK
    fn receive(&mut self, who: Who, frame: CoreFrame) {
        match &mut self.worker {
            Some(worker) if who == Who::Core && reads_host(&frame) => {
                worker.want();
                self.waiting = Some(frame);
            }
            _ => self.process(who, frame),
        }
    }

    /// There is a new reading, or the host did not answer.
    fn refreshed(&mut self, reading: Option<Reading>) {
        if reading.is_none() {
            tracing::warn!("the host did not answer in time");
        }
        self.device.refresh(reading);
        if std::mem::take(&mut self.check) {
            self.device.check_platform();
        }
        if let Some(frame) = self.waiting.take() {
            self.process(Who::Core, frame);
        }
    }

    fn check_platform(&mut self) {
        match &mut self.worker {
            Some(worker) => {
                self.check = true;
                // Otherwise there is one on the way, which will do.
                if self.waiting.is_none() {
                    worker.want();
                }
            }
            None => self.device.check_platform(),
        }
    }

    fn process(&mut self, who: Who, frame: CoreFrame) {
        if let Err(error) = self.handle(who, frame) {
            tracing::warn!(code = error.code.as_str(), "closing the session");
            let reason = close(CloseCode::BadFrame, &error.message);
            self.end_session(who, reason, End::Lost(Duration::ZERO));
        }
    }

    /// An error ends the session.
    fn handle(&mut self, who: Who, frame: CoreFrame) -> Result<(), ProtocolError> {
        // Not `lane`, because the device is needed next to it.
        let lane = match who {
            Who::Core => &mut self.core,
            Who::Admin => &mut self.admin,
        };
        let Some(active) = &mut lane.active else {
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
            // There is one set of streams, and it belongs to Core. The engine refuses
            // `telemetry.subscribe` to everybody else.
            CoreFrame::Credit(_) | CoreFrame::Ack(_) if who == Who::Admin => {}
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
        if self.waiting.is_some() {
            // The link does not work until there is an answer.
            return false;
        }
        let Some(active) = self.core.active.as_mut().filter(|a| a.ready.is_some()) else {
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
        admin: Option<AdminListener>,
        mut arrivals: mpsc::Receiver<Arrival>,
        mut stop: Pin<&mut impl Future<Output = ()>>,
    ) -> Result<()> {
        let mut due = Instant::now();
        loop {
            tokio::select! {
                biased;
                () = &mut stop => return Ok(()),
                () = sleep_until(due) => {}
                // All that the administrator needs comes before Core, which could otherwise
                // keep the loop busy with connections.
                Some(()) = self.admin.closing.next() => continue,
                admission = next_local(&admin) => {
                    self.arrive(Who::Admin, admission, Instant::now(), None);
                    continue;
                }
                frame = next_frame(&mut self.admin.active) => match frame {
                    Ok(frame) => self.receive(Who::Admin, frame),
                    Err(end) => self.lost(Who::Admin, &end),
                },
                reading = next_reading(&mut self.worker) => self.refreshed(reading),
                // Before new connections, so that those cannot pile up.
                Some(()) = self.core.closing.next() => continue,
                admission = next_local(&listener) => {
                    self.arrive(Who::Core, admission, Instant::now(), None);
                    continue;
                }
                Some(Arrival { admission, dialled, ended }) = arrivals.recv() => {
                    self.arrive(Who::Core, admission, dialled, Some(ended));
                    continue;
                }
                frame = next_frame(&mut self.core.active), if self.waiting.is_none() => match frame {
                    Ok(frame) => self.receive(Who::Core, frame),
                    Err(end) => self.lost(Who::Core, &end),
                },
            }
            // A request can have started or ended a change.
            let tick = self.device.tick()?;
            if tick.check {
                self.check_platform();
            }
            if tick.progress == Progress::CloseSessions {
                self.end_after_apply();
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
        for who in [Who::Core, Who::Admin] {
            let reason = close(CloseCode::Shutdown, "routerd stops");
            self.end_session(who, reason, End::Lost(Duration::ZERO));
        }
        let closing = async {
            while self.core.closing.next().await.is_some() {}
            while self.admin.closing.next().await.is_some() {}
        };
        let _ = timeout(STOP_TIMEOUT, closing).await;
    }
}

/// Every way to Core and the one for `ctl`, set up as far as they can fail.
pub struct Links {
    listener: Option<RouterdListener>,
    admin: Option<AdminListener>,
    dialer: Option<Dialer>,
}

impl Links {
    /// Nobody is answered before [`run`] or [`run_linux`] goes on with the links.
    ///
    /// `admin` has no policy, because it is always the same one: UID 0.
    pub async fn open(
        local: Option<(SocketConfig, LocalSocketPolicy)>,
        admin: Option<SocketConfig>,
        remote: Option<RemoteConfig>,
    ) -> Result<Self> {
        let dialer = remote.map(Dialer::new).transpose()?;
        let listener = match local {
            Some((socket, policy)) => Some(
                RouterdListener::bind(&socket, policy)
                    .await
                    .context("cannot listen on the socket")?,
            ),
            None => None,
        };
        // After the other one. If they share a directory that is missing, Core has to get in.
        let admin = match admin {
            Some(socket) => Some(
                AdminListener::bind(&socket, AdminSocketPolicy)
                    .await
                    .context("cannot listen on the admin socket")?,
            ),
            None => None,
        };
        Ok(Self {
            listener,
            admin,
            dialer,
        })
    }
}

/// What the device can do, without a name or an address of the host.
fn log_start<A: Platform>(mode: Mode, device: &Device<A>, links: &Links) -> Result<()> {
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
        unix_socket = links.listener.is_some(),
        admin_socket = links.admin.is_some(),
        mtls = links.dialer.is_some(),
        operations = report.operations.join(","),
        resources_write = count(Access::Write),
        resources_read = count(Access::Read),
        resources_none = count(Access::None),
        "panoptikon-routerd starts"
    );
    Ok(())
}

/// Serve Core until `stop`. The start cannot fail any more.
async fn serve<A: Platform>(
    device: Device<A>,
    worker: Option<Worker>,
    links: Links,
    stop: Pin<&mut impl Future<Output = ()>>,
) -> Result<Device<A>> {
    let (sender, arrivals) = mpsc::channel(1);
    let mut dialing = JoinSet::new();
    if let Some(dialer) = links.dialer {
        dialing.spawn(dialer.run(sender));
    }
    let mut server = Server {
        device,
        core: Lane::default(),
        admin: Lane::default(),
        worker,
        waiting: None,
        check: false,
        applied: None,
    };
    tracing::info!("ready for Core");
    // This drops the listeners, which removes each socket if it is still the own one.
    let result = server
        .serve(links.listener, links.admin, arrivals, stop)
        .await;
    dialing.abort_all();
    server.stop().await;
    result.map(|()| server.device)
}

/// Serve the host as `read` shows it, until `stop`.
pub async fn run_linux(
    id: Uuid,
    signer: Box<dyn DeviceSigner + Send + Sync>,
    read: HostReader,
    links: Links,
    mut stop: Pin<&mut impl Future<Output = ()>>,
) -> Result<()> {
    let mut worker = Worker::new(read);
    worker.want();
    let reading = tokio::select! {
        biased;
        () = &mut stop => return Ok(()),
        reading = worker.next() => reading.context("the host does not answer")?,
    };
    let device = Device::linux_read_only(id, signer, reading)?;
    log_start(Mode::LinuxReadonly, &device, &links)?;
    serve(device, Some(worker), links, stop).await?;
    Ok(())
}

/// Serve a simulated device until `stop`, and keep the events that Core does not have.
async fn serve_simulator<A: Platform>(
    state: &StateDir,
    device: Device<A>,
    links: Links,
    stop: Pin<&mut impl Future<Output = ()>>,
) -> Result<()> {
    log_start(Mode::Simulator, &device, &links)?;
    // From here on new events get numbers.
    state.forget_events()?;
    let mut device = serve(device, None, links, stop).await?;
    // Every other record was durable before anybody heard of it.
    if let Some(streams) = device.streams() {
        state.save_events(&streams.save())?;
    }
    Ok(())
}

/// Run until `stop`. The caller has checked the command line.
///
/// What can fail comes first: the state directory, the ID and the links. A start that
/// fails leaves the stored events for the next one.
pub async fn run(config: Config, stop: impl Future<Output = ()>) -> Result<()> {
    tokio::pin!(stop);
    let Config {
        device,
        local,
        admin,
        remote,
    } = config;
    let has_admin = admin.is_some();
    match device {
        DeviceConfig::Simulator {
            state_dir,
            runtime_dir,
            device_id,
            co_located,
        } => {
            let state = StateDir::open(&state_dir)?;
            // If the file is not from here, nothing else is made next to it.
            let saved = state.events()?;
            let approvers = state.approvers()?;
            let identity = state.identity(device_id.as_ref())?;
            let links = Links::open(local, admin, remote).await?;
            state.keep_identity(&identity)?;
            let id = identity.id;
            let keys = Keys {
                device: identity.key,
                approvers,
            };
            if keys.approvers.is_empty() {
                if has_admin {
                    tracing::warn!("no approver is enrolled, so only `ctl` can confirm a change");
                } else {
                    tracing::warn!("no approver is enrolled, so no change can be confirmed");
                }
            }
            match runtime_dir {
                Some(runtime) => {
                    let device = Device::guarded(&state, &runtime, id, keys, saved, co_located)?;
                    serve_simulator(&state, device, links, stop).await?;
                }
                None => {
                    let device = Device::simulator(&state, id, keys, saved)?;
                    serve_simulator(&state, device, links, stop).await?;
                }
            }
        }
        DeviceConfig::LinuxReadOnly {
            state_dir,
            device_id,
        } => {
            let state = state_dir.as_deref().map(StateDir::open).transpose()?;
            let identity = state
                .as_ref()
                .map(|state| state.identity(device_id.as_ref()))
                .transpose()?;
            let links = Links::open(local, admin, remote).await?;
            let (id, signer): (_, Box<dyn DeviceSigner + Send + Sync>) = match (&state, identity) {
                (Some(state), Some(identity)) => {
                    state.keep_identity(&identity)?;
                    (identity.id, Box::new(identity.key))
                }
                // A key that ends with the process would tell nobody which device this is.
                _ => (
                    device_id.context("the device has no ID")?,
                    Box::new(SimulatorSigner),
                ),
            };
            run_linux(id, signer, Arc::new(Reading::host), links, stop).await?;
        }
    }
    tracing::info!("panoptikon-routerd has stopped");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;
    use std::task::{Context as TaskContext, Poll, Wake};

    use routerd_engine::telemetry::EventKind;
    use routerd_engine::{Approvers, Shared, SimulatorAdapter};
    use routerd_linux::Reading;
    use routerd_protocol::common::{Challenge, RequestId};
    use routerd_protocol::frame::{NoParams, Request};
    use routerd_protocol::handshake::ClockState;
    use routerd_protocol::telemetry::{Ack, Credit, Status, SubscribeParams};
    use routerd_protocol::transaction::{
        ConfigApply, ConfirmWindowSeconds, StageResult, TransactionState, TransactionStatus,
    };
    use routerd_protocol::{ErrorCode, Operation};
    use routerd_transport::policy::UnixPeer;
    use routerd_transport::{authorize_peer, Connection, PeerIdentity};
    use tokio::sync::oneshot::error::TryRecvError;

    use super::*;
    use crate::base::{core, stage_request, uuid, variant};
    use crate::online::{Client, Failure};
    use crate::setup::{accepted, Remote};

    type Simulated = Server<Shared<SimulatorAdapter>>;

    fn server(place: &tempfile::TempDir) -> Simulated {
        let state = StateDir::open(&place.path().join("state")).unwrap();
        let keys = Keys {
            approvers: Approvers::default(),
            device: state.identity(None).unwrap().key,
        };
        Server {
            device: Device::simulator(&state, uuid(0xd), keys, None).unwrap(),
            core: Lane::default(),
            admin: Lane::default(),
            worker: None,
            waiting: None,
            check: false,
            applied: None,
        }
    }

    /// A connection that this device has dialled, and the end of Core, which has to live.
    async fn dial(remote: &Remote) -> (Admission, impl Sized) {
        let dialling = remote.dialer.dial(ClockState::Synced, &remote.core_policy);
        let (dialled, core) = tokio::join!(dialling, remote.admit());
        (dialled.unwrap(), core)
    }

    #[tokio::test]
    async fn an_arrival_from_before_the_apply_leaves_the_session_alone() {
        let place = tempfile::tempdir().unwrap();
        let mut server = server(&place);
        let remote = Remote::new().await;
        let early = Instant::now();
        let (stale, _stale_core) = dial(&remote).await;
        server.end_after_apply();

        let (new, _core) = dial(&remote).await;
        let (sender, mut ended) = oneshot::channel();
        server.arrive(Who::Core, new, Instant::now(), Some(sender));
        assert!(server.core.active.is_some());

        let (sender, mut turned_away) = oneshot::channel();
        server.arrive(Who::Core, stale, early, Some(sender));
        assert_eq!(turned_away.try_recv(), Ok(End::PostApply));
        assert!(server.core.active.is_some(), "the new session is gone");
        assert_eq!(ended.try_recv(), Err(TryRecvError::Empty));
        // It still gets to know why.
        assert_eq!(server.core.closing.0.len(), 1);

        // One from after the apply does replace the session.
        let (newer, _newer_core) = dial(&remote).await;
        server.arrive(Who::Core, newer, Instant::now(), None);
        assert!(server.core.active.is_some());
        assert_eq!(ended.try_recv(), Ok(End::Superseded));
    }

    /// A connection as `admin.sock` accepts it from UID 0, which this process need not be. The
    /// bytes go over another transport, and nothing in the loop looks at that.
    async fn admin(remote: &Remote) -> (Admission, Connection) {
        let (dialled, core) = tokio::join!(
            remote.dialer.dial(ClockState::Synced, &remote.core_policy),
            remote.admit()
        );
        let mut arrived = accepted(dialled.unwrap());
        let root = UnixPeer {
            uid: 0,
            gid: 0,
            pid: None,
        };
        let root = PeerIdentity::UnixSocket(root);
        arrived.auth = authorize_peer(&root, &AdminSocketPolicy).unwrap();
        (Admission::Accepted(arrived), accepted(core).connection)
    }

    #[tokio::test]
    async fn core_and_the_administrator_do_not_replace_each_other() {
        let place = tempfile::tempdir().unwrap();
        let mut server = server(&place);
        let remote = Remote::new().await;
        let mut ends = Vec::new();
        let mut cores = Vec::new();
        for _ in 0..2 {
            let (arrival, core) = dial(&remote).await;
            cores.push(core);
            let (sender, ended) = oneshot::channel();
            server.arrive(Who::Core, arrival, Instant::now(), Some(sender));
            ends.push(ended);
        }
        assert_eq!(ends[0].try_recv(), Ok(End::Superseded));
        let mut admins = Vec::new();
        for _ in 0..2 {
            let (arrival, admin) = admin(&remote).await;
            admins.push(admin);
            server.arrive(Who::Admin, arrival, Instant::now(), None);
            assert_eq!(ends[1].try_recv(), Err(TryRecvError::Empty));
        }
        // One of each has been replaced, by its own kind.
        assert_eq!(server.core.closing.0.len(), 1);
        assert_eq!(server.admin.closing.0.len(), 1);

        let (arrival, _core) = dial(&remote).await;
        server.arrive(Who::Core, arrival, Instant::now(), None);
        assert_eq!(ends[1].try_recv(), Ok(End::Superseded));
        let is_admin = |active: &Active| active.auth.principal.to_string() == "local:admin";
        assert!(server.admin.active.as_ref().is_some_and(is_admin));
        assert_eq!(server.admin.closing.0.len(), 1);
        assert!(!server.core.active.as_ref().is_some_and(is_admin));

        // The end of an apply is the one thing that ends both.
        server.end_after_apply();
        assert!(server.core.active.is_none() && server.admin.active.is_none());
    }

    /// Run the loop next to a client on `admin.sock`.
    async fn visit<T>(
        server: &mut Simulated,
        remote: &Remote,
        ask: impl AsyncFnOnce(Client) -> T,
    ) -> Result<T, Failure> {
        let (arrival, connection) = admin(remote).await;
        server.arrive(Who::Admin, arrival, Instant::now(), None);
        let (_sender, arrivals) = mpsc::channel(1);
        let (done, stop) = oneshot::channel::<()>();
        let mut stop = std::pin::pin!(async {
            let _ = stop.await;
        });
        let client = async {
            let result = match Client::on(connection).await {
                Ok(client) => Ok(ask(client).await),
                Err(failure) => Err(failure),
            };
            drop(done);
            result
        };
        let (served, result) =
            tokio::join!(server.serve(None, None, arrivals, stop.as_mut()), client);
        served.unwrap();
        result
    }

    /// Stage and apply a change as Core, up to the point where the device begins with it.
    fn begin_change(server: &mut Simulated, id: u64) -> TransactionStatus {
        // The guard has to see the device first.
        server.device.tick().unwrap();
        let mut ask = |operation| {
            let id = RequestId::MIN;
            let request = Request { id, operation };
            let session = Session {
                auth: &core(1),
                opened: Duration::ZERO,
            };
            let request = request.to_envelope().unwrap();
            server.device.answer(session, request)
        };
        let status = ask(Operation::StatusGet(NoParams {}));
        let status: Status = status.into_result().unwrap();
        let stage = stage_request(id, status.revision, &variant(id));
        let staged = ask(Operation::TxStage(stage));
        let staged: StageResult = staged.into_result().unwrap();
        let staged = staged.transaction.unwrap();
        let apply = ConfigApply {
            transaction_id: staged.transaction_id,
            generation: staged.generation,
            plan_digest: staged.plan_digest.unwrap(),
            confirm_window_seconds: ConfirmWindowSeconds::new(300).unwrap(),
            actor: staged.actor,
            approval: None,
        };
        let begun = ask(Operation::TxApply(apply)).into_result();
        let begun: TransactionStatus = begun.unwrap();
        assert_eq!(begun.state, TransactionState::AppliedPending);
        begun
    }

    /// Without the loop, which would end the sessions then.
    async fn finish_apply(server: &mut Simulated) {
        while server.device.tick().unwrap().progress != Progress::CloseSessions {
            sleep(Duration::from_millis(1)).await;
        }
        // As the loop does.
        sleep(Duration::from_millis(2)).await;
    }

    /// Whoever is let in at the socket can do this without any key. It does not need to be root,
    /// so that everybody can run it.
    #[tokio::test]
    async fn the_console_confirms_right_after_the_apply_without_an_approver() {
        let place = tempfile::tempdir().unwrap();
        let mut server = server(&place);
        let remote = Remote::new().await;
        let begun = begin_change(&mut server, 100);

        // A session from before the end of the apply never sees the challenge.
        let start = Instant::now();
        let early = visit(&mut server, &remote, async |mut client| loop {
            assert!(start.elapsed() < Duration::from_secs(30), "it goes on");
            match client.status().await {
                Ok(status) => {
                    let open = status.open_transaction.unwrap();
                    assert_eq!(open.confirm_challenge, None);
                }
                Err(failure) => return failure,
            }
        });
        let early = early.await.unwrap_or_else(|failure| failure);
        assert!(matches!(early, Failure::PostApply), "{early:?}");

        let late = visit(&mut server, &remote, async |mut client| {
            let open = client.status().await.unwrap().open_transaction.unwrap();
            let challenge = open.confirm_challenge.clone().unwrap();
            let stale = Challenge::new("0".repeat(32)).unwrap();
            let refused = client.confirm(&open, &stale).await.unwrap_err();
            let confirmed = client.confirm(&open, &challenge).await.unwrap();
            (refused, confirmed)
        });
        let (refused, confirmed) = late.await.unwrap();
        assert!(
            matches!(&refused, Failure::Refused(e) if e.code == ErrorCode::ConfirmChallengeInvalid),
            "{refused:?}"
        );
        assert_eq!(confirmed.state, TransactionState::Confirmed);
        let revision = server.device.status().unwrap().revision;
        assert_eq!(revision.confirmed_generation, begun.generation);
    }

    /// There is one set of streams, and Core reads it.
    #[tokio::test]
    async fn the_administrator_cannot_take_the_streams_of_core() {
        let place = tempfile::tempdir().unwrap();
        let mut server = server(&place);
        let remote = Remote::new().await;
        let refused = visit(&mut server, &remote, async |mut client| {
            let topics = serde_json::json!({"topics": [{"topic": "events"}]});
            let subscribe = serde_json::from_value(topics).unwrap();
            client
                .ask::<NoParams>(Operation::TelemetrySubscribe(subscribe))
                .await
        });
        let refused = refused.await.unwrap().unwrap_err();
        assert!(
            matches!(&refused, Failure::Refused(e) if e.code == ErrorCode::OperationUnsupported),
            "{refused:?}"
        );

        let events = serde_json::json!({"topics": [{"topic": "events"}]});
        let events: SubscribeParams = serde_json::from_value(events).unwrap();
        let credit: Credit = serde_json::from_str("{\"bytes\": 60000}").unwrap();
        let streams = server.device.streams().unwrap();
        streams.subscribe(&events);
        let now = Duration::ZERO;
        streams.event(EventKind::LinkState, serde_json::Map::new(), now);
        let saved = streams.save();
        let ack = serde_json::json!({"stream_id": saved.stream_id, "seq": saved.last_seq});
        let ack: Ack = serde_json::from_value(ack).unwrap();

        // Neither what the administrator sends nor the end of that session is about them.
        let (arrival, _admin) = admin(&remote).await;
        server.arrive(Who::Admin, arrival, Instant::now(), None);
        for frame in [CoreFrame::Credit(credit.clone()), CoreFrame::Ack(ack)] {
            server.handle(Who::Admin, frame).unwrap();
        }
        assert_eq!(server.device.streams().unwrap().next_frame(now), None);
        server.end_session(Who::Admin, post_apply(), End::PostApply);
        let streams = server.device.streams().unwrap();
        streams.credit(&credit);
        assert!(matches!(
            streams.next_frame(now),
            Some(RouterdFrame::Event(_))
        ));
    }

    /// The device stops to answer in the middle of a request of Core, which is when somebody
    /// needs the console. Everything there is far from the time that a handshake has.
    #[tokio::test]
    async fn a_host_that_hangs_does_not_hold_up_the_console() {
        // Less than the time that a reading may take, and enough for a machine under load.
        const PROMPT: Duration = Duration::from_secs(5);
        assert!(PROMPT < crate::reader::PATIENCE);
        let place = tempfile::tempdir().unwrap();
        let mut server = server(&place);
        let remote = Remote::new().await;
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        let (begin, mut begun) = mpsc::unbounded_channel();
        server.worker = Some(Worker::new(Arc::new(move |budget| {
            let _ = begin.send(());
            let _ = held.lock().unwrap().recv();
            Reading::host(budget)
        })));
        begin_change(&mut server, 100);
        finish_apply(&mut server).await;

        let (arrival, _core) = dial(&remote).await;
        server.arrive(Who::Core, arrival, Instant::now(), None);
        let id = RequestId::MIN;
        let request = Request {
            id,
            operation: Operation::StatusGet(NoParams {}),
        };
        server.receive(
            Who::Core,
            CoreFrame::Request(request.to_envelope().unwrap()),
        );
        assert!(server.waiting.is_some());

        let start = Instant::now();
        let confirmed = visit(&mut server, &remote, async |mut client| {
            let open = client.status().await.unwrap().open_transaction.unwrap();
            let challenge = open.confirm_challenge.clone().unwrap();
            client.confirm(&open, &challenge).await.unwrap()
        });
        assert_eq!(confirmed.await.unwrap().state, TransactionState::Confirmed);
        // Otherwise nothing hangs here, and this shows nothing.
        begun.try_recv().unwrap();

        begin_change(&mut server, 101);
        finish_apply(&mut server).await;
        let reverted = visit(&mut server, &remote, async |mut client| {
            let open = client.status().await.unwrap().open_transaction.unwrap();
            client.revert(&open).await.unwrap();
            let ended = client.watch(&open, Instant::now() + PROMPT).await.unwrap();
            client.reset_exposure().await.unwrap();
            ended
        });
        assert_eq!(reverted.await.unwrap().state, TransactionState::Reverted);
        assert!(start.elapsed() < PROMPT, "{:?}", start.elapsed());
        // Core still waits for its reading, in the same session.
        assert!(server.waiting.is_some() && server.core.active.is_some());
        drop(release);
    }

    /// The time at which a task could have gone on.
    #[derive(Default)]
    struct Woken(OnceLock<Instant>);

    impl Wake for Woken {
        fn wake(self: Arc<Self>) {
            let _ = self.0.set(Instant::now());
        }
    }

    /// In another thread the dialer dials as soon as it is told.
    #[tokio::test]
    async fn the_apply_is_over_before_the_dialer_hears_of_it() {
        let place = tempfile::tempdir().unwrap();
        let mut server = server(&place);
        let remote = Remote::new().await;
        let (arrival, _core) = dial(&remote).await;
        let (sender, mut ended) = oneshot::channel();
        server.arrive(Who::Core, arrival, Instant::now(), Some(sender));

        let woken = Arc::new(Woken::default());
        let waker = Arc::clone(&woken).into();
        let mut context = TaskContext::from_waker(&waker);
        assert!(Pin::new(&mut ended).poll(&mut context).is_pending());
        server.end_after_apply();
        let told = Pin::new(&mut ended).poll(&mut context);
        assert_eq!(told, Poll::Ready(Ok(End::PostApply)));
        assert!(server.applied.unwrap() <= *woken.0.get().unwrap());
    }

    #[tokio::test]
    async fn closing_sessions_are_bounded_and_make_room_when_they_are_done() {
        let mut closing = Closing::default();
        let (done, wait) = tokio::sync::watch::channel(false);
        for _ in 0..100 {
            let mut wait = wait.clone();
            closing.add(async move {
                let _ = wait.wait_for(|done| *done).await;
            });
        }
        assert_eq!(closing.0.len(), MAX_CLOSING);
        // Those that did not fit are gone, with everything they had.
        drop(wait);
        assert_eq!(done.receiver_count(), MAX_CLOSING);
        done.send(true).unwrap();
        assert_eq!(closing.next().await, Some(()));
        while done.receiver_count() > 0 {
            tokio::task::yield_now().await;
        }
        closing.add(pending());
        assert_eq!(closing.0.len(), 1);
    }
}
