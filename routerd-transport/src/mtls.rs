//! The remote transport: mutual TLS 1.3 over TCP.
//!
//! routerd dials and Core listens, so a device opens no port for management. The roles in
//! the protocol stay the same: Core requests and routerd decides.
//!
//! A connection passes two checks, and nothing of the protocol is read before the second:
//!
//! 1. The TLS handshake. Both sides need a certificate of the installation CA that is
//!    valid now, and the key of it. The one of Core also has to be for the address or name
//!    that routerd dialled. The one of a device may have expired up to
//!    [`RENEWAL_GRACE`](crate::renew::RENEWAL_GRACE) ago, and then the second check lets it do nothing but renew. A peer that fails gets a
//!    TLS alert.
//! 2. [`authorize_peer`](crate::authorize_peer) with the role, the ID, the pin of the key
//!    and the serial number from the certificate. A peer that fails gets
//!    `close: peer_not_authorized`, as on the local socket, and there is an audit record.
//!
//! In TLS 1.3 the handshake of routerd ends before Core has checked the device. So
//! [`RouterdDialer::dial`] can succeed although Core refuses, and the session then ends
//! before `welcome`.
//!
//! Sessions are never resumed and there is no early data, so every connection repeats both
//! checks.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use routerd_protocol::common::{SpkiPin, Uuid};
use routerd_protocol::handshake::ClockState;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{Resumption, WebPkiServerVerifier};
use rustls::crypto::{ring, CryptoProvider};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{NoServerSessionStorage, VerifierBuilderError, WebPkiClientVerifier};
use rustls::version::TLS13;
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, RootCertStore,
    ServerConfig, SignatureScheme,
};
use sha2::{Digest, Sha256};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};
use x509_parser::certificate::X509Certificate;
use x509_parser::extensions::GeneralName;
use x509_parser::parse_x509_certificate;

use crate::admission::{admit, Admission};
use crate::connection::Connection;
use crate::policy::{
    AuthorizedDevice, CertSerial, DevicePolicy, PeerIdentity, RemoteCorePolicy, TlsName, TlsPeer,
};
use crate::renew::{is_renewable, RenewOnlyPolicy, RenewingDevice};

/// Both sides insist on it.
pub const ALPN: &[u8] = b"panoptikon-routerd/1";

/// Time to connect and finish the TLS handshake.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Own certificate and key, and the CA of the installation. The files, their modes and
/// their renewal are the business of the caller.
pub struct TlsCredentials {
    /// The own certificate first.
    pub chain: Vec<CertificateDer<'static>>,
    pub key: PrivateKeyDer<'static>,
    /// The CA certificates that may have issued the one of the peer.
    pub ca: Vec<CertificateDer<'static>>,
}

impl TlsCredentials {
    /// The device that the own certificate names, which is the ID that `hello` has to
    /// have. `None` if it names a Core, or not exactly one peer.
    pub fn device_id(&self) -> Option<Uuid> {
        match identify(self.chain.first()?)?.name {
            TlsName::Routerd(id) => Some(id),
            TlsName::Core(_) => None,
        }
    }

    fn roots(&self) -> Result<Arc<RootCertStore>, rustls::Error> {
        roots(&self.ca)
    }
}

