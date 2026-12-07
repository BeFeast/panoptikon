//! Scripted, verified CA-compromise / CA-rotation cutover (`panoptikon-gw pki cutover`).
//!
//! Performs the entire cutover under one exclusion:
//! 1. Validates the replacement CA, server certificate/key (pair, SAN, chain to
//!    the new CA, full rustls `ServerConfig`), and client pins before touching
//!    any live service or file.
//! 2. Stops `panoptikon-gw-api.service` and `panoptikon-gw-priv.socket` (so no
//!    new helper request can be accepted), verifies zero `panoptikon-gw-priv@*`
//!    instances are still running, and takes the store writer lock, the apply
//!    lock, and the pins lock (non-blocking, in canonical order).
//! 3. Under that exclusion, verifies the gateway is clear: no store pending
//!    transaction, no `state.json.pending`, no failed/incomplete rollback
//!    (`state.json.restore`), active generation matches `confirmed`, and no
//!    failed gateway units or inactive gated services.
//! 4. Writes and read-back-verifies a complete pre-cutover backup before
//!    modifying any file in `tls_dir`.
//! 5. Atomically swaps `ca.crt`, `server.pem`, `clients.pins.revoked`,
//!    `clients.pins`, and `pins-enforced`, verifies `tls::server_config`, and
//!    restarts `panoptikon-gw-priv.socket` and `panoptikon-gw-api.service`.
//! 6. If any swap or restart step fails, restores every file atomically from
//!    the verified backup (never `rm -rf`ing `tls_dir`) and restarts the API so
//!    the gateway is always in either the old or the new state, never a mix.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use rustls::client::danger::ServerCertVerifier as _;
use rustls::client::WebPkiServerVerifier;
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use serde::{Deserialize, Serialize};

use crate::api::tls::{self, PinPaths};
use crate::apply;
use crate::cmd;
use crate::pki;
use crate::render::{API_UNIT, PRIV_SOCKET_UNIT};
use crate::store::Store;

/// Default directory under `root` for verified pre-cutover backups.
pub const CUTOVER_BACKUP_REL: &str = "var/lib/panoptikon-gw/pki-backups";

const BACKUP_MANIFEST: &str = "manifest.json";

#[derive(Debug, Clone)]
pub struct CutoverOptions {
    pub tls_dir: PathBuf,
    pub root: PathBuf,
    pub from: PathBuf,
    pub ca_cert: Option<PathBuf>,
    pub pins: Vec<String>,
    pub pins_from: Option<PathBuf>,
    pub deny_all: bool,
    pub expected_names: Vec<String>,
    pub key_gid: Option<u32>,
    pub backup_root: Option<PathBuf>,
    pub dry_run: bool,
}

#[derive(Debug, Clone)]
pub struct CutoverReport {
    pub dry_run: bool,
    pub warnings: Vec<String>,
    pub backup_dir: Option<PathBuf>,
    pub installed_pins: usize,
    pub revoked_old_keys: usize,
}

/// Systemd/service control abstraction. Live gateway (`root == "/"`) uses
/// [`LiveRuntime`]; scratch roots use [`ScratchRuntime`]; tests inject fakes.
pub trait RuntimeControl {
    /// Stop `panoptikon-gw-api.service` and `panoptikon-gw-priv.socket` and
    /// verify both are inactive. Returns `(api_was_active, socket_was_active)`.
    fn stop_api_and_socket(&self) -> Result<(bool, bool)>;

    /// Return any active/activating/deactivating/reloading
    /// `panoptikon-gw-priv@*.service` unit names.
    fn active_helper_instances(&self) -> Result<Vec<String>>;

    /// Return any failed gateway units or inactive gated units from `gen_units`.
    fn unhealthy_units(&self, gen_units: &[String]) -> Result<Vec<String>>;

    /// Start the requested units and verify `panoptikon-gw-api.service` stays
    /// active when `start_api` is true.
    fn start_and_verify(&self, start_api: bool, start_socket: bool) -> Result<()>;

    /// Stop `panoptikon-gw-api.service` before restoring files during rollback.
    fn stop_api_for_rollback(&self) -> Result<()>;
}

/// Live systemd runtime for `root == "/"`.
pub struct LiveRuntime;

fn systemctl_is_active(unit: &str) -> String {
    let r = cmd::run(
        &cmd::argv(&["systemctl", "is-active", "--", unit]),
        Duration::from_secs(10),
    );
    r.output.lines().next().unwrap_or("unknown").trim().into()
}

fn is_running_state(state: &str) -> bool {
    matches!(
        state,
        "active" | "activating" | "deactivating" | "reloading"
    )
}

impl RuntimeControl for LiveRuntime {
    fn stop_api_and_socket(&self) -> Result<(bool, bool)> {
        let api_was_active = systemctl_is_active(API_UNIT) == "active";
        let socket_was_active = systemctl_is_active(PRIV_SOCKET_UNIT) == "active";
        let r = cmd::run(
            &cmd::argv(&["systemctl", "stop", "--", API_UNIT, PRIV_SOCKET_UNIT]),
            Duration::from_secs(30),
        );
        if !r.success() {
            bail!(
                "failed to stop {API_UNIT} and {PRIV_SOCKET_UNIT}: {}",
                r.output.trim()
            );
        }
        for unit in [API_UNIT, PRIV_SOCKET_UNIT] {
            let st = systemctl_is_active(unit);
            if is_running_state(&st) {
                bail!("{unit} is still {st} after stop");
            }
        }
        Ok((api_was_active, socket_was_active))
    }

    fn active_helper_instances(&self) -> Result<Vec<String>> {
        let r = cmd::run(
            &cmd::argv(&[
                "systemctl",
                "list-units",
                "--type=service",
                "--all",
                "--no-legend",
                "--plain",
                "--state=activating,active,deactivating,reloading",
                "panoptikon-gw-priv@*.service",
            ]),
            Duration::from_secs(10),
        );
        if !r.success() {
            bail!(
                "checking active privileged helper instances failed: {}",
                r.output.trim()
            );
        }
        Ok(r.output
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .filter(|name| name.starts_with("panoptikon-gw-priv@"))
            .map(str::to_string)
            .collect())
    }

    fn unhealthy_units(&self, gen_units: &[String]) -> Result<Vec<String>> {
        let mut issues = Vec::new();
        let r = cmd::run(
            &cmd::argv(&[
                "systemctl",
                "list-units",
                "--all",
                "--no-legend",
                "--plain",
                "--state=failed",
                "panoptikon-gw-*.service",
                "panoptikon-gw-*.timer",
            ]),
            Duration::from_secs(10),
        );
        if !r.success() {
            bail!("checking failed gateway units failed: {}", r.output.trim());
        }
        for line in r.output.lines() {
            if let Some(unit) = line.split_whitespace().next() {
                if unit != API_UNIT && unit != PRIV_SOCKET_UNIT {
                    issues.push(format!("{unit} (failed)"));
                }
            }
        }
        for unit in gen_units
            .iter()
            .filter(|u| apply::GATED_UNITS.contains(&u.as_str()))
        {
            let st = systemctl_is_active(unit);
            if st != "active" {
                issues.push(format!("{unit} ({st})"));
            }
        }
        Ok(issues)
    }

