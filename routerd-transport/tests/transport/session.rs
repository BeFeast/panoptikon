//! Sessions over real sockets, for either transport.
//!
//! A test that needs a timeout calls `pause` first. The clock then jumps to the next timer
//! whenever this thread would wait, also if a socket is ready. So it is paused only where
//! no answer has to arrive before the next timer.

use std::collections::BTreeSet;
use std::time::Duration;

use routerd_engine::host::Target;
use routerd_engine::Profile;
use routerd_protocol::capabilities::CapabilityReport;
use routerd_protocol::common::{FrameLimit, RequestId, SpkiPin};
use routerd_protocol::frame::{Action, ActionParams, CorePinParams, NoParams, Response};
use routerd_protocol::framing::encode_frame;
use routerd_protocol::handshake::{Close, CloseCode, Grant, ProtocolRange};
use routerd_protocol::session::{
    CloseReason, CoreConfig, DEAD_INTERVAL, HANDSHAKE_STEP_TIMEOUT, PING_INTERVAL,
};
use routerd_protocol::telemetry::Status;
use routerd_protocol::transaction::ConfigPlan;
use routerd_protocol::{CoreFrame, ErrorCode, Operation, Request, RouterdFrame};
use routerd_transport::connection::WRITE_TIMEOUT;
use routerd_transport::link::CLOSE_TIMEOUT;
use routerd_transport::policy::Decision;
use routerd_transport::{Admission, CoreLink, LinkEnd, Progress, RouterdLink};
use serde_json::{json, Map, Value};
use tokio::time::{pause, resume, sleep, timeout, Instant};

use crate::base::{
    core, document, linux_json, revert_request, running, source, stage_request, uuid, variant,
    START,
};
use crate::setup::*;
use crate::support::World;

/// Both ends, after the handshake.
async fn active(kind: Kind) -> (RouterdLink, CoreLink) {
    let (accepted, connection) = kind.wire().await.connect().await;
    let mut core = CoreLink::new(connection, core_config()).unwrap();
    let mut device = routerd_link(accepted);
    let mut engine = running(Profile::Linux, &linux_json());
    let capabilities = engine.capabilities().unwrap();
    let status = engine.status(START).unwrap();
    let grants = shake_hands(&mut device, &mut core, capabilities, status).await;
    assert_eq!(grants, ALL_GRANTS);
    assert_eq!(device.negotiated(), core.negotiated());
    assert!(device.negotiated().is_some());
    (device, core)
}

/// Returns the grants that Core is told.
async fn shake_hands(
    device: &mut RouterdLink,
    core: &mut CoreLink,
    capabilities: CapabilityReport,
    status: Status,
) -> Vec<Grant> {
    let device_side = async {
        let frame = device.next().await.unwrap();
        assert!(matches!(frame, CoreFrame::HelloAck(_)), "{frame:?}");
        device.send_ready(uuid(0x5), capabilities, status).unwrap();
        device.next().await
    };
    let core_side = async {
        assert!(matches!(core.next().await, Ok(RouterdFrame::Hello(_))));
        match core.next().await {
            Ok(RouterdFrame::Ready(ready)) => ready.grants,
            other => panic!("{other:?}"),
        }
    };
    tokio::select! {
        end = device_side => panic!("{end:?}"),
        grants = core_side => grants,
    }
}

/// Send requests one after the other to a whole device behind the link.
async fn ask(
    wire: &Wire,
    world: &mut World,
    operations: Vec<Operation>,
) -> (Vec<Grant>, Vec<Response>) {
    let (accepted, connection) = wire.connect().await;
    let auth = accepted.auth.clone();
    let mut core = CoreLink::new(connection, core_config()).unwrap();
    let mut device = routerd_link(accepted);
    let now = world.now();
    let engine = world.engine();
    let capabilities = engine.capabilities().unwrap();
    let status = engine.status(now).unwrap();
    let grants = shake_hands(&mut device, &mut core, capabilities, status).await;
    let serve = async {
        loop {
            let Ok(CoreFrame::Request(envelope)) = device.next().await else {
                panic!("no request");
            };
            let response = engine.handle(&auth, &envelope.into_request().unwrap(), now);
            device.send(&RouterdFrame::Response(response)).unwrap();
        }
    };
    let ask = async {
        let mut responses = Vec::new();
        for (id, operation) in (1..).zip(operations) {
            let id = RequestId::new(id).unwrap();
            let request = Request { id, operation };
            let frame = CoreFrame::Request(request.to_envelope().unwrap());
            core.send(&frame).unwrap();
            match core.next().await {
                Ok(RouterdFrame::Response(response)) => responses.push(response),
                other => panic!("{other:?}"),
            }
        }
        responses
    };
    tokio::select! {
        () = serve => unreachable!(),
        responses = ask => (grants, responses),
    }
}