pub(crate) fn roots(ca: &[CertificateDer<'_>]) -> Result<Arc<RootCertStore>, rustls::Error> {
    let mut roots = RootCertStore::empty();
    for certificate in ca {
        roots.add(certificate.clone().into_owned())?;
    }
    Ok(Arc::new(roots))
}

#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    #[error("the certificate, key or CA cannot be used: {0}")]
    Credentials(#[from] rustls::Error),
    #[error("the CA cannot be used: {0}")]
    Ca(#[from] VerifierBuilderError),
    #[error("cannot listen: {0}")]
    Listen(#[from] io::Error),
}

/// Why there is no authenticated peer. Nothing of the protocol was sent or read.
#[derive(Debug, thiserror::Error)]
pub enum HandshakeError {
    #[error("the connection failed: {0}")]
    Io(io::Error),
    /// Also a certificate that is missing, expired or not from the CA.
    #[error("TLS failed: {0}")]
    Tls(rustls::Error),
    #[error("the peer did not finish the TLS handshake in time")]
    Timeout,
    #[error("the peer does not speak this protocol")]
    WrongProtocol,
    #[error("the certificate of the peer has no single name of a Core or a routerd")]
    NoName,
}

impl From<io::Error> for HandshakeError {
    fn from(error: io::Error) -> Self {
        match error.downcast::<rustls::Error>() {
            Ok(error) => Self::Tls(error),
            Err(error) => Self::Io(error),
        }
    }
}

pub(crate) fn parse(certificate: &[u8]) -> Option<X509Certificate<'_>> {
    match parse_x509_certificate(certificate) {
        Ok(([], parsed)) => Some(parsed),
        _ => None,
    }
}

pub(crate) fn spki_pin(public_key_der: &[u8]) -> Option<SpkiPin> {
    let digest = STANDARD.encode(Sha256::digest(public_key_der));
    SpkiPin::new(format!("sha256/{digest}")).ok()
}

/// Seconds since 1970 of the first and the last moment at which a certificate is valid.
pub(crate) fn validity(certificate: &[u8]) -> Option<(u64, u64)> {
    let certificate = parse(certificate)?;
    let validity = certificate.validity();
    Some((
        validity.not_before.timestamp().try_into().ok()?,
        validity.not_after.timestamp().try_into().ok()?,
    ))
}

/// Who the certificate names. It does not look at the time.
pub(crate) fn identify(certificate: &[u8]) -> Option<TlsPeer> {
    let certificate = parse(certificate)?;
    let names = certificate.subject_alternative_name().ok()??;
    let mut uris = names.value.general_names.iter().filter_map(|name| {
        if let GeneralName::URI(uri) = name {
            Some(*uri)
        } else {
            None
        }
    });
    let (Some(uri), None) = (uris.next(), uris.next()) else {
        return None;
    };
    let (role, id) = uri.strip_prefix("urn:panoptikon:")?.split_once(':')?;
    let id = Uuid::new(id).ok()?;
    let name = match role {
        "core" => TlsName::Core(id),
        "routerd" => TlsName::Routerd(id),
        _ => return None,
    };
    Some(TlsPeer {
        name,
        pin: spki_pin(certificate.public_key().raw)?,
        serial: CertSerial::from_bytes(certificate.raw_serial()),
        not_after: certificate
            .validity()
            .not_after
            .timestamp()
            .try_into()
            .ok()?,
        is_expired: false,
    })
}

/// The peer of a finished handshake. `now` is the time to compare a certificate of a device
/// with. The one of Core was checked during the handshake.
fn authenticated(
    stream: TlsStream<TcpStream>,
    now: Option<UnixTime>,
) -> Result<Connection, HandshakeError> {
    let (_, session) = stream.get_ref();
    // rustls goes on if the peer names no protocol at all.
    if session.alpn_protocol() != Some(ALPN) {
        return Err(HandshakeError::WrongProtocol);
    }
    let peer = session
        .peer_certificates()
        .and_then(|chain| {
            let leaf = chain.first()?;
            let mut peer = identify(leaf)?;
            if let Some(now) = now {
                peer.is_expired = now.as_secs() > peer.not_after;
            }
            Some(peer)
        })
        .ok_or(HandshakeError::NoName)?;
    Ok(Connection::new(stream, PeerIdentity::MutualTls(peer)))
}

pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::new(ring::default_provider())
}

/// Where Core waits for its devices.
pub struct CoreListener {
    tcp: TcpListener,
    tls: TlsAcceptor,
}

impl CoreListener {
    pub async fn bind(
        address: SocketAddr,
        credentials: &TlsCredentials,
    ) -> Result<Self, SetupError> {
        let verifier =
            WebPkiClientVerifier::builder_with_provider(credentials.roots()?, provider())
                .build()?;
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&TLS13])?
            .with_client_cert_verifier(Arc::new(DeviceVerifier { webpki: verifier }))
            .with_single_cert(credentials.chain.clone(), credentials.key.clone_key())?;
        config.alpn_protocols = vec![ALPN.to_vec()];
        config.session_storage = Arc::new(NoServerSessionStorage {});
        config.send_tls13_tickets = 0;
        Ok(Self {
            tcp: TcpListener::bind(address).await?,
            tls: TlsAcceptor::from(Arc::new(config)),
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.tcp.local_addr()
    }

    /// Wait for a TCP connection. The rest is up to the peer and takes time, so do it in a
    /// task of its own, and limit how many there are.
    ///
    /// An error is about one connection or about resources such as file descriptors. The
    /// listener stays usable. Wait a moment before the next call. Cancel safe.
    pub async fn accept(&self) -> io::Result<IncomingDevice> {
        let (tcp, address) = self.tcp.accept().await?;
        Ok(IncomingDevice {
            tcp,
            address,
            tls: self.tls.clone(),
        })
    }
}

/// Somebody who opened a TCP connection.
pub struct IncomingDevice {
    tcp: TcpStream,
    address: SocketAddr,
    tls: TlsAcceptor,
}

impl IncomingDevice {
    /// For the log. No decision depends on it.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// The first check. It takes [`HANDSHAKE_TIMEOUT`] at most.
    pub async fn handshake(self) -> Result<AuthenticatedDevice, HandshakeError> {
        self.tcp.set_nodelay(true)?;
        let stream = timeout(HANDSHAKE_TIMEOUT, self.tls.accept(self.tcp))
            .await
            .map_err(|_| HandshakeError::Timeout)??;
        Ok(AuthenticatedDevice {
            connection: authenticated(stream.into(), Some(UnixTime::now()))?,
        })
    }
}

/// A peer with a certificate of the CA. It is not allowed to do anything yet.
#[derive(Debug)]
pub struct AuthenticatedDevice {
    connection: Connection,
}

impl AuthenticatedDevice {
    pub fn peer(&self) -> &PeerIdentity {
        self.connection.peer()
    }

    /// Whether the certificate has expired. Then only
    /// [`admit_to_renew`](Self::admit_to_renew) can let the device in.
    pub fn is_expired(&self) -> bool {
        matches!(self.peer(), PeerIdentity::MutualTls(peer) if peer.is_expired)
    }

    /// The second check, with the policy as it is now. The result for a refused device
    /// comes after the device was told, which takes
    /// [`CLOSE_TIMEOUT`](crate::link::CLOSE_TIMEOUT) at most.
    ///
    /// A device whose certificate has expired is refused.
    pub async fn admit(self, policy: &DevicePolicy) -> Admission<AuthorizedDevice> {
        admit(self.connection, policy).await
    }

    /// The second check for a session that can only renew the certificate. Go on with a
    /// [`RenewalLink`](crate::RenewalLink).
    pub async fn admit_to_renew(self, policy: &DevicePolicy) -> Admission<RenewingDevice> {
        admit(self.connection, &RenewOnlyPolicy(policy)).await
    }
}

/// The way from routerd to one address of Core.
pub struct RouterdDialer {
    address: SocketAddr,
    name: ServerName<'static>,
    synced: TlsConnector,
    unsynced: TlsConnector,
}

impl RouterdDialer {
    /// `name` is the DNS name or IP address that the certificate of Core has to have.
    pub fn new(
        address: SocketAddr,
        name: ServerName<'static>,
        credentials: &TlsCredentials,
    ) -> Result<Self, SetupError> {
        let connector = |clock| -> Result<TlsConnector, SetupError> {
            let webpki =
                WebPkiServerVerifier::builder_with_provider(credentials.roots()?, provider())
                    .build()?;
            let mut config = ClientConfig::builder_with_provider(provider())
                .with_protocol_versions(&[&TLS13])?
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(CoreVerifier { webpki, clock }))
                .with_client_auth_cert(credentials.chain.clone(), credentials.key.clone_key())?;
            config.alpn_protocols = vec![ALPN.to_vec()];
            config.resumption = Resumption::disabled();
            Ok(TlsConnector::from(Arc::new(config)))
        };
        Ok(Self {
            address,
            name,
            synced: connector(ClockState::Synced)?,
            unsynced: connector(ClockState::Unsynced)?,
        })
    }

    /// Connect to Core and do both checks. Dropping the call gives the attempt up.
    ///
    /// `clock` is the state that `hello` will report. Without a clock that was set since
    /// the boot, the validity period of the certificate of Core is not checked. CA, name
    /// and pin always are.
    pub async fn dial(
        &self,
        clock: ClockState,
        policy: &RemoteCorePolicy,
    ) -> Result<Admission, HandshakeError> {
        let connector = match clock {
            ClockState::Synced => &self.synced,
            ClockState::Unsynced => &self.unsynced,
        };
        let connect = async {
            let tcp = TcpStream::connect(self.address).await?;
            tcp.set_nodelay(true)?;
            connector.connect(self.name.clone(), tcp).await
        };
        let stream = timeout(HANDSHAKE_TIMEOUT, connect)
            .await
            .map_err(|_| HandshakeError::Timeout)??;
        Ok(admit(authenticated(stream.into(), None)?, policy).await)
    }
}

