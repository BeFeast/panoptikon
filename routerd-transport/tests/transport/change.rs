//! A whole change over either transport: Core, two real connections, and the engine with
//! commit-confirm on a simulated device.

use std::cell::RefCell;
use std::time::Duration;

use routerd_core_client::manager::{Answer, ApplyRequest, ConfirmRequest, Outcome, StageRequest};
use routerd_core_client::record::KnownConfig;
use routerd_core_client::snapshot::{ConfirmState, WriteAccess};
use routerd_core_client::{
    CoreEvent, CoreSessionManager, DeviceRecord, Finding, ManagerConfig, TelemetryConfig,
};
use routerd_engine::engine::commit::Progress as Apply;
use routerd_engine::engine::report;
use routerd_engine::host::Target;
use routerd_engine::{Host, Session};
use routerd_protocol::common::{Actor, FrameLimit, RequestId, Text};
use routerd_protocol::handshake::{
    AuthContext, ClockState, Close, CloseCode, Hello, ProtocolVersion, SUPPORTED_PROTOCOLS,
};
use routerd_protocol::transaction::{ConfirmWindowSeconds, TransactionState};
use routerd_protocol::{CoreFrame, RouterdFrame};
use routerd_transport::policy::Decision;
use routerd_transport::{
    Accepted, Admission, Connection, LinkEnd, PeerAudit, Progress, RouterdLink,
};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::time::{interval, sleep, timeout, Instant, MissedTickBehavior};

use crate::base::source;
use crate::setup::*;
use crate::support::*;

/// The loop of a daemon around the engine. The clock of the device runs faster than the
/// real one.
struct Device<'a> {
    world: &'a RefCell<World>,
    audits: &'a RefCell<Vec<PeerAudit>>,
    session: Option<Active>,
    sessions: u64,
}

struct Active {
    link: RouterdLink,
    auth: AuthContext,
    /// Device time at which the handshake finished.
    opened: Duration,
}

async fn next_frame(session: &mut Option<Active>) -> Result<CoreFrame, LinkEnd> {
    match session {
        Some(active) => active.link.next().await,
        None => std::future::pending().await,
    }
}

impl Device<'_> {
    async fn run(mut self, mut arrivals: UnboundedReceiver<Admission>) {
        let mut ticks = interval(ms(1));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                Some(admission) = arrivals.recv() => {
                    self.audits.borrow_mut().push(admission.audit().clone());
                    self.accept(accepted(admission));
                }
                frame = next_frame(&mut self.session) => match frame {
                    Ok(frame) => self.handle(frame),
                    Err(_) => {
                        self.session = None;
                        let mut world = self.world.borrow_mut();
                        world.engine().telemetry_mut().unwrap().end_session();
                    }
                },
                _ = ticks.tick() => self.tick(),
            }
        }
    }

    fn accept(&mut self, peer: Accepted) {
        let mut world = self.world.borrow_mut();
        let hello = Hello {
            device_id: uuid(0xd),
            boot_id: world.host.boot_id(),
            protocols: SUPPORTED_PROTOCOLS.to_vec(),
            max_frame_bytes: FrameLimit::MAX,
            clock_state: ClockState::Synced,
            software: Text::new("routerd test").unwrap(),
            revision: world.engine().revision(),
        };
        world.engine().telemetry_mut().unwrap().end_session();
        let auth = peer.auth.clone();
        let minimum = ProtocolVersion { major: 1, minor: 0 };
        self.session = Some(Active {
            link: RouterdLink::new(peer, hello, minimum).unwrap(),
            auth,
            opened: world.now(),
        });
    }

    fn handle(&mut self, frame: CoreFrame) {
        let mut world = self.world.borrow_mut();
        let now = world.now();
        let active = self.session.as_mut().unwrap();
        match frame {
            CoreFrame::HelloAck(_) => {
                self.sessions += 1;
                let capabilities = world.engine().capabilities().unwrap();
                let status = world.engine().status(now).unwrap();
                let id = uuid(0x5e55_0000 + self.sessions);
                active.link.send_ready(id, capabilities, status).unwrap();
                active.opened = now;
            }
            CoreFrame::Request(envelope) => {
                let session = Session {
                    auth: &active.auth,
                    opened: active.opened,
                };
                let request = envelope.into_request().unwrap();
                let response = world.engine().handle_session(session, &request, now);
                let sent = active.link.send(&RouterdFrame::Response(response));
                sent.unwrap();
            }
            CoreFrame::Credit(credit) => world.engine().telemetry_mut().unwrap().credit(&credit),
            CoreFrame::Ack(ack) => world.engine().telemetry_mut().unwrap().ack(&ack).unwrap(),
            other => panic!("{other:?}"),
        }
    }

    fn tick(&mut self) {
        let mut world = self.world.borrow_mut();
        let (_, progress) = world.tick(ms(20));
        let now = world.now();
        let Some(active) = &mut self.session else {
            return;
        };
        if progress == Some(Apply::CloseSessions) {
            let close = Close {
                code: CloseCode::PostApply,
                message: None,
                protocols: Vec::new(),
            };
            active.link.close(close).unwrap();
            // As the daemon does: a session has to be opened later than the apply, and the next
            // one can be ready before the next tick.
            world.host.advance(ms(2));
        } else if active.link.negotiated().is_some() && active.link.is_flushed() {
            let streams = world.engine().telemetry_mut().unwrap();
            if let Some(frame) = streams.next_frame(now) {
                active.link.send(&frame).unwrap();
            }
        }
    }
}

