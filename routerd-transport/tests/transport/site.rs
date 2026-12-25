//! A Core with a registry and both of its listeners, for the tests of enrollment and
//! renewal.

use std::collections::BTreeSet;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use routerd_engine::Profile;
use routerd_protocol::common::{Label, SpkiPin, Uuid};
use routerd_protocol::handshake::ClockState;
use routerd_protocol::session::CloseReason;
use routerd_protocol::{CoreFrame, RouterdFrame};
use routerd_transport::enroll::{
    enroll, DeviceFacts, EnrollAudit, EnrollError, EnrollStatus, EnrollmentTarget,
};
use routerd_transport::mtls::AuthenticatedDevice;
use routerd_transport::policy::Decision;
use routerd_transport::registry::Approval;
use routerd_transport::{
    Accepted, Admission, AuthError, CoreLink, CoreListener, DeviceCa, DeviceIdentity, DeviceKey,
    DeviceRegistry, EnrollmentListener, EnrollmentToken, LinkEnd, PeerIdentity, RegistryState,
    RegistryStore, RemoteCorePolicy, RouterdDialer, RouterdLink,
};
use rustls::pki_types::{ServerName, UnixTime};

use crate::base::{linux_json, running, START};
use crate::setup::*;
use crate::support::uuid;

pub const DAY: u64 = 24 * 60 * 60;

pub fn device_id() -> Uuid {
    uuid(0xd)
}

pub fn days_ago(days: u64) -> UnixTime {
    UnixTime::since_unix_epoch(Duration::from_secs(UnixTime::now().as_secs() - days * DAY))
}

pub fn later(time: UnixTime, by: Duration) -> UnixTime {
    UnixTime::since_unix_epoch(Duration::from_secs(time.as_secs()) + by)
}

pub fn facts() -> DeviceFacts {
    DeviceFacts {
        software: Label::new("routerd test").unwrap(),
        model: Label::new("simulator").unwrap(),
    }
}

/// The stored state as text, as a file would have it.
#[derive(Clone, Default)]
pub struct Disk(Arc<Mutex<DiskState>>);

#[derive(Default)]
struct DiskState {
    text: Option<String>,
    is_full: bool,
}

impl Disk {
    pub fn set_full(&self, is_full: bool) {
        self.0.lock().unwrap().is_full = is_full;
    }

    pub fn text(&self) -> String {
        self.0.lock().unwrap().text.clone().unwrap()
    }
}

impl RegistryStore for Disk {
    fn save(&mut self, state: &RegistryState) -> io::Result<()> {
        let mut disk = self.0.lock().unwrap();
        if disk.is_full {
            return Err(io::ErrorKind::StorageFull.into());
        }
        disk.text = Some(serde_json::to_string(state).unwrap());
        Ok(())
    }
}

pub struct Site {
    pub authority: Authority,
    pub core: Issued,
    pub disk: Disk,
    pub registry: DeviceRegistry,
    pub enrollment: EnrollmentListener,
    pub control: CoreListener,
}

fn registry(authority: &Authority, state: RegistryState, disk: &Disk) -> DeviceRegistry {
    let (certificate, key) = authority.issuer();
    let ca = DeviceCa::new(certificate, &key).unwrap();
    DeviceRegistry::new(ca, state, Box::new(disk.clone()))
}

impl Site {
    pub async fn new() -> Self {
        let authority = Authority::new();
        let core = authority.issue(Leaf::core());
        let any = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let disk = Disk::default();
        Self {
            registry: registry(&authority, RegistryState::default(), &disk),
            enrollment: EnrollmentListener::bind(any, &core.credentials)
                .await
                .unwrap(),
            control: CoreListener::bind(any, &core.credentials).await.unwrap(),
            authority,
            core,
            disk,
        }
    }

    /// Core starts again with what it has stored.
    pub fn restart(&mut self) {
        let state = serde_json::from_str(&self.disk.text()).unwrap();
        self.registry = registry(&self.authority, state, &self.disk);
    }

    pub fn target(&self) -> EnrollmentTarget {
        let address = self.enrollment.local_addr().unwrap();
        EnrollmentTarget {
            address,
            name: ServerName::from(address.ip()),
            core_id: uuid(1),
            core_pin: self.core.pin.clone(),
        }
    }

    pub fn token(&mut self, approval: Approval, now: UnixTime) -> EnrollmentToken {
        self.registry
            .issue_token(&device_id(), approval, now)
            .unwrap()
    }

    /// One request over TLS. `now` is the time of Core.
    pub async fn enroll(
        &mut self,
        token: &EnrollmentToken,
        key: &DeviceKey,
        now: UnixTime,
    ) -> (Result<EnrollStatus, EnrollError>, EnrollAudit) {
        let target = self.target();
        let core = async {
            let incoming = self.enrollment.accept().await.unwrap();
            let (request, device) = incoming.receive().await.unwrap();
            let enrolled = self.registry.enroll(&request, now);
            device.answer(&enrolled.answer).await.unwrap();
            enrolled.audit
        };
        tokio::join!(enroll(&target, token, key, facts()), core)
    }

