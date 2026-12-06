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
use axum::Router;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

use super::Peer;
use crate::pki;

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

/// Where the pins live: `clients.pins` in the API TLS directory, and the
/// enforcement marker in the gateway's state directory
/// (`var/lib/panoptikon-gw/pins-enforced` under the root), outside the TLS
/// directory, so restoring or replacing that directory cannot silently turn
/// enforcement off.
#[derive(Debug, Clone)]
pub struct PinPaths {
    pub pins: PathBuf,
    pub marker: PathBuf,
    /// Revoked SPKI pins (`clients.pins.revoked`), refused by `pins-install`.
    pub revoked: PathBuf,
}

impl PinPaths {
    pub fn new(tls_dir: &Path, root: &Path) -> Self {
        PinPaths {
            pins: tls_dir.join(pki::CLIENT_PINS),
            marker: root.join(pki::PINS_ENFORCED_REL),
            revoked: tls_dir.join(pki::CLIENT_PINS_REVOKED),
        }
    }
}

/// The client pin file and its enforcement marker ([`PinPaths`]).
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
pub(crate) fn read_pin_file(path: &Path) -> std::result::Result<Option<Vec<u8>>, String> {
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

pub(crate) fn parse_pin_bytes(
    path: &Path,
    b: &[u8],
) -> std::result::Result<BTreeSet<(String, String)>, String> {
    std::str::from_utf8(b)
        .map_err(anyhow::Error::from)
        .and_then(parse_pins)
        .map_err(|e| format!("{}: {e:#}", path.display()))
}

impl ClientPins {
    pub fn new(paths: PinPaths) -> Self {
        ClientPins {
            path: paths.pins,
            marker: paths.marker,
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
            PinMode::Enforced(set) if set.is_empty() => format!(
                "{} holds no pins: every client key is revoked (deny-all)",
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

pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    std::fs::File::open(dir)
        .and_then(|d| d.sync_all())
        .with_context(|| format!("syncing {}", dir.display()))
}

/// Exclusive lock held by every command that changes the pins (install,
/// revoke, revoke-all, disable) for its whole read-modify-write, so two
/// concurrent changes cannot overwrite each other.
fn open_pins_lock_file(paths: &PinPaths) -> Result<(PathBuf, std::fs::File)> {
    let dir = paths
        .pins
        .parent()
        .ok_or_else(|| anyhow!("{} has no directory", paths.pins.display()))?;
    let path = dir.join(".clients.pins.lock");
    let f = {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        // Not left to the umask, also for a file created earlier.
        f.set_permissions(std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("setting the mode of {}", path.display()))?;
        f
    };
    Ok((path, f))
}

fn pins_write_lock(paths: &PinPaths) -> Result<std::fs::File> {
    let (path, f) = open_pins_lock_file(paths)?;
    f.lock()
        .with_context(|| format!("locking {}", path.display()))?;
    Ok(f)
}

pub(crate) fn try_pins_write_lock(paths: &PinPaths) -> Result<Option<std::fs::File>> {
    let (path, f) = open_pins_lock_file(paths)?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("locking {}", path.display()))
        }
    }
}

/// A key may be pinned under one CN only: revoking it by key must not leave
/// it valid under another name.
pub(crate) fn check_unique_keys(set: &BTreeSet<(String, String)>, what: &str) -> Result<()> {
    let mut owner: std::collections::BTreeMap<&str, &str> = Default::default();
    for (cn, pin) in set {
        if let Some(other) = owner.insert(pin.as_str(), cn.as_str()) {
            if other != cn {
                bail!("{what}: key {pin} is pinned under both {other:?} and {cn:?}");
            }
        }
    }
    Ok(())
}

/// `pki pins-list`: the installed `clients.pins` as one read (`None`
/// without a file). Only regular files of at most [`MAX_PIN_FILE`] bytes are
/// read, without blocking.
pub fn list_pins(paths: &PinPaths) -> Result<Option<String>> {
    match read_pin_file(&paths.pins).map_err(|e| anyhow!(e))? {
        Some(b) => Ok(Some(
            String::from_utf8(b).context("clients.pins is not UTF-8")?,
        )),
        None => Ok(None),
    }
}

/// `pki pins-install`: **add** pins (`<cn> sha256/<base64>` lines, from
/// `--pin` and/or `--from`) to `clients.pins` and make pinning durable with
/// the marker. It never replaces the list: a pin is only ever removed by
/// `pins-revoke`/`pins-revoke-all`, so installing from an old copy cannot
/// bring back a key revoked since. Adding a pin that is already there is a
/// no-op. A key on the revoked list ([`PinPaths::revoked`]) is refused, and
/// then nothing is added (all or nothing), so a batch file prepared before a
/// revoke cannot bring the key back either. Everything runs under the pins
/// lock; the result is validated (one CN per key, size limit) before the
/// rename. Returns the number of pins added and the total.
pub fn install_pins(
    paths: &PinPaths,
    from: Option<&Path>,
    lines: &[String],
) -> Result<(usize, usize)> {
    let _lock = pins_write_lock(paths)?;
    let mut text = String::new();
    if let Some(from) = from {
        let bytes = read_pin_file(from)
            .map_err(|e| anyhow!(e))?
            .ok_or_else(|| anyhow!("{} does not exist", from.display()))?;
        text.push_str(&String::from_utf8(bytes).context("the pin file is not UTF-8")?);
        text.push('\n');
    }
    for l in lines {
        text.push_str(l);
        text.push('\n');
    }
    let adding = parse_pins(&text).context("the pins to add")?;
    if adding.is_empty() {
        bail!("no pins to add (give --pin \"<cn> sha256/<base64>\" or --from FILE)");
    }
    check_unique_keys(&adding, "the pins to add")?;
    let (_, revoked) = read_revoked(paths)?;
    let refused: Vec<String> = adding
        .iter()
        .filter(|(_, pin)| revoked.contains(pin))
        .map(|(cn, pin)| format!("{pin} ({cn})"))
        .collect();
    if !refused.is_empty() {
        bail!(
            "revoked key(s) {}; nothing added. Re-enable a key deliberately with `pki pins-unrevoke --spki <pin>` first",
            refused.join(", ")
        );
    }
    let current_text = match read_pin_file(&paths.pins).map_err(|e| anyhow!(e))? {
        Some(b) => String::from_utf8(b).context("clients.pins is not UTF-8")?,
        None => String::new(),
    };
    let current = parse_pins(&current_text).with_context(|| {
        format!(
            "{} does not parse; fix it with `pki pins-revoke-all`, then add the pins again",
            paths.pins.display()
        )
    })?;
    let mut new_text = current_text.clone();
    if !new_text.is_empty() && !new_text.ends_with('\n') {
        new_text.push('\n');
    }
    let mut added = 0;
    for (cn, pin) in &adding {
        if current.contains(&(cn.clone(), pin.clone())) {
            continue;
        }
        if let Some((other, _)) = current.iter().find(|(_, p)| p == pin) {
            bail!(
                "key {pin} is already pinned under {other:?}; revoke it first to move it to {cn:?}"
            );
        }
        new_text.push_str(&format!("{cn} {pin}\n"));
        added += 1;
    }
    let total = current.len() + added;
    if added > 0 || !paths.marker.exists() {
        write_pins_file(paths, new_text.as_bytes())?;
    }
    Ok((added, total))
}

/// `pki pins-revoke --spki PIN`: remove every entry of that key from the
/// installed `clients.pins`, under any CN, and keep the rest of the file
/// (comments included), and add it to the revoked list. Returns the CNs it
/// was removed from. Refuses an unknown key, a pin file that does not exist
/// or does not parse, and a revoked list it cannot extend.
pub fn revoke_pin(paths: &PinPaths, spki: &str) -> Result<Vec<String>> {
    if !pki::is_spki_pin(spki) {
        bail!("{spki:?} is not sha256/<base64 of 32 bytes>");
    }
    let _lock = pins_write_lock(paths)?;
    let bytes = read_pin_file(&paths.pins)
        .map_err(|e| anyhow!(e))?
        .ok_or_else(|| {
            anyhow!(
                "{} does not exist: pinning is not enabled (`pki pins-install` first)",
                paths.pins.display()
            )
        })?;
    parse_pin_bytes(&paths.pins, &bytes).map_err(|e| anyhow!(e))?;
    let text = String::from_utf8(bytes)?;
    let mut kept = String::new();
    let mut removed = Vec::new();
    for line in text.lines() {
        let body = line.split('#').next().unwrap_or_default();
        let mut f = body.split_whitespace();
        match (f.next(), f.next()) {
            (Some(cn), Some(pin)) if pin == spki => removed.push(cn.to_string()),
            _ => {
                kept.push_str(line);
                kept.push('\n');
            }
        }
    }
    if removed.is_empty() {
        bail!("{spki} is not pinned in {}", paths.pins.display());
    }
    // On the revoked list first: if the pin file write then fails, the key
    // is still pinned but can no longer be re-added, and a retry finishes.
    add_revoked(paths, &[spki])?;
    // A note about the revocation, only while it keeps the file within the
    // size limit (removing lines never grows it).
    let note = format!(
        "# {spki} revoked by `panoptikon-gw pki pins-revoke` (unix time {})\n",
        now_secs()
    );
    if (kept.len() + note.len()) as u64 <= MAX_PIN_FILE {
        kept.push_str(&note);
    }
    write_pins_file(paths, kept.as_bytes())?;
    Ok(removed)
}

/// `pki pins-revoke-all`: emergency deny-all. Installs a valid, empty pin
/// set and the marker: every client key is refused from the next request on
/// (open connections included) and after restarts, `serve` still starts,
/// and a later `pins-install` of a new key restores access without a
/// restart. The keys of a readable pin file go on the revoked list first.
/// Deny-all always happens: a pin file that does not parse, or a revoked
/// list that cannot be extended, only adds a warning to the result.
/// Returns the number of keys put on the revoked list and the warning.
pub fn revoke_all_pins(paths: &PinPaths) -> Result<(usize, Option<String>)> {
    let text = format!(
        "# deny-all: every client key revoked by `panoptikon-gw pki pins-revoke-all` (unix time {}).\n# Restore access with `panoptikon-gw pki pins-install` of a new key.\n",
        now_secs()
    );
    let _lock = pins_write_lock(paths)?;
    let listed = read_pin_file(&paths.pins)
        .and_then(|b| match b {
            Some(b) => parse_pin_bytes(&paths.pins, &b),
            None => Ok(BTreeSet::new()),
        })
        .map_err(|e| anyhow!(e))
        .and_then(|set| {
            let keys: BTreeSet<&str> = set.iter().map(|(_, p)| p.as_str()).collect();
            add_revoked(paths, &keys.iter().copied().collect::<Vec<_>>())?;
            Ok(keys.len())
        });
    write_pins_file(paths, text.as_bytes())?;
    Ok(match listed {
        Ok(n) => (n, None),
        Err(e) => (
            0,
            Some(format!(
                "the old keys are not on the revoked list ({e:#}); never add them back"
            )),
        ),
    })
}

/// `pki pins-unrevoke --spki PIN`: take a key off the revoked list (the
/// rare deliberate re-enable), under the pins lock. It does not pin the key;
/// `pins-install` does that afterwards. Refuses a key that is not listed.
pub fn unrevoke_pin(paths: &PinPaths, spki: &str) -> Result<()> {
    if !pki::is_spki_pin(spki) {
        bail!("{spki:?} is not sha256/<base64 of 32 bytes>");
    }
    let _lock = pins_write_lock(paths)?;
    let (text, set) = read_revoked(paths)?;
    if !set.contains(spki) {
        bail!("{spki} is not on {}", paths.revoked.display());
    }
    let mut kept = String::new();
    for line in text.lines() {
        if line.split('#').next().unwrap_or_default().trim() != spki {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    replace_small_file(&paths.revoked, kept.as_bytes(), 0o600)
}

/// Parse the revoked list: one `sha256/<base64>` per line; blank lines and
/// text after `#` are ignored.
pub(crate) fn parse_revoked(text: &str) -> Result<BTreeSet<String>> {
    let mut set = BTreeSet::new();
    for (n, line) in text.lines().enumerate() {
        let body = line.split('#').next().unwrap_or_default().trim();
        if body.is_empty() {
            continue;
        }
        if !pki::is_spki_pin(body) {
            bail!(
                "line {}: {body:?} is not sha256/<base64 of 32 bytes>",
                n + 1
            );
        }
        set.insert(body.to_string());
    }
    Ok(set)
}

/// The revoked list, read like `clients.pins` (regular file of at most
/// [`MAX_PIN_FILE`] bytes, without blocking); empty when there is no file.
/// A list that cannot be read or parsed is an error (fail closed). Callers
/// hold [`pins_write_lock`].
pub(crate) fn read_revoked(paths: &PinPaths) -> Result<(String, BTreeSet<String>)> {
    let shown = paths.revoked.display();
    let text = match read_pin_file(&paths.revoked).map_err(|e| anyhow!(e))? {
        Some(b) => String::from_utf8(b).with_context(|| format!("{shown} is not UTF-8"))?,
        None => String::new(),
    };
    let set = parse_revoked(&text).with_context(|| format!("{shown} does not parse"))?;
    Ok((text, set))
}

/// Append keys to the revoked list (those already there are skipped), within
/// [`MAX_PIN_FILE`]. Callers hold [`pins_write_lock`].
fn add_revoked(paths: &PinPaths, spkis: &[&str]) -> Result<()> {
    let (mut text, set) = read_revoked(paths)?;
    let new: BTreeSet<&str> = spkis
        .iter()
        .copied()
        .filter(|s| !set.contains(*s))
        .collect();
    if new.is_empty() {
        return Ok(());
    }
    if text.is_empty() {
        text.push_str("# Revoked client key pins: `pki pins-install` refuses them.\n# Re-enable one only deliberately: `panoptikon-gw pki pins-unrevoke --spki <pin>`.\n");
    }
    if !text.ends_with('\n') {
        text.push('\n');
    }
    for s in new {
        text.push_str(s);
        text.push('\n');
    }
    if text.len() as u64 > MAX_PIN_FILE {
        bail!(
            "{} would exceed {MAX_PIN_FILE} bytes; nothing changed (take keys that can never return off it with `pki pins-unrevoke`)",
            paths.revoked.display()
        );
    }
    replace_small_file(&paths.revoked, text.as_bytes(), 0o600)
}

/// Replace `path` with `bytes` in one rename (file and directory synced).
pub(crate) fn replace_small_file(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| anyhow!("{} has no directory", path.display()))?;
    let name = path
        .file_name()
        .ok_or_else(|| anyhow!("{} has no file name", path.display()))?;
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!(".{}.", name.to_string_lossy()))
        .tempfile_in(dir)
        .with_context(|| format!("creating a temporary file in {}", dir.display()))?;
    {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;
        tmp.write_all(bytes)?;
        tmp.as_file().sync_all()?;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    tmp.persist(path)
        .with_context(|| format!("replacing {}", path.display()))?;
    sync_dir(dir)
}

/// Replace `clients.pins` atomically (rename), then make sure the marker
/// exists. The new content is checked first with the same parser and size
/// limit the API uses, so a command never installs a file the API would
/// refuse. Callers hold [`pins_write_lock`].
fn write_pins_file(paths: &PinPaths, bytes: &[u8]) -> Result<()> {
    if bytes.len() as u64 > MAX_PIN_FILE {
        bail!(
            "the new {} would be {} bytes, over the {MAX_PIN_FILE}-byte limit; nothing changed",
            paths.pins.display(),
            bytes.len()
        );
    }
    parse_pin_bytes(&paths.pins, bytes)
        .map_err(|e| anyhow!("the new pin file would not parse ({e}); nothing changed"))?;
    replace_small_file(&paths.pins, bytes, 0o644)?;
    if !paths.marker.exists() {
        let state_dir = paths
            .marker
            .parent()
            .ok_or_else(|| anyhow!("{} has no directory", paths.marker.display()))?;
        std::fs::create_dir_all(state_dir)
            .with_context(|| format!("creating {}", state_dir.display()))?;
        std::fs::write(
            &paths.marker,
            "# panoptikon-gw: client key pinning is enforced; a missing or broken clients.pins refuses every client.\n# Leave pinning only with `panoptikon-gw pki pins-disable` and a service restart.\n",
        )
        .with_context(|| format!("writing {}", paths.marker.display()))?;
        sync_dir(state_dir)?;
    }
    Ok(())
}

/// The server certificate chain and key, parsed from one byte buffer.
type ServerIdentity = (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>);

/// Certificate chain and key from PEM bytes, checked to form a usable pair.
pub(crate) fn identity_from_pem(
    cert_pem: &[u8],
    key_pem: &[u8],
    what: &str,
) -> Result<ServerIdentity> {
    let chain = CertificateDer::pem_slice_iter(cert_pem)
        .collect::<std::result::Result<Vec<_>, _>>()
        .with_context(|| format!("{what}: parsing the certificate chain"))?;
    if chain.is_empty() {
        bail!("{what}: no certificate");
    }
    let key = PrivateKeyDer::from_pem_slice(key_pem)
        .with_context(|| format!("{what}: reading the private key"))?;
    ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(chain.clone(), key.clone_key())
        .with_context(|| format!("{what}: certificate and key do not form a usable pair"))?;
    Ok((chain, key))
}

/// The server certificate and key the API starts with. `server.pem` (chain
/// and key in one file, written by `pki install-server`) wins; without it
/// the legacy pair `server.crt` + `server.key` is used. Each file is read
/// once, so the chain and key always come from the same generation.
fn server_identity(dir: &Path) -> Result<ServerIdentity> {
    let combined = dir.join(pki::SERVER_PEM);
    match std::fs::read(&combined) {
        Ok(pem) => identity_from_pem(&pem, &pem, &combined.display().to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let (crt, key) = (dir.join(pki::SERVER_CERT), dir.join(pki::SERVER_KEY));
            let cert_pem =
                std::fs::read(&crt).with_context(|| format!("reading {}", crt.display()))?;
            let key_pem =
                std::fs::read(&key).with_context(|| format!("reading {}", key.display()))?;
            identity_from_pem(
                &cert_pem,
                &key_pem,
                &format!("{} + {}", crt.display(), key.display()),
            )
        }
        Err(e) => Err(e).with_context(|| format!("reading {}", combined.display())),
    }
}

/// Does the leaf certificate's SAN cover `name` (an IP address or a DNS
/// name; `*.example` covers one label)?
pub(crate) fn san_covers(leaf: &CertificateDer<'_>, name: &str) -> Result<bool> {
    use x509_parser::extensions::GeneralName;
    let (_, cert) = x509_parser::parse_x509_certificate(leaf.as_ref())
        .map_err(|e| anyhow!("parsing the server certificate: {e}"))?;
    let Some(san) = cert
        .subject_alternative_name()
        .map_err(|e| anyhow!("reading the SAN: {e}"))?
    else {
        return Ok(false);
    };
    let want_ip: Option<std::net::IpAddr> = name.parse().ok();
    let want = name.trim_end_matches('.').to_ascii_lowercase();
    for g in &san.value.general_names {
        match (g, want_ip) {
            (GeneralName::IPAddress(b), Some(ip)) => {
                let got = match b.len() {
                    4 => <[u8; 4]>::try_from(*b).ok().map(std::net::IpAddr::from),
                    16 => <[u8; 16]>::try_from(*b).ok().map(std::net::IpAddr::from),
                    _ => None,
                };
                if got == Some(ip) {
                    return Ok(true);
                }
            }
            (GeneralName::DNSName(d), None) => {
                let d = d.trim_end_matches('.').to_ascii_lowercase();
                if d == want {
                    return Ok(true);
                }
                if let Some(suffix) = d.strip_prefix("*.") {
                    if want
                        .split_once('.')
                        .is_some_and(|(label, rest)| !label.is_empty() && rest == suffix)
                    {
                        return Ok(true);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(false)
}

/// `pki install-server`: install `<from>/server.crt` and `<from>/server.key`
/// as one file, `<tls_dir>/server.pem` (chain, then key).
///
/// - Each source is read once; the pair is checked on exactly those bytes,
///   rebuilt from the parsed chain and key, loaded back with the API's own
///   loader and written with a single rename (mode `0640`, group `key_gid`
///   set before any byte is written). A crash leaves the old or the new
///   identity, never a mix.
/// - `expected_names` (the gateway's API address or name) must all be
///   covered by the certificate's SAN. When none is given, the returned
///   warnings say that the SAN was not checked.
/// - The `server.pem` it replaces is kept as a new backup
///   `server.pem.prev.<UTC timestamp>` (never overwriting one; the newest
///   [`MAX_SERVER_BACKUPS`] are kept) for [`restore_previous_server`]. The
///   legacy `server.crt` + `server.key` are left in place, so the previous
///   binary (which reads only those) still starts after a rollback.
pub fn install_server(
    tls_dir: &Path,
    from: &Path,
    key_gid: Option<u32>,
    expected_names: &[String],
) -> Result<InstallReport> {
    install_server_with(tls_dir, from, key_gid, expected_names, |_| Ok(()))
}

/// [`install_server`] with a hook between writing the new `server.pem` and
/// switching it in (tests fail there, standing in for a crash).
fn install_server_with(
    tls_dir: &Path,
    from: &Path,
    key_gid: Option<u32>,
    expected_names: &[String],
    before_switch: impl FnOnce(&Path) -> Result<()>,
) -> Result<InstallReport> {
    let cert_path = from.join(pki::SERVER_CERT);
    let key_path = from.join(pki::SERVER_KEY);
    let cert_pem =
        std::fs::read(&cert_path).with_context(|| format!("reading {}", cert_path.display()))?;
    let key_pem =
        std::fs::read(&key_path).with_context(|| format!("reading {}", key_path.display()))?;
    let (chain, key) = identity_from_pem(&cert_pem, &key_pem, &from.display().to_string())?;
    let mut warnings = Vec::new();
    if expected_names.is_empty() {
        warnings.push(format!(
            "the gateway API name is not configured: the SAN of {} was NOT checked",
            cert_path.display()
        ));
    }
    for name in expected_names {
        if !san_covers(&chain[0], name)? {
            bail!(
                "{} does not cover {name:?} in its subject alternative names",
                cert_path.display()
            );
        }
    }
    // Rebuild the file from the parsed chain and the verified key only: any
    // other block in the inputs (an old key left in server.crt) is dropped,
    // so the loader cannot pick a different key than the one checked.
    let combined = assemble_identity(&chain, &key)?;
    let (loaded_chain, loaded_key) =
        identity_from_pem(&combined, &combined, "assembled server.pem")?;
    if loaded_chain != chain || loaded_key.secret_der() != key.secret_der() {
        bail!("assembled server.pem does not load back as the checked pair");
    }
    let current = tls_dir.join(pki::SERVER_PEM);
    let old = match std::fs::read(&current) {
        Ok(old) => Some(old),
        // First switch from the legacy pair: it stays in place
        // (`--restore-legacy`).
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("reading {}", current.display())),
    };
    // Back up the identity in use (synced, with the directory) BEFORE the
    // switch, unless a backup with the same bytes exists: an interrupted
    // run never leaves the old identity only in memory. Prune only after
    // the switch succeeded.
    let backup = match old.filter(|old| *old != combined) {
        Some(old) => Some(match existing_backup_with(tls_dir, &old)? {
            Some(name) => name,
            None => write_server_backup(tls_dir, &old, key_gid)?,
        }),
        None => None,
    };
    stage_and_switch(tls_dir, pki::SERVER_PEM, &combined, key_gid, before_switch)?;
    if backup.is_some() {
        prune_server_backups(tls_dir)?;
    }
    Ok(InstallReport { warnings, backup })
}

/// What `install-server` did: warnings to show loudly, and the backup that
/// holds the replaced `server.pem` (if there was one).
#[derive(Debug)]
pub struct InstallReport {
    pub warnings: Vec<String>,
    pub backup: Option<String>,
}

/// A backup whose bytes equal `bytes`, if any.
fn existing_backup_with(tls_dir: &Path, bytes: &[u8]) -> Result<Option<String>> {
    for name in server_backups(tls_dir)? {
        if std::fs::read(tls_dir.join(&name)).ok().as_deref() == Some(bytes) {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// Server identity backups kept in the TLS directory.
pub const MAX_SERVER_BACKUPS: usize = 5;

/// `server.pem.prev.<UTC timestamp>`; names sort by time.
fn server_backup_name() -> String {
    let t = time::OffsetDateTime::now_utc();
    format!(
        "{}{:04}{:02}{:02}T{:02}{:02}{:02}.{:09}Z",
        pki::SERVER_PEM_PREV_PREFIX,
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        t.nanosecond()
    )
}

/// Backup file names, oldest first.
pub fn server_backups(tls_dir: &Path) -> Result<Vec<String>> {
    let mut names: Vec<String> = std::fs::read_dir(tls_dir)
        .with_context(|| format!("listing {}", tls_dir.display()))?
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with(pki::SERVER_PEM_PREV_PREFIX))
        .collect();
    names.sort();
    Ok(names)
}

/// Write `bytes` as a new backup (never replacing an existing file), synced.
fn write_server_backup(tls_dir: &Path, bytes: &[u8], gid: Option<u32>) -> Result<String> {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt;
    for _ in 0..16 {
        let name = server_backup_name();
        let mut tmp = tempfile::Builder::new()
            .prefix(".server.")
            .tempfile_in(tls_dir)
            .with_context(|| format!("creating a temporary file in {}", tls_dir.display()))?;
        if let Some(gid) = gid {
            std::os::unix::fs::fchown(tmp.as_file(), None, Some(gid))
                .with_context(|| format!("setting group {gid} on the backup"))?;
        }
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o640))?;
        tmp.write_all(bytes)?;
        tmp.as_file().sync_all()?;
        match tmp.persist_noclobber(tls_dir.join(&name)) {
            Ok(_) => {
                sync_dir(tls_dir)?;
                return Ok(name);
            }
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.error).with_context(|| format!("writing {name}")),
        }
    }
    bail!("could not find a free backup name in {}", tls_dir.display())
}

/// Delete the oldest backups beyond [`MAX_SERVER_BACKUPS`] (called after the
/// new backup is synced). The newest backup that loads is never deleted, so
/// a working identity stays restorable even behind unusable ones.
fn prune_server_backups(tls_dir: &Path) -> Result<()> {
    let names = server_backups(tls_dir)?;
    if names.len() <= MAX_SERVER_BACKUPS {
        return Ok(());
    }
    let newest_good = names.iter().rev().find(|n| {
        std::fs::read(tls_dir.join(n))
            .ok()
            .is_some_and(|pem| identity_from_pem(&pem, &pem, n).is_ok())
    });
    let mut excess = names.len() - MAX_SERVER_BACKUPS;
    for old in &names {
        if excess == 0 {
            break;
        }
        if Some(old) == newest_good {
            continue;
        }
        std::fs::remove_file(tls_dir.join(old)).with_context(|| format!("removing {old}"))?;
        excess -= 1;
    }
    sync_dir(tls_dir)
}

/// Keep the current `server.pem` as `server.pem.undo` (hard link, same
/// owner and mode) before a restore replaces or removes it.
fn keep_undo(tls_dir: &Path) -> Result<()> {
    let undo = tls_dir.join(pki::SERVER_PEM_UNDO);
    match std::fs::remove_file(&undo) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).context("removing the old server.pem.undo"),
    }
    std::fs::hard_link(tls_dir.join(pki::SERVER_PEM), &undo)
        .context("keeping server.pem as server.pem.undo")
}

/// `pki install-server --restore-previous[=FILE]`: put a backup back as
/// `server.pem`: the newest `server.pem.prev.*`, or the one named (a file
/// name in the TLS directory). The backup is load-checked and kept; the
/// replaced `server.pem` is kept as `server.pem.undo`. Restoring the
/// identity already in use changes nothing, so a retry is harmless.
pub fn restore_previous_server(tls_dir: &Path, which: Option<&str>) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let name = match which {
        Some(w) => {
            let base = Path::new(w)
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| anyhow!("{w:?} is not a backup file name"))?
                .to_string();
            if !base.starts_with(pki::SERVER_PEM_PREV_PREFIX) {
                bail!("{base:?} is not a server.pem.prev.* backup");
            }
            base
        }
        None => server_backups(tls_dir)?.pop().ok_or_else(|| {
            anyhow!(
                "no server.pem.prev.* backup in {} (see --undo-restore and --restore-legacy)",
                tls_dir.display()
            )
        })?,
    };
    let backup = tls_dir.join(&name);
    let pem = std::fs::read(&backup).with_context(|| format!("reading {}", backup.display()))?;
    identity_from_pem(&pem, &pem, &backup.display().to_string())?;
    let current = tls_dir.join(pki::SERVER_PEM);
    if std::fs::read(&current).ok().as_deref() == Some(pem.as_slice()) {
        return Ok(format!("{name} is already in use; nothing changed"));
    }
    if current.exists() {
        keep_undo(tls_dir)?;
    }
    let gid = std::fs::metadata(&backup).ok().map(|m| m.gid());
    stage_and_switch(tls_dir, pki::SERVER_PEM, &pem, gid, |_| Ok(()))?;
    Ok(format!(
        "server.pem restored from {name} (the replaced one is server.pem.undo)"
    ))
}

/// `pki install-server --undo-restore`: put `server.pem.undo` back as
/// `server.pem` (load-checked).
pub fn undo_restore_server(tls_dir: &Path) -> Result<String> {
    let undo = tls_dir.join(pki::SERVER_PEM_UNDO);
    let pem = std::fs::read(&undo)
        .with_context(|| format!("reading {} (nothing to undo?)", undo.display()))?;
    identity_from_pem(&pem, &pem, &undo.display().to_string())?;
    std::fs::rename(&undo, tls_dir.join(pki::SERVER_PEM)).context("restoring server.pem.undo")?;
    sync_dir(tls_dir)?;
    Ok("server.pem.undo put back as server.pem".into())
}

/// `pki install-server --restore-legacy [--force]`: serve the legacy
/// `server.crt` + `server.key` again by removing `server.pem` (kept as
/// `server.pem.undo`). The pair must load, and an expired certificate is
/// refused unless `force`.
pub fn restore_legacy_server(tls_dir: &Path, force: bool) -> Result<String> {
    let (crt, key) = (
        tls_dir.join(pki::SERVER_CERT),
        tls_dir.join(pki::SERVER_KEY),
    );
    let cert_pem = std::fs::read(&crt).with_context(|| format!("reading {}", crt.display()))?;
    let key_pem = std::fs::read(&key).with_context(|| format!("reading {}", key.display()))?;
    let (chain, _) = identity_from_pem(&cert_pem, &key_pem, "legacy server.crt + server.key")?;
    let (_, leaf) = x509_parser::parse_x509_certificate(chain[0].as_ref())
        .map_err(|e| anyhow!("parsing {}: {e}", crt.display()))?;
    let not_after = leaf.validity().not_after.timestamp();
    if not_after <= now_secs() && !force {
        bail!(
            "{} expired (not after {}); pass --force to serve it anyway",
            crt.display(),
            leaf.validity().not_after
        );
    }
    let current = tls_dir.join(pki::SERVER_PEM);
    if !current.exists() {
        bail!("no server.pem: the legacy pair is already in use");
    }
    keep_undo(tls_dir)?;
    std::fs::remove_file(&current).context("removing server.pem")?;
    sync_dir(tls_dir)?;
    Ok("server.pem removed (kept as server.pem.undo): the legacy server.crt + server.key serve again".into())
}

fn pem_block(out: &mut String, label: &str, der: &[u8]) {
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(der);
    out.push_str(&format!("-----BEGIN {label}-----\n"));
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
}

/// `server.pem` content: the certificate chain, then the key, re-encoded
/// from their parsed DER.
pub(crate) fn assemble_identity(
    chain: &[CertificateDer<'_>],
    key: &PrivateKeyDer<'_>,
) -> Result<Vec<u8>> {
    let label = match key {
        PrivateKeyDer::Pkcs1(_) => "RSA PRIVATE KEY",
        PrivateKeyDer::Sec1(_) => "EC PRIVATE KEY",
        PrivateKeyDer::Pkcs8(_) => "PRIVATE KEY",
        _ => bail!("unsupported private key encoding"),
    };
    let mut out = String::new();
    for c in chain {
        pem_block(&mut out, "CERTIFICATE", c.as_ref());
    }
    pem_block(&mut out, label, key.secret_der());
    Ok(out.into_bytes())
}

/// Write `bytes` to a temporary file in `tls_dir` and rename it to `name`.
/// `before_switch` runs between the two (tests use it to fail there,
/// standing in for a crash).
pub(crate) fn stage_and_switch(
    tls_dir: &Path,
    name: &str,
    bytes: &[u8],
    gid: Option<u32>,
    before_switch: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt;
    let mut tmp = tempfile::Builder::new()
        .prefix(".server.")
        .tempfile_in(tls_dir)
        .with_context(|| format!("creating a temporary file in {}", tls_dir.display()))?;
    if let Some(gid) = gid {
        std::os::unix::fs::fchown(tmp.as_file(), None, Some(gid))
            .with_context(|| format!("setting group {gid} on the new {name}"))?;
    }
    tmp.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o640))?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    before_switch(tmp.path())?;
    tmp.persist(tls_dir.join(name))
        .with_context(|| format!("replacing {name}"))?;
    sync_dir(tls_dir)
}