    fn start_and_verify(&self, start_api: bool, start_socket: bool) -> Result<()> {
        if start_socket {
            let r = cmd::run(
                &cmd::argv(&["systemctl", "start", "--", PRIV_SOCKET_UNIT]),
                Duration::from_secs(30),
            );
            if !r.success() {
                bail!("failed to start {PRIV_SOCKET_UNIT}: {}", r.output.trim());
            }
        }
        if start_api {
            let r = cmd::run(
                &cmd::argv(&["systemctl", "start", "--", API_UNIT]),
                Duration::from_secs(30),
            );
            if !r.success() {
                bail!("failed to start {API_UNIT}: {}", r.output.trim());
            }
            // Type=simple returns immediately; settle briefly twice so an
            // immediate startup crash (bad cert, bad pins, bind error) is caught.
            for _ in 0..2 {
                std::thread::sleep(Duration::from_millis(400));
                let st = systemctl_is_active(API_UNIT);
                if st != "active" {
                    bail!("{API_UNIT} is {st} after start (expected active)");
                }
            }
        }
        Ok(())
    }

    fn stop_api_for_rollback(&self) -> Result<()> {
        let r = cmd::run(
            &cmd::argv(&["systemctl", "stop", "--", API_UNIT]),
            Duration::from_secs(30),
        );
        if !r.success() {
            bail!(
                "failed to stop {API_UNIT} for rollback: {}",
                r.output.trim()
            );
        }
        Ok(())
    }
}

/// No-op runtime for scratch roots (`root != "/"`).
pub struct ScratchRuntime;

impl RuntimeControl for ScratchRuntime {
    fn stop_api_and_socket(&self) -> Result<(bool, bool)> {
        Ok((false, false))
    }

    fn active_helper_instances(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    fn unhealthy_units(&self, _gen_units: &[String]) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    fn start_and_verify(&self, _start_api: bool, _start_socket: bool) -> Result<()> {
        Ok(())
    }

    fn stop_api_for_rollback(&self) -> Result<()> {
        Ok(())
    }
}

/// Injection points used by tests to verify rollback from every partial swap
/// state and lock continuity across the entire cutover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwapStep {
    AfterCa,
    AfterServer,
    AfterRevoked,
    AfterPins,
    AfterMarker,
    AfterVerify,
}

struct PreparedCutover {
    ca_pem: Vec<u8>,
    server_pem: Vec<u8>,
    pins_set: BTreeSet<(String, String)>,
    pins_bytes: Vec<u8>,
    warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupManifest {
    had_server_pem: bool,
    had_clients_pins: bool,
    had_revoked: bool,
    had_marker: bool,
    api_was_active: bool,
    socket_was_active: bool,
}

struct VerifiedBackup {
    dir: PathBuf,
    manifest: BackupManifest,
}

fn parse_ca_pem(bytes: &[u8], what: &str) -> Result<Vec<CertificateDer<'static>>> {
    let certs = CertificateDer::pem_slice_iter(bytes)
        .collect::<std::result::Result<Vec<_>, _>>()
        .with_context(|| format!("{what}: parsing CA certificate(s)"))?;
    if certs.is_empty() {
        bail!("{what}: holds no certificate");
    }
    Ok(certs)
}

fn first_san_server_name(leaf: &CertificateDer<'_>) -> Result<ServerName<'static>> {
    use x509_parser::extensions::GeneralName;
    let (_, cert) = x509_parser::parse_x509_certificate(leaf.as_ref())
        .map_err(|e| anyhow!("parsing server certificate: {e}"))?;
    let Some(san) = cert
        .subject_alternative_name()
        .map_err(|e| anyhow!("reading server certificate SAN: {e}"))?
    else {
        bail!("server certificate has no subject alternative names");
    };
    for g in &san.value.general_names {
        match g {
            GeneralName::IPAddress(b) => {
                let ip = match b.len() {
                    4 => <[u8; 4]>::try_from(*b).ok().map(std::net::IpAddr::from),
                    16 => <[u8; 16]>::try_from(*b).ok().map(std::net::IpAddr::from),
                    _ => None,
                };
                if let Some(ip) = ip {
                    return Ok(ServerName::IpAddress(ip.into()));
                }
            }
            GeneralName::DNSName(d) => {
                if let Ok(sn) = ServerName::try_from(d.to_string()) {
                    return Ok(sn);
                }
            }
            _ => {}
        }
    }
    bail!("server certificate SAN contains no usable IP or DNS name")
}

/// Validate the replacement CA, server cert+key, SANs, chain to the new CA,
/// full rustls `ServerConfig`, and client pins before touching any service or
/// file.
fn prepare_cutover(opts: &CutoverOptions) -> Result<PreparedCutover> {
    if !opts.tls_dir.is_dir() {
        bail!("TLS directory {} does not exist", opts.tls_dir.display());
    }

    let ca_path = opts
        .ca_cert
        .clone()
        .unwrap_or_else(|| opts.from.join(pki::CA_CERT));
    let ca_pem =
        std::fs::read(&ca_path).with_context(|| format!("reading {}", ca_path.display()))?;
    let ca_certs = parse_ca_pem(&ca_pem, &ca_path.display().to_string())?;

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = RootCertStore::empty();
    for c in &ca_certs {
        roots
            .add(c.clone())
            .with_context(|| format!("adding CA from {}", ca_path.display()))?;
    }
    let roots = Arc::new(roots);
    let client_verifier =
        WebPkiClientVerifier::builder_with_provider(roots.clone(), provider.clone())
            .build()
            .context("building client certificate verifier for new CA")?;

    let cert_path = opts.from.join(pki::SERVER_CERT);
    let key_path = opts.from.join(pki::SERVER_KEY);
    let cert_pem =
        std::fs::read(&cert_path).with_context(|| format!("reading {}", cert_path.display()))?;
    let key_pem =
        std::fs::read(&key_path).with_context(|| format!("reading {}", key_path.display()))?;
    let (chain, key) =
        tls::identity_from_pem(&cert_pem, &key_pem, &opts.from.display().to_string())?;

    let mut warnings = Vec::new();
    if opts.expected_names.is_empty() {
        warnings.push(format!(
            "the gateway API name is not configured: the SAN of {} was NOT checked against a configured address",
            cert_path.display()
        ));
    }
    for name in &opts.expected_names {
        if !tls::san_covers(&chain[0], name)? {
            bail!(
                "{} does not cover {name:?} in its subject alternative names",
                cert_path.display()
            );
        }
    }

    // Verify that the new server certificate actually chains to the new CA
    // (prevents pairing a server cert from the compromised CA with the new CA).
    let server_verifier = WebPkiServerVerifier::builder_with_provider(roots, provider.clone())
        .build()
        .context("building server certificate verifier for new CA")?;
    let verify_names: Vec<ServerName<'static>> = if opts.expected_names.is_empty() {
        vec![first_san_server_name(&chain[0])?]
    } else {
        opts.expected_names
            .iter()
            .map(|n| {
                ServerName::try_from(n.clone())
                    .map_err(|_| anyhow!("invalid expected API name {n:?}"))
            })
            .collect::<Result<Vec<_>>>()?
    };
    let now = UnixTime::now();
    for sn in &verify_names {
        server_verifier
            .verify_server_cert(&chain[0], &chain[1..], sn, &[], now)
            .with_context(|| {
                format!(
                    "{} does not chain to {} (or is not valid for {sn:?})",
                    cert_path.display(),
                    ca_path.display()
                )
            })?;
    }

    let server_pem = tls::assemble_identity(&chain, &key)?;
    let (loaded_chain, loaded_key) =
        tls::identity_from_pem(&server_pem, &server_pem, "assembled server.pem")?;
    if loaded_chain != chain || loaded_key.secret_der() != key.secret_der() {
        bail!("assembled server.pem does not load back as the checked pair");
    }

    // Prove rustls builds the complete ServerConfig with the new CA + identity.
    ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(client_verifier)
        .with_single_cert(loaded_chain, loaded_key)
        .context("building rustls ServerConfig with new CA and server identity")?;

    // Parse and validate replacement client pins.
    let mut raw_pins = String::new();
    if let Some(from) = opts.pins_from.as_deref() {
        let bytes = tls::read_pin_file(from)
            .map_err(|e| anyhow!(e))?
            .ok_or_else(|| anyhow!("{} does not exist", from.display()))?;
        raw_pins.push_str(&String::from_utf8(bytes).context("the pin file is not UTF-8")?);
        raw_pins.push('\n');
    }
    for line in &opts.pins {
        raw_pins.push_str(line);
        raw_pins.push('\n');
    }
    let pins_set = tls::parse_pins(&raw_pins).context("the replacement client pins")?;
    if pins_set.is_empty() && !opts.deny_all {
        bail!(
            "no replacement client pins given (pass --pin \"<cn> sha256/<base64>\" or --pins-from FILE, or --deny-all for emergency deny-all)"
        );
    }
    tls::check_unique_keys(&pins_set, "the replacement client pins")?;

    let mut pins_out = String::from("# Installed by `panoptikon-gw pki cutover`.\n");
    for (cn, pin) in &pins_set {
        pins_out.push_str(&format!("{cn} {pin}\n"));
    }
    let pins_bytes = pins_out.into_bytes();
    if pins_bytes.len() as u64 > tls::MAX_PIN_FILE {
        bail!(
            "the new clients.pins would be {} bytes, over the {}-byte limit",
            pins_bytes.len(),
            tls::MAX_PIN_FILE
        );
    }
    tls::parse_pin_bytes(Path::new("clients.pins"), &pins_bytes)
        .map_err(|e| anyhow!("generated clients.pins does not parse: {e}"))?;

    Ok(PreparedCutover {
        ca_pem,
        server_pem,
        pins_set,
        pins_bytes,
        warnings,
    })
}

