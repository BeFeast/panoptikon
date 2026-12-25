//! Keys and certificates of devices: Core issues, the device checks what it gets.
//!
//! The key is made on the device and never leaves it. Core sees a signing request, takes
//! nothing but the public key from it, and writes every name in the certificate itself.

use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use rcgen::{
    CertificateParams, CertificateSigningRequestParams, DistinguishedName, ExtendedKeyUsagePurpose,
    IsCa, KeyPair, KeyUsagePurpose, PublicKey, SanType, SerialNumber,
};
use routerd_protocol::common::{RequestId, SpkiPin, Text, Uuid};
use routerd_protocol::frame::{RenewOp, RenewParams, RenewRequest, RenewResult};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{
    CertificateDer, CertificateSigningRequestDer, PrivateKeyDer, PrivatePkcs8KeyDer, UnixTime,
};
use rustls::server::WebPkiClientVerifier;

use crate::mtls::{identify, parse, provider, roots, spki_pin, validity, TlsCredentials};
use crate::policy::{CertSerial, TlsName};

/// How long the certificate of a device is valid.
pub const CERTIFICATE_LIFETIME: Duration = Duration::from_secs(90 * 24 * 60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum IdentityError {
    #[error("the CA certificate and its key cannot be used to issue certificates")]
    Ca,
    #[error("the key cannot be used")]
    Key,
    #[error("the system has no randomness")]
    Random,
    #[error("the certificate could not be made")]
    Issue,
    #[error("the signing request is malformed, badly signed or for an unsupported key")]
    Csr,
    /// Do not store it, and keep what is there.
    #[error("Core sent a certificate that is not for this device and key, or not of its CA")]
    WrongCertificate,
}

pub(crate) fn random<const N: usize>() -> Result<[u8; N], IdentityError> {
    let mut bytes = [0; N];
    provider()
        .secure_random
        .fill(&mut bytes)
        .map_err(|_| IdentityError::Random)?;
    Ok(bytes)
}

fn pem(label: &str, der: &[u8]) -> String {
    let text = STANDARD.encode(der);
    let mut pem = format!("-----BEGIN {label}-----\n");
    let mut rest = text.as_str();
    while !rest.is_empty() {
        let (line, tail) = rest.split_at(rest.len().min(64));
        pem.push_str(line);
        pem.push('\n');
        rest = tail;
    }
    pem.push_str(&format!("-----END {label}-----\n"));
    pem
}

pub(crate) fn certificate_pem(der: &[u8]) -> String {
    pem("CERTIFICATE", der)
}

fn certificates(pem: &str) -> Result<Vec<CertificateDer<'static>>, IdentityError> {
    CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<Result<_, _>>()
        .map_err(|_| IdentityError::WrongCertificate)
}

/// A signing request whose sender has the key.
pub(crate) struct DeviceCsr {
    key: PublicKey,
    pub pin: SpkiPin,
}

impl DeviceCsr {
    pub fn from_pem(pem: &str) -> Result<Self, IdentityError> {
        use x509_parser::certification_request::X509CertificationRequest;
        use x509_parser::prelude::FromDer;

        let der = CertificateSigningRequestDer::from_pem_slice(pem.as_bytes())
            .map_err(|_| IdentityError::Csr)?;
        let Ok(([], parsed)) = X509CertificationRequest::from_der(&der) else {
            return Err(IdentityError::Csr);
        };
        let pin = spki_pin(parsed.certification_request_info.subject_pki.raw)
            .ok_or(IdentityError::Csr)?;
        // This checks the signature.
        let key = CertificateSigningRequestParams::from_der(&der)
            .map_err(|_| IdentityError::Csr)?
            .public_key;
        let supported = [
            &rcgen::PKCS_ECDSA_P256_SHA256,
            &rcgen::PKCS_ECDSA_P384_SHA384,
            &rcgen::PKCS_ED25519,
        ];
        if !supported.contains(&key.algorithm()) {
            return Err(IdentityError::Csr);
        }
        Ok(Self { key, pin })
    }
}

pub(crate) struct IssuedCertificate {
    pub chain_pem: String,
    pub serial: CertSerial,
    /// Seconds since 1970.
    pub not_after: u64,
}

/// The CA of the installation, as far as devices are concerned.
pub struct DeviceCa {
    certificate: CertificateDer<'static>,
    issuer: rcgen::Certificate,
    key: KeyPair,
}

impl DeviceCa {
    pub fn new(
        certificate: CertificateDer<'static>,
        key: &PrivatePkcs8KeyDer<'_>,
    ) -> Result<Self, IdentityError> {
        let key = KeyPair::try_from(key).map_err(|_| IdentityError::Ca)?;
        let is_usable = parse(&certificate)
            .is_some_and(|ca| ca.is_ca() && ca.public_key().raw == key.public_key_der());
        if !is_usable {
            return Err(IdentityError::Ca);
        }
        // rcgen takes the name and the key ID of the issuer from this copy. Nobody sees it.
        let issuer = CertificateParams::from_ca_cert_der(&certificate)
            .and_then(|params| params.self_signed(&key))
            .map_err(|_| IdentityError::Ca)?;
        Ok(Self {
            certificate,
            issuer,
            key,
        })
    }

    /// For the device, which checks Core against it.
    pub(crate) fn pem(&self) -> String {
        certificate_pem(&self.certificate)
    }

