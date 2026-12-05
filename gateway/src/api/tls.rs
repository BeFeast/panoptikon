//! HTTPS with mandatory client certificates (rustls, ring provider).
//!
//! The TLS layer rejects clients without a certificate or with one not
//! signed by the API CA. The subject CN of the accepted certificate is
//! attached to every request ([`Peer`]); the router refuses CNs outside the
//! allow-list with 403.
//!
//! Per-client key pins ([`ClientPins`], `<tls dir>/clients.pins`) revoke a
//! single client key without touching the CA or other clients: once the
//! file exists, every request must come from a key pinned under its CN.
//! The file is re-read when it changes, so a revocation takes effect on the
//! next request, including on connections that are already open.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use axum::extract::Request;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Router};
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

use super::{ApiError, Peer};
use crate::pki;
use crate::store::StoreError;

/// Most connections served at once (the Controller needs a handful).
pub const MAX_CONNECTIONS: usize = 64;

fn certs(path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    let v = CertificateDer::pem_file_iter(path)
        .with_context(|| format!("reading {}", path.display()))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .with_context(|| format!("parsing {}", path.display()))?;
    if v.is_empty() {
        return Err(anyhow!("{} holds no certificate", path.display()));
    }
    Ok(v)
}

// ---------------------------------------------------------------- pins

/// Parsed `clients.pins`: `(CN, pin)` pairs, pin = `sha256/<base64>` of the
/// client certificate's SubjectPublicKeyInfo (see [`pki::spki_pin`]).
///
/// One entry per line: `<cn> sha256/<base64> [# comment]`. Blank lines and
/// lines starting with `#` are ignored. A CN may have several pins (the
/// overlap while a client rotates its key).
pub fn parse_pins(text: &str) -> Result<BTreeSet<(String, String)>> {
    let mut out = BTreeSet::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let mut f = line.split_whitespace();
        let (Some(cn), Some(pin), None) = (f.next(), f.next(), f.next()) else {
            bail!("line {}: expected `<cn> sha256/<base64>`", n + 1);
        };
        if !crate::check::is_client_cn(cn) {
            bail!(
                "line {}: CN {cn:?}: 1..64 of letters, digits, . - _ @",
                n + 1
            );
        }
        if !pki::is_spki_pin(pin) {
            bail!("line {}: {pin:?} is not sha256/<base64 of 32 bytes>", n + 1);
        }
        out.insert((cn.to_string(), pin.to_string()));
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PinMode {
    /// No pin file: CA + CN only (the pre-pin behaviour).
    Unpinned,
    Enforced(BTreeSet<(String, String)>),
    /// The file exists but cannot be read or parsed: nobody is trusted.
    Broken(String),
}

/// The client pin file. It is a few lines long, so it is read on every
/// request and parsed again only when its bytes change: a revocation takes
/// effect immediately, whatever the file system's timestamp resolution.
pub struct ClientPins {
    path: PathBuf,
    cache: Mutex<Option<CachedPins>>,
}

/// What the last read returned (file bytes, `None` = no file, or the read
/// error) and the mode derived from it.
type CachedPins = (std::result::Result<Option<Vec<u8>>, String>, Arc<PinMode>);

impl ClientPins {
    pub fn new(path: PathBuf) -> Self {
        ClientPins {
            path,
            cache: Mutex::new(None),
        }
    }

    fn mode(&self) -> Arc<PinMode> {
        // A read error other than "no file" (permissions, I/O) fails closed
        // like a parse error, and goes through the same cache so the
        // operator gets one journal line per state change.
        let read = match std::fs::read(&self.path) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", self.path.display())),
        };
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((r, m)) = cache.as_ref() {
            if *r == read {
                return m.clone();
            }
        }
        let m = Arc::new(match &read {
            Err(e) => PinMode::Broken(e.clone()),
            Ok(None) => PinMode::Unpinned,
            Ok(Some(b)) => match std::str::from_utf8(b)
                .map_err(anyhow::Error::from)
                .and_then(parse_pins)
            {
                Ok(set) => PinMode::Enforced(set),
                Err(e) => PinMode::Broken(format!("{}: {e:#}", self.path.display())),
            },
        });
        match m.as_ref() {
            PinMode::Unpinned => eprintln!(
                "panoptikon-gw serve: no {}: client keys are not pinned (CA and CN only)",
                self.path.display()
            ),
            PinMode::Enforced(set) => eprintln!(
                "panoptikon-gw serve: {} loaded: {} pinned client key(s)",
                self.path.display(),
                set.len()
            ),
            PinMode::Broken(e) => {
                eprintln!("panoptikon-gw serve: refusing every client: {e}")
            }
        }
        *cache = Some((read, m.clone()));
        m
    }

    /// Fail fast at startup on a pin file that cannot be used.
    pub fn check(&self) -> Result<()> {
        match self.mode().as_ref() {
            PinMode::Broken(e) => Err(anyhow!("{e}")),
            _ => Ok(()),
        }
    }

    /// Whether a client with this CN and key pin may make a request.
    pub fn allows(&self, cn: Option<&str>, pin: Option<&str>) -> bool {
        match self.mode().as_ref() {
            PinMode::Unpinned => true,
            PinMode::Enforced(set) => match (cn, pin) {
                (Some(cn), Some(pin)) => set.contains(&(cn.to_string(), pin.to_string())),
                _ => false,
            },
            PinMode::Broken(_) => false,
        }
    }
}

// ---------------------------------------------------------------- server