/// Check that the gateway has no pending transaction, no failed/incomplete
/// rollback (`state.json.restore`), no active/confirmed generation mismatch,
/// and no failed or inactive required units. Callers hold both the store writer
/// lock and the apply lock.
fn check_gateway_clear(store: &Store, root: &Path, runtime: &dyn RuntimeControl) -> Result<()> {
    let mut reasons = Vec::new();

    if let Some(p) = store.pending() {
        reasons.push(format!(
            "store transaction {} (generation {}) is pending confirm or rollback",
            p.id, p.generation
        ));
    }

    let st = apply::read_state(root)?;
    if let Some(pending) = st.pending {
        reasons.push(format!(
            "apply generation {pending} is pending confirm or rollback"
        ));
    }
    if let Some(restore) = &st.restore {
        reasons.push(format!(
            "incomplete/failed rollback requires retry ({} service(s) / {} path(s) pending restore in state.json)",
            restore.services.len(),
            restore.paths.len()
        ));
    }

    let active = apply::active_gen(root);
    if st.confirmed.is_some() && active != st.confirmed {
        reasons.push(format!(
            "active generation ({active:?}) does not match confirmed generation ({:?})",
            st.confirmed
        ));
    }

    let gen_units = active
        .or(st.confirmed)
        .map(|n| apply::gen_units(root, n))
        .unwrap_or_default();
    let unhealthy = runtime.unhealthy_units(&gen_units)?;
    if !unhealthy.is_empty() {
        reasons.push(format!(
            "unhealthy or failed gateway unit(s): {}",
            unhealthy.join(", ")
        ));
    }

    if !reasons.is_empty() {
        bail!("gateway is not clear for cutover: {}", reasons.join("; "));
    }
    Ok(())
}

fn timestamp_slug() -> String {
    let t = time::OffsetDateTime::now_utc();
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}.{:09}Z",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        t.nanosecond()
    )
}

fn write_synced_file(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    f.set_permissions(std::fs::Permissions::from_mode(mode))?;
    Ok(())
}

fn verify_current_live_for_backup(tls_dir: &Path, pin_paths: &PinPaths) -> Result<()> {
    let ca_path = tls_dir.join(pki::CA_CERT);
    let ca_bytes = std::fs::read(&ca_path)
        .with_context(|| format!("reading current {}", ca_path.display()))?;
    parse_ca_pem(&ca_bytes, &ca_path.display().to_string())?;

    let server_pem_path = tls_dir.join(pki::SERVER_PEM);
    match std::fs::read(&server_pem_path) {
        Ok(bytes) => {
            tls::identity_from_pem(&bytes, &bytes, &server_pem_path.display().to_string())?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let crt = tls_dir.join(pki::SERVER_CERT);
            let key = tls_dir.join(pki::SERVER_KEY);
            let cert_pem = std::fs::read(&crt)
                .with_context(|| format!("reading current {}", crt.display()))?;
            let key_pem = std::fs::read(&key)
                .with_context(|| format!("reading current {}", key.display()))?;
            tls::identity_from_pem(
                &cert_pem,
                &key_pem,
                &format!("{} + {}", crt.display(), key.display()),
            )?;
        }
        Err(e) => {
            return Err(e)
                .with_context(|| format!("reading current {}", server_pem_path.display()));
        }
    }

    if let Some(b) = tls::read_pin_file(&pin_paths.pins).map_err(|e| anyhow!(e))? {
        tls::parse_pin_bytes(&pin_paths.pins, &b).map_err(|e| anyhow!(e))?;
    }
    tls::read_revoked(pin_paths)?;
    Ok(())
}

