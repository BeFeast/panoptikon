//! Fixtures, a small deterministic random generator and a pair of sessions.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use routerd_protocol::common::{FrameLimit, Uuid};
use routerd_protocol::framing::encode_frame;
use routerd_protocol::handshake::{
    AuthContext, Close, CloseCode, Grant, Hello, Principal, ProtocolRange, ProtocolVersion, Ready,
    Transport,
};
use routerd_protocol::session::{CoreConfig, Phase, RouterdConfig};
use routerd_protocol::{CoreFrame, CoreSession, ProtocolError, RouterdFrame, RouterdSession};
use serde_json::Value;

pub const LIMIT: FrameLimit = FrameLimit::MAX;
pub const T0: Duration = Duration::from_secs(1000);
const CORE_ID: &str = "00000000-0000-4000-8000-000000000020";

pub fn secs(seconds: u64) -> Duration {
    T0 + Duration::from_secs(seconds)
}

/// SplitMix64. The seed is part of every failure message, so a case can be repeated.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number below `bound`, which must not be 0.
    pub fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    /// Cut `bytes` into random pieces, some of them empty.
    pub fn chunks<'a>(&mut self, mut bytes: &'a [u8], max: usize) -> Vec<&'a [u8]> {
        let mut chunks = Vec::new();
        while !bytes.is_empty() {
            let (chunk, rest) = bytes.split_at(self.below(max + 1).min(bytes.len()));
            chunks.push(chunk);
            bytes = rest;
        }
        chunks
    }
}

/// Every fixture of a directory, sorted by name.
pub fn fixtures(dir: &str) -> Vec<(String, Value)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(dir);
    let mut found: Vec<_> = std::fs::read_dir(path)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_stem().unwrap().to_string_lossy().into_owned();
            let value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            (name, value)
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(found.len() > 10, "{dir}");
    found
}

pub fn fixture(dir: &str, name: &str) -> Value {
    let found = fixtures(dir).into_iter().find(|(n, _)| n == name);
    found.unwrap_or_else(|| panic!("{dir}/{name}")).1
}

pub fn core_frame(name: &str) -> CoreFrame {
    CoreFrame::decode(fixture("valid/core", name).to_string().as_bytes(), LIMIT).unwrap()
}

pub fn routerd_frame(name: &str) -> RouterdFrame {
    RouterdFrame::decode(fixture("valid/routerd", name).to_string().as_bytes(), LIMIT).unwrap()
}

/// A JSON text as it goes over the wire.
pub fn wire(json: impl ToString) -> Vec<u8> {
    encode_frame(json.to_string().as_bytes(), LIMIT).unwrap()
}

pub fn hello() -> Hello {
    match routerd_frame("hello") {
        RouterdFrame::Hello(hello) => hello,
        other => panic!("{other:?}"),
    }
}

pub fn ready() -> Ready {
    match routerd_frame("ready-linux") {
        RouterdFrame::Ready(ready) => *ready,
        other => panic!("{other:?}"),
    }
}

pub fn range(major: u32, min_minor: u32, max_minor: u32) -> ProtocolRange {
    ProtocolRange {
        major,
        min_minor,
        max_minor,
    }
}

pub fn version(major: u32, minor: u32) -> ProtocolVersion {
    ProtocolVersion { major, minor }
}

pub fn core_config() -> CoreConfig {
    CoreConfig {
        core_id: Uuid::new(CORE_ID).unwrap(),
        core_instance_id: Uuid::new("00000000-0000-4000-8000-000000000021").unwrap(),
        protocols: vec![range(1, 0, 0)],
        max_frame_bytes: LIMIT,
        expected_device: Some(hello().device_id),
    }
}

pub fn routerd_config() -> RouterdConfig {
    RouterdConfig {
        hello: hello(),
        minimum: version(1, 0),
        auth: AuthContext {
            principal: Principal::Core(Uuid::new(CORE_ID).unwrap()),
            grants: BTreeSet::from([Grant::Observe, Grant::Plan]),
            transport: Transport::UnixSocket,
        },
    }
}

pub fn send_ready(routerd: &mut RouterdSession, now: Duration) -> Result<(), ProtocolError> {
    let ready = ready();
    routerd.send_ready(ready.session_id, ready.capabilities, ready.status, now)
}

pub fn shutdown() -> Close {
    Close {
        code: CloseCode::Shutdown,
        message: None,
        protocols: Vec::new(),
    }
}

/// The methods both session types have, for tests that run on either side.
pub trait Side {
    type Received: std::fmt::Debug + PartialEq;
    fn feed(
        &mut self,
        input: &mut &[u8],
        now: Duration,
    ) -> Result<Option<Self::Received>, ProtocolError>;
    fn transmit(&mut self) -> Option<Vec<u8>>;
    fn state(&self) -> &Phase;
}

macro_rules! side {
    ($session:ty, $received:ty) => {
        impl Side for $session {
            type Received = $received;
            fn feed(
                &mut self,
                input: &mut &[u8],
                now: Duration,
            ) -> Result<Option<$received>, ProtocolError> {
                self.receive(input, now)
            }
            fn transmit(&mut self) -> Option<Vec<u8>> {
                self.poll_transmit()
            }
            fn state(&self) -> &Phase {
                self.phase()
            }
        }
    };
}

side!(CoreSession, RouterdFrame);
side!(RouterdSession, CoreFrame);

/// Everything the session wants to write.
pub fn output(session: &mut impl Side) -> Vec<u8> {
    std::iter::from_fn(|| session.transmit())
        .flatten()
        .collect()
}

/// Pass all of `bytes` to a session and collect the frames for the caller.
pub fn deliver<S: Side>(
    session: &mut S,
    mut bytes: &[u8],
    now: Duration,
) -> Result<Vec<S::Received>, ProtocolError> {
    let mut frames = Vec::new();
    while let Some(frame) = session.feed(&mut bytes, now)? {
        frames.push(frame);
    }
    assert!(bytes.is_empty(), "input was left over");
    Ok(frames)
}

/// Payload of the only frame in `bytes`.
pub fn only_frame(bytes: &[u8]) -> Value {
    let length = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
    assert_eq!(bytes.len(), 4 + length, "expected exactly one frame");
    serde_json::from_slice(&bytes[4..]).unwrap()
}

/// Two sessions right after a complete handshake at `T0`.
pub fn active_pair() -> (CoreSession, RouterdSession) {
    let mut core = CoreSession::new(core_config(), T0).unwrap();
    let mut routerd = RouterdSession::new(routerd_config(), T0).unwrap();
    deliver(&mut core, &output(&mut routerd), T0).unwrap();
    deliver(&mut routerd, &output(&mut core), T0).unwrap();
    send_ready(&mut routerd, T0).unwrap();
    deliver(&mut core, &output(&mut routerd), T0).unwrap();
    assert!(core.negotiated().is_some() && routerd.negotiated().is_some());
    (core, routerd)
}
