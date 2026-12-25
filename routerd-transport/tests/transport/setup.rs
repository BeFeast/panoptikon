//! Real sockets: files in a temporary directory, and TCP on the loopback interface with
//! certificates of a CA that lives as long as the test.

use std::collections::BTreeSet;
use std::fs::{self, Permissions};
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::{chown, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    SanType, SerialNumber,
};
use routerd_protocol::common::{FrameLimit, SpkiPin, Text};
use routerd_protocol::framing::FrameDecoder;
use routerd_protocol::handshake::{
    ClockState, Close, CloseCode, Grant, Hello, ProtocolVersion, SUPPORTED_PROTOCOLS,
};
use routerd_protocol::session::CoreConfig;
use routerd_protocol::RouterdFrame;
use routerd_transport::policy::{
    AuthorizedDevice, CertSerial, DeviceTrust, TlsName, TlsPeer, UnixPeer,
};
use routerd_transport::{
    connect, Accepted, Admission, AuthError, Connection, CoreListener, DevicePolicy,
    LocalSocketPolicy, PeerIdentity, Progress, RemoteCorePolicy, RouterdDialer, RouterdLink,
    RouterdListener, SocketConfig, SocketMode, TlsCredentials,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::net::UnixStream;

use crate::base::linux;
use crate::support::uuid;

pub const ALL_GRANTS: [Grant; 6] = [
    Grant::Observe,
    Grant::Plan,
    Grant::Change,
    Grant::Decide,
    Grant::Action,
    Grant::Identity,
];

/// This process as the kernel reports it.
pub fn own() -> UnixPeer {
    let (stream, _other) = UnixStream::pair().unwrap();
    let own = stream.peer_cred().unwrap();
    UnixPeer {
        uid: own.uid(),
        gid: own.gid(),
        pid: own.pid(),
    }
}

/// A single shared copy of the test binary readable by `USER`.
///
/// Copying the executable once before any child is spawned prevents parallel tests
/// from racing `fs::copy` against `fork`/`exec` and failing with `ETXTBSY`.
fn shared_test_exe(user: u32) -> &'static Path {
    static SHARED: OnceLock<(TempDir, PathBuf)> = OnceLock::new();
    let (_, program) = SHARED.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("tests");
        fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
        fs::set_permissions(dir.path(), Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&program, Permissions::from_mode(0o755)).unwrap();
        chown(dir.path(), Some(user), Some(user)).unwrap();
        (dir, program)
    });
    program.as_path()
}

/// Whether the test can go on here. The socket never lets root in, and CI runs as root. In
/// that case the test runs again as an ordinary user, and the caller returns.
pub fn is_ordinary_user(test: &str) -> bool {
    const USER: u32 = 47_113;
    if own().uid != 0 {
        return true;
    }
    // The build directory may be closed for others.
    let program = shared_test_exe(USER);
    let home = tempfile::tempdir().unwrap();
    chown(home.path(), Some(USER), Some(USER)).unwrap();
    let output = Command::new(program)
        .args(["--exact", test])
        .env("TMPDIR", home.path())
        .current_dir(home.path())
        .uid(USER)
        .gid(USER)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("1 passed"), "no test has this name: {text}");
    false
}

/// A policy that lets this process in.
pub fn own_policy() -> LocalSocketPolicy {
    LocalSocketPolicy {
        core_id: uuid(1),
        allowed_uid: own().uid,
        allowed_gid: own().gid,
        grants: BTreeSet::from(ALL_GRANTS),
    }
}

pub struct Place {
    pub config: SocketConfig,
    pub directory: TempDir,
}

impl Place {
    pub fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        Self {
            config: SocketConfig {
                path: directory.path().join("run/routerd.sock"),
                mode: SocketMode::Group,
            },
            directory,
        }
    }

    pub fn path(&self) -> &PathBuf {
        &self.config.path
    }

    pub async fn listen(&self, policy: LocalSocketPolicy) -> RouterdListener {
        RouterdListener::bind(&self.config, policy).await.unwrap()
    }
}

pub fn accepted<G: std::fmt::Debug>(admission: Admission<G>) -> Accepted<G> {
    match admission {
        Admission::Accepted(accepted) => accepted,
        Admission::Refused(audit) => panic!("{audit:?}"),
    }
}

/// CA of an installation.
pub struct Authority {
    certificate: Certificate,
    key: KeyPair,
}

/// What a certificate says. The key is a new one each time.
pub struct Leaf {
    pub uris: Vec<String>,
    pub usage: ExtendedKeyUsagePurpose,
    /// Years.
    pub valid: (i32, i32),
    pub address: Ipv4Addr,
    pub serial: u8,
}