fn request(id: u64) -> CoreFrame {
    let request = Request {
        id: RequestId::new(id).unwrap(),
        operation: Operation::StatusGet(NoParams {}),
    };
    CoreFrame::Request(request.to_envelope().unwrap())
}

fn response(id: RequestId, bytes: usize) -> RouterdFrame {
    let result: Map<String, Value> =
        serde_json::from_value(json!({"padding": "x".repeat(bytes)})).unwrap();
    RouterdFrame::Response(Response {
        id,
        result: Some(result),
        error: None,
    })
}

/// Core writes far more than the buffers hold while the device answers far more.
pub async fn many_requests_and_long_answers_do_not_block_each_other(kind: Kind) {
    const COUNT: u64 = 5000;
    let (mut device, mut core) = active(kind).await;
    for id in 1..=COUNT {
        core.send(&request(id)).unwrap();
    }
    let serve = async {
        loop {
            match device.next().await {
                Ok(CoreFrame::Request(request)) => {
                    device.send(&response(request.id, 10_000)).unwrap();
                }
                other => panic!("{other:?}"),
            }
        }
    };
    let read = async {
        for id in 1..=COUNT {
            match core.next().await {
                Ok(RouterdFrame::Response(response)) => assert_eq!(response.id.get(), id),
                other => panic!("{other:?}"),
            }
        }
    };
    tokio::select! {
        () = serve => {}
        () = read => {}
    }
}

pub async fn a_peer_that_does_not_read_is_dropped(kind: Kind) {
    let (mut device, mut core) = active(kind).await;
    let id = RequestId::new(1).unwrap();
    device.send(&response(id, 8_000_000)).unwrap();
    pause();
    let start = Instant::now();
    match device.next().await {
        Err(LinkEnd::Closed(CloseReason::Local(close))) => {
            assert_eq!(close.code, CloseCode::SlowConsumer);
        }
        other => panic!("{other:?}"),
    }
    let waited = start.elapsed();
    assert!(waited >= WRITE_TIMEOUT, "{waited:?}");
    assert!(waited < WRITE_TIMEOUT + Duration::from_secs(1));
    resume();
    drop(device);
    // Core has a part of the frame.
    assert!(matches!(core.next().await, Err(LinkEnd::Failed(_))));
}

/// Reading a little from time to time does not buy more time.
pub async fn a_peer_that_reads_very_slowly_is_dropped(kind: Kind) {
    let (accepted, mut core) = kind.wire().await.connect().await;
    let mut connection = accepted.connection;
    pause();
    // More than the buffers of TCP can grow to.
    connection.start_frame(vec![b'x'; 64_000_000]);
    let start = Instant::now();
    let write = async {
        let progress = connection.exchange(false, None).await.unwrap();
        assert_eq!(progress, Progress::Stalled);
    };
    let drip = async {
        loop {
            sleep(Duration::from_secs(1)).await;
            let _ = core.exchange(true, Some(Instant::now())).await.unwrap();
        }
    };
    tokio::select! {
        () = write => {}
        () = drip => {}
    }
    assert!(start.elapsed() < WRITE_TIMEOUT + Duration::from_secs(1));
}

pub async fn an_idle_session_lives_on_ping_and_a_dead_one_ends(kind: Kind) {
    let (mut device, mut core) = active(kind).await;
    // The calls are dropped again and again, which must not lose anything. It also keeps
    // the jumps of the clock short.
    pause();
    let start = Instant::now();
    while start.elapsed() < 4 * DEAD_INTERVAL {
        tokio::select! {
            end = device.next() => panic!("{end:?}"),
            end = core.next() => panic!("{end:?}"),
            () = sleep(Duration::from_millis(700)) => {}
        }
    }
    // Core hangs.
    let start = Instant::now();
    match device.next().await {
        Err(LinkEnd::Failed(error)) => assert_eq!(error.code, ErrorCode::Timeout),
        other => panic!("{other:?}"),
    }
    assert!(start.elapsed() > DEAD_INTERVAL - PING_INTERVAL - Duration::from_secs(1));
    match core.next().await {
        Err(LinkEnd::Closed(CloseReason::Peer(close))) => {
            assert_eq!(close.code, CloseCode::Timeout);
        }
        // Core notices its own silence first.
        Err(LinkEnd::Failed(error)) => assert_eq!(error.code, ErrorCode::Timeout),
        other => panic!("{other:?}"),
    }
}

