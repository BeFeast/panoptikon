//! Enrollment: how a device gets its first certificate.
//!
//! 1. An operator calls [`DeviceRegistry::issue_token`] and gives the device the token and
//!    an [`EnrollmentTarget`], by hand or in an image.
//! 2. The device makes a key and calls [`enroll`]. It checks the key of Core against the pin
//!    during the TLS handshake, before it sends anything. The CA comes with the answer.
//! 3. The first valid request binds the token to its key. If the operator has to approve
//!    the key, the device asks again later with [`enroll`].
//! 4. Core records the pin of the key and the certificate, and only then answers.
//!
//! # Which requests get a certificate
//!
//! | Token | Key | Answer |
//! |---|---|---|
//! | Unknown, replaced or expired | Any | Refused |
//! | Not used yet | Any that is free | Token bound to the key, certificate after approval |
//! | Used | The same | **The same certificate**, so a lost answer costs nothing |
//! | Used | Another one | Refused, and the audit record names both the device and the key |
//! | Used | The same, but revoked or replaced since | Refused |
//!
//! So a token enrolls one key and never a second one. The repeated answer holds nothing
//! that helps anybody without the private key, and it ends with the token after
//! [`TOKEN_LIFETIME`]. A device that has lost its key or missed that time needs a new token
//! from the operator.
//!
//! A refused device does not learn the reason. It is in the [`EnrollAudit`].

use std::fmt::{self, Write as _};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use routerd_protocol::common::{FrameLimit, Label, Sha256, SpkiPin, Text, Uuid};
use routerd_protocol::framing::{encode_frame, FrameDecoder};
use routerd_protocol::{ErrorCode, ProtocolError, Wire};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::Resumption;
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::NoServerSessionStorage;
use rustls::version::TLS13;
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, ServerConfig, SignatureScheme,
};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_rustls::{server, TlsAcceptor, TlsConnector};

use crate::identity::{random, DeviceCsr, DeviceIdentity, DeviceKey, IdentityError};
use crate::mtls::{
    identify, provider, HandshakeError, SetupError, TlsCredentials, HANDSHAKE_TIMEOUT,
};
use crate::policy::{authorize_peer, CertSerial, PeerIdentity, TlsName, TlsPeer};
use crate::registry::{Approval, Claim, DeviceRegistry, Issued, KeyConflict};

/// Not the one of a control session, so neither can be taken for the other.
pub const ENROLL_ALPN: &[u8] = b"panoptikon-routerd-enroll/1";

/// How long a token can be used, also for a repeated request.
pub const TOKEN_LIFETIME: Duration = Duration::from_secs(15 * 60);

/// Time for the request, and for the answer.
pub const ENROLL_STEP_TIMEOUT: Duration = Duration::from_secs(10);

fn hex(bytes: &[u8]) -> String {
    let mut text = String::new();
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// 256 random bits that let one device enroll. `Debug` does not show them.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EnrollmentToken(Sha256);

impl EnrollmentToken {
    pub(crate) fn generate() -> Result<Self, IdentityError> {
        // It has the same form as a digest: 64 hexadecimal digits.
        Sha256::new(hex(&random::<32>()?))
            .map(Self)
            .map_err(|_| IdentityError::Random)
    }

    /// Read what the operator typed.
    pub fn new(text: &str) -> Result<Self, ProtocolError> {
        Sha256::new(text.trim().to_ascii_lowercase())
            .map(Self)
            .map_err(|_| {
                ProtocolError::new(
                    ErrorCode::SchemaInvalid,
                    "a token has 64 hexadecimal digits",
                )
            })
    }

    /// The secret, to show it to the operator.
    pub fn reveal(&self) -> &str {
        self.0.as_str()
    }

    pub(crate) fn hash(&self) -> Sha256 {
        Sha256::new(hex(&sha2::Sha256::digest(self.reveal())))
            .expect("a digest has 64 hexadecimal digits")
    }
}

impl fmt::Debug for EnrollmentToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EnrollmentToken(secret)")
    }
}