/// The session manager on real connections. Its wish for one makes both sides connect, in
/// the direction of the transport.
struct Core<'a> {
    manager: CoreSessionManager,
    connection: Option<Connection>,
    wire: &'a Wire,
    device: UnboundedSender<Admission>,
    start: Instant,
    events: Vec<CoreEvent>,
}

impl Core<'_> {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    async fn step(&mut self) {
        let now = self.now();
        self.manager.handle_timeout(now);
        if self.connection.is_none() && self.manager.wants_connection(now) {
            let sides = tokio::join!(self.wire.routerd_side(), self.wire.core_side());
            self.device.send(sides.0).unwrap();
            self.connection = Some(sides.1);
            self.manager.connected(self.now()).unwrap();
        }
        while let Some(event) = self.manager.poll_event() {
            self.events.push(event);
        }
        let saved = self.manager.record().clone();
        self.manager.events_saved(&saved, now);
        let Some(connection) = &mut self.connection else {
            return sleep(ms(1)).await;
        };
        if !connection.is_writing() {
            if let Some(frame) = self.manager.poll_transmit() {
                connection.start_frame(frame);
            }
        }
        let until = Instant::now() + ms(1);
        let progress = connection.exchange(true, Some(until)).await.unwrap();
        let now = self.now();
        match progress {
            Progress::Received(bytes) => self.manager.receive(&bytes, now),
            Progress::Written | Progress::Idle => {}
            Progress::EndOfStream | Progress::Stalled => {
                self.connection = None;
                self.manager.disconnected(now);
            }
        }
    }

    /// Work until there is what the caller looks for.
    async fn wait<T>(&mut self, what: &str, mut find: impl FnMut(&mut Self) -> Option<T>) -> T {
        let search = async {
            loop {
                self.step().await;
                if let Some(found) = find(self) {
                    return found;
                }
            }
        };
        timeout(secs(60), search)
            .await
            .unwrap_or_else(|_| panic!("no {what}"))
    }

    async fn answer(&mut self, id: RequestId) -> Answer {
        self.wait("answer", |core| {
            core.events.iter().find_map(|event| match event {
                CoreEvent::Answered { request, answer } if *request == id => Some(answer.clone()),
                _ => None,
            })
        })
        .await
    }
}

pub async fn a_change_is_confirmed_over_a_second_connection(kind: Kind) {
    let mut world = World::new(Target::Linux);
    let mut streams = 0x57_0000;
    let telemetry = report::TelemetryConfig {
        stream_ids: Box::new(move || {
            streams += 1;
            uuid(streams)
        }),
        max_events: 1000,
        max_samples: 1000,
        saved: None,
    };
    world.engine().enable_telemetry(telemetry).unwrap();
    let record = DeviceRecord {
        device_id: Some(uuid(0xd)),
        known: Some(KnownConfig::from(&world.engine().revision())),
        ..DeviceRecord::default()
    };
    let world = RefCell::new(world);
    let audits = RefCell::new(Vec::new());
    let wire = kind.wire().await;
    let (sender, arrivals) = unbounded_channel();
    let device = Device {
        world: &world,
        audits: &audits,
        session: None,
        sessions: 0,
    };
    let config = ManagerConfig {
        core_id: uuid(1),
        core_instance_id: uuid(0xc),
        protocols: SUPPORTED_PROTOCOLS.to_vec(),
        max_frame_bytes: FrameLimit::MAX,
        telemetry: TelemetryConfig::default(),
        random: Box::new(|| 0),
    };
    let core = Core {
        manager: CoreSessionManager::new(config, record, Duration::ZERO),
        connection: None,
        wire: &wire,
        device: sender,
        start: Instant::now(),
        events: Vec::new(),
    };
    tokio::select! {
        () = device.run(arrivals) => {}
        () = operate(core, &world) => {}
    }

    // Two connections, and the transport said whose they are.
    let audits = audits.into_inner();
    assert_eq!(audits.len(), 2);
    for audit in audits {
        assert_eq!(audit.peer, wire.core());
        let Decision::Accepted { principal, grants } = audit.decision else {
            panic!("{audit:?}");
        };
        assert_eq!(principal, format!("core:{}", uuid(1)));
        assert_eq!(grants.len(), ALL_GRANTS.len());
    }
    world.into_inner().assert_at_rest();
}

