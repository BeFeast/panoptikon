//! A host that answers late or not at all. The loop runs in this process, because the
//! binary can only read the real host.

use std::future::Future;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use routerd::reader::{HostReader, BUDGET};
use routerd::server::{run_linux, Links};
use routerd_engine::SimulatorSigner;
use routerd_linux::Reading;
use routerd_protocol::capabilities::{Access, CapabilityReport};
use routerd_protocol::handshake::CloseCode;
use routerd_protocol::session::CloseReason;
use routerd_transport::{connect, CoreLink, LinkEnd, SocketConfig, SocketMode};
use serde_json::json;
use tokio::sync::oneshot;
use tokio::time::{timeout, Instant};

use crate::base::uuid;
use crate::core::RawCore;
use crate::daemon::{is_ordinary_user, Place};
use crate::setup::{core_config, own, own_policy};

/// Far less than a reading takes here.
const PROMPT: Duration = Duration::from_secs(1);

/// The real host, until `hangs` is set. Then a reading never ends.
fn reader(hangs: &Arc<AtomicBool>) -> HostReader {
    let hangs = Arc::clone(hangs);
    Arc::new(move |budget| {
        while hangs.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(5));
        }
        Reading::host(budget)
    })
}

/// Run the loop next to Core, and stop it when Core sends the signal or is done.
async fn run(
    place: &Place,
    read: HostReader,
    core: impl Future<Output = ()>,
    stop: oneshot::Receiver<()>,
) {
    let config = SocketConfig {
        path: place.socket(),
        mode: SocketMode::Group,
    };
    let links = Links::open(Some((config, own_policy())), None, None)
        .await
        .unwrap();
    let stop = pin!(async {
        let _ = stop.await;
    });
    let (result, ()) = tokio::join!(
        run_linux(uuid(0xd), Box::new(SimulatorSigner), read, links, stop),
        core
    );
    result.unwrap();
}

async fn close_code(mut link: CoreLink) -> CloseCode {
    loop {
        match link.next().await {
            Ok(_) => {}
            Err(LinkEnd::Closed(CloseReason::Peer(close))) => return close.code,
            Err(other) => panic!("{other}"),
        }
    }
}

#[tokio::test]
async fn a_signal_and_a_new_session_do_not_wait_for_the_host() {
    if !is_ordinary_user("probe::a_signal_and_a_new_session_do_not_wait_for_the_host") {
        return;
    }
    let place = Place::new();
    let hangs = Arc::new(AtomicBool::new(false));
    let (signal, stop) = oneshot::channel();
    let core = async {
        // The device works, and then the host hangs in the middle of a request.
        let mut first = RawCore::connect(&place.socket()).await;
        hangs.store(true, Ordering::SeqCst);
        assert!(timeout(PROMPT / 4, first.ask("status.get", json!({})))
            .await
            .is_err());

        let second = connect(&place.socket(), own().uid).await.unwrap();
        let mut second = CoreLink::new(second, core_config()).unwrap();
        let code = timeout(PROMPT, close_code(first.link)).await.unwrap();
        assert_eq!(code, CloseCode::Superseded);
        // It gets `hello`, and no `ready` yet.
        timeout(PROMPT, second.next()).await.unwrap().unwrap();
        assert!(timeout(PROMPT / 4, second.next()).await.is_err());

        let signalled = Instant::now();
        signal.send(()).unwrap();
        let code = timeout(PROMPT, close_code(second)).await.unwrap();
        assert_eq!(code, CloseCode::Shutdown);
        signalled
    };
    let mut signalled = None;
    let core = async { signalled = Some(core.await) };
    run(&place, reader(&hangs), core, stop).await;
    assert!(signalled.unwrap().elapsed() < PROMPT);
    assert!(!place.socket().exists());
    hangs.store(false, Ordering::SeqCst);
}

#[tokio::test]
async fn a_signal_ends_a_start_that_waits_for_the_host() {
    if !is_ordinary_user("probe::a_signal_ends_a_start_that_waits_for_the_host") {
        return;
    }
    let place = Place::new();
    let hangs = Arc::new(AtomicBool::new(true));
    let (signal, stop) = oneshot::channel();
    let start = Instant::now();
    let core = async { signal.send(()).unwrap() };
    run(&place, reader(&hangs), core, stop).await;
    assert!(start.elapsed() < PROMPT);
    hangs.store(false, Ordering::SeqCst);
}

#[tokio::test]
async fn a_session_gets_ready_although_the_host_does_not_answer() {
    if !is_ordinary_user("probe::a_session_gets_ready_although_the_host_does_not_answer") {
        return;
    }
    let place = Place::new();
    let hangs = Arc::new(AtomicBool::new(false));
    let (signal, stop) = oneshot::channel();
    let core = async {
        drop(RawCore::connect(&place.socket()).await);
        hangs.store(true, Ordering::SeqCst);
        // The handshake has a deadline of its own, on both sides.
        let start = Instant::now();
        let mut core = RawCore::connect(&place.socket()).await;
        assert!(start.elapsed() > BUDGET);

        hangs.store(false, Ordering::SeqCst);
        let report: CapabilityReport = core
            .ask("capabilities.get", json!({}))
            .await
            .into_result()
            .unwrap();
        assert!(report.resources.iter().all(|r| r.access != Access::Write));
        signal.send(()).unwrap();
        assert_eq!(close_code(core.link).await, CloseCode::Shutdown);
    };
    run(&place, reader(&hangs), core, stop).await;
}