/// `pki pins-disable`: remove the marker and the pin file. The running
/// server keeps refusing every client until it is restarted.
pub fn disable_pins(paths: &PinPaths) -> Result<()> {
    let _lock = pins_write_lock(paths)?;
    for path in [&paths.marker, &paths.pins] {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("removing {}", path.display())),
        }
        if let Some(dir) = path.parent() {
            if dir.exists() {
                sync_dir(dir)?;
            }
        }
    }
    Ok(())
}

/// Rate limit for "refused … not pinned" journal lines.
///
/// - Per CN + key: the first refusal is logged at once, later ones at most
///   once per [`RefusalLog::INTERVAL`] with the number suppressed in between.
/// - Global: at most [`RefusalLog::GLOBAL_MAX`] lines per interval across
///   all pairs. Repeats may use only [`RefusalLog::REPEAT_MAX`] of them, so
///   a pair never logged before always finds room unless other new pairs
///   used the whole budget. The next line after a full window reports how
///   many lines were dropped.
/// - A pair's cooldown starts only when a line for it is actually written:
///   a refusal dropped by the global budget is retried on the next one.
/// - The table holds [`RefusalLog::MAX_ENTRIES`] pairs. When it is full, the
///   pair refused least recently is evicted, so active pairs keep their
///   state under high-cardinality refusals.
#[derive(Default)]
pub struct RefusalLog {
    state: Mutex<RefusalState>,
}