pub fn core_uri(n: u64) -> String {
    format!("urn:panoptikon:core:{}", uuid(n))
}

pub fn routerd_uri(n: u64) -> String {
    format!("urn:panoptikon:routerd:{}", uuid(n))
}

impl Leaf {
    pub fn core() -> Self {
        Self {
            uris: vec![core_uri(1)],
            usage: ExtendedKeyUsagePurpose::ServerAuth,
            valid: (2000, 4000),
            address: Ipv4Addr::LOCALHOST,
            serial: 0xc0,
        }
    }

    pub fn routerd() -> Self {
        Self {
            uris: vec![routerd_uri(0xd)],
            usage: ExtendedKeyUsagePurpose::ClientAuth,
            serial: 0xd0,
            ..Self::core()
        }
    }
}

pub struct Issued {
    pub credentials: TlsCredentials,
    pub pin: SpkiPin,
    pub serial: CertSerial,
    pub not_after: u64,
}

impl Authority {
    /// Certificate and key in PKCS#8, for Core to issue with.
    pub fn issuer(&self) -> (CertificateDer<'static>, PrivatePkcs8KeyDer<'static>) {
        (
            self.certificate.der().clone(),
            self.key.serialize_der().into(),
        )
    }

    pub fn new() -> Self {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        Self {
            certificate: params.self_signed(&key).unwrap(),
            key,
        }
    }

    pub fn issue(&self, leaf: Leaf) -> Issued {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::default();
        params.subject_alt_names = leaf
            .uris
            .into_iter()
            .map(|uri| SanType::URI(uri.try_into().unwrap()))
            .chain([SanType::IpAddress(leaf.address.into())])
            .collect();
        params.extended_key_usages = vec![leaf.usage];
        params.not_before = rcgen::date_time_ymd(leaf.valid.0, 1, 1);
        params.not_after = rcgen::date_time_ymd(leaf.valid.1, 1, 1);
        let not_after = params.not_after.unix_timestamp().try_into().unwrap();
        params.serial_number = Some(SerialNumber::from(vec![0x0a, leaf.serial]));
        let certificate = params
            .signed_by(&key, &self.certificate, &self.key)
            .unwrap();
        let digest = STANDARD.encode(Sha256::digest(key.public_key_der()));
        Issued {
            credentials: TlsCredentials {
                chain: vec![certificate.der().clone()],
                key: PrivateKeyDer::Pkcs8(key.serialize_der().into()),
                ca: vec![self.certificate.der().clone()],
            },
            pin: SpkiPin::new(format!("sha256/{digest}")).unwrap(),
            serial: format!("0A:{:02X}", leaf.serial).parse().unwrap(),
            not_after,
        }
    }
}

/// Both ends of the remote transport and what each knows about the other.
pub struct Remote {
    pub listener: CoreListener,
    pub dialer: RouterdDialer,
    pub core_policy: RemoteCorePolicy,
    pub devices: DevicePolicy,
    pub core: TlsPeer,
}

impl Remote {
    pub async fn new() -> Self {
        let authority = Authority::new();
        let core = authority.issue(Leaf::core());
        Self::with(&core, &authority.issue(Leaf::routerd())).await
    }

    /// The policies let these two in.
    pub async fn with(core: &Issued, device: &Issued) -> Self {
        let any = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let listener = CoreListener::bind(any, &core.credentials).await.unwrap();
        let address = listener.local_addr().unwrap();
        let name = ServerName::from(address.ip());
        let trust = DeviceTrust {
            pins: BTreeSet::from([device.pin.clone()]),
            ..DeviceTrust::default()
        };
        Self {
            listener,
            dialer: RouterdDialer::new(address, name, &device.credentials).unwrap(),
            core_policy: RemoteCorePolicy {
                core_id: uuid(1),
                pins: BTreeSet::from([core.pin.clone()]),
                grants: BTreeSet::from(ALL_GRANTS),
            },
            devices: DevicePolicy {
                devices: [(uuid(0xd), trust)].into(),
            },
            core: TlsPeer {
                name: TlsName::Core(uuid(1)),
                pin: core.pin.clone(),
                serial: core.serial.clone(),
                not_after: core.not_after,
                is_expired: false,
            },
        }
    }

    pub async fn admit(&self) -> Admission<AuthorizedDevice> {
        let incoming = self.listener.accept().await.unwrap();
        let device = incoming.handshake().await.unwrap();
        device.admit(&self.devices).await
    }
}

/// One of the transports, with a policy.
pub enum Wire {
    Local {
        place: Place,
        listener: RouterdListener,
    },
    Remote(Box<Remote>),
}

#[derive(Debug, Clone, Copy)]
pub enum Kind {
    Local,
    Remote,
}