async fn operate(mut core: Core<'_>, world: &RefCell<World>) {
    let actor = || Actor::new("operator@example.test").unwrap();
    let first = core
        .wait("reconciled session", |core| {
            let snapshot = core.manager.snapshot(core.now());
            (snapshot.writes == WriteAccess::Allowed).then_some(snapshot)
        })
        .await;
    assert_eq!(first.finding, Some(Finding::InSync));

    let doc = candidate(Target::Linux, 1);
    let now = core.now();
    let request = core.manager.plan(source(&document(&doc)), now).unwrap();
    let Answer::Plan(plan) = core.answer(request).await else {
        panic!("no plan");
    };
    assert!(plan.valid);

    let stage = StageRequest {
        transaction_id: uuid(100),
        plan_digest: plan.plan_digest,
        drift_digest: None,
        actor: actor(),
        comment: None,
    };
    let now = core.now();
    let prepared = core.manager.prepare_stage(stage, now).unwrap();
    let request = core.manager.commit_stage(prepared, now).unwrap();
    let Answer::Stage(staged) = core.answer(request).await else {
        panic!("not staged");
    };
    let transaction = staged.transaction.unwrap();
    assert_eq!(transaction.state, TransactionState::Validated);

    let apply = ApplyRequest {
        transaction_id: uuid(100),
        plan_digest: transaction.plan_digest.unwrap(),
        confirm_window_seconds: ConfirmWindowSeconds::new(WINDOW).unwrap(),
        actor: actor(),
        approval: None,
    };
    let now = core.now();
    core.manager.apply(apply, now).unwrap();
    let second = core
        .wait("second session with a pending change", |core| {
            let snapshot = core.manager.snapshot(core.now());
            let pending = snapshot.pending.as_ref()?;
            (pending.confirm == ConfirmState::Ready).then_some(snapshot)
        })
        .await;
    assert_ne!(second.session_id, first.session_id);
    assert!(world.borrow().runs(&doc));
    assert_eq!(world.borrow().lkg(), 1, "nothing is confirmed yet");

    let confirm = ConfirmRequest {
        transaction_id: uuid(100),
        evidence: vec![world.borrow_mut().signed()],
        actor: actor(),
    };
    let now = core.now();
    let request = core.manager.confirm(confirm, now).unwrap();
    match core.answer(request).await {
        Answer::Transaction(t) => assert_eq!(t.state, TransactionState::Confirmed),
        other => panic!("{other:?}"),
    }
    core.wait("outcome", |core| {
        core.events.iter().find_map(|event| match event {
            CoreEvent::TransactionEnded {
                transaction_id,
                outcome: Outcome::Decided(transaction),
            } if *transaction_id == uuid(100) => {
                assert_eq!(transaction.state, TransactionState::Confirmed);
                Some(())
            }
            _ => None,
        })
    })
    .await;
    core.wait("event about the confirm", |core| {
        core.events.iter().find_map(|event| match event {
            CoreEvent::DeviceEvent(event) => (event.kind == "tx.state"
                && event.data["state"] == "confirmed"
                && event.data["confirmed_generation"] == 2)
                .then_some(()),
            _ => None,
        })
    })
    .await;
    core.wait("reconciled session", |core| {
        let snapshot = core.manager.snapshot(core.now());
        (snapshot.writes == WriteAccess::Allowed && snapshot.pending.is_none()).then_some(())
    })
    .await;
    assert_eq!(world.borrow().lkg(), 2);
    assert!(world.borrow().runs(&doc));
}