#[derive(Default)]
struct RefusalState {
    /// (CN, pin) → entry.
    pairs: std::collections::HashMap<(String, String), RefusalEntry>,
    window_start: Option<std::time::Instant>,
    window_lines: usize,
    dropped: u64,
}

struct RefusalEntry {
    /// When a line for this pair was last written; `None` = never.
    last_line: Option<std::time::Instant>,
    last_seen: std::time::Instant,
    suppressed: u64,
}

impl RefusalLog {
    pub const INTERVAL: Duration = Duration::from_secs(60);
    pub const GLOBAL_MAX: usize = 20;
    /// Lines per window that repeats (pairs logged before) may use.
    pub const REPEAT_MAX: usize = 15;
    const MAX_ENTRIES: usize = 1024;

    /// The journal line for this refusal, or `None` when it is suppressed.
    pub fn note(&self, cn: &str, pin: &str, now: std::time::Instant) -> Option<String> {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let st = &mut *guard;
        let key = (cn.to_string(), pin.to_string());
        if !st.pairs.contains_key(&key) && st.pairs.len() >= Self::MAX_ENTRIES {
            let oldest = st
                .pairs
                .iter()
                .min_by_key(|(_, e)| e.last_seen)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                st.pairs.remove(&k);
            }
        }
        let entry = st.pairs.entry(key).or_insert(RefusalEntry {
            last_line: None,
            last_seen: now,
            suppressed: 0,
        });
        entry.last_seen = now;
        let first = entry.last_line.is_none();
        if entry
            .last_line
            .is_some_and(|t| now.duration_since(t) < Self::INTERVAL)
        {
            entry.suppressed += 1;
            return None;
        }
        if st
            .window_start
            .is_none_or(|w| now.duration_since(w) >= Self::INTERVAL)
        {
            st.window_start = Some(now);
            st.window_lines = 0;
        }
        let budget = if first {
            Self::GLOBAL_MAX
        } else {
            Self::REPEAT_MAX
        };
        if st.window_lines >= budget {
            // No line: the cooldown does not start, the next refusal retries.
            entry.suppressed += 1;
            st.dropped += 1;
            return None;
        }
        st.window_lines += 1;
        entry.last_line = Some(now);
        let mut line = match std::mem::take(&mut entry.suppressed) {
            0 => format!("refused CN {cn:?} key {pin}: not pinned"),
            n => format!(
                "refused CN {cn:?} key {pin}: not pinned ({n} more refusal(s) since the last line)"
            ),
        };
        if let n @ 1.. = std::mem::take(&mut st.dropped) {
            line.push_str(&format!(
                " [{n} refusal line(s) dropped by the global journal limit]"
            ));
        }
        Some(line)
    }
}