pub async fn a_close_reaches_the_peer_after_what_was_queued(kind: Kind) {
    let (mut device, mut core) = active(kind).await;
    // Core writes into a connection that is closed, and still learns why.
    for id in 1..=5000 {
        core.send(&request(id)).unwrap();
    }
    device
        .send(&response(RequestId::new(1).unwrap(), 1_000_000))
        .unwrap();
    device
        .close(Close {
            code: CloseCode::PostApply,
            message: None,
            protocols: Vec::new(),
        })
        .unwrap();
    let close = async move {
        let end = device.next().await;
        assert!(matches!(end, Err(LinkEnd::Closed(CloseReason::Local(_)))));
        drop(device);
    };
    let read = async {
        assert!(matches!(core.next().await, Ok(RouterdFrame::Response(_))));
        match core.next().await {
            Err(LinkEnd::Closed(CloseReason::Peer(close))) => {
                assert_eq!(close.code, CloseCode::PostApply);
            }
            other => panic!("{other:?}"),
        }
    };
    tokio::join!(close, read);
}

/// What a raw Core sends after it connected, whether it then stops sending, and how the
/// session ends.
pub async fn a_core_that_breaks_the_contract_learns_why(kind: Kind) {
    let too_long = (FrameLimit::MIN.get() + 1).to_be_bytes().to_vec();
    let not_json = encode_frame(b"hello", FrameLimit::MIN).unwrap();
    let too_early = encode_frame(br#"{"kind":"ping","nonce":1}"#, FrameLimit::MIN).unwrap();
    let bad = ErrorCode::BadFrame;
    for (sent, ends, expected) in [
        (too_long, false, Some((bad.clone(), CloseCode::BadFrame))),
        (not_json, false, Some((bad.clone(), CloseCode::BadFrame))),
        (too_early, false, Some((bad.clone(), CloseCode::BadFrame))),
        (vec![0, 0], true, Some((bad, CloseCode::BadFrame))),
        (Vec::new(), true, None),
        (
            Vec::new(),
            false,
            Some((ErrorCode::Timeout, CloseCode::Timeout)),
        ),
    ] {
        let (accepted, mut core) = kind.wire().await.connect().await;
        let mut link = routerd_link(accepted);
        let is_silent = sent.is_empty() && !ends;
        core.start_frame(sent);
        if ends {
            core.shut_down();
        }
        let limit = HANDSHAKE_STEP_TIMEOUT + CLOSE_TIMEOUT + Duration::from_secs(1);
        if is_silent {
            pause();
        }
        let device = async move { timeout(limit, link.next()).await.unwrap().unwrap_err() };
        let raw = async move { read_frames(&mut core).await };
        let (end, frames) = tokio::join!(device, raw);
        if is_silent {
            resume();
        }
        assert!(matches!(frames[0], RouterdFrame::Hello(_)));
        match (expected, end) {
            (Some((error, code)), LinkEnd::Failed(found)) => {
                assert_eq!(found.code, error);
                match &frames[1..] {
                    [RouterdFrame::Close(close)] => assert_eq!(close.code, code),
                    other => panic!("{other:?}"),
                }
            }
            (None, LinkEnd::Closed(CloseReason::Disconnected)) => assert_eq!(frames.len(), 1),
            (expected, end) => panic!("{expected:?} {end:?}"),
        }
    }
}

pub async fn an_unauthorized_core_is_refused_before_the_handshake(kind: Kind) {
    for (wire, reason) in kind.refusing().await {
        let raw = async {
            let mut core = wire.core_side().await;
            // What a refused peer sends is never looked at.
            core.start_frame(b"\0\0\0\x02{}".to_vec());
            read_frames(&mut core).await
        };
        let (admission, frames) = tokio::join!(wire.routerd_side(), raw);
        let Admission::Refused(audit) = admission else {
            panic!("{admission:?}");
        };
        assert_eq!(audit.peer, wire.core());
        assert_eq!(audit.decision, Decision::Refused { reason });
        // No `hello`.
        match &frames[..] {
            [RouterdFrame::Close(close)] => assert_refusal(close),
            other => panic!("{other:?}"),
        }
    }
}

/// How both ends see a session that fails in the handshake.
async fn failed_handshake(kind: Kind, config: CoreConfig) -> (LinkEnd, LinkEnd) {
    let (accepted, connection) = kind.wire().await.connect().await;
    let mut device = routerd_link(accepted);
    let mut core = CoreLink::new(connection, config).unwrap();
    let device = async move { device.next().await.unwrap_err() };
    let core = async move {
        loop {
            if let Err(end) = core.next().await {
                return end;
            }
        }
    };
    tokio::join!(device, core)
}

pub async fn peers_without_a_common_version_say_so(kind: Kind) {
    let protocols = vec![ProtocolRange {
        major: 2,
        min_minor: 0,
        max_minor: 3,
    }];
    let config = CoreConfig {
        protocols: protocols.clone(),
        ..core_config()
    };
    match failed_handshake(kind, config).await {
        (LinkEnd::Closed(CloseReason::Peer(close)), LinkEnd::Failed(error)) => {
            assert_eq!(close.code, CloseCode::ProtocolUnsupported);
            assert_eq!(close.protocols, protocols);
            assert_eq!(error.code, ErrorCode::ProtocolUnsupported);
        }
        other => panic!("{other:?}"),
    }
}

/// The transport has authenticated Core 1.
pub async fn a_core_with_another_id_in_the_handshake_is_refused(kind: Kind) {
    let config = CoreConfig {
        core_id: uuid(2),
        ..core_config()
    };
    match failed_handshake(kind, config).await {
        (LinkEnd::Failed(error), LinkEnd::Closed(CloseReason::Peer(close))) => {
            assert_eq!(error.code, ErrorCode::IdentityMismatch);
            assert_eq!(close.code, CloseCode::IdentityMismatch);
        }
        other => panic!("{other:?}"),
    }
}

pub async fn core_can_do_what_the_policy_grants_and_nothing_else(kind: Kind) {
    for grants in [
        [Grant::Observe, Grant::Plan],
        [Grant::Observe, Grant::Action],
        [Grant::Observe, Grant::Identity],
        [Grant::Action, Grant::Identity],
    ] {
        let wire = kind.with_grants(BTreeSet::from(grants)).await;
        let mut world = World::new(Target::Linux);
        let before = world.engine().revision();
        let plan = ConfigPlan {
            expected: before.clone(),
            desired: source(&document(&variant(1))),
        };
        let stage = stage_request(100, before.clone(), &variant(1));
        let action = ActionParams {
            action_id: uuid(101),
            actor: stage.actor.clone(),
            action: Action::DdnsUpdate {},
        };
        let core_pin = CorePinParams {
            next_pin: SpkiPin::new(format!("sha256/{}=", "A".repeat(43))).unwrap(),
        };
        // With the grant, the engine gets the last two and does not have them yet.
        let unsupported = Some(ErrorCode::OperationUnsupported);
        let cases = [
            (Grant::Observe, Operation::StatusGet(NoParams {}), None),
            (Grant::Plan, Operation::ConfigPlan(plan), None),
            (Grant::Change, Operation::TxStage(stage), None),
            (
                Grant::Decide,
                Operation::TxRevert(revert_request(100, 2)),
                None,
            ),
            (
                Grant::Action,
                Operation::ActionRun(action),
                unsupported.clone(),
            ),
            (
                Grant::Identity,
                Operation::IdentityCorePin(core_pin),
                unsupported,
            ),
        ];
        let mut operations = Vec::new();
        let mut expected = Vec::new();
        for (grant, operation, granted) in cases {
            operations.push(operation);
            expected.push(if grants.contains(&grant) {
                granted
            } else {
                Some(ErrorCode::GrantMissing)
            });
        }
        let (told, responses) = ask(&wire, &mut world, operations).await;
        assert_eq!(told, grants);
        let codes: Vec<_> = responses
            .into_iter()
            .map(|response| response.error.map(|error| error.code))
            .collect();
        assert_eq!(codes, expected, "{grants:?}");
        assert_eq!(world.engine().revision(), before);
    }
}

/// A Core that was restored from a backup does not know the newest generation.
pub async fn a_request_for_a_stale_generation_changes_nothing(kind: Kind) {
    let mut world = World::new(Target::Linux);
    let old = world.engine().revision();
    world.stage(100, &variant(1));
    let now = world.now();
    let revert = revert_request(100, 2);
    world.engine().abandon(&core(1), &revert, now).unwrap();
    let current = world.engine().revision();
    assert_ne!(current, old);

    let stale = Operation::TxStage(stage_request(101, old, &variant(2)));
    let (_, responses) = ask(&kind.wire().await, &mut world, vec![stale]).await;
    let error = responses[0].error.as_ref().unwrap();
    assert_eq!(error.code, ErrorCode::StaleGeneration);
    assert_eq!(error.revision.as_deref(), Some(&current));
    assert_eq!(world.engine().revision(), current);
}