/// The normal check of a client certificate, except that it may have expired not too long
/// ago. [`authenticated`] marks such a peer.
#[derive(Debug)]
struct DeviceVerifier {
    webpki: Arc<dyn ClientCertVerifier>,
}

impl ClientCertVerifier for DeviceVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        self.webpki.root_hint_subjects()
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        let verify = |at| {
            self.webpki
                .verify_client_cert(end_entity, intermediates, at)
        };
        let error = match verify(now) {
            Err(
                error @ rustls::Error::InvalidCertificate(
                    CertificateError::Expired | CertificateError::ExpiredContext { .. },
                ),
            ) => error,
            result => return result,
        };
        // It can also be another certificate of the chain that has expired.
        match validity(end_entity) {
            Some((_, end)) if now.as_secs() > end && is_renewable(end, now) => {
                // Everything else has to be right.
                verify(UnixTime::since_unix_epoch(Duration::from_secs(end)))
            }
            _ => Err(error),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.webpki.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.webpki.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.webpki.supported_verify_schemes()
    }
}

/// The normal check of a server certificate, for a device that may not know the time.
#[derive(Debug)]
struct CoreVerifier {
    webpki: Arc<WebPkiServerVerifier>,
    clock: ClockState,
}

impl ServerCertVerifier for CoreVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let now = match self.clock {
            ClockState::Synced => now,
            // A time at which the certificate is valid.
            ClockState::Unsynced => {
                let (start, _) = validity(end_entity).ok_or(CertificateError::BadEncoding)?;
                UnixTime::since_unix_epoch(Duration::from_secs(start))
            }
        };
        self.webpki
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.webpki.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.webpki.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.webpki.supported_verify_schemes()
    }
}