/// What a device says about itself, for the operator. No decision depends on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceFacts {
    pub software: Label,
    pub model: Label,
}

/// The only frame of the device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrollRequest {
    pub token: EnrollmentToken,
    pub csr_pem: Text<8192>,
    pub facts: DeviceFacts,
}

impl Wire for EnrollRequest {}

/// The only frame of Core.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum EnrollAnswer {
    Issued {
        device_id: Uuid,
        certificate_chain_pem: Text<16_384>,
        ca_pem: Text<16_384>,
    },
    /// The key is bound to the token. Ask again with the same one.
    AwaitingApproval {},
    Refused {
        error: ProtocolError,
    },
}

impl Wire for EnrollAnswer {}

// ── Core ───────────────────────────────────────────────────────────────────────────

/// Why a request is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum EnrollRefusal {
    #[error("no device has this token")]
    UnknownToken,
    #[error("the token has expired")]
    ExpiredToken,
    /// Somebody else may have the token. Alert the operator.
    #[error("the token was used with another key")]
    ReusedToken,
    #[error("the key of the token was revoked or replaced after it was enrolled")]
    SpentToken,
    #[error("the signing request cannot be used")]
    BadCsr,
    #[error("the key is revoked")]
    RevokedKey,
    #[error("the key belongs to another device")]
    KeyInUse,
    #[error("the certificate could not be made")]
    NotIssued,
    /// The device may ask again.
    #[error("the certificate was not stored, so the device did not get it")]
    NotStored,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum EnrollOutcome {
    Issued {
        serial: CertSerial,
        approval: Approval,
    },
    /// The certificate from before, once more.
    Repeated {
        serial: CertSerial,
    },
    AwaitingApproval,
    Refused {
        reason: EnrollRefusal,
    },
}

/// Audit record about one request. The caller adds the time and writes the journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EnrollAudit {
    /// The device of the token.
    pub device_id: Option<Uuid>,
    /// The key of the request.
    pub pin: Option<SpkiPin>,
    #[serde(flatten)]
    pub outcome: EnrollOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "the device waits for the answer, and the decision belongs in the audit journal"]
pub struct Enrolled {
    pub answer: EnrollAnswer,
    pub audit: EnrollAudit,
}

impl DeviceRegistry {
    /// Decide about a request, see the [module documentation](self). When this returns, the
    /// decision is stored. If the answer then gets lost, the device repeats its request.
    ///
    /// A new certificate replaces every key that the device had, so
    /// [check](crate::registry#after-a-change) its open sessions.
    pub fn enroll(&mut self, request: &EnrollRequest, now: UnixTime) -> Enrolled {
        let mut audit = EnrollAudit {
            device_id: None,
            pin: None,
            outcome: EnrollOutcome::AwaitingApproval,
        };
        let answer = match self.try_enroll(request, now, &mut audit) {
            Ok(answer) => answer,
            Err(reason) => {
                audit.outcome = EnrollOutcome::Refused { reason };
                let (code, message) = match reason {
                    EnrollRefusal::NotStored => {
                        (ErrorCode::StoreUnavailable, "Core cannot store it now")
                    }
                    _ => (ErrorCode::PeerNotAuthorized, "the enrollment is refused"),
                };
                let mut error = ProtocolError::new(code, message);
                error.retryable = reason == EnrollRefusal::NotStored;
                EnrollAnswer::Refused { error }
            }
        };
        Enrolled { answer, audit }
    }

