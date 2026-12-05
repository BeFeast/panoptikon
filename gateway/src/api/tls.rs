//! HTTPS with mandatory client certificates (rustls, ring provider).
//!
//! The TLS layer rejects clients without a certificate or with one not
//! signed by the API CA. The subject CN of the accepted certificate is
//! attached to every request ([`Peer`]); the router refuses CNs outside the
//! allow-list with 403.
//!
//! Per-client key pins ([`ClientPins`], `<tls dir>/clients.pins`) revoke a
//! single client key without touching the CA or other clients: once pinning
//! is in effect, every request must come from a key pinned under its CN.
//! Changes are seen on the next request, including on connections that are
//! already open, and pinning fails closed (see [`ClientPins`]).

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

/// Largest accepted `clients.pins` (a few hundred clients).
pub const MAX_PIN_FILE: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
enum PinMode {
    /// Pinning was never enabled: CA + CN only (the v1.1 behaviour).
    Unpinned,
    Enforced(BTreeSet<(String, String)>),
    /// Pinning is required but the pins cannot be used: nobody is trusted.
    Broken(String),
}

/// What a `stat` of the pin file says; the file is re-read only when this
/// changes (or while its timestamps are too recent to tell edits apart).
type Stamp = (u64, u64, u64, i64, i64, i64, i64);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Probe {
    marker: bool,
    file: std::result::Result<Option<Stamp>, String>,
}

#[derive(Default)]
struct PinState {
    cached: Option<(Probe, Arc<PinMode>)>,
    /// Pinning has been in effect in this process (marker seen or pins
    /// loaded). From then on a missing file fails closed until restart.
    sticky: bool,
    logged: Option<String>,
}

/// The client pin file `clients.pins` and its marker
/// `clients.pins.required`.
///
/// - The marker makes pinning durable: while it exists, a missing,
///   unreadable or malformed pin file refuses every client, also after a
///   restart. `pki pins-install` writes both; `pki pins-disable` plus a
///   restart is the only way back to CA + CN.
/// - Without the marker, pins found at runtime are enforced and pinning
///   stays in effect for the rest of the process, so removing the file never
///   reopens access. Startup refuses a pin file without its marker.
/// - Each request costs two `stat` calls; the file itself (regular files of
///   at most [`MAX_PIN_FILE`] bytes only) is read when its metadata changes.
pub struct ClientPins {
    path: PathBuf,
    marker: PathBuf,
    state: Mutex<PinState>,
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

/// Open without blocking (a FIFO in place of the file must not hang a
/// worker), then require a regular file within the size cap.
fn read_pin_file(path: &Path) -> std::result::Result<Option<Vec<u8>>, String> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt;
    let shown = path.display();
    let f = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{shown}: {e}")),
    };
    let m = f.metadata().map_err(|e| format!("{shown}: {e}"))?;
    if !m.is_file() {
        return Err(format!("{shown}: not a regular file"));
    }
    let mut buf = Vec::new();
    f.take(MAX_PIN_FILE + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("{shown}: {e}"))?;
    if buf.len() as u64 > MAX_PIN_FILE {
        return Err(format!("{shown}: larger than {MAX_PIN_FILE} bytes"));
    }
    Ok(Some(buf))
}

fn parse_pin_bytes(
    path: &Path,
    b: &[u8],
) -> std::result::Result<BTreeSet<(String, String)>, String> {
    std::str::from_utf8(b)
        .map_err(anyhow::Error::from)
        .and_then(parse_pins)
        .map_err(|e| format!("{}: {e:#}", path.display()))
}

impl ClientPins {
    pub fn new(path: PathBuf) -> Self {
        let mut marker = path.clone().into_os_string();
        marker.push(".required");
        ClientPins {
            path,
            marker: PathBuf::from(marker),
            state: Mutex::new(PinState::default()),
        }
    }

    fn probe(&self) -> (Probe, bool) {
        use std::os::unix::fs::MetadataExt;
        // An error other than "no marker" counts as a marker (fail closed).
        let marker = !matches!(
            std::fs::symlink_metadata(&self.marker),
            Err(ref e) if e.kind() == std::io::ErrorKind::NotFound
        );
        let mut recent = false;
        let file = match std::fs::metadata(&self.path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", self.path.display())),
            Ok(m) if !m.is_file() => Err(format!("{}: not a regular file", self.path.display())),
            Ok(m) if m.len() > MAX_PIN_FILE => Err(format!(
                "{}: larger than {MAX_PIN_FILE} bytes",
                self.path.display()
            )),
            Ok(m) => {
                // Timestamps are coarse: an edit within the same tick keeps
                // them. Re-read while the file changed in the last seconds.
                recent = now_secs() - m.mtime().max(m.ctime()) <= 2;
                Ok(Some((
                    m.dev(),
                    m.ino(),
                    m.size(),
                    m.mtime(),
                    m.mtime_nsec(),
                    m.ctime(),
                    m.ctime_nsec(),
                )))
            }
        };
        (Probe { marker, file }, recent)
    }