    pub(crate) fn issue(
        &self,
        device_id: &Uuid,
        csr: &DeviceCsr,
        now: UnixTime,
    ) -> Result<IssuedCertificate, IdentityError> {
        let start = rcgen::date_time_ymd(1970, 1, 1) + Duration::from_secs(now.as_secs());
        let name = format!("urn:panoptikon:routerd:{device_id}");
        let mut serial = random::<16>()?;
        // Positive, and always of the same length.
        serial[0] = (serial[0] & 0x7f) | 0x40;

        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params.subject_alt_names = vec![SanType::URI(
            name.try_into().map_err(|_| IdentityError::Issue)?,
        )];
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        params.not_before = start;
        params.not_after = start + CERTIFICATE_LIFETIME;
        params.serial_number = Some(SerialNumber::from(serial.to_vec()));
        let certificate = params
            .signed_by(&csr.key, &self.issuer, &self.key)
            .map_err(|_| IdentityError::Issue)?;
        let der = certificate.der();
        // The pin that Core records has to be the one that TLS will see.
        match (identify(der), validity(der)) {
            (Some(peer), Some((_, not_after))) if peer.pin == csr.pin => Ok(IssuedCertificate {
                chain_pem: certificate_pem(der),
                serial: peer.serial,
                not_after,
            }),
            _ => Err(IdentityError::Issue),
        }
    }
}

/// The private key of a device. Make a new one for each enrollment and each renewal, and
/// store it before the first request, so that a retry can use the same one.
pub struct DeviceKey {
    key: KeyPair,
    pin: SpkiPin,
}

impl DeviceKey {
    /// A new ECDSA key on P-256.
    pub fn generate() -> Result<Self, IdentityError> {
        Self::from_pair(KeyPair::generate().map_err(|_| IdentityError::Random)?)
    }

    pub fn from_pkcs8(der: &PrivatePkcs8KeyDer<'_>) -> Result<Self, IdentityError> {
        Self::from_pair(KeyPair::try_from(der).map_err(|_| IdentityError::Key)?)
    }

    fn from_pair(key: KeyPair) -> Result<Self, IdentityError> {
        let pin = spki_pin(&key.public_key_der()).ok_or(IdentityError::Key)?;
        Ok(Self { key, pin })
    }

    /// The secret, to store it in a file that only routerd can read.
    pub fn to_pkcs8(&self) -> PrivatePkcs8KeyDer<'static> {
        self.key.serialize_der().into()
    }

    /// The fingerprint to show, which the operator compares with the one in Core.
    pub fn pin(&self) -> &SpkiPin {
        &self.pin
    }

    pub(crate) fn csr_pem(&self) -> Result<Text<8192>, IdentityError> {
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        let csr = params
            .serialize_request(&self.key)
            .map_err(|_| IdentityError::Csr)?;
        Text::new(pem("CERTIFICATE REQUEST", csr.der())).map_err(|_| IdentityError::Csr)
    }

    /// Ask Core for a certificate for this new key, in a session with the old one.
    pub fn renew_request(&self, id: RequestId) -> Result<RenewRequest, IdentityError> {
        Ok(RenewRequest {
            id,
            op: RenewOp::IdentityRenew,
            params: RenewParams {
                csr_pem: self.csr_pem()?,
            },
        })
    }
}

/// What a device stores next to its key. None of it is secret.
///
/// Replace identity and key together and atomically. Keep the old ones until then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceIdentity {
    pub device_id: Uuid,
    /// The own certificate first.
    pub chain: Vec<CertificateDer<'static>>,
    pub ca: Vec<CertificateDer<'static>>,
}

impl DeviceIdentity {
    /// Check what Core sent, before it replaces anything.
    pub(crate) fn from_pem(
        device_id: Uuid,
        chain: &str,
        ca: &str,
        key: &DeviceKey,
    ) -> Result<Self, IdentityError> {
        Self::checked(device_id, certificates(chain)?, certificates(ca)?, key)
    }

    fn checked(
        device_id: Uuid,
        chain: Vec<CertificateDer<'static>>,
        ca: Vec<CertificateDer<'static>>,
        key: &DeviceKey,
    ) -> Result<Self, IdentityError> {
        let wrong = IdentityError::WrongCertificate;
        let (leaf, intermediates) = chain.split_first().ok_or(wrong)?;
        let peer = identify(leaf).ok_or(wrong)?;
        if peer.name != TlsName::Routerd(device_id.clone()) || peer.pin != key.pin {
            return Err(wrong);
        }
        // This device may not know the time. Core does.
        let (start, _) = validity(leaf).ok_or(wrong)?;
        WebPkiClientVerifier::builder_with_provider(roots(&ca).map_err(|_| wrong)?, provider())
            .build()
            .map_err(|_| wrong)?
            .verify_client_cert(
                leaf,
                intermediates,
                UnixTime::since_unix_epoch(Duration::from_secs(start)),
            )
            .map_err(|_| wrong)?;
        Ok(Self {
            device_id,
            chain,
            ca,
        })
    }

    /// The identity after Core has answered [`DeviceKey::renew_request`] of `key`.
    pub fn renewed(&self, result: &RenewResult, key: &DeviceKey) -> Result<Self, IdentityError> {
        Self::checked(
            self.device_id.clone(),
            certificates(result.certificate_chain_pem.as_str())?,
            self.ca.clone(),
            key,
        )
    }

    /// When to renew: after two thirds of the lifetime.
    pub fn renew_at(&self) -> Option<UnixTime> {
        let (start, end) = validity(self.chain.first()?)?;
        let at = start + end.checked_sub(start)? / 3 * 2;
        Some(UnixTime::since_unix_epoch(Duration::from_secs(at)))
    }

    /// For a [`RouterdDialer`](crate::RouterdDialer).
    pub fn credentials(&self, key: &DeviceKey) -> TlsCredentials {
        TlsCredentials {
            chain: self.chain.clone(),
            key: PrivateKeyDer::Pkcs8(key.to_pkcs8()),
            ca: self.ca.clone(),
        }
    }
}