// ---------------------------------------------------------------- server

/// Listener material: the rustls config and the client pin file.
pub struct Tls {
    pub config: Arc<ServerConfig>,
    pub pins: Arc<ClientPins>,
}

/// Server config from `<dir>/ca.crt`, the server identity (`server.pem`, or
/// the legacy `server.crt` + `server.key`) and the optional
/// `<dir>/clients.pins` with its marker under `root` ([`PinPaths`]).
/// `ca.crt` may hold several CAs (overlap during CA rotation).
pub fn server_config(dir: &Path, root: &Path) -> Result<Tls> {
    let tls = server_config_unchecked(dir, root)?;
    tls.pins.check()?;
    Ok(tls)
}

/// [`server_config`] without the startup check of the pin file (tests: the
/// request path must fail closed on its own).
#[doc(hidden)]
pub fn server_config_unchecked(dir: &Path, root: &Path) -> Result<Tls> {
    Ok(Tls {
        config: rustls_config(dir)?,
        pins: Arc::new(ClientPins::new(PinPaths::new(dir, root))),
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
    let (chain, key) = server_identity(dir)?;
    let mut cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(verifier)
        .with_single_cert(chain, key)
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
    let refusals = Arc::new(RefusalLog::default());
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
        let refusals = refusals.clone();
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
            // The pin verdict is taken per request (the file may change while
            // the connection stays open) and handed to the router in `Peer`;
            // the router refuses unpinned keys inside its audit layer, so a
            // refused write is audited like any other refusal. Only the
            // journal line is rate-limited here.
            let check = move |mut req: Request, next: Next| {
                let key_pinned = pins.allows(cn.as_deref(), pin.as_deref());
                if !key_pinned {
                    if let Some(line) = refusals.note(
                        cn.as_deref().unwrap_or_default(),
                        pin.as_deref().unwrap_or("(unreadable)"),
                        std::time::Instant::now(),
                    ) {
                        eprintln!("panoptikon-gw serve: {line}");
                    }
                }
                req.extensions_mut().insert(Peer {
                    cn: cn.clone(),
                    key_pinned,
                });
                next.run(req)
            };
            let app = app.layer(axum::middleware::from_fn(check));
            let svc = TowerToHyperService::new(app);
            let conn = hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(30))
                .serve_connection(TokioIo::new(tls), svc);
            let _ = conn.await;
        });
    }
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

    /// Test layout: the pin file in `dir`, the marker under `dir/state-root`.
    fn paths_in(dir: &Path) -> PinPaths {
        PinPaths::new(dir, &dir.join("state-root"))
    }

    fn pins_in(dir: &Path) -> ClientPins {
        ClientPins::new(paths_in(dir))
    }

    /// `pins-install --from FILE`: returns the number of pins added.
    fn inst(paths: &PinPaths, from: &Path) -> Result<usize> {
        install_pins(paths, Some(from), &[]).map(|(added, _)| added)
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
        assert!(
            inst(&paths_in(&dir), &src).is_err(),
            "empty pin set refused"
        );
        std::fs::write(&src, "controller nonsense\n").unwrap();
        assert!(inst(&paths_in(&dir), &src).is_err(), "invalid pins refused");
        assert!(!dir.join(pki::CLIENT_PINS).exists());
        std::fs::write(&src, format!("controller {PIN_A}\n")).unwrap();
        assert_eq!(inst(&paths_in(&dir), &src).unwrap(), 1);
        assert!(paths_in(&dir).marker.exists());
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
        assert_eq!(inst(&paths_in(&dir), &src).unwrap(), 1);
        assert!(restarted.allows(Some("controller"), Some(PIN_A)));

        // Leaving pinning: disable, and the running process stays closed;
        // only a restart returns to CA + CN.
        disable_pins(&paths_in(&dir)).unwrap();
        assert!(!restarted.allows(Some("controller"), Some(PIN_A)));
        let fresh = pins_in(&dir);
        assert!(fresh.check().is_ok());
        assert!(fresh.allows(Some("controller"), Some(PIN_B)));
    }

    #[test]
    fn revoke_all_is_a_valid_deny_all_state() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("api");
        std::fs::create_dir(&dir).unwrap();
        let src = tmp.path().join("new.pins");
        std::fs::write(&src, format!("controller {PIN_A}\n")).unwrap();
        inst(&paths_in(&dir), &src).unwrap();
        let pins = pins_in(&dir);
        assert!(pins.allows(Some("controller"), Some(PIN_A)));
        // The last key goes: refused at once, startup still succeeds.
        revoke_all_pins(&paths_in(&dir)).unwrap();
        assert!(paths_in(&dir).marker.exists());
        assert!(!pins.allows(Some("controller"), Some(PIN_A)));
        let restarted = pins_in(&dir);
        assert!(restarted.check().is_ok(), "deny-all must not block startup");
        assert!(!restarted.allows(Some("controller"), Some(PIN_A)));
        assert!(!restarted.allows(Some("controller"), None));
        // Also from a never-pinned state.
        let fresh = tmp.path().join("fresh");
        std::fs::create_dir(&fresh).unwrap();
        revoke_all_pins(&paths_in(&fresh)).unwrap();
        assert!(!pins_in(&fresh).allows(Some("controller"), Some(PIN_A)));
        // A replacement pin restores access without a restart.
        std::fs::write(&src, format!("controller {PIN_B}\n")).unwrap();
        inst(&paths_in(&dir), &src).unwrap();
        assert!(restarted.allows(Some("controller"), Some(PIN_B)));
        assert!(!restarted.allows(Some("controller"), Some(PIN_A)));
    }

    #[test]
    fn refusal_log_is_rate_limited() {
        let log = RefusalLog::default();
        let t0 = std::time::Instant::now();
        let first = log.note("controller", PIN_A, t0).unwrap();
        assert!(
            first.contains("not pinned") && !first.contains("more"),
            "{first}"
        );
        for i in 1..=500u64 {
            assert!(log
                .note("controller", PIN_A, t0 + Duration::from_millis(i))
                .is_none());
        }
        // Another key is logged independently.
        assert!(log.note("controller", PIN_B, t0).is_some());
        let later = log
            .note(
                "controller",
                PIN_A,
                t0 + RefusalLog::INTERVAL + Duration::from_secs(1),
            )
            .unwrap();
        assert!(later.contains("500 more refusal(s)"), "{later}");
        let again = log
            .note("controller", PIN_A, t0 + RefusalLog::INTERVAL * 3)
            .unwrap();
        assert!(!again.contains("more"), "{again}");
    }

    #[test]
    fn refusal_dropped_by_the_budget_is_retried_and_firsts_have_priority() {
        let log = RefusalLog::default();
        let t0 = std::time::Instant::now();
        // Window 1: new pairs use the whole budget.
        for i in 0..RefusalLog::GLOBAL_MAX {
            assert!(log.note(&format!("r{i}"), PIN_A, t0).is_some());
        }
        // A first refusal that finds the budget exhausted gets no line, and
        // no cooldown: it is logged in the next window.
        assert!(log.note("late", PIN_A, t0).is_none());
        assert!(log
            .note("late", PIN_A, t0 + Duration::from_secs(1))
            .is_none());
        let w2 = t0 + RefusalLog::INTERVAL + Duration::from_secs(1);
        let late = log.note("late", PIN_A, w2).unwrap();
        assert!(late.contains("\"late\""), "{late}");
        assert!(late.contains("2 more refusal(s)"), "{late}");
        // Window 2: repeats are due again but may use only REPEAT_MAX lines;
        // a new pair still gets a line after them.
        let mut repeats = 1; // "late" counted as a first above
        for i in 0..RefusalLog::GLOBAL_MAX {
            if log.note(&format!("r{i}"), PIN_A, w2).is_some() {
                repeats += 1;
            }
        }
        assert_eq!(repeats, RefusalLog::REPEAT_MAX);
        assert!(
            log.note("fresh", PIN_A, w2).is_some(),
            "new pairs keep priority"
        );
        // A repeat dropped in window 2 is retried in window 3.
        let w3 = w2 + RefusalLog::INTERVAL;
        let r19 = log.note(&format!("r{}", RefusalLog::GLOBAL_MAX - 1), PIN_A, w3);
        assert!(r19.is_some());
    }

    #[test]
    fn refusal_log_has_a_global_limit_and_evicts_inactive_pairs() {
        let log = RefusalLog::default();
        let t0 = std::time::Instant::now();
        assert!(log.note("active", PIN_A, t0).is_some());
        // Thousands of distinct pairs within one window: the global budget
        // caps the journal, and the active pair is refreshed between them.
        let mut lines = 1;
        for i in 0..5000u64 {
            let at = t0 + Duration::from_millis(i);
            if log.note(&format!("cn{i}"), PIN_A, at).is_some() {
                lines += 1;
            }
            if i % 100 == 0 {
                assert!(log.note("active", PIN_A, at).is_none(), "per-pair limit");
            }
        }
        assert_eq!(lines, RefusalLog::GLOBAL_MAX, "global budget per window");
        {
            let st = log.state.lock().unwrap();
            assert!(st.pairs.len() <= RefusalLog::MAX_ENTRIES);
            assert!(st
                .pairs
                .contains_key(&("active".to_string(), PIN_A.to_string())));
        }
        // Next window: the active pair is not treated as new, and the dropped
        // lines are reported.
        let next = log
            .note(
                "active",
                PIN_A,
                t0 + RefusalLog::INTERVAL + Duration::from_secs(10),
            )
            .unwrap();
        assert!(next.contains("more refusal(s)"), "{next}");
        assert!(
            next.contains("dropped by the global journal limit"),
            "{next}"
        );
    }

    fn server_pair(dir: &Path, name: &str) -> PathBuf {
        let ca = dir.join("ca");
        if !ca.exists() {
            pki::init(&ca, "Test CA", 30).unwrap();
        }
        let out = dir.join(name);
        let ip = ["127.0.0.1".parse().unwrap()];
        pki::issue(&ca, &out, pki::Kind::Server, "gw", &ip, &[], 30).unwrap();
        out
    }

    fn leaf_of(dir: &Path) -> Vec<u8> {
        server_identity(dir).unwrap().0[0].as_ref().to_vec()
    }

    fn leaf_file(path: &Path) -> Vec<u8> {
        CertificateDer::from_pem_file(path)
            .unwrap()
            .as_ref()
            .to_vec()
    }

    #[test]
    fn install_server_switches_one_file_readable_by_the_api_user() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let tmp = tempfile::tempdir().unwrap();
        let a = server_pair(tmp.path(), "a");
        let b = server_pair(tmp.path(), "b");
        let tls = tmp.path().join("api");
        std::fs::create_dir(&tls).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        // The CA host writes the key 0600.
        assert_eq!(mode(&a.join(pki::SERVER_KEY)), 0o600);

        // Legacy flat layout (a deployed gateway before #959) still loads.
        std::fs::copy(a.join(pki::SERVER_CERT), tls.join(pki::SERVER_CERT)).unwrap();
        std::fs::copy(a.join(pki::SERVER_KEY), tls.join(pki::SERVER_KEY)).unwrap();
        assert_eq!(leaf_of(&tls), leaf_file(&a.join(pki::SERVER_CERT)));

        let gid = unsafe { libc::getgid() };
        install_server(&tls, &b, Some(gid), &["127.0.0.1".into()]).unwrap();
        let pem = tls.join(pki::SERVER_PEM);
        assert_eq!(mode(&pem), 0o640);
        assert_eq!(std::fs::metadata(&pem).unwrap().gid(), gid);
        // The legacy pair stays, so the previous binary still starts.
        assert!(tls.join(pki::SERVER_KEY).exists(), "legacy key kept");
        assert!(tls.join(pki::SERVER_CERT).exists(), "legacy cert kept");
        // Startup loads chain and key from the same file and generation.
        assert_eq!(leaf_of(&tls), leaf_file(&b.join(pki::SERVER_CERT)));
        rustls_config_for_test(&tls, &a);

        // A mismatched pair is refused and nothing changes.
        let mixed = tmp.path().join("mixed");
        std::fs::create_dir(&mixed).unwrap();
        std::fs::copy(a.join(pki::SERVER_CERT), mixed.join(pki::SERVER_CERT)).unwrap();
        std::fs::copy(b.join(pki::SERVER_KEY), mixed.join(pki::SERVER_KEY)).unwrap();
        let before = std::fs::read(&pem).unwrap();
        assert!(install_server(&tls, &mixed, Some(gid), &["127.0.0.1".into()]).is_err());
        assert_eq!(std::fs::read(&pem).unwrap(), before);
    }

    /// `rustls_config` needs a CA file too; give it one and build the config.
    fn rustls_config_for_test(tls: &Path, any_issued: &Path) {
        if !tls.join(pki::CA_CERT).exists() {
            std::fs::copy(any_issued.join(pki::CA_CERT), tls.join(pki::CA_CERT)).unwrap();
        }
        rustls_config(tls).unwrap();
    }

    #[test]
    fn install_server_ignores_a_stale_key_in_the_certificate_file() {
        let tmp = tempfile::tempdir().unwrap();
        let a = server_pair(tmp.path(), "a");
        let b = server_pair(tmp.path(), "b");
        let tls = tmp.path().join("api");
        std::fs::create_dir(&tls).unwrap();
        // server.crt of b with a's private key in front of the certificate.
        let mixed = tmp.path().join("stale");
        std::fs::create_dir(&mixed).unwrap();
        let mut crt = std::fs::read(a.join(pki::SERVER_KEY)).unwrap();
        crt.extend(std::fs::read(b.join(pki::SERVER_CERT)).unwrap());
        std::fs::write(mixed.join(pki::SERVER_CERT), crt).unwrap();
        std::fs::copy(b.join(pki::SERVER_KEY), mixed.join(pki::SERVER_KEY)).unwrap();
        install_server(&tls, &mixed, None, &["127.0.0.1".into()]).unwrap();
        // The installed file holds b's chain and b's key, nothing else, and
        // the API loader accepts it.
        let (chain, key) = server_identity(&tls).unwrap();
        assert_eq!(chain[0].as_ref(), leaf_file(&b.join(pki::SERVER_CERT)));
        let b_key = PrivateKeyDer::from_pem_file(b.join(pki::SERVER_KEY)).unwrap();
        assert_eq!(key.secret_der(), b_key.secret_der());
        let pem = std::fs::read_to_string(tls.join(pki::SERVER_PEM)).unwrap();
        assert_eq!(pem.matches("PRIVATE KEY-----").count(), 2, "one key block");
        rustls_config_for_test(&tls, &b);
    }

    #[test]
    fn interrupted_install_leaves_a_consistent_pair() {
        let tmp = tempfile::tempdir().unwrap();
        let a = server_pair(tmp.path(), "a");
        let b = server_pair(tmp.path(), "b");
        let tls = tmp.path().join("api");
        std::fs::create_dir(&tls).unwrap();
        install_server(&tls, &a, None, &["127.0.0.1".into()]).unwrap();
        let installed = std::fs::read(tls.join(pki::SERVER_PEM)).unwrap();

        // Fail after the new file is fully written, before the switch (the
        // only step between the old and the new identity).
        let mut combined = std::fs::read(b.join(pki::SERVER_CERT)).unwrap();
        combined.extend(std::fs::read(b.join(pki::SERVER_KEY)).unwrap());
        let err = stage_and_switch(&tls, pki::SERVER_PEM, &combined, None, |staged| {
            assert!(staged.exists());
            Err(anyhow!("simulated crash"))
        });
        assert!(err.is_err());
        assert_eq!(std::fs::read(tls.join(pki::SERVER_PEM)).unwrap(), installed);
        assert_eq!(leaf_of(&tls), leaf_file(&a.join(pki::SERVER_CERT)));
        rustls_config_for_test(&tls, &a);

        // A real crash leaves the staged temporary behind; it is ignored,
        // and stale legacy files of another key never win over server.pem.
        std::fs::write(tls.join(".server.leftover"), &combined).unwrap();
        std::fs::copy(b.join(pki::SERVER_CERT), tls.join(pki::SERVER_CERT)).unwrap();
        std::fs::copy(b.join(pki::SERVER_KEY), tls.join(pki::SERVER_KEY)).unwrap();
        assert_eq!(leaf_of(&tls), leaf_file(&a.join(pki::SERVER_CERT)));
        rustls_config_for_test(&tls, &a);

        // A legacy pair whose files come from different generations is
        // refused at startup instead of serving a broken identity.
        std::fs::remove_file(tls.join(pki::SERVER_PEM)).unwrap();
        std::fs::copy(a.join(pki::SERVER_KEY), tls.join(pki::SERVER_KEY)).unwrap();
        assert!(server_identity(&tls).is_err());
    }

    #[test]
    fn enforcement_marker_lives_outside_the_tls_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let tls = tmp.path().join("api");
        let root = tmp.path().join("root");
        std::fs::create_dir(&tls).unwrap();
        let paths = PinPaths::new(&tls, &root);
        assert_eq!(
            paths.marker,
            root.join("var/lib/panoptikon-gw/pins-enforced")
        );
        let src = tmp.path().join("new.pins");
        std::fs::write(&src, format!("controller {PIN_A}\n")).unwrap();
        inst(&paths, &src).unwrap();
        assert!(paths.marker.exists());
        assert!(!tls.join("clients.pins.required").exists());
        // Restoring an old TLS directory without any pin file does not turn
        // enforcement off: the marker is elsewhere, so startup and requests
        // fail closed.
        std::fs::remove_dir_all(&tls).unwrap();
        std::fs::create_dir(&tls).unwrap();
        let restarted = ClientPins::new(paths.clone());
        assert!(restarted.check().is_err());
        assert!(!restarted.allows(Some("controller"), Some(PIN_A)));
        // A corrupt file under the marker also fails closed.
        std::fs::write(&paths.pins, "garbage\n").unwrap();
        assert!(ClientPins::new(paths.clone()).check().is_err());
        assert!(!restarted.allows(Some("controller"), Some(PIN_A)));
    }

    #[test]
    fn revoke_by_key_removes_it_under_every_cn() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("api");
        std::fs::create_dir(&dir).unwrap();
        let src = tmp.path().join("new.pins");
        // The same key under two CNs is refused at install.
        std::fs::write(&src, format!("controller {PIN_A}\nbackup {PIN_A}\n")).unwrap();
        let err = inst(&paths_in(&dir), &src).unwrap_err();
        assert!(err.to_string().contains("pinned under both"), "{err}");
        // A file written by hand may still list it twice: revoke removes all.
        std::fs::write(
            &src,
            format!("# master\ncontroller {PIN_A}\ncontroller {PIN_B}  # new\n"),
        )
        .unwrap();
        inst(&paths_in(&dir), &src).unwrap();
        std::fs::write(
            dir.join(pki::CLIENT_PINS),
            format!("controller {PIN_A}\nbackup {PIN_A}\ncontroller {PIN_B}\n"),
        )
        .unwrap();
        let pins = pins_in(&dir);
        assert!(pins.allows(Some("backup"), Some(PIN_A)));
        let removed = revoke_pin(&paths_in(&dir), PIN_A).unwrap();
        assert_eq!(
            removed,
            vec!["controller".to_string(), "backup".to_string()]
        );
        assert!(!pins.allows(Some("controller"), Some(PIN_A)));
        assert!(!pins.allows(Some("backup"), Some(PIN_A)));
        assert!(pins.allows(Some("controller"), Some(PIN_B)));
        assert!(pins_in(&dir).check().is_ok());
        // Unknown key, bad syntax, or no pin file: refused, file unchanged.
        let before = std::fs::read(dir.join(pki::CLIENT_PINS)).unwrap();
        assert!(revoke_pin(&paths_in(&dir), PIN_A).is_err());
        assert!(revoke_pin(&paths_in(&dir), "sha256/short").is_err());
        assert_eq!(std::fs::read(dir.join(pki::CLIENT_PINS)).unwrap(), before);
        let empty = tmp.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        assert!(revoke_pin(&paths_in(&empty), PIN_A).is_err());
        // Revoking the last key leaves a valid deny-all file.
        revoke_pin(&paths_in(&dir), PIN_B).unwrap();
        assert!(pins_in(&dir).check().is_ok());
        assert!(!pins.allows(Some("controller"), Some(PIN_B)));
    }

    #[test]
    fn install_server_checks_the_san_and_restores_the_previous_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let a = server_pair(tmp.path(), "a");
        let b = server_pair(tmp.path(), "b");
        let tls = tmp.path().join("api");
        std::fs::create_dir(&tls).unwrap();
        // Legacy pair of `a`, as deployed before #959.
        std::fs::copy(a.join(pki::SERVER_CERT), tls.join(pki::SERVER_CERT)).unwrap();
        std::fs::copy(a.join(pki::SERVER_KEY), tls.join(pki::SERVER_KEY)).unwrap();

        // The SAN must cover the configured name; refused installs change nothing.
        let err = install_server(&tls, &b, None, &["192.0.2.1".into()]).unwrap_err();
        assert!(err.to_string().contains("192.0.2.1"), "{err}");
        assert!(install_server(&tls, &b, None, &["gw.example.test".into()]).is_err());
        assert!(!tls.join(pki::SERVER_PEM).exists());
        // No configured name: installed, with a loud warning.
        let warnings = install_server(&tls, &b, None, &[]).unwrap().warnings;
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("NOT checked"), "{warnings:?}");
        assert_eq!(leaf_of(&tls), leaf_file(&b.join(pki::SERVER_CERT)));
        assert!(
            server_backups(&tls).unwrap().is_empty(),
            "previous = legacy pair"
        );

        // Second install: the replaced server.pem (b) becomes a backup.
        install_server(&tls, &a, None, &["127.0.0.1".into()]).unwrap();
        assert_eq!(leaf_of(&tls), leaf_file(&a.join(pki::SERVER_CERT)));
        assert_eq!(server_backups(&tls).unwrap().len(), 1);
        // Restore the newest backup: back to b; a is kept as server.pem.undo.
        restore_previous_server(&tls, None).unwrap();
        assert_eq!(leaf_of(&tls), leaf_file(&b.join(pki::SERVER_CERT)));
        assert!(tls.join(pki::SERVER_PEM_UNDO).exists());
        assert_eq!(server_backups(&tls).unwrap().len(), 1, "backup kept");
        rustls_config_for_test(&tls, &b);
        // A retry changes nothing (b already in use; undo still holds a).
        let msg = restore_previous_server(&tls, None).unwrap();
        assert!(msg.contains("already in use"), "{msg}");
        assert_eq!(leaf_of(&tls), leaf_file(&b.join(pki::SERVER_CERT)));
        // The restore can be undone: back to a.
        undo_restore_server(&tls).unwrap();
        assert_eq!(leaf_of(&tls), leaf_file(&a.join(pki::SERVER_CERT)));
        // Legacy only on request: the legacy pair (a, valid) serves again.
        restore_legacy_server(&tls, false).unwrap();
        assert!(!tls.join(pki::SERVER_PEM).exists());
        assert_eq!(leaf_of(&tls), leaf_file(&a.join(pki::SERVER_CERT)));
        undo_restore_server(&tls).unwrap();
        assert!(tls.join(pki::SERVER_PEM).exists());
        // A name outside the backups is refused.
        assert!(restore_previous_server(&tls, Some("server.pem.undo")).is_err());
    }

    #[test]
    fn server_backups_are_never_overwritten_and_capped() {
        let tmp = tempfile::tempdir().unwrap();
        let tls = tmp.path().join("api");
        std::fs::create_dir(&tls).unwrap();
        let ip = ["127.0.0.1".to_string()];
        let first = server_pair(tmp.path(), "s0");
        install_server(&tls, &first, None, &ip).unwrap();
        let mut made = Vec::new();
        for i in 1..=(MAX_SERVER_BACKUPS + 3) {
            let next = server_pair(tmp.path(), &format!("s{i}"));
            let report = install_server(&tls, &next, None, &ip).unwrap();
            let name = report.backup.expect("the replaced identity is backed up");
            assert!(!made.contains(&name), "a backup name is never reused");
            made.push(name);
            assert!(server_backups(&tls).unwrap().len() <= MAX_SERVER_BACKUPS);
        }
        let names = server_backups(&tls).unwrap();
        assert_eq!(names, made[made.len() - MAX_SERVER_BACKUPS..].to_vec());
        // Installing the identity in use again creates no backup.
        let last = server_pair(tmp.path(), "last");
        install_server(&tls, &last, None, &ip).unwrap();
        let before = server_backups(&tls).unwrap();
        let again = install_server(&tls, &last, None, &ip).unwrap();
        assert!(again.backup.is_none());
        assert_eq!(server_backups(&tls).unwrap(), before);
        // A replaced identity already backed up reuses that backup.
        restore_previous_server(&tls, None).unwrap();
        let newest = server_backups(&tls).unwrap().pop().unwrap();
        let other = server_pair(tmp.path(), "other");
        let report = install_server(&tls, &other, None, &ip).unwrap();
        assert_eq!(report.backup.as_deref(), Some(newest.as_str()));
        assert_eq!(server_backups(&tls).unwrap(), before);
    }

    /// Review 10: killed between writing the backup and the rename, the old
    /// identity is restorable with the CLI path (`--restore-previous`).
    #[test]
    fn killed_between_backup_and_switch_the_old_identity_is_restorable() {
        let tmp = tempfile::tempdir().unwrap();
        let a = server_pair(tmp.path(), "a");
        let b = server_pair(tmp.path(), "b");
        let tls = tmp.path().join("api");
        std::fs::create_dir(&tls).unwrap();
        let ip = ["127.0.0.1".to_string()];
        install_server(&tls, &a, None, &ip).unwrap();
        let a_bytes = std::fs::read(tls.join(pki::SERVER_PEM)).unwrap();
        assert!(server_backups(&tls).unwrap().is_empty());
        let err = install_server_with(&tls, &b, None, &ip, |_| {
            // At this point the backup of A is already on disk.
            Err(anyhow!("killed"))
        });
        assert!(err.is_err());
        let names = server_backups(&tls).unwrap();
        assert_eq!(names.len(), 1);
        assert_eq!(std::fs::read(tls.join(&names[0])).unwrap(), a_bytes);
        // Even if server.pem is lost afterwards, A comes back.
        std::fs::remove_file(tls.join(pki::SERVER_PEM)).unwrap();
        restore_previous_server(&tls, None).unwrap();
        assert_eq!(std::fs::read(tls.join(pki::SERVER_PEM)).unwrap(), a_bytes);
        assert_eq!(leaf_of(&tls), leaf_file(&a.join(pki::SERVER_CERT)));
    }

    /// Review 9: a corrupt server.pem, one good backup, and interrupted
    /// installs: the good backup stays and stays restorable.
    #[test]
    fn interrupted_installs_never_prune_the_working_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let a = server_pair(tmp.path(), "a");
        let b = server_pair(tmp.path(), "b");
        let tls = tmp.path().join("api");
        std::fs::create_dir(&tls).unwrap();
        let ip = ["127.0.0.1".to_string()];
        install_server(&tls, &a, None, &ip).unwrap();
        install_server(&tls, &b, None, &ip).unwrap();
        let good = server_backups(&tls).unwrap();
        assert_eq!(good.len(), 1);
        std::fs::write(tls.join(pki::SERVER_PEM), "corrupt\n").unwrap();
        for i in 0..(MAX_SERVER_BACKUPS + 2) {
            let c = server_pair(tmp.path(), &format!("c{i}"));
            let r = install_server_with(&tls, &c, None, &ip, |_| Err(anyhow!("crash {i}")));
            assert!(r.is_err());
        }
        // The corrupt identity in use is backed up once (same bytes reused);
        // nothing is pruned without a successful switch.
        let names = server_backups(&tls).unwrap();
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(names.contains(&good[0]));
        // Successful installs after unusable backups never prune the newest
        // backup that loads.
        std::fs::write(tls.join(pki::SERVER_PEM), "corrupt 0\n").unwrap();
        for i in 0..(MAX_SERVER_BACKUPS + 2) {
            let c = server_pair(tmp.path(), &format!("d{i}"));
            install_server(&tls, &c, None, &ip).unwrap();
            // Make the identity in use unusable again before the next install.
            std::fs::write(tls.join(pki::SERVER_PEM), format!("corrupt {}\n", i + 1)).unwrap();
        }
        let names = server_backups(&tls).unwrap();
        assert!(names.len() <= MAX_SERVER_BACKUPS);
        assert!(names.contains(&good[0]), "{names:?}");
        restore_previous_server(&tls, Some(&good[0])).unwrap();
        assert_eq!(leaf_of(&tls), leaf_file(&a.join(pki::SERVER_CERT)));
    }

    /// Review 8: B (the identity in use) is unusable, A exists only as a
    /// backup, and installing C fails midway. A must stay restorable.
    #[test]
    fn a_failed_install_keeps_older_backups_restorable() {
        let tmp = tempfile::tempdir().unwrap();
        let a = server_pair(tmp.path(), "a");
        let b = server_pair(tmp.path(), "b");
        let c = server_pair(tmp.path(), "c");
        let tls = tmp.path().join("api");
        std::fs::create_dir(&tls).unwrap();
        let ip = ["127.0.0.1".to_string()];
        install_server(&tls, &a, None, &ip).unwrap();
        install_server(&tls, &b, None, &ip).unwrap();
        let a_backup = server_backups(&tls).unwrap().pop().unwrap();
        let a_bytes = std::fs::read(tls.join(&a_backup)).unwrap();
        // B becomes unusable; A exists only as its backup.
        std::fs::write(tls.join(pki::SERVER_PEM), "garbage B\n").unwrap();
        // Installing C fails after backing B up, before the switch: server.pem
        // is unchanged, A's backup untouched, nothing pruned.
        let err = install_server_with(&tls, &c, None, &ip, |_| Err(anyhow!("simulated crash")));
        assert!(err.is_err());
        assert_eq!(
            std::fs::read_to_string(tls.join(pki::SERVER_PEM)).unwrap(),
            "garbage B\n"
        );
        let names = server_backups(&tls).unwrap();
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(names.contains(&a_backup));
        assert_eq!(std::fs::read(tls.join(&a_backup)).unwrap(), a_bytes);
        // The newest backup is the unusable B: refused, nothing changes.
        assert!(restore_previous_server(&tls, None).is_err());
        // A is restorable by name.
        restore_previous_server(&tls, Some(&a_backup)).unwrap();
        assert_eq!(std::fs::read(tls.join(pki::SERVER_PEM)).unwrap(), a_bytes);
        assert_eq!(leaf_of(&tls), leaf_file(&a.join(pki::SERVER_CERT)));
    }

    /// Review 10: `pins-install` only adds. A revoke that lands between an
    /// operator's copy of the list and an install from that copy cannot be
    /// undone; adding a pin that is already there is a no-op.
    #[test]
    fn install_only_adds_so_a_stale_copy_cannot_readd_a_revoked_key() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("api");
        std::fs::create_dir(&dir).unwrap();
        let paths = paths_in(&dir);
        let line = |cn: &str, pin: &str| format!("{cn} {pin}");
        assert_eq!(
            install_pins(
                &paths,
                None,
                &[line("controller", PIN_A), line("backup", PIN_B)]
            )
            .unwrap(),
            (2, 2)
        );
        // The operator copies the list ...
        let copy = list_pins(&paths).unwrap().unwrap();
        // ... a revoke lands meanwhile ...
        revoke_pin(&paths, PIN_B).unwrap();
        // ... and an add of a new client prepared from that copy keeps B out.
        let c_pin = "sha256/CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCA=";
        assert_eq!(
            install_pins(&paths, None, &[line("third", c_pin)]).unwrap(),
            (1, 2)
        );
        let pins = pins_in(&dir);
        assert!(
            !pins.allows(Some("backup"), Some(PIN_B)),
            "revoked key stays out"
        );
        assert!(pins.allows(Some("third"), Some(c_pin)));
        // Re-adding pins already present is a no-op (file unchanged).
        let before = std::fs::read(&paths.pins).unwrap();
        assert_eq!(
            install_pins(&paths, None, &[line("controller", PIN_A)]).unwrap(),
            (0, 2)
        );
        assert_eq!(std::fs::read(&paths.pins).unwrap(), before);
        // A key pinned under one CN cannot be added under another.
        let err = install_pins(&paths, None, &[line("other", PIN_A)]).unwrap_err();
        assert!(err.to_string().contains("already pinned"), "{err}");
        // Nothing to add, or invalid lines: refused, file unchanged.
        assert!(install_pins(&paths, None, &[]).is_err());
        assert!(install_pins(&paths, None, &["controller nonsense".into()]).is_err());
        assert_eq!(std::fs::read(&paths.pins).unwrap(), before);
        assert!(copy.contains(PIN_B), "the copy was stale");
    }

    /// Review 11: a batch file prepared before a revoke (A and B, A revoked
    /// meanwhile) cannot re-add A: `pins-install` refuses keys on the revoked
    /// list, all or nothing. `pins-unrevoke` is the deliberate way back.
    #[test]
    fn a_stale_batch_file_cannot_readd_a_revoked_key() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("api");
        std::fs::create_dir(&dir).unwrap();
        let paths = paths_in(&dir);
        let c_pin = "sha256/CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCA=";
        // The batch file, prepared and installed once.
        let batch = tmp.path().join("batch.pins");
        std::fs::write(&batch, format!("controller {PIN_A}\nbackup {PIN_B}\n")).unwrap();
        assert_eq!(inst(&paths, &batch).unwrap(), 2);
        // A is revoked; it goes on the revoked list, private to root.
        revoke_pin(&paths, PIN_A).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&paths.revoked)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // The whole stale file, plus a new client C: refused, naming A, and
        // nothing is added (C neither).
        std::fs::write(
            &batch,
            format!("controller {PIN_A}\nbackup {PIN_B}\nthird {c_pin}\n"),
        )
        .unwrap();
        let before = std::fs::read(&paths.pins).unwrap();
        let err = inst(&paths, &batch).unwrap_err();
        assert!(err.to_string().contains(PIN_A), "{err}");
        assert!(err.to_string().contains("pins-unrevoke"), "{err}");
        assert_eq!(std::fs::read(&paths.pins).unwrap(), before);
        // The same through --pin, also under another CN.
        assert!(install_pins(&paths, None, &[format!("other {PIN_A}")]).is_err());
        let pins = pins_in(&dir);
        assert!(!pins.allows(Some("controller"), Some(PIN_A)));
        assert!(pins.allows(Some("backup"), Some(PIN_B)));
        assert!(!pins.allows(Some("third"), Some(c_pin)));
        // Unrevoke: only a listed, well-formed key; then the install works.
        assert!(unrevoke_pin(&paths, PIN_B).is_err(), "B was never revoked");
        assert!(unrevoke_pin(&paths, "sha256/short").is_err());
        unrevoke_pin(&paths, PIN_A).unwrap();
        assert!(pins_in(&dir).allows(Some("backup"), Some(PIN_B)));
        assert!(
            !pins.allows(Some("controller"), Some(PIN_A)),
            "unrevoke does not pin"
        );
        assert_eq!(inst(&paths, &batch).unwrap(), 2);
        assert!(pins.allows(Some("controller"), Some(PIN_A)));
        assert!(pins.allows(Some("third"), Some(c_pin)));
        // Revoke-all lists every key it removes.
        assert_eq!(revoke_all_pins(&paths).unwrap(), (3, None));
        let err = inst(&paths, &batch).unwrap_err();
        for pin in [PIN_A, PIN_B, c_pin] {
            assert!(err.to_string().contains(pin), "{err}");
        }
        // A revoked list that cannot be read refuses every install (fail
        // closed); revoke-all still denies all and only warns.
        std::fs::write(&paths.revoked, "garbage\n").unwrap();
        let fresh = tmp.path().join("fresh.pins");
        std::fs::write(
            &fresh,
            "fourth sha256/DDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDA=\n",
        )
        .unwrap();
        assert!(inst(&paths, &fresh).is_err());
        std::fs::remove_file(&paths.revoked).unwrap();
        let c = std::ffi::CString::new(paths.revoked.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(
            inst(&paths, &fresh).is_err(),
            "FIFO refused without blocking"
        );
        std::fs::remove_file(&paths.revoked).unwrap();
        assert_eq!(inst(&paths, &fresh).unwrap(), 1);
        std::fs::write(&paths.revoked, "garbage\n").unwrap();
        let (n, warning) = revoke_all_pins(&paths).unwrap();
        assert_eq!(n, 0);
        assert!(warning.is_some());
        assert!(pins_in(&dir).check().is_ok());
        assert!(!pins.allows(
            Some("fourth"),
            Some("sha256/DDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDA=")
        ));
    }

    /// The pins lock file is created 0600 whatever the umask.
    #[test]
    fn pins_lock_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("api");
        std::fs::create_dir(&dir).unwrap();
        install_pins(&paths_in(&dir), None, &[format!("controller {PIN_A}")]).unwrap();
        let mode = std::fs::metadata(dir.join(".clients.pins.lock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    /// Write an expired server certificate signed by the test CA as the
    /// legacy pair in `tls`.
    fn expired_legacy_pair(ca_dir: &Path, tls: &Path) {
        let ca_pem = std::fs::read_to_string(ca_dir.join(pki::CA_CERT)).unwrap();
        let ca_key =
            rcgen::KeyPair::from_pem(&std::fs::read_to_string(ca_dir.join(pki::CA_KEY)).unwrap())
                .unwrap();
        let ca = rcgen::CertificateParams::from_ca_cert_pem(&ca_pem)
            .unwrap()
            .self_signed(&ca_key)
            .unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let mut p = rcgen::CertificateParams::new(vec!["gw.example.test".to_string()]).unwrap();
        let now = time::OffsetDateTime::now_utc();
        p.not_before = now - time::Duration::days(10);
        p.not_after = now - time::Duration::days(1);
        let cert = p.signed_by(&key, &ca, &ca_key).unwrap();
        std::fs::write(tls.join(pki::SERVER_CERT), cert.pem()).unwrap();
        std::fs::write(tls.join(pki::SERVER_KEY), key.serialize_pem()).unwrap();
    }

    #[test]
    fn restore_legacy_refuses_an_expired_pair_unless_forced() {
        let tmp = tempfile::tempdir().unwrap();
        let a = server_pair(tmp.path(), "a");
        let tls = tmp.path().join("api");
        std::fs::create_dir(&tls).unwrap();
        expired_legacy_pair(&tmp.path().join("ca"), &tls);
        install_server(&tls, &a, None, &["127.0.0.1".into()]).unwrap();
        let err = restore_legacy_server(&tls, false).unwrap_err();
        assert!(err.to_string().contains("expired"), "{err}");
        assert!(tls.join(pki::SERVER_PEM).exists(), "nothing changed");
        restore_legacy_server(&tls, true).unwrap();
        assert!(!tls.join(pki::SERVER_PEM).exists());
        assert!(tls.join(pki::SERVER_PEM_UNDO).exists());
        undo_restore_server(&tls).unwrap();
        assert_eq!(leaf_of(&tls), leaf_file(&a.join(pki::SERVER_CERT)));
    }

    /// `n` distinct valid pins.
    fn many_pins(n: usize) -> Vec<String> {
        use base64::Engine as _;
        (0..n)
            .map(|i| {
                let mut b = [0u8; 32];
                b[..8].copy_from_slice(&(i as u64).to_be_bytes());
                format!(
                    "sha256/{}",
                    base64::engine::general_purpose::STANDARD.encode(b)
                )
            })
            .collect()
    }

    #[test]
    fn concurrent_revokes_both_stick() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("api");
        std::fs::create_dir(&dir).unwrap();
        let pins = many_pins(40);
        let src = tmp.path().join("new.pins");
        let mut text = String::new();
        for (i, p) in pins.iter().enumerate() {
            text.push_str(&format!("c{i} {p}\n"));
        }
        std::fs::write(&src, &text).unwrap();
        inst(&paths_in(&dir), &src).unwrap();
        for round in 0..10 {
            let (x, y) = (pins[2 * round].clone(), pins[2 * round + 1].clone());
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let spawn = |key: String| {
                let barrier = barrier.clone();
                let paths = paths_in(&dir);
                std::thread::spawn(move || {
                    barrier.wait();
                    revoke_pin(&paths, &key).unwrap();
                })
            };
            let (h1, h2) = (spawn(x.clone()), spawn(y.clone()));
            h1.join().unwrap();
            h2.join().unwrap();
            let left = std::fs::read_to_string(dir.join(pki::CLIENT_PINS)).unwrap();
            let set = parse_pins(&left).unwrap();
            assert!(
                !set.iter().any(|(_, p)| *p == x || *p == y),
                "round {round}"
            );
            assert_eq!(set.len(), pins.len() - 2 * (round + 1));
            let (_, revoked) = read_revoked(&paths_in(&dir)).unwrap();
            assert!(
                revoked.contains(&x) && revoked.contains(&y),
                "round {round}"
            );
            assert_eq!(revoked.len(), 2 * (round + 1));
        }
    }

    #[test]
    fn pin_file_size_limit_holds_for_install_and_revoke() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("api");
        std::fs::create_dir(&dir).unwrap();
        let paths = paths_in(&dir);
        // An installed pin file of exactly MAX_PIN_FILE bytes: pins, padding.
        let all = many_pins(1001);
        let mut text = String::new();
        for (i, p) in all[..1000].iter().enumerate() {
            let line = format!("c{i} {p}\n");
            if (text.len() + line.len() + 2) as u64 > MAX_PIN_FILE {
                break;
            }
            text.push_str(&line);
        }
        let pad = MAX_PIN_FILE as usize - text.len() - 1;
        text.push('#');
        text.push_str(&"x".repeat(pad - 1));
        text.push('\n');
        assert_eq!(text.len() as u64, MAX_PIN_FILE);
        std::fs::write(&paths.pins, &text).unwrap();
        std::fs::create_dir_all(paths.marker.parent().unwrap()).unwrap();
        std::fs::write(&paths.marker, "").unwrap();
        assert!(pins_in(&dir).check().is_ok());
        // Adding a new pin would cross the limit: refused, nothing changes.
        let err = install_pins(&paths, None, &[format!("new {}", all[1000])]).unwrap_err();
        assert!(err.to_string().contains("limit"), "{err}");
        assert_eq!(std::fs::read_to_string(&paths.pins).unwrap(), text);
        // A source file over the limit is refused as well.
        let src = tmp.path().join("big.pins");
        let mut over = text.clone();
        over.insert(over.len() - 1, 'x');
        std::fs::write(&src, &over).unwrap();
        assert!(install_pins(&paths, Some(&src), &[]).is_err());
        // A revoke at the limit keeps the file within it, and the API loads it.
        let first = parse_pins(&text).unwrap().into_iter().next().unwrap().1;
        revoke_pin(&paths, &first).unwrap();
        let after = std::fs::read(&paths.pins).unwrap();
        assert!(after.len() as u64 <= MAX_PIN_FILE);
        assert!(pins_in(&dir).check().is_ok());
        // The writer itself refuses oversized or unparsable content.
        let _lock = pins_write_lock(&paths).unwrap();
        assert!(write_pins_file(&paths, over.as_bytes()).is_err());
        assert!(write_pins_file(&paths, b"garbage\n").is_err());
        assert_eq!(std::fs::read(&paths.pins).unwrap(), after);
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