    fn mode(&self) -> Arc<PinMode> {
        let (probe, recent) = self.probe();
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if !recent {
            if let Some((p, m)) = st.cached.as_ref() {
                if *p == probe {
                    return m.clone();
                }
            }
        }
        if probe.marker {
            st.sticky = true;
        }
        let mode = match &probe.file {
            Err(e) => PinMode::Broken(e.clone()),
            Ok(None) if probe.marker => PinMode::Broken(format!(
                "{} is missing and {} requires pinning",
                self.path.display(),
                self.marker.display()
            )),
            Ok(None) if st.sticky => PinMode::Broken(format!(
                "{} was removed while pinning was in effect (restore it with `pki pins-install`, or leave pinning with `pki pins-disable` and a restart)",
                self.path.display()
            )),
            Ok(None) => PinMode::Unpinned,
            Ok(Some(_)) => match read_pin_file(&self.path)
                .and_then(|b| match b {
                    Some(b) => parse_pin_bytes(&self.path, &b),
                    None => Err(format!("{} vanished while reading", self.path.display())),
                }) {
                Ok(set) => {
                    st.sticky = true;
                    PinMode::Enforced(set)
                }
                Err(e) => PinMode::Broken(e),
            },
        };
        let line = match &mode {
            PinMode::Unpinned => format!(
                "no {}: client keys are not pinned (CA and CN only)",
                self.path.display()
            ),
            PinMode::Enforced(set) => format!(
                "{} loaded: {} pinned client key(s){}",
                self.path.display(),
                set.len(),
                if probe.marker {
                    ""
                } else {
                    " (no marker yet: run `pki pins-install` to keep pinning across restarts)"
                }
            ),
            PinMode::Broken(e) => format!("refusing every client: {e}"),
        };
        if st.logged.as_deref() != Some(&line) {
            eprintln!("panoptikon-gw serve: {line}");
            st.logged = Some(line);
        }
        let mode = Arc::new(mode);
        st.cached = Some((probe, mode.clone()));
        mode
    }

    /// Startup: refuse unusable pins, and a pin file without its marker
    /// (pinning that would silently end when the file goes away).
    pub fn check(&self) -> Result<()> {
        let mode = self.mode();
        if let PinMode::Broken(e) = mode.as_ref() {
            bail!("{e}");
        }
        if matches!(mode.as_ref(), PinMode::Enforced(_)) && !self.probe().0.marker {
            bail!(
                "{} exists without {}: install the pins with `panoptikon-gw pki pins-install`",
                self.path.display(),
                self.marker.display()
            );
        }
        Ok(())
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

fn sync_dir(dir: &Path) -> Result<()> {
    std::fs::File::open(dir)
        .and_then(|d| d.sync_all())
        .with_context(|| format!("syncing {}", dir.display()))
}

/// `pki pins-install`: validate `from`, replace `<dir>/clients.pins`
/// atomically (rename) and make pinning durable with the marker. Refuses an
/// empty pin set (it would lock every client out). Returns the pin count.
pub fn install_pins(dir: &Path, from: &Path) -> Result<usize> {
    let bytes = read_pin_file(from)
        .map_err(|e| anyhow!(e))?
        .ok_or_else(|| anyhow!("{} does not exist", from.display()))?;
    let set = parse_pin_bytes(from, &bytes).map_err(|e| anyhow!(e))?;
    if set.is_empty() {
        bail!(
            "{} holds no pins; that would refuse every client",
            from.display()
        );
    }
    let mut tmp = tempfile::Builder::new()
        .prefix(".clients.pins.")
        .tempfile_in(dir)
        .with_context(|| format!("creating a temporary file in {}", dir.display()))?;
    {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o644))?;
    }
    let pins = dir.join(pki::CLIENT_PINS);
    tmp.persist(&pins)
        .with_context(|| format!("replacing {}", pins.display()))?;
    sync_dir(dir)?;
    let marker = dir.join(pki::CLIENT_PINS_REQUIRED);
    if !marker.exists() {
        std::fs::write(
            &marker,
            "# panoptikon-gw: client key pinning is required; a missing clients.pins refuses every client.\n# Leave pinning only with `panoptikon-gw pki pins-disable` and a service restart.\n",
        )
        .with_context(|| format!("writing {}", marker.display()))?;
        sync_dir(dir)?;
    }
    Ok(set.len())
}

/// `pki pins-disable`: remove the marker and the pin file. The running
/// server keeps refusing every client until it is restarted.
pub fn disable_pins(dir: &Path) -> Result<()> {
    for name in [pki::CLIENT_PINS_REQUIRED, pki::CLIENT_PINS] {
        match std::fs::remove_file(dir.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("removing {name}")),
        }
    }
    sync_dir(dir)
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
    let tls = server_config_unchecked(dir)?;
    tls.pins.check()?;
    Ok(tls)
}