/// Listener material: the rustls config and the client pin file.
pub struct Tls {
    pub config: Arc<ServerConfig>,
    pub pins: Arc<ClientPins>,
}

/// Server config from `<dir>/{ca.crt,server.crt,server.key}` plus the
/// optional `<dir>/clients.pins`. `ca.crt` may hold several CAs (overlap
/// during CA rotation).
pub fn server_config(dir: &Path) -> Result<Tls> {
    let pins = Arc::new(ClientPins::new(dir.join(pki::CLIENT_PINS)));
    pins.check()?;
    Ok(Tls {
        config: rustls_config(dir)?,
        pins,
    })
}

fn rustls_config(dir: &Path) -> Result<Arc<ServerConfig>> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = RootCertStore::empty();
    for c in certs(&dir.join(pki::CA_CERT))? {
        roots.add(c).context("adding the API CA")?;
    }
    let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .context("client certificate verifier")?;
    let key_path = dir.join(pki::SERVER_KEY);
    let key = PrivateKeyDer::from_pem_file(&key_path)
        .with_context(|| format!("reading {}", key_path.display()))?;
    let mut cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(verifier)
        .with_single_cert(certs(&dir.join(pki::SERVER_CERT))?, key)
        .context("server certificate and key")?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}

/// Accept TLS connections on `listener` until `shutdown` resolves.
pub async fn serve(
    listener: TcpListener,
    tls: Tls,
    app: Router,
    shutdown: impl Future<Output = ()>,
) -> Result<()> {
    let acceptor = TlsAcceptor::from(tls.config);
    let pins = tls.pins;
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
    tokio::pin!(shutdown);
    loop {
        let (tcp, _addr) = tokio::select! {
            r = listener.accept() => match r {
                Ok(x) => x,
                Err(e) => {
                    eprintln!("panoptikon-gw serve: accept: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
            _ = &mut shutdown => return Ok(()),
        };
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            drop(tcp);
            continue;
        };
        let acceptor = acceptor.clone();
        let app = app.clone();
        let pins = pins.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let tls =
                match tokio::time::timeout(Duration::from_secs(10), acceptor.accept(tcp)).await {
                    Ok(Ok(s)) => s,
                    // No certificate, wrong CA, bad handshake, or too slow.
                    _ => return,
                };
            let leaf = tls.get_ref().1.peer_certificates().and_then(|c| c.first());
            let cn = leaf.and_then(|c| pki::common_name(c.as_ref()));
            let pin = leaf.and_then(|c| pki::spki_pin(c.as_ref()));
            let check = {
                let cn = cn.clone();
                move |req: Request, next: Next| {
                    let ok = pins.allows(cn.as_deref(), pin.as_deref());
                    if !ok {
                        eprintln!(
                            "panoptikon-gw serve: refused CN {:?} key {}: not pinned",
                            cn.as_deref().unwrap_or_default(),
                            pin.as_deref().unwrap_or("(unreadable)")
                        );
                    }
                    async move {
                        if ok {
                            next.run(req).await
                        } else {
                            key_not_pinned()
                        }
                    }
                }
            };
            let app = app
                .layer(Extension(Peer { cn }))
                .layer(axum::middleware::from_fn(check));
            let svc = TowerToHyperService::new(app);
            let conn = hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(30))
                .serve_connection(TokioIo::new(tls), svc);
            let _ = conn.await;
        });
    }
}

fn key_not_pinned() -> Response {
    ApiError(StoreError::new(
        403,
        "client_key_not_pinned",
        "client certificate key is not pinned for its CN",
    ))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIN_A: &str = "sha256/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
    const PIN_B: &str = "sha256/BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA=";

    #[test]
    fn pin_file_syntax() {
        let set = parse_pins(&format!(
            "# header\n\ncontroller {PIN_A}  # current\ncontroller {PIN_B}\n"
        ))
        .unwrap();
        assert_eq!(set.len(), 2);
        for bad in [
            "controller".to_string(),
            format!("controller {PIN_A} extra"),
            format!("bad cn {PIN_A}"),
            "controller sha256/short".to_string(),
            "controller md5/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_string(),
        ] {
            assert!(parse_pins(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn pins_follow_the_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(pki::CLIENT_PINS);
        let pins = ClientPins::new(path.clone());
        // No file: CA + CN only.
        assert!(pins.allows(Some("controller"), Some(PIN_A)));
        assert!(pins.allows(Some("controller"), None));
        std::fs::write(&path, format!("controller {PIN_A}\n")).unwrap();
        assert!(pins.allows(Some("controller"), Some(PIN_A)));
        assert!(!pins.allows(Some("controller"), Some(PIN_B)));
        assert!(!pins.allows(Some("other"), Some(PIN_A)), "pins are per CN");
        assert!(!pins.allows(None, None));
        // In-place edit of the same length: the next check sees it.
        std::fs::write(&path, format!("controller {PIN_B}\n")).unwrap();
        assert!(!pins.allows(Some("controller"), Some(PIN_A)));
        assert!(pins.allows(Some("controller"), Some(PIN_B)));
        // A broken file trusts nobody and fails startup.
        std::fs::write(&path, "controller nonsense\n").unwrap();
        assert!(!pins.allows(Some("controller"), Some(PIN_B)));
        assert!(pins.check().is_err());
        // An empty file is enforced and trusts nobody.
        std::fs::write(&path, "").unwrap();
        assert!(pins.check().is_ok());
        assert!(!pins.allows(Some("controller"), Some(PIN_B)));
    }
}