    /// Fills in `audit` as far as it gets.
    fn try_enroll(
        &mut self,
        request: &EnrollRequest,
        now: UnixTime,
        audit: &mut EnrollAudit,
    ) -> Result<EnrollAnswer, EnrollRefusal> {
        // Comparing hashes tells a client nothing about the token by the time it takes.
        let hash = request.token.hash();
        let (device_id, enrollment) = self
            .state
            .enrollments
            .iter()
            .find(|(_, enrollment)| enrollment.token_hash == hash)
            .ok_or(EnrollRefusal::UnknownToken)?;
        audit.device_id = Some(device_id.clone());
        if now.as_secs() >= enrollment.expires_at {
            return Err(EnrollRefusal::ExpiredToken);
        }
        let csr =
            DeviceCsr::from_pem(request.csr_pem.as_str()).map_err(|_| EnrollRefusal::BadCsr)?;
        audit.pin = Some(csr.pin.clone());

        let device_id = device_id.clone();
        let mut enrollment = enrollment.clone();
        let is_new = enrollment.claim.is_none();
        let claim = enrollment.claim.get_or_insert_with(|| Claim {
            pin: csr.pin.clone(),
            facts: request.facts.clone(),
            is_approved: enrollment.approval == Approval::InAdvance,
            issued: None,
        });
        if claim.pin != csr.pin {
            return Err(EnrollRefusal::ReusedToken);
        }
        if let Some(issued) = &claim.issued {
            // Only if it would still let the device in.
            let peer = PeerIdentity::MutualTls(TlsPeer {
                name: TlsName::Routerd(device_id.clone()),
                pin: csr.pin,
                serial: issued.serial.clone(),
                not_after: issued.not_after,
                is_expired: false,
            });
            authorize_peer(&peer, self.policy()).map_err(|_| EnrollRefusal::SpentToken)?;
            audit.outcome = EnrollOutcome::Repeated {
                serial: issued.serial.clone(),
            };
            return self.issued_answer(device_id, &issued.certificate_chain_pem);
        }
        self.check_key(&device_id, &csr.pin, true)
            .map_err(|conflict| match conflict {
                KeyConflict::Revoked => EnrollRefusal::RevokedKey,
                KeyConflict::InUse => EnrollRefusal::KeyInUse,
            })?;

        let mut state = self.state.clone();
        if !claim.is_approved {
            if is_new {
                state.enrollments.insert(device_id, enrollment);
                self.commit(state).map_err(|_| EnrollRefusal::NotStored)?;
            }
            return Ok(EnrollAnswer::AwaitingApproval {});
        }

        let certificate = self
            .ca
            .issue(&device_id, &csr, now)
            .map_err(|_| EnrollRefusal::NotIssued)?;
        let answer = self.issued_answer(device_id.clone(), &certificate.chain_pem)?;
        claim.issued = Some(Issued {
            serial: certificate.serial.clone(),
            not_after: certificate.not_after,
            certificate_chain_pem: certificate.chain_pem,
        });
        let approval = enrollment.approval;
        let trust = state.policy.devices.entry(device_id.clone()).or_default();
        trust.pins = [csr.pin].into();
        state.renewals.remove(&device_id);
        state.enrollments.insert(device_id, enrollment);
        self.commit(state).map_err(|_| EnrollRefusal::NotStored)?;
        audit.outcome = EnrollOutcome::Issued {
            serial: certificate.serial,
            approval,
        };
        Ok(answer)
    }

    fn issued_answer(
        &self,
        device_id: Uuid,
        chain_pem: &str,
    ) -> Result<EnrollAnswer, EnrollRefusal> {
        let text = |pem: String| Text::new(pem).map_err(|_| EnrollRefusal::NotIssued);
        Ok(EnrollAnswer::Issued {
            device_id,
            certificate_chain_pem: text(chain_pem.to_owned())?,
            ca_pem: text(self.ca.pem())?,
        })
    }
}

// ── Connections ────────────────────────────────────────────────────────────────────