/// Write a complete backup of the current TLS material and read it back from
/// disk to prove it is complete and loadable before modifying `tls_dir`.
fn create_verified_backup(
    tls_dir: &Path,
    pin_paths: &PinPaths,
    backup_root: &Path,
    api_was_active: bool,
    socket_was_active: bool,
) -> Result<VerifiedBackup> {
    use std::os::unix::fs::PermissionsExt;

    let ca_path = tls_dir.join(pki::CA_CERT);
    let ca_bytes = std::fs::read(&ca_path)
        .with_context(|| format!("reading current {}", ca_path.display()))?;
    parse_ca_pem(&ca_bytes, &ca_path.display().to_string())?;

    let server_pem_path = tls_dir.join(pki::SERVER_PEM);
    let old_server_pem = match std::fs::read(&server_pem_path) {
        Ok(bytes) => {
            tls::identity_from_pem(&bytes, &bytes, &server_pem_path.display().to_string())?;
            Some(bytes)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let crt = tls_dir.join(pki::SERVER_CERT);
            let key = tls_dir.join(pki::SERVER_KEY);
            let cert_pem = std::fs::read(&crt)
                .with_context(|| format!("reading current {}", crt.display()))?;
            let key_pem = std::fs::read(&key)
                .with_context(|| format!("reading current {}", key.display()))?;
            tls::identity_from_pem(
                &cert_pem,
                &key_pem,
                &format!("{} + {}", crt.display(), key.display()),
            )?;
            None
        }
        Err(e) => {
            return Err(e)
                .with_context(|| format!("reading current {}", server_pem_path.display()));
        }
    };

    let old_pins = tls::read_pin_file(&pin_paths.pins).map_err(|e| anyhow!(e))?;
    if let Some(ref b) = old_pins {
        tls::parse_pin_bytes(&pin_paths.pins, b).map_err(|e| anyhow!(e))?;
    }
    let old_revoked = tls::read_pin_file(&pin_paths.revoked).map_err(|e| anyhow!(e))?;
    if let Some(ref b) = old_revoked {
        let s = std::str::from_utf8(b).context("clients.pins.revoked is not UTF-8")?;
        tls::parse_revoked(s).context("clients.pins.revoked does not parse")?;
    }
    let had_marker = pin_paths.marker.exists();

    std::fs::create_dir_all(backup_root)
        .with_context(|| format!("creating {}", backup_root.display()))?;
    std::fs::set_permissions(backup_root, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("setting permissions on {}", backup_root.display()))?;

    let mut dir = None;
    for _ in 0..16 {
        let candidate = backup_root.join(format!("cutover-{}", timestamp_slug()));
        match std::fs::create_dir(&candidate) {
            Ok(()) => {
                std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o700))?;
                dir = Some(candidate);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("creating {}", candidate.display())),
        }
    }
    let dir = dir.ok_or_else(|| anyhow!("could not allocate backup directory"))?;

    let manifest = BackupManifest {
        had_server_pem: old_server_pem.is_some(),
        had_clients_pins: old_pins.is_some(),
        had_revoked: old_revoked.is_some(),
        had_marker,
        api_was_active,
        socket_was_active,
    };

    write_synced_file(&dir.join(pki::CA_CERT), &ca_bytes, 0o600)?;
    if let Some(ref pem) = old_server_pem {
        write_synced_file(&dir.join(pki::SERVER_PEM), pem, 0o600)?;
    }
    if let Some(ref pins) = old_pins {
        write_synced_file(&dir.join(pki::CLIENT_PINS), pins, 0o600)?;
    }
    if let Some(ref rev) = old_revoked {
        write_synced_file(&dir.join(pki::CLIENT_PINS_REVOKED), rev, 0o600)?;
    }
    write_synced_file(
        &dir.join(BACKUP_MANIFEST),
        &serde_json::to_vec_pretty(&manifest)?,
        0o600,
    )?;
    tls::sync_dir(&dir)?;
    tls::sync_dir(backup_root)?;

    // Read-back verification from disk before any live file is modified.
    let rb_ca = std::fs::read(dir.join(pki::CA_CERT)).context("verifying backed-up ca.crt")?;
    parse_ca_pem(&rb_ca, "backed-up ca.crt")?;
    if manifest.had_server_pem {
        let rb_srv =
            std::fs::read(dir.join(pki::SERVER_PEM)).context("verifying backed-up server.pem")?;
        tls::identity_from_pem(&rb_srv, &rb_srv, "backed-up server.pem")?;
    }
    if manifest.had_clients_pins {
        let rb_pins = std::fs::read(dir.join(pki::CLIENT_PINS))
            .context("verifying backed-up clients.pins")?;
        tls::parse_pin_bytes(&dir.join(pki::CLIENT_PINS), &rb_pins)
            .map_err(|e| anyhow!("verifying backed-up clients.pins: {e}"))?;
    }
    if manifest.had_revoked {
        let rb_rev = std::fs::read(dir.join(pki::CLIENT_PINS_REVOKED))
            .context("verifying backed-up clients.pins.revoked")?;
        let s = std::str::from_utf8(&rb_rev).context("backed-up clients.pins.revoked UTF-8")?;
        tls::parse_revoked(s).context("verifying backed-up clients.pins.revoked")?;
    }

    Ok(VerifiedBackup { dir, manifest })
}

fn compute_next_revoked(
    pin_paths: &PinPaths,
    new_pins: &BTreeSet<(String, String)>,
) -> Result<(Option<Vec<u8>>, usize)> {
    let (mut rev_text, rev_set) = tls::read_revoked(pin_paths)?;
    let refused: Vec<String> = new_pins
        .iter()
        .filter(|(_, pin)| rev_set.contains(pin))
        .map(|(cn, pin)| format!("{pin} ({cn})"))
        .collect();
    if !refused.is_empty() {
        bail!(
            "replacement pin(s) are already on {}: {}; nothing changed",
            pin_paths.revoked.display(),
            refused.join(", ")
        );
    }

    let new_keys: BTreeSet<&str> = new_pins.iter().map(|(_, p)| p.as_str()).collect();
    let old_set = match tls::read_pin_file(&pin_paths.pins).map_err(|e| anyhow!(e))? {
        Some(b) => tls::parse_pin_bytes(&pin_paths.pins, &b).map_err(|e| anyhow!(e))?,
        None => BTreeSet::new(),
    };
    let to_revoke: BTreeSet<&str> = old_set
        .iter()
        .map(|(_, p)| p.as_str())
        .filter(|p| !new_keys.contains(p) && !rev_set.contains(*p))
        .collect();
    if to_revoke.is_empty() {
        return Ok((None, 0));
    }
    if rev_text.is_empty() {
        rev_text.push_str(
            "# Revoked client key pins: `pki pins-install` refuses them.\n# Re-enable one only deliberately: `panoptikon-gw pki pins-unrevoke --spki <pin>`.\n",
        );
    }
    if !rev_text.ends_with('\n') {
        rev_text.push('\n');
    }
    for key in &to_revoke {
        rev_text.push_str(key);
        rev_text.push('\n');
    }
    if rev_text.len() as u64 > tls::MAX_PIN_FILE {
        bail!(
            "{} would exceed {} bytes after revoking replaced keys; nothing changed",
            pin_paths.revoked.display(),
            tls::MAX_PIN_FILE
        );
    }
    Ok((Some(rev_text.into_bytes()), to_revoke.len()))
}

