use std::sync::Arc;

use base64::Engine;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};
use sha2::{Digest, Sha256};
use x509_parser::prelude::parse_x509_certificate;

use super::GatewayError;

type ServerPin = [u8; 32];

/// Leaf server certificate SPKI did not match any configured pin.
#[derive(Debug)]
pub(super) struct ServerPinMismatch;

impl std::fmt::Display for ServerPinMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Gateway server certificate SPKI does not match any configured pin"
        )
    }
}

impl std::error::Error for ServerPinMismatch {}

/// Parse one or more whitespace separated SHA-256 SPKI pins.
pub fn parse_server_pins(value: &str) -> Result<Vec<ServerPin>, String> {
    const EXPECTED: &str =
        "Gateway server pins must use sha256/<base64> with a 32-byte SHA-256 digest.";
    let pins = value
        .split_whitespace()
        .map(|pin| {
            pin.strip_prefix("sha256/")
                .and_then(|encoded| {
                    base64::engine::general_purpose::STANDARD
                        .decode(encoded)
                        .ok()
                })
                .and_then(|bytes| bytes.try_into().ok())
                .ok_or_else(|| EXPECTED.to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    if pins.is_empty() {
        return Err(EXPECTED.into());
    }
    Ok(pins)
}

pub(super) fn pinned_config(
    ca: &[u8],
    cert: &[u8],
    key: &[u8],
    pins: Vec<ServerPin>,
) -> Result<ClientConfig, GatewayError> {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(ca) {
        roots
            .add(
                cert.map_err(|e| GatewayError::Config(format!("invalid CA certificate PEM: {e}")))?,
            )
            .map_err(|e| GatewayError::Config(format!("invalid CA certificate: {e}")))?;
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let webpki = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .map_err(|e| GatewayError::Config(format!("building Gateway CA verifier: {e}")))?;
    let certs = CertificateDer::pem_slice_iter(cert)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| GatewayError::Config(format!("invalid client certificate PEM: {e}")))?;
    let key = PrivateKeyDer::from_pem_slice(key)
        .map_err(|e| GatewayError::Config(format!("invalid client key PEM: {e}")))?;
    ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| GatewayError::Config(format!("configuring Gateway TLS versions: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedServerVerifier { webpki, pins }))
        .with_client_auth_cert(certs, key)
        .map_err(|e| GatewayError::Config(format!("configuring Gateway client identity: {e}")))
}

#[derive(Debug)]
struct PinnedServerVerifier {
    webpki: Arc<WebPkiServerVerifier>,
    pins: Vec<ServerPin>,
}

impl ServerCertVerifier for PinnedServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let verified = self.webpki.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )?;
        let (_, leaf) = parse_x509_certificate(end_entity.as_ref())
            .map_err(|_| CertificateError::BadEncoding)?;
        let pin: ServerPin = Sha256::digest(leaf.public_key().raw).into();
        if !self.pins.contains(&pin) {
            return Err(rustls::Error::InvalidCertificate(CertificateError::Other(
                rustls::OtherError(Arc::new(ServerPinMismatch)),
            )));
        }
        Ok(verified)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway_api::{GatewayClient, GatewayRequest, GatewaySettings};
    use rcgen::{BasicConstraints, Certificate, CertificateParams, DnType, IsCa, KeyPair};
    use reqwest::{Method, StatusCode};
    use rustls::{server::WebPkiClientVerifier, ServerConfig};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    fn ca(name: &str) -> (Certificate, KeyPair) {
        let mut params = CertificateParams::default();
        params.distinguished_name.push(DnType::CommonName, name);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        (params.self_signed(&key).unwrap(), key)
    }

    fn pin(key: &KeyPair) -> String {
        let digest = Sha256::digest(key.public_key_der());
        format!(
            "sha256/{}",
            base64::engine::general_purpose::STANDARD.encode(digest)
        )
    }

    struct MutualTls {
        ca: Certificate,
        ca_key: KeyPair,
        files: tempfile::TempDir,
    }

    impl MutualTls {
        fn new() -> Self {
            let (ca, ca_key) = ca("Gateway test CA");
            let key = KeyPair::generate().unwrap();
            let cert = CertificateParams::default()
                .signed_by(&key, &ca, &ca_key)
                .unwrap();
            let files = tempfile::tempdir().unwrap();
            for (name, pem) in [
                ("ca.crt", ca.pem()),
                ("client.crt", cert.pem()),
                ("client.key", key.serialize_pem()),
            ] {
                std::fs::write(files.path().join(name), pem).unwrap();
            }
            Self { ca, ca_key, files }
        }

        async fn request(
            &self,
            leaf: &Certificate,
            key: &KeyPair,
            pins: Option<String>,
        ) -> Result<StatusCode, GatewayError> {
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let mut roots = RootCertStore::empty();
            roots.add(self.ca.der().clone()).unwrap();
            let verify_client =
                WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
                    .build()
                    .unwrap();
            let config = ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_client_cert_verifier(verify_client)
                .with_single_cert(
                    vec![leaf.der().clone()],
                    PrivateKeyDer::Pkcs8(key.serialize_der().into()),
                )
                .unwrap();

            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let Ok(stream) = TlsAcceptor::from(Arc::new(config)).accept(tcp).await else {
                    return;
                };
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                loop {
                    line.clear();
                    if stream.read_line(&mut line).await.unwrap() == 0 {
                        return;
                    }
                    if line == "\r\n" {
                        break;
                    }
                }
                stream
                    .get_mut()
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await
                    .unwrap();
            });
            let path = |file| Some(self.files.path().join(file).to_str().unwrap().to_string());
            let settings = GatewaySettings {
                base_url: format!("https://{address}"),
                client_cert_path: path("client.crt"),
                client_key_path: path("client.key"),
                ca_cert_path: path("ca.crt"),
                server_pins: pins,
            };
            let client = GatewayClient::build(&settings).unwrap();
            let result = client
                .request(GatewayRequest::new(Method::GET, "/status"))
                .await;
            server.await.unwrap();
            result.map(|response| response.status)
        }
    }

    #[tokio::test]
    async fn server_key_rotation_and_ca_only() {
        let tls = MutualTls::new();
        let params = CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
        let old_key = KeyPair::generate().unwrap();
        let new_key = KeyPair::generate().unwrap();
        let old_leaf = params
            .clone()
            .signed_by(&old_key, &tls.ca, &tls.ca_key)
            .unwrap();
        let new_leaf = params.signed_by(&new_key, &tls.ca, &tls.ca_key).unwrap();
        let old_pin = pin(&old_key);

        assert_eq!(
            tls.request(&old_leaf, &old_key, Some(old_pin.clone()))
                .await
                .unwrap(),
            StatusCode::OK
        );
        let err = tls
            .request(&new_leaf, &new_key, Some(old_pin.clone()))
            .await
            .unwrap_err();
        assert!(
            matches!(err, GatewayError::ServerPinMismatch(_)),
            "expected ServerPinMismatch, got {err:?}"
        );
        assert!(err.to_string().contains("pin mismatch"), "{err}");

        let overlap = format!("{old_pin}\n{}", pin(&new_key));
        for (leaf, key) in [(&old_leaf, &old_key), (&new_leaf, &new_key)] {
            assert_eq!(
                tls.request(leaf, key, Some(overlap.clone())).await.unwrap(),
                StatusCode::OK
            );
        }
        assert_eq!(
            tls.request(&new_leaf, &new_key, None).await.unwrap(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn matching_pin_cannot_override_ca_or_hostname() {
        let tls = MutualTls::new();
        let (other_ca, other_ca_key) = ca("Untrusted test CA");
        let key = KeyPair::generate().unwrap();
        let wrong_ca = CertificateParams::new(vec!["127.0.0.1".into()])
            .unwrap()
            .signed_by(&key, &other_ca, &other_ca_key)
            .unwrap();
        let wrong_name = CertificateParams::new(vec!["gw.example.test".into()])
            .unwrap()
            .signed_by(&key, &tls.ca, &tls.ca_key)
            .unwrap();
        for (leaf, expected) in [
            (&wrong_ca, "UnknownIssuer"),
            (&wrong_name, "certificate not valid for name"),
        ] {
            let err = tls.request(leaf, &key, Some(pin(&key))).await.unwrap_err();
            assert!(err.to_string().contains(expected), "{err}");
        }
    }

    #[test]
    fn malformed_pin_refuses_to_build_before_loading_files() {
        let valid = pin(&KeyPair::generate().unwrap());
        for malformed in [
            " \n".into(),
            "sha512/AA==".into(),
            "sha256/AAAA".into(),
            format!("{valid} sha256/*"),
            valid.trim_end_matches('=').to_string(),
        ] {
            let settings = GatewaySettings {
                base_url: "https://gw.example.test".into(),
                client_cert_path: None,
                client_key_path: None,
                ca_cert_path: None,
                server_pins: Some(malformed),
            };
            assert!(matches!(
                GatewayClient::build(&settings),
                Err(GatewayError::InvalidServerPins(_))
            ));
        }
    }
}