impl Kind {
    pub async fn wire(self) -> Wire {
        self.with_grants(BTreeSet::from(ALL_GRANTS)).await
    }

    pub async fn with_grants(self, grants: BTreeSet<Grant>) -> Wire {
        match self {
            Self::Local => {
                let policy = LocalSocketPolicy {
                    grants,
                    ..own_policy()
                };
                Self::local(policy).await
            }
            Self::Remote => {
                let mut remote = Remote::new().await;
                remote.core_policy.grants = grants;
                Wire::Remote(Box::new(remote))
            }
        }
    }

    async fn local(policy: LocalSocketPolicy) -> Wire {
        let place = Place::new();
        let listener = place.listen(policy).await;
        Wire::Local { place, listener }
    }

    /// Transports on which routerd refuses this Core, each for one reason.
    pub async fn refusing(self) -> Vec<(Wire, AuthError)> {
        match self {
            Self::Local => {
                let wrong_uid = LocalSocketPolicy {
                    allowed_uid: own().uid + 1,
                    ..own_policy()
                };
                let wrong_gid = LocalSocketPolicy {
                    allowed_gid: own().gid + 1,
                    ..own_policy()
                };
                vec![
                    (Self::local(wrong_uid).await, AuthError::WrongUid),
                    (Self::local(wrong_gid).await, AuthError::WrongGid),
                ]
            }
            Self::Remote => {
                let mut wrong_name = Remote::new().await;
                wrong_name.core_policy.core_id = uuid(2);
                let mut wrong_pin = Remote::new().await;
                wrong_pin.core_policy.pins =
                    BTreeSet::from([Authority::new().issue(Leaf::core()).pin]);
                vec![
                    (Wire::Remote(Box::new(wrong_name)), AuthError::WrongName),
                    (Wire::Remote(Box::new(wrong_pin)), AuthError::WrongPin),
                ]
            }
        }
    }
}

impl Wire {
    /// What routerd has to find out about this Core.
    pub fn core(&self) -> PeerIdentity {
        match self {
            Self::Local { .. } => PeerIdentity::UnixSocket(own()),
            Self::Remote(remote) => PeerIdentity::MutualTls(remote.core.clone()),
        }
    }

    /// routerd's side of the next connection. It needs [`core_side`](Self::core_side) at
    /// the same time.
    pub async fn routerd_side(&self) -> Admission {
        match self {
            Self::Local { listener, .. } => listener.accept().await.unwrap(),
            Self::Remote(remote) => remote
                .dialer
                .dial(ClockState::Synced, &remote.core_policy)
                .await
                .unwrap(),
        }
    }

    pub async fn core_side(&self) -> Connection {
        match self {
            Self::Local { place, .. } => connect(place.path(), own().uid).await.unwrap(),
            Self::Remote(remote) => accepted(remote.admit().await).connection,
        }
    }

    pub async fn connect(&self) -> (Accepted, Connection) {
        let (admission, core) = tokio::join!(self.routerd_side(), self.core_side());
        (accepted(admission), core)
    }
}

pub fn hello() -> Hello {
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

pub fn routerd_link(accepted: Accepted) -> RouterdLink {
    RouterdLink::new(accepted, hello(), ProtocolVersion { major: 1, minor: 0 }).unwrap()
}

pub fn core_config() -> CoreConfig {
    CoreConfig {
        core_id: uuid(1),
        core_instance_id: uuid(0xc),
        protocols: SUPPORTED_PROTOCOLS.to_vec(),
        max_frame_bytes: FrameLimit::MAX,
        expected_device: Some(uuid(0xd)),
    }
}

/// Everything that a raw Core gets until the end, while it finishes what it writes.
pub async fn read_frames(core: &mut Connection) -> Vec<RouterdFrame> {
    let mut decoder = FrameDecoder::new(FrameLimit::MAX);
    let mut frames = Vec::new();
    loop {
        match core.exchange(true, None).await.unwrap() {
            Progress::Received(bytes) => {
                let mut input = &bytes[..];
                while let Some(payload) = decoder.decode(&mut input).unwrap() {
                    frames.push(RouterdFrame::decode(&payload, FrameLimit::MAX).unwrap());
                }
            }
            Progress::Written => {}
            Progress::EndOfStream => break,
            other => panic!("{other:?}"),
        }
    }
    decoder.finish().unwrap();
    frames
}

/// The one `close` that a refused peer gets. It does not say what was wrong.
pub fn assert_refusal(close: &Close) {
    assert_eq!(close.code, CloseCode::PeerNotAuthorized);
    let message = close.message.as_ref().unwrap();
    assert_eq!(message.as_str(), "the peer is not authorized");
}