fn ensure_marker(marker: &Path) -> Result<()> {
    if marker.exists() {
        return Ok(());
    }
    let state_dir = marker
        .parent()
        .ok_or_else(|| anyhow!("{} has no directory", marker.display()))?;
    std::fs::create_dir_all(state_dir)
        .with_context(|| format!("creating {}", state_dir.display()))?;
    std::fs::write(
        marker,
        "# panoptikon-gw: client key pinning is enforced; a missing or broken clients.pins refuses every client.\n# Leave pinning only with `panoptikon-gw pki pins-disable` and a service restart.\n",
    )
    .with_context(|| format!("writing {}", marker.display()))?;
    tls::sync_dir(state_dir)
}

fn remove_if_exists(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => {
            if let Some(dir) = path.parent() {
                if dir.exists() {
                    tls::sync_dir(dir)?;
                }
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
    }
}

fn rollback_from_backup(
    tls_dir: &Path,
    root: &Path,
    pin_paths: &PinPaths,
    key_gid: Option<u32>,
    backup: &VerifiedBackup,
    runtime: &dyn RuntimeControl,
) -> Result<()> {
    let _ = runtime.stop_api_for_rollback();

    let ca_bytes = std::fs::read(backup.dir.join(pki::CA_CERT))
        .context("reading ca.crt from verified backup")?;
    tls::replace_small_file(&tls_dir.join(pki::CA_CERT), &ca_bytes, 0o644)?;

    if backup.manifest.had_server_pem {
        let pem = std::fs::read(backup.dir.join(pki::SERVER_PEM))
            .context("reading server.pem from verified backup")?;
        tls::stage_and_switch(tls_dir, pki::SERVER_PEM, &pem, key_gid, |_| Ok(()))?;
    } else {
        remove_if_exists(&tls_dir.join(pki::SERVER_PEM))?;
    }

    if backup.manifest.had_clients_pins {
        let pins = std::fs::read(backup.dir.join(pki::CLIENT_PINS))
            .context("reading clients.pins from verified backup")?;
        tls::replace_small_file(&pin_paths.pins, &pins, 0o644)?;
    } else {
        remove_if_exists(&pin_paths.pins)?;
    }

    if backup.manifest.had_revoked {
        let rev = std::fs::read(backup.dir.join(pki::CLIENT_PINS_REVOKED))
            .context("reading clients.pins.revoked from verified backup")?;
        tls::replace_small_file(&pin_paths.revoked, &rev, 0o600)?;
    } else {
        remove_if_exists(&pin_paths.revoked)?;
    }

    if !backup.manifest.had_marker {
        remove_if_exists(&pin_paths.marker)?;
    } else {
        ensure_marker(&pin_paths.marker)?;
    }

    tls::server_config(tls_dir, root).context("verifying restored TLS configuration")?;
    runtime
        .start_and_verify(
            backup.manifest.api_was_active,
            backup.manifest.socket_was_active,
        )
        .context("restarting API after rollback")?;
    Ok(())
}

/// Run the scripted, verified CA cutover on `opts.root`.
pub fn cutover(opts: &CutoverOptions) -> Result<CutoverReport> {
    if opts.root == Path::new("/") {
        cutover_with(opts, &LiveRuntime, |_| Ok(()))
    } else {
        cutover_with(opts, &ScratchRuntime, |_| Ok(()))
    }
}

/// Core implementation with injectable [`RuntimeControl`] and swap-step hook
/// for deterministic testing of exclusion, clearness, and rollback paths.
pub fn cutover_with(
    opts: &CutoverOptions,
    runtime: &dyn RuntimeControl,
    mut on_step: impl FnMut(SwapStep) -> Result<()>,
) -> Result<CutoverReport> {
    let prepared = prepare_cutover(opts)?;
    let store = Store::new(&opts.root);
    let pin_paths = PinPaths::new(&opts.tls_dir, &opts.root);

    if opts.dry_run {
        let helpers = runtime.active_helper_instances()?;
        if !helpers.is_empty() {
            bail!(
                "privileged helper request(s) currently running: {}",
                helpers.join(", ")
            );
        }
        let _store_lock = store
            .try_writer_lock()?
            .ok_or_else(|| anyhow!("store writer lock is held by another operation"))?;
        let _apply_lock = apply::try_lock(&opts.root)?
            .ok_or_else(|| anyhow!("apply lock is held by another operation"))?;
        let _pins_lock = tls::try_pins_write_lock(&pin_paths)?
            .ok_or_else(|| anyhow!("pins lock is held by another operation"))?;
        check_gateway_clear(&store, &opts.root, runtime)?;
        let (_, revoked_old_keys) = compute_next_revoked(&pin_paths, &prepared.pins_set)?;
        verify_current_live_for_backup(&opts.tls_dir, &pin_paths)?;
        return Ok(CutoverReport {
            dry_run: true,
            warnings: prepared.warnings,
            backup_dir: None,
            installed_pins: prepared.pins_set.len(),
            revoked_old_keys,
        });
    }

    // Step 1: stop API and helper socket so no new helper requests can start.
    let (api_was_active, socket_was_active) = runtime.stop_api_and_socket()?;

    // Helper closure to restore stopped services on any pre-swap refusal.
    let restore_services = |err: anyhow::Error| -> anyhow::Error {
        if let Err(restart_err) = runtime.start_and_verify(api_was_active, socket_was_active) {
            return anyhow!(
                "{err:#}; additionally failed to restore stopped API services: {restart_err:#}"
            );
        }
        err
    };

    // Step 2: verify zero helper instances are still running.
    let helpers = match runtime.active_helper_instances() {
        Ok(h) => h,
        Err(e) => return Err(restore_services(e)),
    };
    if !helpers.is_empty() {
        return Err(restore_services(anyhow!(
            "privileged helper request(s) still running: {}; refusing cutover",
            helpers.join(", ")
        )));
    }

    // Step 3: take store writer lock -> apply lock -> pins lock (canonical order).
    let _store_lock = match store.try_writer_lock() {
        Ok(Some(l)) => l,
        Ok(None) => {
            return Err(restore_services(anyhow!(
                "store writer lock is held by another operation; refusing cutover"
            )))
        }
        Err(e) => return Err(restore_services(e)),
    };
    let _apply_lock = match apply::try_lock(&opts.root) {
        Ok(Some(l)) => l,
        Ok(None) => {
            return Err(restore_services(anyhow!(
                "apply lock is held by another operation; refusing cutover"
            )))
        }
        Err(e) => return Err(restore_services(e)),
    };
    let _pins_lock = match tls::try_pins_write_lock(&pin_paths) {
        Ok(Some(l)) => l,
        Ok(None) => {
            return Err(restore_services(anyhow!(
                "pins lock is held by another operation; refusing cutover"
            )))
        }
        Err(e) => return Err(restore_services(e)),
    };

    // Step 4: check clearness under exclusion (no pending, no failed rollback,
    // no active/confirmed mismatch, no failed/inactive units).
    if let Err(e) = check_gateway_clear(&store, &opts.root, runtime) {
        return Err(restore_services(e));
    }

    // Step 5: check revoked list and compute updated revoked list.
    let (next_revoked, revoked_old_keys) =
        match compute_next_revoked(&pin_paths, &prepared.pins_set) {
            Ok(v) => v,
            Err(e) => return Err(restore_services(e)),
        };

    // Step 6: write and read-back-verify backup before mutating tls_dir.
    let backup_root = opts
        .backup_root
        .clone()
        .unwrap_or_else(|| opts.root.join(CUTOVER_BACKUP_REL));
    let backup = match create_verified_backup(
        &opts.tls_dir,
        &pin_paths,
        &backup_root,
        api_was_active,
        socket_was_active,
    ) {
        Ok(b) => b,
        Err(e) => {
            return Err(restore_services(
                e.context("creating verified pre-cutover backup"),
            ))
        }
    };

    // Step 7: swap files atomically, verify on-disk ServerConfig + pins, and
    // start & verify the API. Any failure triggers defined rollback.
    let swap_result: Result<()> = (|| {
        tls::replace_small_file(&opts.tls_dir.join(pki::CA_CERT), &prepared.ca_pem, 0o644)?;
        on_step(SwapStep::AfterCa)?;

        tls::stage_and_switch(
            &opts.tls_dir,
            pki::SERVER_PEM,
            &prepared.server_pem,
            opts.key_gid,
            |_| Ok(()),
        )?;
        on_step(SwapStep::AfterServer)?;

        if let Some(ref rev_bytes) = next_revoked {
            tls::replace_small_file(&pin_paths.revoked, rev_bytes, 0o600)?;
        }
        on_step(SwapStep::AfterRevoked)?;

        tls::replace_small_file(&pin_paths.pins, &prepared.pins_bytes, 0o644)?;
        on_step(SwapStep::AfterPins)?;

        ensure_marker(&pin_paths.marker)?;
        on_step(SwapStep::AfterMarker)?;

        tls::server_config(&opts.tls_dir, &opts.root)
            .context("verifying new on-disk TLS configuration")?;
        on_step(SwapStep::AfterVerify)?;

        runtime
            .start_and_verify(true, true)
            .context("starting API with new TLS configuration")?;
        Ok(())
    })();

    if let Err(cutover_err) = swap_result {
        match rollback_from_backup(
            &opts.tls_dir,
            &opts.root,
            &pin_paths,
            opts.key_gid,
            &backup,
            runtime,
        ) {
            Ok(()) => bail!(
                "cutover failed ({cutover_err:#}); rolled back to previous TLS state from {} and restored API",
                backup.dir.display()
            ),
            Err(rb_err) => bail!(
                "CRITICAL: cutover failed ({cutover_err:#}) AND rollback failed ({rb_err:#}); verified backup is preserved at {}",
                backup.dir.display()
            ),
        }
    }

    Ok(CutoverReport {
        dry_run: false,
        warnings: prepared.warnings,
        backup_dir: Some(backup.dir),
        installed_pins: prepared.pins_set.len(),
        revoked_old_keys,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct FakeRuntime {
        api_active: AtomicBool,
        socket_active: AtomicBool,
        helpers: Vec<String>,
        unhealthy: Vec<String>,
        fail_start_count: AtomicUsize,
        fail_rollback_start: AtomicBool,
        stop_calls: AtomicUsize,
        start_calls: AtomicUsize,
    }

    impl FakeRuntime {
        fn healthy() -> Self {
            Self {
                api_active: AtomicBool::new(true),
                socket_active: AtomicBool::new(true),
                helpers: Vec::new(),
                unhealthy: Vec::new(),
                fail_start_count: AtomicUsize::new(0),
                fail_rollback_start: AtomicBool::new(false),
                stop_calls: AtomicUsize::new(0),
                start_calls: AtomicUsize::new(0),
            }
        }
    }

    impl RuntimeControl for FakeRuntime {
        fn stop_api_and_socket(&self) -> Result<(bool, bool)> {
            self.stop_calls.fetch_add(1, Ordering::SeqCst);
            let a = self.api_active.swap(false, Ordering::SeqCst);
            let s = self.socket_active.swap(false, Ordering::SeqCst);
            Ok((a, s))
        }

        fn active_helper_instances(&self) -> Result<Vec<String>> {
            Ok(self.helpers.clone())
        }

        fn unhealthy_units(&self, _gen_units: &[String]) -> Result<Vec<String>> {
            Ok(self.unhealthy.clone())
        }

        fn start_and_verify(&self, start_api: bool, start_socket: bool) -> Result<()> {
            self.start_calls.fetch_add(1, Ordering::SeqCst);
            let rem = self.fail_start_count.load(Ordering::SeqCst);
            if rem > 0 {
                self.fail_start_count.fetch_sub(1, Ordering::SeqCst);
                bail!("simulated panoptikon-gw-api.service start failure");
            }
            if self.fail_rollback_start.load(Ordering::SeqCst) {
                bail!("simulated rollback API restart failure");
            }
            if start_socket {
                self.socket_active.store(true, Ordering::SeqCst);
            }
            if start_api {
                self.api_active.store(true, Ordering::SeqCst);
            }
            Ok(())
        }

        fn stop_api_for_rollback(&self) -> Result<()> {
            self.api_active.store(false, Ordering::SeqCst);
            Ok(())
        }
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        tls_dir: PathBuf,
        new_bundle: PathBuf,
        old_client_pin: String,
        new_client_pin: String,
    }

    impl Fixture {
        fn new(install_initial_pins: bool, install_server_pem: bool) -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("root");
            let tls_dir = root.join("etc/panoptikon-gw/api");
            std::fs::create_dir_all(&tls_dir).unwrap();

            // Old CA + server + client
            let old_ca = tmp.path().join("old-ca");
            pki::init(&old_ca, "Old CA", 30).unwrap();
            let old_srv = tmp.path().join("old-srv");
            pki::issue(
                &old_ca,
                &old_srv,
                pki::Kind::Server,
                "gw",
                &["127.0.0.1".parse().unwrap()],
                &[],
                30,
            )
            .unwrap();
            let old_cli = tmp.path().join("old-cli");
            pki::issue(
                &old_ca,
                &old_cli,
                pki::Kind::Client,
                "controller",
                &[],
                &[],
                30,
            )
            .unwrap();
            let old_client_pin = pki::pin_line(&old_cli.join(pki::CLIENT_CERT)).unwrap();

            std::fs::copy(old_srv.join(pki::CA_CERT), tls_dir.join(pki::CA_CERT)).unwrap();
            std::fs::copy(
                old_srv.join(pki::SERVER_CERT),
                tls_dir.join(pki::SERVER_CERT),
            )
            .unwrap();
            std::fs::copy(old_srv.join(pki::SERVER_KEY), tls_dir.join(pki::SERVER_KEY)).unwrap();
            if install_server_pem {
                tls::install_server(&tls_dir, &old_srv, None, &["127.0.0.1".into()]).unwrap();
            }
            if install_initial_pins {
                tls::install_pins(
                    &PinPaths::new(&tls_dir, &root),
                    None,
                    std::slice::from_ref(&old_client_pin),
                )
                .unwrap();
            }

            // New CA + server + client
            let new_ca = tmp.path().join("new-ca");
            pki::init(&new_ca, "New CA", 30).unwrap();
            let new_bundle = tmp.path().join("new-srv");
            pki::issue(
                &new_ca,
                &new_bundle,
                pki::Kind::Server,
                "gw",
                &["127.0.0.1".parse().unwrap()],
                &[],
                30,
            )
            .unwrap();
            let new_cli = tmp.path().join("new-cli");
            pki::issue(
                &new_ca,
                &new_cli,
                pki::Kind::Client,
                "controller",
                &[],
                &[],
                30,
            )
            .unwrap();
            let new_client_pin = pki::pin_line(&new_cli.join(pki::CLIENT_CERT)).unwrap();

            Self {
                _tmp: tmp,
                root,
                tls_dir,
                new_bundle,
                old_client_pin,
                new_client_pin,
            }
        }

        fn opts(&self) -> CutoverOptions {
            CutoverOptions {
                tls_dir: self.tls_dir.clone(),
                root: self.root.clone(),
                from: self.new_bundle.clone(),
                ca_cert: None,
                pins: vec![self.new_client_pin.clone()],
                pins_from: None,
                deny_all: false,
                expected_names: vec!["127.0.0.1".into()],
                key_gid: None,
                backup_root: None,
                dry_run: false,
            }
        }
    }

    #[test]
    fn cutover_swaps_ca_server_and_pins_and_revokes_old_keys() {
        let fx = Fixture::new(true, true);
        let rt = FakeRuntime::healthy();
        let old_ca = std::fs::read(fx.tls_dir.join(pki::CA_CERT)).unwrap();
        let old_srv = std::fs::read(fx.tls_dir.join(pki::SERVER_PEM)).unwrap();

        let report = cutover_with(&fx.opts(), &rt, |_| Ok(())).unwrap();
        assert!(!report.dry_run);
        assert_eq!(report.installed_pins, 1);
        assert_eq!(report.revoked_old_keys, 1);
        assert!(report.backup_dir.as_ref().unwrap().is_dir());
        assert!(rt.api_active.load(Ordering::SeqCst));
        assert!(rt.socket_active.load(Ordering::SeqCst));

        assert_ne!(
            std::fs::read(fx.tls_dir.join(pki::CA_CERT)).unwrap(),
            old_ca
        );
        assert_ne!(
            std::fs::read(fx.tls_dir.join(pki::SERVER_PEM)).unwrap(),
            old_srv
        );

        let loaded = tls::server_config(&fx.tls_dir, &fx.root).unwrap();
        let (new_cn, new_spki) = fx.new_client_pin.split_once(' ').unwrap();
        let (old_cn, old_spki) = fx.old_client_pin.split_once(' ').unwrap();
        assert!(loaded.pins.allows(Some(new_cn), Some(new_spki)));
        assert!(!loaded.pins.allows(Some(old_cn), Some(old_spki)));

        // Old key is on clients.pins.revoked so a stale pin list cannot re-add it.
        let err = tls::install_pins(
            &PinPaths::new(&fx.tls_dir, &fx.root),
            None,
            std::slice::from_ref(&fx.old_client_pin),
        )
        .unwrap_err();
        assert!(err.to_string().contains("revoked"), "{err:#}");
    }

    // Finding 1: refuses when a privileged helper instance is in flight, or when
    // any exclusion lock (store writer, apply, pins) is held.
    #[test]
    fn finding1_refuses_when_helper_in_flight_or_locks_held() {
        // 1a. Active helper instance
        let fx = Fixture::new(true, true);
        let mut rt = FakeRuntime::healthy();
        rt.helpers = vec!["panoptikon-gw-priv@42.service".into()];
        let err = cutover_with(&fx.opts(), &rt, |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("helper request"), "{err:#}");
        assert!(rt.api_active.load(Ordering::SeqCst), "API must be restored");

        // 1b. Store writer lock held
        let fx = Fixture::new(true, true);
        let rt = FakeRuntime::healthy();
        let _store_lock = Store::new(&fx.root).writer_lock().unwrap();
        let err = cutover_with(&fx.opts(), &rt, |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("store writer lock"), "{err:#}");
        assert!(rt.api_active.load(Ordering::SeqCst));
        drop(_store_lock);

        // 1c. Apply lock held
        let fx = Fixture::new(true, true);
        let rt = FakeRuntime::healthy();
        let _apply_lock = apply::lock(&fx.root).unwrap();
        let err = cutover_with(&fx.opts(), &rt, |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("apply lock"), "{err:#}");
        assert!(rt.api_active.load(Ordering::SeqCst));
        drop(_apply_lock);
    }

    // Finding 2: clearness check and swap happen under one continuous exclusion
    // holding both store writer lock and apply lock; pending state is refused.
    #[test]
    fn finding2_holds_store_and_apply_locks_throughout_cutover_and_refuses_pending() {
        // 2a. Verify both locks are held during swap steps
        let fx = Fixture::new(true, true);
        let rt = FakeRuntime::healthy();
        let root_for_hook = fx.root.clone();
        let mut saw_steps = 0usize;
        cutover_with(&fx.opts(), &rt, |_step| {
            saw_steps += 1;
            assert!(
                Store::new(&root_for_hook)
                    .try_writer_lock()
                    .unwrap()
                    .is_none(),
                "store writer lock must stay held throughout swap"
            );
            assert!(
                apply::try_lock(&root_for_hook).unwrap().is_none(),
                "apply lock must stay held throughout swap"
            );
            Ok(())
        })
        .unwrap();
        assert_eq!(saw_steps, 6);

        // 2b. Pending apply generation in state.json is refused
        let fx = Fixture::new(true, true);
        let rt = FakeRuntime::healthy();
        let st_path = fx.root.join(apply::STATE);
        std::fs::create_dir_all(st_path.parent().unwrap()).unwrap();
        let pending_state = apply::State {
            confirmed: Some(1),
            pending: Some(2),
            ..Default::default()
        };
        std::fs::write(&st_path, serde_json::to_vec(&pending_state).unwrap()).unwrap();
        let err = cutover_with(&fx.opts(), &rt, |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("pending"), "{err:#}");
        assert!(rt.api_active.load(Ordering::SeqCst));
    }

    // Finding 4: failed rollback (`state.json.restore` present after `pending`
    // cleared) and failed gateway units are reported as NOT clear.
    #[test]
    fn finding4_reports_failed_rollback_and_failed_units_as_not_clear() {
        // 4a. state.json.pending is None, but state.json.restore is Some(...)
        let fx = Fixture::new(true, true);
        let rt = FakeRuntime::healthy();
        let st_path = fx.root.join(apply::STATE);
        std::fs::create_dir_all(st_path.parent().unwrap()).unwrap();
        let mut services = BTreeMap::new();
        services.insert("nftables.service".into(), true);
        let failed_rb = apply::State {
            confirmed: Some(1),
            pending: None,
            restore: Some(apply::Restore {
                paths: BTreeSet::from(["etc/nftables.conf".into()]),
                services,
                sysctls: BTreeMap::new(),
                unbound_restart: true,
            }),
            ..Default::default()
        };
        std::fs::write(&st_path, serde_json::to_vec(&failed_rb).unwrap()).unwrap();
        let err = cutover_with(&fx.opts(), &rt, |_| Ok(())).unwrap_err();
        assert!(
            err.to_string().contains("incomplete/failed rollback"),
            "{err:#}"
        );
        assert!(rt.api_active.load(Ordering::SeqCst));

        // 4b. Failed gateway unit reported by systemd
        let fx = Fixture::new(true, true);
        let mut rt = FakeRuntime::healthy();
        rt.unhealthy = vec!["panoptikon-gw-guard@3.service (failed)".into()];
        let err = cutover_with(&fx.opts(), &rt, |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("unhealthy or failed"), "{err:#}");
        assert!(rt.api_active.load(Ordering::SeqCst));
    }

    // Atomic swap + defined rollback: failure at any swap step or API start
    // restores the exact pre-cutover CA, server.pem, pins, revoked, marker.
    #[test]
    fn rollback_restores_exact_state_on_failure_at_every_step() {
        let steps = [
            SwapStep::AfterCa,
            SwapStep::AfterServer,
            SwapStep::AfterRevoked,
            SwapStep::AfterPins,
            SwapStep::AfterMarker,
            SwapStep::AfterVerify,
        ];
        for fail_at in steps {
            let fx = Fixture::new(true, true);
            let rt = FakeRuntime::healthy();
            let old_ca = std::fs::read(fx.tls_dir.join(pki::CA_CERT)).unwrap();
            let old_srv = std::fs::read(fx.tls_dir.join(pki::SERVER_PEM)).unwrap();
            let old_pins = std::fs::read(fx.tls_dir.join(pki::CLIENT_PINS)).unwrap();

            let err = cutover_with(&fx.opts(), &rt, |step| {
                if step == fail_at {
                    bail!("injected failure at {step:?}");
                }
                Ok(())
            })
            .unwrap_err();
            assert!(
                err.to_string().contains("rolled back"),
                "{fail_at:?}: {err:#}"
            );
            assert_eq!(
                std::fs::read(fx.tls_dir.join(pki::CA_CERT)).unwrap(),
                old_ca
            );
            assert_eq!(
                std::fs::read(fx.tls_dir.join(pki::SERVER_PEM)).unwrap(),
                old_srv
            );
            assert_eq!(
                std::fs::read(fx.tls_dir.join(pki::CLIENT_PINS)).unwrap(),
                old_pins
            );
            assert!(
                !fx.tls_dir.join(pki::CLIENT_PINS_REVOKED).exists(),
                "revoked file created during failed cutover must be removed on rollback"
            );
            assert!(rt.api_active.load(Ordering::SeqCst));
            tls::server_config(&fx.tls_dir, &fx.root).unwrap();
        }

        // Failure when starting panoptikon-gw-api.service after swap
        let fx = Fixture::new(true, true);
        let rt = FakeRuntime::healthy();
        rt.fail_start_count.store(1, Ordering::SeqCst);
        let old_ca = std::fs::read(fx.tls_dir.join(pki::CA_CERT)).unwrap();
        let err = cutover_with(&fx.opts(), &rt, |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("rolled back"), "{err:#}");
        assert_eq!(
            std::fs::read(fx.tls_dir.join(pki::CA_CERT)).unwrap(),
            old_ca
        );
        assert!(rt.api_active.load(Ordering::SeqCst));
    }

    #[test]
    fn rollback_from_legacy_unpinned_removes_new_server_pem_and_marker() {
        let fx = Fixture::new(false, false);
        let rt = FakeRuntime::healthy();
        rt.fail_start_count.store(1, Ordering::SeqCst);
        let old_ca = std::fs::read(fx.tls_dir.join(pki::CA_CERT)).unwrap();

        let err = cutover_with(&fx.opts(), &rt, |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("rolled back"), "{err:#}");
        assert_eq!(
            std::fs::read(fx.tls_dir.join(pki::CA_CERT)).unwrap(),
            old_ca
        );
        assert!(!fx.tls_dir.join(pki::SERVER_PEM).exists());
        assert!(!fx.tls_dir.join(pki::CLIENT_PINS).exists());
        assert!(!fx.root.join(pki::PINS_ENFORCED_REL).exists());
        tls::server_config(&fx.tls_dir, &fx.root).unwrap();
    }

    #[test]
    fn refuses_mismatched_ca_chain_and_wrong_san() {
        let fx = Fixture::new(true, true);
        let rt = FakeRuntime::healthy();

        // Server cert from new_bundle paired with OLD ca.crt -> chain mismatch!
        let mut opts = fx.opts();
        opts.ca_cert = Some(fx.tls_dir.join(pki::CA_CERT));
        let err = cutover_with(&opts, &rt, |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("does not chain"), "{err:#}");
        assert_eq!(
            rt.stop_calls.load(Ordering::SeqCst),
            0,
            "must fail before stopping API"
        );

        // Wrong SAN
        let mut opts = fx.opts();
        opts.expected_names = vec!["192.0.2.99".into()];
        let err = cutover_with(&opts, &rt, |_| Ok(())).unwrap_err();
        assert!(
            err.to_string().contains("subject alternative names"),
            "{err:#}"
        );
        assert_eq!(rt.stop_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn dry_run_validates_without_stopping_or_mutating() {
        let fx = Fixture::new(true, true);
        let rt = FakeRuntime::healthy();
        let old_ca = std::fs::read(fx.tls_dir.join(pki::CA_CERT)).unwrap();
        let mut opts = fx.opts();
        opts.dry_run = true;

        let report = cutover_with(&opts, &rt, |_| Ok(())).unwrap();
        assert!(report.dry_run);
        assert!(report.backup_dir.is_none());
        assert_eq!(rt.stop_calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            std::fs::read(fx.tls_dir.join(pki::CA_CERT)).unwrap(),
            old_ca
        );
    }

    #[test]
    fn double_failure_reports_critical_and_preserves_backup() {
        let fx = Fixture::new(true, true);
        let rt = FakeRuntime::healthy();
        rt.fail_start_count.store(1, Ordering::SeqCst);
        rt.fail_rollback_start.store(true, Ordering::SeqCst);

        let err = cutover_with(&fx.opts(), &rt, |_| Ok(())).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("CRITICAL"), "{msg}");
        assert!(msg.contains("verified backup is preserved"), "{msg}");
    }
}
