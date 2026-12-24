//! Sessions over real sockets.
//!
//! A test that needs a timeout calls `pause` first. The clock then jumps to the next timer
//! whenever this thread would wait, also if a socket is ready. So it is paused only where
//! no answer has to arrive before the next timer.

use std::time::Duration;

use routerd_engine::Profile;
use routerd_protocol::common::{FrameLimit, RequestId, Text};
use routerd_protocol::frame::{NoParams, Response};
use routerd_protocol::framing::{encode_frame, FrameDecoder};
use routerd_protocol::handshake::{
    ClockState, Close, CloseCode, Hello, ProtocolVersion, SUPPORTED_PROTOCOLS,
};
use routerd_protocol::session::{
    CloseReason, CoreConfig, DEAD_INTERVAL, HANDSHAKE_STEP_TIMEOUT, PING_INTERVAL,
};
use routerd_protocol::{CoreFrame, ErrorCode, Operation, Request, RouterdFrame};
use routerd_transport::connection::WRITE_TIMEOUT;
use routerd_transport::{connect, CoreLink, LinkEnd, Progress, RouterdLink, RouterdListener};
use serde_json::{json, Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::time::{pause, resume, sleep, timeout, Instant};

use crate::base::{linux, linux_json, running, START};
use crate::setup::*;
use crate::support::uuid;

fn hello() -> Hello {
    Hello {
        device_id: uuid(0xd),
        boot_id: uuid(0xb),
        protocols: SUPPORTED_PROTOCOLS.to_vec(),
        max_frame_bytes: FrameLimit::MIN,
        clock_state: ClockState::Synced,
        software: Text::new("routerd test").unwrap(),
        revision: linux().revision(),
    }
}

async fn accept(listener: &RouterdListener) -> RouterdLink {
    let peer = accepted(listener.accept().await.unwrap());
    RouterdLink::new(peer, hello(), ProtocolVersion { major: 1, minor: 0 }).unwrap()
}

/// Both ends, after the handshake.
async fn active(place: &Place) -> (RouterdLink, CoreLink) {
    let listener = place.listen(own_policy()).await;
    let connection = connect(place.path(), own().uid).await.unwrap();
    let config = CoreConfig {
        core_id: uuid(1),
        core_instance_id: uuid(0xc),
        protocols: SUPPORTED_PROTOCOLS.to_vec(),
        max_frame_bytes: FrameLimit::MAX,
        expected_device: Some(uuid(0xd)),
    };
    let mut core = CoreLink::new(connection, config).unwrap();
    let mut device = accept(&listener).await;
    let shake = async {
        let frame = device.next().await.unwrap();
        assert!(matches!(frame, CoreFrame::HelloAck(_)), "{frame:?}");
        let mut engine = running(Profile::Linux, &linux_json());
        let capabilities = engine.capabilities().unwrap();
        let status = engine.status(START).unwrap();
        device.send_ready(uuid(0x5), capabilities, status).unwrap();
        device.next().await
    };
    let core_side = async {
        assert!(matches!(core.next().await, Ok(RouterdFrame::Hello(_))));
        let Ok(RouterdFrame::Ready(ready)) = core.next().await else {
            panic!("no ready");
        };
        assert_eq!(ready.grants, ALL_GRANTS);
    };
    tokio::select! {
        end = shake => panic!("{end:?}"),
        () = core_side => {}
    }
    assert_eq!(device.negotiated(), core.negotiated());
    assert!(device.negotiated().is_some());
    (device, core)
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

/// Everything a raw client gets until the end.
async fn read_frames(client: &mut UnixStream) -> Vec<RouterdFrame> {
    let mut decoder = FrameDecoder::new(FrameLimit::MAX);
    let mut frames = Vec::new();
    let mut buffer = [0; 4096];
    while let Ok(count @ 1..) = client.read(&mut buffer).await {
        let mut input = &buffer[..count];
        while let Some(payload) = decoder.decode(&mut input).unwrap() {
            frames.push(RouterdFrame::decode(&payload, FrameLimit::MAX).unwrap());
        }
    }
    decoder.finish().unwrap();
    frames
}

/// Core writes far more than the buffers hold while the device answers far more.
#[tokio::test]
async fn many_requests_and_long_answers_do_not_block_each_other() {
    const COUNT: u64 = 5000;
    if !is_ordinary_user("session::many_requests_and_long_answers_do_not_block_each_other") {
        return;
    }
    let (mut device, mut core) = active(&Place::new()).await;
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

#[tokio::test]
async fn a_peer_that_does_not_read_is_dropped() {
    if !is_ordinary_user("session::a_peer_that_does_not_read_is_dropped") {
        return;
    }
    let (mut device, mut core) = active(&Place::new()).await;
    let id = RequestId::new(1).unwrap();
    device.send(&response(id, 4_000_000)).unwrap();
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
#[tokio::test]
async fn a_peer_that_reads_very_slowly_is_dropped() {
    if !is_ordinary_user("session::a_peer_that_reads_very_slowly_is_dropped") {
        return;
    }
    let place = Place::new();
    let listener = place.listen(own_policy()).await;
    let mut client = UnixStream::connect(place.path()).await.unwrap();
    let mut connection = accepted(listener.accept().await.unwrap()).connection;
    pause();
    connection.start_frame(vec![b'x'; 8_000_000]);
    let start = Instant::now();
    let write = async {
        let progress = connection.exchange(false, None).await.unwrap();
        assert_eq!(progress, Progress::Stalled);
    };
    let drip = async {
        loop {
            sleep(Duration::from_secs(1)).await;
            let _ = client.read(&mut [0; 65_536]).await.unwrap();
        }
    };
    tokio::select! {
        () = write => {}
        () = drip => {}
    }
    assert!(start.elapsed() < WRITE_TIMEOUT + Duration::from_secs(1));
}

#[tokio::test]
async fn an_idle_session_lives_on_ping_and_a_dead_one_ends() {
    if !is_ordinary_user("session::an_idle_session_lives_on_ping_and_a_dead_one_ends") {
        return;
    }
    let (mut device, mut core) = active(&Place::new()).await;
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

#[tokio::test]
async fn a_close_reaches_the_peer_after_what_was_queued() {
    if !is_ordinary_user("session::a_close_reaches_the_peer_after_what_was_queued") {
        return;
    }
    let (mut device, mut core) = active(&Place::new()).await;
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

/// What the raw client sends after it connected, whether it then stops sending, and how
/// the session ends.
#[tokio::test]
async fn a_peer_that_breaks_the_contract_learns_why() {
    if !is_ordinary_user("session::a_peer_that_breaks_the_contract_learns_why") {
        return;
    }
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
        let place = Place::new();
        let listener = place.listen(own_policy()).await;
        let mut client = UnixStream::connect(place.path()).await.unwrap();
        client.write_all(&sent).await.unwrap();
        if ends {
            client.shutdown().await.unwrap();
        }
        let mut link = accept(&listener).await;
        let limit = HANDSHAKE_STEP_TIMEOUT + Duration::from_secs(1);
        let is_silent = sent.is_empty() && !ends;
        if is_silent {
            pause();
        }
        let end = timeout(limit, link.next()).await.unwrap().unwrap_err();
        if is_silent {
            resume();
        }
        drop(link);
        let frames = read_frames(&mut client).await;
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