/// Why there is no request, no answer or no identity.
#[derive(Debug, thiserror::Error)]
pub enum EnrollError {
    #[error(transparent)]
    Setup(#[from] SetupError),
    /// For a device also: the key of Core is not the pinned one. The token was not sent.
    #[error(transparent)]
    Handshake(#[from] HandshakeError),
    #[error("the connection failed: {0}")]
    Io(#[from] io::Error),
    /// A device that waits for its answer asks again with the same key.
    #[error("the peer closed the connection too early")]
    Disconnected,
    #[error("the peer took too long")]
    Timeout,
    #[error("the peer broke the contract: {0}")]
    Frame(ProtocolError),
    #[error("Core refused: {0}")]
    Refused(ProtocolError),
    #[error(transparent)]
    Identity(#[from] IdentityError),
}

/// One frame, and nothing after it.
async fn read_frame<T: Wire>(stream: &mut (impl AsyncRead + Unpin)) -> Result<T, EnrollError> {
    let read = async {
        let mut decoder = FrameDecoder::new(FrameLimit::MIN);
        let mut buffer = [0; 4096];
        loop {
            let count = match stream.read(&mut buffer).await {
                Ok(0) => return Err(EnrollError::Disconnected),
                Ok(count) => count,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
                    ) =>
                {
                    return Err(EnrollError::Disconnected)
                }
                Err(error) => return Err(error.into()),
            };
            let mut input = &buffer[..count];
            if let Some(payload) = decoder.decode(&mut input).map_err(EnrollError::Frame)? {
                if !input.is_empty() {
                    return Err(EnrollError::Frame(ProtocolError::new(
                        ErrorCode::BadFrame,
                        "there is more than one frame",
                    )));
                }
                return T::decode(&payload).map_err(EnrollError::Frame);
            }
        }
    };
    timeout(ENROLL_STEP_TIMEOUT, read)
        .await
        .map_err(|_| EnrollError::Timeout)?
}

async fn write_frame(
    stream: &mut (impl AsyncWrite + Unpin),
    frame: &impl Serialize,
) -> Result<(), EnrollError> {
    let payload = serde_json::to_vec(frame).map_err(|_| {
        EnrollError::Frame(ProtocolError::new(
            ErrorCode::Internal,
            "the frame does not encode",
        ))
    })?;
    let bytes = encode_frame(&payload, FrameLimit::MIN).map_err(EnrollError::Frame)?;
    let write = async {
        stream.write_all(&bytes).await?;
        stream.flush().await
    };
    timeout(ENROLL_STEP_TIMEOUT, write)
        .await
        .map_err(|_| EnrollError::Timeout)??;
    Ok(())
}

/// Where Core waits for devices without a certificate. Give it an address of its own, and
/// limit how many connections there are at a time.
pub struct EnrollmentListener {
    tcp: TcpListener,
    tls: TlsAcceptor,
}

impl EnrollmentListener {
    /// `credentials` are the ones of the [`CoreListener`](crate::CoreListener).
    pub async fn bind(
        address: SocketAddr,
        credentials: &TlsCredentials,
    ) -> Result<Self, SetupError> {
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&TLS13])?
            .with_no_client_auth()
            .with_single_cert(credentials.chain.clone(), credentials.key.clone_key())?;
        config.alpn_protocols = vec![ENROLL_ALPN.to_vec()];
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

    /// Wait for a TCP connection. Do the rest in a task of its own. Cancel safe.
    pub async fn accept(&self) -> io::Result<IncomingEnrollment> {
        let (tcp, address) = self.tcp.accept().await?;
        Ok(IncomingEnrollment {
            tcp,
            address,
            tls: self.tls.clone(),
        })
    }
}

/// Somebody who opened a TCP connection.
pub struct IncomingEnrollment {
    tcp: TcpStream,
    address: SocketAddr,
    tls: TlsAcceptor,
}

impl IncomingEnrollment {
    /// For the log. No decision depends on it.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Read the request, for [`DeviceRegistry::enroll`]. Nothing is known about the sender.
    pub async fn receive(self) -> Result<(EnrollRequest, EnrollingDevice), EnrollError> {
        self.tcp.set_nodelay(true)?;
        let mut stream = timeout(HANDSHAKE_TIMEOUT, self.tls.accept(self.tcp))
            .await
            .map_err(|_| HandshakeError::Timeout)?
            .map_err(HandshakeError::from)?;
        if stream.get_ref().1.alpn_protocol() != Some(ENROLL_ALPN) {
            return Err(HandshakeError::WrongProtocol.into());
        }
        let request = read_frame(&mut stream).await?;
        Ok((request, EnrollingDevice { stream }))
    }
}

/// A device that waits for its answer.
pub struct EnrollingDevice {
    stream: server::TlsStream<TcpStream>,
}

impl EnrollingDevice {
    /// An error means that the device may not have the answer. It can ask again.
    pub async fn answer(mut self, answer: &EnrollAnswer) -> Result<(), EnrollError> {
        write_frame(&mut self.stream, answer).await?;
        timeout(ENROLL_STEP_TIMEOUT, self.stream.shutdown())
            .await
            .map_err(|_| EnrollError::Timeout)??;
        Ok(())
    }
}

// ── Device ─────────────────────────────────────────────────────────────────────────

/// What the operator gives the device besides the token.
#[derive(Debug, Clone)]
pub struct EnrollmentTarget {
    /// Of the [`EnrollmentListener`].
    pub address: SocketAddr,
    /// Sent as server name. The pin decides, so the certificate need not have it.
    pub name: ServerName<'static>,
    pub core_id: Uuid,
    pub core_pin: SpkiPin,
}

/// What Core says to a device that it does not refuse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnrollStatus {
    /// Store it together with the key and the policy for Core, then dial Core.
    Issued(DeviceIdentity),
    /// Show [`DeviceKey::pin`], and call [`enroll`] again after a while.
    AwaitingApproval,
}

/// Ask Core for a certificate.
///
/// Store `key` before the first call, and use the same one for each call with this token.
/// After an error other than [`EnrollError::Refused`] nobody knows whether Core has issued
/// the certificate, and the next call gets it in either case.
pub async fn enroll(
    target: &EnrollmentTarget,
    token: &EnrollmentToken,
    key: &DeviceKey,
    facts: DeviceFacts,
) -> Result<EnrollStatus, EnrollError> {
    let request = EnrollRequest {
        token: token.clone(),
        csr_pem: key.csr_pem()?,
        facts,
    };
    let mut config = ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&TLS13])
        .map_err(SetupError::from)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedCore {
            name: TlsName::Core(target.core_id.clone()),
            pin: target.core_pin.clone(),
            provider: provider(),
        }))
        .with_no_client_auth();
    config.alpn_protocols = vec![ENROLL_ALPN.to_vec()];
    config.resumption = Resumption::disabled();
    let connect = async {
        let tcp = TcpStream::connect(target.address).await?;
        tcp.set_nodelay(true)?;
        TlsConnector::from(Arc::new(config))
            .connect(target.name.clone(), tcp)
            .await
    };
    let mut stream = timeout(HANDSHAKE_TIMEOUT, connect)
        .await
        .map_err(|_| HandshakeError::Timeout)?
        .map_err(HandshakeError::from)?;
    if stream.get_ref().1.alpn_protocol() != Some(ENROLL_ALPN) {
        return Err(HandshakeError::WrongProtocol.into());
    }
    write_frame(&mut stream, &request).await?;
    match read_frame(&mut stream).await? {
        EnrollAnswer::Issued {
            device_id,
            certificate_chain_pem,
            ca_pem,
        } => Ok(EnrollStatus::Issued(DeviceIdentity::from_pem(
            device_id,
            certificate_chain_pem.as_str(),
            ca_pem.as_str(),
            key,
        )?)),
        EnrollAnswer::AwaitingApproval {} => Ok(EnrollStatus::AwaitingApproval),
        EnrollAnswer::Refused { error } => Err(EnrollError::Refused(error)),
    }
}

/// Knows Core by its key and its ID. There is no CA yet to check the certificate with, and
/// maybe no clock. The signature of the handshake proves that the peer has the key.
#[derive(Debug)]
struct PinnedCore {
    name: TlsName,
    pin: SpkiPin,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedCore {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match identify(end_entity) {
            Some(peer) if peer.name == self.name && peer.pin == self.pin => {
                Ok(ServerCertVerified::assertion())
            }
            _ => Err(CertificateError::ApplicationVerificationFailure.into()),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls12_signature(message, cert, dss, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, cert, dss, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
