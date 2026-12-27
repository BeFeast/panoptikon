//! The loop of the daemon: connections, one session, and the clock of the device.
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
use routerd_transport::{
    Accepted, Admission, LinkEnd, LocalSocketPolicy, PeerAudit, RouterdLink, RouterdListener,
    SocketConfig,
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

struct Server<A> {
    device: Device<A>,
    active: Option<Active>,
    closing: Closing,
    /// `None` if the device has no host.
    worker: Option<Worker>,
    /// A frame of the session whose answer needs a reading. The next frame is not read
    /// before it is answered.
    waiting: Option<CoreFrame>,
    /// The check of the platform needs a reading.
    check: bool,
    /// When the last apply was over.
    applied: Option<Instant>,
}

impl<A: Platform> Server<A> {
    /// End the session and let the peer know why, without waiting for it.
    fn end_session(&mut self, reason: Close, end: End) {
        let Some(mut active) = self.active.take() else {
            return;
        };
        self.forget_session(active.ended.take(), end);
        self.say_goodbye(active.link, reason);
    }

    fn say_goodbye(&mut self, mut link: RouterdLink, reason: Close) {
        // An error means that the link is closed already, and then `next` says so.
        let _ = link.close(reason);
        self.closing
            .add(async move { while link.next().await.is_ok() {} });
    }

    fn forget_session(&mut self, ended: Option<oneshot::Sender<End>>, end: End) {
        if let Some(streams) = self.device.streams() {
            streams.end_session();
        }
        self.waiting = None;
        if let Some(worker) = self.worker.as_mut().filter(|_| !self.check) {
            worker.forget();
        }
        if let Some(ended) = ended {
            let _ = ended.send(end);
        }
    }

    /// Core has one session. A new one replaces it, because the old one may be half open.
    ///
    /// `made` is when the connection began, or later if nobody can tell.
    fn arrive(&mut self, admission: Admission, made: Instant, ended: Option<oneshot::Sender<End>>) {
        audit(admission.audit());
        let Admission::Accepted(accepted) = admission else {
            return;
        };
        // The new rules can let a connection live that they would not let begin. So this one
        // does not show that Core can still be reached, and a challenge in it would. It also
        // replaces nothing, because the session that is there can be from after the apply.
        if self.applied.is_some_and(|applied| made <= applied) {
            tracing::info!("the connection is from before the end of the apply");
            self.turn_away(accepted, ended);
            return;
        }
        self.end_session(
            close(CloseCode::Superseded, "Core has opened another session"),
            End::Superseded,
        );
        if let Err(error) = self.start(accepted, ended) {
            tracing::error!(code = error.code.as_str(), "cannot start a session");
        }
    }

    /// Tell a connection from before the end of the apply to come back. The session stays as
    /// it is.
    fn turn_away(&mut self, accepted: Accepted, ended: Option<oneshot::Sender<End>>) {
        if let Some(ended) = ended {
            let _ = ended.send(End::PostApply);
        }
        match self.link(accepted) {
            Ok(link) => self.say_goodbye(link, post_apply()),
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
        self.end_session(post_apply(), End::PostApply);
    }

    fn link(&self, accepted: Accepted) -> Result<RouterdLink, ProtocolError> {
        RouterdLink::new(accepted, self.device.hello()?, MINIMUM)
    }

    fn start(
        &mut self,
        accepted: Accepted,
        ended: Option<oneshot::Sender<End>>,
    ) -> Result<(), ProtocolError> {
        let auth = accepted.auth.clone();
        self.active = Some(Active {
            link: self.link(accepted)?,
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
            // Without the message, which is up to the peer.
            LinkEnd::Closed(CloseReason::Local(close)) => {
                tracing::info!(by = "routerd", code = ?close.code, "the session has ended");
            }
            LinkEnd::Closed(CloseReason::Peer(close)) => {
                tracing::info!(by = "core", code = ?close.code, "the session has ended");
            }
            LinkEnd::Closed(CloseReason::Disconnected) => {
                tracing::info!("the session has ended without a reason");
            }
            LinkEnd::Failed(error) => {
                tracing::warn!(code = error.code.as_str(), "the session has failed");
            }
            LinkEnd::Io(error) => tracing::warn!("the connection has failed: {}", error.kind()),
        }
        self.forget_session(active.ended.take(), End::of(reason, ready_for));
    }

    /// Answer a frame, or first ask for the reading that the answer needs.
    fn receive(&mut self, frame: CoreFrame) {
        match &mut self.worker {
            Some(worker) if reads_host(&frame) => {
                worker.want();
                self.waiting = Some(frame);
            }
            _ => self.process(frame),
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
            self.process(frame);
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

    fn process(&mut self, frame: CoreFrame) {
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
        if self.waiting.is_some() {
            // The link does not work until there is an answer.
            return false;
        }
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
        mut stop: Pin<&mut impl Future<Output = ()>>,
    ) -> Result<()> {
        let mut due = Instant::now();
        loop {
            tokio::select! {
                biased;
                () = &mut stop => return Ok(()),
                () = sleep_until(due) => {}
                // Before new connections, so that those cannot pile up.
                Some(()) = self.closing.next() => continue,
                admission = next_local(&listener) => {
                    self.arrive(admission, Instant::now(), None);
                    continue;
                }
                Some(Arrival { admission, dialled, ended }) = arrivals.recv() => {
                    self.arrive(admission, dialled, Some(ended));
                    continue;
                }
                reading = next_reading(&mut self.worker) => self.refreshed(reading),
                frame = next_frame(&mut self.active), if self.waiting.is_none() => match frame {
                    Ok(frame) => self.receive(frame),
                    Err(end) => self.lost(&end),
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
        self.end_session(
            close(CloseCode::Shutdown, "routerd stops"),
            End::Lost(Duration::ZERO),
        );
        let closing = async { while self.closing.next().await.is_some() {} };
        let _ = timeout(STOP_TIMEOUT, closing).await;
    }
}

/// Every way to Core, set up as far as it can fail.
pub struct Links {
    listener: Option<RouterdListener>,
    dialer: Option<Dialer>,
}

impl Links {
    /// Nobody is answered before [`run`] or [`run_linux`] goes on with the links.
    pub async fn open(
        local: Option<(SocketConfig, LocalSocketPolicy)>,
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
        Ok(Self { listener, dialer })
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
        active: None,
        closing: Closing::default(),
        worker,
        waiting: None,
        check: false,
        applied: None,
    };
    tracing::info!("ready for Core");
    // This drops the listener, which removes the socket if it is still the own one.
    let result = server.serve(links.listener, arrivals, stop).await;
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
        remote,
    } = config;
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
            let links = Links::open(local, remote).await?;
            state.keep_identity(&identity)?;
            let id = identity.id;
            let keys = Keys {
                device: identity.key,
                approvers,
            };
            if keys.approvers.is_empty() {
                tracing::warn!("no approver is enrolled, so no change can be confirmed");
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
            let links = Links::open(local, remote).await?;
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

    use routerd_engine::{Approvers, Shared, SimulatorAdapter};
    use routerd_protocol::handshake::ClockState;
    use tokio::sync::oneshot::error::TryRecvError;

    use super::*;
    use crate::base::uuid;
    use crate::setup::Remote;

    type Simulated = Server<Shared<SimulatorAdapter>>;

    fn server(place: &tempfile::TempDir) -> Simulated {
        let state = StateDir::open(&place.path().join("state")).unwrap();
        let keys = Keys {
            approvers: Approvers::default(),
            device: state.identity(None).unwrap().key,
        };
        Server {
            device: Device::simulator(&state, uuid(0xd), keys, None).unwrap(),
            active: None,
            closing: Closing::default(),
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
        server.arrive(new, Instant::now(), Some(sender));
        assert!(server.active.is_some());

        let (sender, mut turned_away) = oneshot::channel();
        server.arrive(stale, early, Some(sender));
        assert_eq!(turned_away.try_recv(), Ok(End::PostApply));
        assert!(server.active.is_some(), "the new session is gone");
        assert_eq!(ended.try_recv(), Err(TryRecvError::Empty));
        // It still gets to know why.
        assert_eq!(server.closing.0.len(), 1);

        // One from after the apply does replace the session.
        let (newer, _newer_core) = dial(&remote).await;
        server.arrive(newer, Instant::now(), None);
        assert!(server.active.is_some());
        assert_eq!(ended.try_recv(), Ok(End::Superseded));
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
        server.arrive(arrival, Instant::now(), Some(sender));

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