/// [`server_config`] without the startup check of the pin file (tests: the
/// request path must fail closed on its own).
#[doc(hidden)]
pub fn server_config_unchecked(dir: &Path) -> Result<Tls> {
    Ok(Tls {
        config: rustls_config(dir)?,
        pins: Arc::new(ClientPins::new(dir.join(pki::CLIENT_PINS))),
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

    fn pins_in(dir: &Path) -> ClientPins {
        ClientPins::new(dir.join(pki::CLIENT_PINS))
    }

    #[test]
    fn pins_follow_the_file_and_never_fall_back() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(pki::CLIENT_PINS);
        let pins = pins_in(tmp.path());
        // Never enabled: CA + CN only.
        assert!(pins.allows(Some("controller"), Some(PIN_A)));
        assert!(pins.allows(Some("controller"), None));
        assert!(pins.check().is_ok());
        std::fs::write(&path, format!("controller {PIN_A}\n")).unwrap();
        assert!(pins.allows(Some("controller"), Some(PIN_A)));
        assert!(!pins.allows(Some("controller"), Some(PIN_B)));
        assert!(!pins.allows(Some("other"), Some(PIN_A)), "pins are per CN");
        assert!(!pins.allows(None, None));
        // Startup refuses pins without the marker.
        assert!(pins_in(tmp.path()).check().is_err());
        // In-place edit of the same length: the next check sees it.
        std::fs::write(&path, format!("controller {PIN_B}\n")).unwrap();
        assert!(!pins.allows(Some("controller"), Some(PIN_A)));
        assert!(pins.allows(Some("controller"), Some(PIN_B)));
        // A broken file trusts nobody.
        std::fs::write(&path, "controller nonsense\n").unwrap();
        assert!(!pins.allows(Some("controller"), Some(PIN_B)));
        assert!(pins.check().is_err());
        // An empty file is enforced and trusts nobody.
        std::fs::write(&path, "").unwrap();
        assert!(!pins.allows(Some("controller"), Some(PIN_B)));
        // Removing the file after pinning took effect does not reopen access.
        std::fs::remove_file(&path).unwrap();
        assert!(!pins.allows(Some("controller"), Some(PIN_B)));
        assert!(!pins.allows(Some("controller"), None));
        assert!(pins.check().is_err());
    }

    #[test]
    fn marker_keeps_pinning_across_restarts_until_disabled() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("api");
        std::fs::create_dir(&dir).unwrap();
        let src = tmp.path().join("new.pins");
        std::fs::write(&src, "# nothing\n").unwrap();
        assert!(install_pins(&dir, &src).is_err(), "empty pin set refused");
        std::fs::write(&src, "controller nonsense\n").unwrap();
        assert!(install_pins(&dir, &src).is_err(), "invalid pins refused");
        assert!(!dir.join(pki::CLIENT_PINS).exists());
        std::fs::write(&src, format!("controller {PIN_A}\n")).unwrap();
        assert_eq!(install_pins(&dir, &src).unwrap(), 1);
        assert!(dir.join(pki::CLIENT_PINS_REQUIRED).exists());
        let pins = pins_in(&dir);
        assert!(pins.check().is_ok());
        assert!(pins.allows(Some("controller"), Some(PIN_A)));
        assert!(!pins.allows(Some("controller"), Some(PIN_B)));

        // The file goes away, then the service restarts: still closed.
        std::fs::remove_file(dir.join(pki::CLIENT_PINS)).unwrap();
        assert!(!pins.allows(Some("controller"), Some(PIN_A)));
        let restarted = pins_in(&dir);
        assert!(!restarted.allows(Some("controller"), Some(PIN_A)));
        assert!(!restarted.allows(Some("controller"), None));
        assert!(restarted.check().is_err());

        // Reinstall restores service without a restart.
        assert_eq!(install_pins(&dir, &src).unwrap(), 1);
        assert!(restarted.allows(Some("controller"), Some(PIN_A)));

        // Leaving pinning: disable, and the running process stays closed;
        // only a restart returns to CA + CN.
        disable_pins(&dir).unwrap();
        assert!(!restarted.allows(Some("controller"), Some(PIN_A)));
        let fresh = pins_in(&dir);
        assert!(fresh.check().is_ok());
        assert!(fresh.allows(Some("controller"), Some(PIN_B)));
    }

    #[test]
    fn special_and_oversized_files_fail_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(pki::CLIENT_PINS);
        let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
        let pins = pins_in(tmp.path());
        // Does not block on the FIFO and refuses everyone.
        assert!(!pins.allows(Some("controller"), Some(PIN_A)));
        assert!(pins.check().is_err());
        assert!(read_pin_file(&path).is_err());
        std::fs::remove_file(&path).unwrap();
        let line = format!("controller {PIN_A}\n");
        std::fs::write(&path, line.repeat((MAX_PIN_FILE as usize) / line.len() + 1)).unwrap();
        assert!(!pins.allows(Some("controller"), Some(PIN_A)));
        assert!(pins.check().is_err());
    }
}