    /// A device whose certificate was issued at `now`.
    pub async fn enrolled(&mut self, now: UnixTime) -> Device {
        let token = self.token(Approval::InAdvance, now);
        let key = DeviceKey::generate().unwrap();
        let (status, _) = self.enroll(&token, &key, now).await;
        Device {
            identity: issued(status),
            key,
        }
    }

    /// Both ends after the TLS handshake. routerd has accepted Core.
    pub async fn dial(&self, device: &Device) -> (Accepted, AuthenticatedDevice) {
        let address = self.control.local_addr().unwrap();
        let credentials = device.identity.credentials(&device.key);
        let name = ServerName::from(address.ip());
        let dialer = RouterdDialer::new(address, name, &credentials).unwrap();
        let policy = RemoteCorePolicy {
            core_id: uuid(1),
            pins: BTreeSet::from([self.core.pin.clone()]),
            grants: BTreeSet::from(ALL_GRANTS),
        };
        let accept = async {
            let incoming = self.control.accept().await.unwrap();
            incoming.handshake().await.unwrap()
        };
        let (dialled, core) = tokio::join!(dialer.dial(ClockState::Synced, &policy), accept);
        (accepted(dialled.unwrap()), core)
    }

    /// A normal session that is ready.
    pub async fn session(&self, device: &Device) -> (RouterdLink, CoreLink) {
        let (routerd, core) = self.dial(device).await;
        let connection = accepted(core.admit(self.registry.policy()).await).connection;
        let mut core = CoreLink::new(connection, core_config()).unwrap();
        let mut routerd = routerd_link(routerd);
        let wait = async {
            assert!(matches!(core.next().await, Ok(RouterdFrame::Hello(_))));
            assert!(matches!(core.next().await, Ok(RouterdFrame::Ready(_))));
        };
        tokio::select! {
            end = answer_welcome(&mut routerd) => panic!("{end:?}"),
            () = wait => {}
        }
        (routerd, core)
    }

    /// The device tries a normal session and one to renew. Core refuses both.
    pub async fn assert_locked_out(&self, device: &Device, reason: AuthError) {
        self.assert_refused(device, reason).await;
        let (routerd, core) = self.dial(device).await;
        assert_told(routerd, reason, core.admit_to_renew(self.registry.policy())).await;
    }

    pub async fn assert_refused(&self, device: &Device, reason: AuthError) {
        let (routerd, core) = self.dial(device).await;
        assert_told(routerd, reason, core.admit(self.registry.policy())).await;
    }
}

/// The device learns that it is refused. Only the audit record has the reason.
async fn assert_told<G: std::fmt::Debug>(
    routerd: Accepted,
    reason: AuthError,
    admit: impl std::future::Future<Output = Admission<G>>,
) {
    let mut link = routerd_link(routerd);
    let (end, admission) = tokio::join!(link.next(), admit);
    let Admission::Refused(audit) = admission else {
        panic!("{admission:?}");
    };
    assert_eq!(audit.decision, Decision::Refused { reason });
    match end {
        Err(LinkEnd::Closed(CloseReason::Peer(close))) => assert_refusal(&close),
        other => panic!("{other:?}"),
    }
}

pub fn send_ready(routerd: &mut RouterdLink) {
    let mut engine = running(Profile::Linux, &linux_json());
    let capabilities = engine.capabilities().unwrap();
    let status = engine.status(START).unwrap();
    routerd.send_ready(uuid(0x5), capabilities, status).unwrap();
}

/// Finish the handshake of routerd and return the first frame after it.
pub async fn answer_welcome(routerd: &mut RouterdLink) -> Result<CoreFrame, LinkEnd> {
    let frame = routerd.next().await?;
    assert!(matches!(frame, CoreFrame::HelloAck(_)), "{frame:?}");
    send_ready(routerd);
    routerd.next().await
}

pub struct Device {
    pub identity: DeviceIdentity,
    pub key: DeviceKey,
}

impl Device {
    pub fn pin(&self) -> SpkiPin {
        self.key.pin().clone()
    }
}

pub fn issued(status: Result<EnrollStatus, EnrollError>) -> DeviceIdentity {
    match status {
        Ok(EnrollStatus::Issued(identity)) => identity,
        other => panic!("{other:?}"),
    }
}

pub fn pin_of(peer: &PeerIdentity) -> SpkiPin {
    match peer {
        PeerIdentity::MutualTls(peer) => peer.pin.clone(),
        other => panic!("{other:?}"),
    }
}
