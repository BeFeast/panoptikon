//! Deterministic corruption of recorded conversations. No case may panic, depend on
//! chunk boundaries, or leave a session in a state the contract does not have.

use routerd_protocol::session::Phase;
use routerd_protocol::{CoreFrame, CoreSession, ProtocolError, RouterdFrame, RouterdSession};

use crate::support::*;

const CASES: u64 = 3000;

/// What can be observed after a session received a stream.
#[derive(Debug, PartialEq)]
struct Outcome<F> {
    frames: Vec<F>,
    error: Option<ProtocolError>,
    phase: Phase,
    output: Vec<u8>,
}

fn run<S: Side>(mut session: S, chunks: &[&[u8]], after: impl Fn(&mut S)) -> Outcome<S::Received> {
    let mut frames = Vec::new();
    let mut error = None;
    for chunk in chunks {
        let mut input = *chunk;
        loop {
            match session.feed(&mut input, T0) {
                Ok(Some(frame)) => frames.push(frame),
                Ok(None) => break,
                Err(e) => {
                    error = Some(e);
                    break;
                }
            }
            after(&mut session);
        }
        assert!(input.is_empty());
    }
    Outcome {
        frames,
        error,
        phase: session.state().clone(),
        output: output(&mut session),
    }
}

fn run_core(chunks: &[&[u8]]) -> Outcome<RouterdFrame> {
    run(CoreSession::new(core_config(), T0).unwrap(), chunks, |_| {})
}

/// routerd sends `ready` as soon as it can, as a daemon would.
fn run_routerd(chunks: &[&[u8]]) -> Outcome<CoreFrame> {
    let mut session = RouterdSession::new(routerd_config(), T0).unwrap();
    output(&mut session);
    run(session, chunks, |session| {
        if matches!(session.phase(), Phase::AwaitingReady(_)) {
            send_ready(session, T0).unwrap();
        }
    })
}

/// A whole conversation in one direction: handshake first, `close` last.
fn conversation(dir: &str, handshake: &[&str]) -> Vec<Vec<u8>> {
    let skipped = ["hello", "ready", "welcome", "pong", "close"];
    let mut frames: Vec<_> = handshake.iter().map(|n| wire(fixture(dir, n))).collect();
    frames.extend(
        fixtures(dir)
            .into_iter()
            .filter(|(name, _)| !skipped.iter().any(|s| name.starts_with(s)))
            .map(|(_, value)| wire(value)),
    );
    frames.push(wire(r#"{"kind":"close","code":"shutdown"}"#));
    frames
}

fn corrupt(rng: &mut Rng, frames: &[Vec<u8>]) -> Vec<u8> {
    let mut frames = frames.to_vec();
    match rng.below(8) {
        // Whole frames: lost, repeated or swapped.
        0 => {
            let at = rng.below(frames.len());
            frames.remove(at);
        }
        1 => {
            let at = rng.below(frames.len());
            frames.insert(at, frames[at].clone());
        }
        2 => {
            let (a, b) = (rng.below(frames.len()), rng.below(frames.len()));
            frames.swap(a, b);
        }
        kind => {
            // Mostly the first frames, because everything later depends on them.
            let index = if rng.below(2) == 0 {
                rng.below(3)
            } else {
                rng.below(frames.len())
            };
            for _ in 0..=rng.below(3) {
                let frame = &mut frames[index];
                if frame.is_empty() {
                    break;
                }
                let at = match rng.below(4) {
                    0 => rng.below(frame.len().min(4)),
                    _ => rng.below(frame.len()),
                };
                match kind {
                    3 => frame[at] ^= 1 << rng.below(8),
                    4 => frame[at] = rng.next() as u8,
                    5 => frame.insert(at, rng.next() as u8),
                    6 => drop(frame.remove(at)),
                    _ => frame.truncate(at),
                }
            }
        }
    }
    frames.concat()
}

fn check<F: std::fmt::Debug + PartialEq>(
    frames: &[Vec<u8>],
    run: impl Fn(&[&[u8]]) -> Outcome<F>,
    is_handshake: impl Fn(&F) -> bool,
) {
    let handshake_frames =
        |outcome: &Outcome<F>| outcome.frames.iter().filter(|f| is_handshake(f)).count();
    let clean = run(&[&frames.concat()]);
    assert_eq!(clean.error, None);
    assert!(matches!(clean.phase, Phase::Closed(_)));
    // Only `ping` is not returned.
    assert_eq!(clean.frames.len(), frames.len() - 1);
    let expected_handshake = handshake_frames(&clean);

    let (mut failed, mut survived) = (0, 0);
    for seed in 0..CASES {
        let mut rng = Rng(seed);
        let stream = corrupt(&mut rng, frames);
        let whole = run(&[&stream]);
        let max = 1 + rng.below(300);
        let split = run(&rng.chunks(&stream, max));
        assert_eq!(whole, split, "seed {seed}: chunks change the result");

        // An error and the phase `Failed` come together, and the last output frame
        // tells the peer.
        match &whole.phase {
            Phase::Failed(error) => {
                assert_eq!(whole.error.as_ref(), Some(error), "seed {seed}");
                let text = String::from_utf8_lossy(&whole.output);
                assert_eq!(text.matches(r#""kind":"close""#).count(), 1, "seed {seed}");
                failed += 1;
            }
            _ => {
                assert_eq!(whole.error, None, "seed {seed}");
                survived += 1;
            }
        }
        // Nothing passes in front of a complete handshake, and none of it twice.
        assert!(
            handshake_frames(&whole) <= expected_handshake,
            "seed {seed}"
        );
        let first_other = whole.frames.iter().position(|f| !is_handshake(f));
        if let (Some(at), Phase::Active(_) | Phase::Failed(_)) = (first_other, &whole.phase) {
            assert_eq!(at, expected_handshake, "seed {seed}");
        }
    }
    // Both kinds of result must occur often, or the corpus tests nothing.
    assert!(
        failed > CASES / 4 && survived > CASES / 50,
        "{failed} {survived}"
    );
}

#[test]
fn corrupted_streams_to_core() {
    check(
        &conversation("valid/routerd", &["hello", "ready-linux"]),
        run_core,
        |frame| matches!(frame, RouterdFrame::Hello(_) | RouterdFrame::Ready(_)),
    );
}

#[test]
fn corrupted_streams_to_routerd() {
    check(
        &conversation("valid/core", &["welcome"]),
        run_routerd,
        |frame| matches!(frame, CoreFrame::HelloAck(_)),
    );
}

#[test]
fn random_bytes_never_open_a_session() {
    for seed in 0..CASES {
        let mut rng = Rng(seed);
        let mut stream: Vec<u8> = (0..rng.below(200)).map(|_| rng.next() as u8).collect();
        // Half of the cases get a correct length, so that the JSON parser sees them.
        if seed % 2 == 0 && !stream.is_empty() {
            stream.splice(0..0, (stream.len() as u32).to_be_bytes());
        }
        let core = run_core(&[&stream]);
        let routerd = run_routerd(&[&stream]);
        assert!(
            core.frames.is_empty() && routerd.frames.is_empty(),
            "seed {seed}"
        );
        if stream.len() >= 4 && seed % 2 == 0 {
            assert!(matches!(core.phase, Phase::Failed(_)), "seed {seed}");
            assert!(matches!(routerd.phase, Phase::Failed(_)), "seed {seed}");
        }
    }
}
