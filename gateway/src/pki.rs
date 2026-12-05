//! `panoptikon-gw pki`: a small private CA for the gateway API (mTLS).
//!
//! - `init` creates `ca.crt` + `ca.key` in a directory that must stay off
//!   the gateway (the Controller host or an operator machine).
//! - `issue-server` signs the gateway's server certificate (`server.crt`,
//!   `server.key`) for its LAN address / name.
//! - `issue-client` signs a client certificate for the Controller
//!   (`client.crt`, `client.key`); its CN must be in
//!   `management.api.allowed_client_cns`. Every issue creates a new key.
//! - `pin` prints the `clients.pins` line of a client certificate: its CN
//!   and the SHA-256 of its SubjectPublicKeyInfo. With a pin file on the
//!   gateway only pinned keys are accepted, so removing a line revokes one
//!   client key. Runbook: `docs/gateway-mtls-runbook.md`.
//!
//! Keys are ECDSA P-256, written with mode 0600 and never overwritten.

use std::io::Write as _;
use std::net::IpAddr;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose, SanType,
};

pub const CA_CERT: &str = "ca.crt";
pub const CA_KEY: &str = "ca.key";
pub const SERVER_CERT: &str = "server.crt";
pub const SERVER_KEY: &str = "server.key";
pub const CLIENT_CERT: &str = "client.crt";
pub const CLIENT_KEY: &str = "client.key";
/// Server chain and key in one file on the gateway (`pki install-server`);
/// preferred over the legacy `server.crt` + `server.key`.
pub const SERVER_PEM: &str = "server.pem";
/// Prefix of the identities `pki install-server` replaced
/// (`server.pem.prev.<UTC timestamp>`, `--restore-previous`).
pub const SERVER_PEM_PREV_PREFIX: &str = "server.pem.prev.";
/// The identity a restore replaced (`--undo-restore`).
pub const SERVER_PEM_UNDO: &str = "server.pem.undo";
/// Per-client key pins next to the server certificate on the gateway.
pub const CLIENT_PINS: &str = "clients.pins";
/// SPKI pins revoked by `pki pins-revoke`/`pins-revoke-all`, next to
/// [`CLIENT_PINS`]: `pins-install` refuses them until `pki pins-unrevoke`.
pub const CLIENT_PINS_REVOKED: &str = "clients.pins.revoked";
/// Marker that makes pinning durable (a missing or broken pin file then
/// refuses every client, also after a restart). Relative to the gateway
/// root and outside the TLS directory, so replacing or restoring that
/// directory cannot turn enforcement off.
pub const PINS_ENFORCED_REL: &str = "var/lib/panoptikon-gw/pins-enforced";
/// Default client certificate lifetime. A client key is revoked through
/// its pin, so the lifetime bounds an unpinned (legacy) or forgotten key,
/// not the reaction to a compromise; renewal is a yearly runbook step.
pub const CLIENT_DAYS: u32 = 365;
/// Default server certificate lifetime.
pub const SERVER_DAYS: u32 = 825;

fn write_new(path: &Path, content: &str, mode: u32) -> Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(mode);
    }
    let mut f = o.open(path).with_context(|| {
        format!(
            "creating {} (existing files are never overwritten)",
            path.display()
        )
    })?;
    f.write_all(content.as_bytes())?;
    f.sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

fn validity(params: &mut CertificateParams, days: u32) -> Result<()> {
    if days == 0 || days > 3650 {
        bail!("--days must be 1..3650");
    }
    let now = time::OffsetDateTime::now_utc();
    params.not_before = now - time::Duration::minutes(5);
    params.not_after = now + time::Duration::days(i64::from(days));
    Ok(())
}

fn dn(cn: &str) -> DistinguishedName {
    let mut d = DistinguishedName::new();
    d.push(DnType::OrganizationName, "Panoptikon");
    d.push(DnType::CommonName, cn);
    d
}

fn check_cn(cn: &str) -> Result<()> {
    if !crate::check::is_client_cn(cn) {
        bail!("CN {cn:?}: use 1..64 of letters, digits, . - _ @");
    }
    Ok(())
}

/// Create a CA in `dir` (created with mode 0700 if missing).
pub fn init(dir: &Path, cn: &str, days: u32) -> Result<()> {
    if dir.join(CA_KEY).exists() || dir.join(CA_CERT).exists() {
        bail!(
            "{} already holds a CA; refusing to replace it",
            dir.display()
        );
    }
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let key = KeyPair::generate()?;
    let mut p = CertificateParams::default();
    p.distinguished_name = dn(cn);
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    validity(&mut p, days)?;
    let cert = p.self_signed(&key)?;
    write_new(&dir.join(CA_KEY), &key.serialize_pem(), 0o600)?;
    write_new(&dir.join(CA_CERT), &cert.pem(), 0o644)?;
    Ok(())
}

/// Copy the CA certificate next to an issued certificate.
fn copy_ca(ca_pem: &str, out: &Path) -> Result<()> {
    let dst = out.join(CA_CERT);
    match std::fs::read_to_string(&dst) {
        Ok(existing) if existing == ca_pem => Ok(()),
        Ok(_) => bail!(
            "{} exists and is a different CA; refusing to replace it",
            dst.display()
        ),
        Err(_) => write_new(&dst, ca_pem, 0o644),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Server,
    Client,
}

/// Sign a leaf certificate with the CA in `ca_dir`; write it to `out`.
pub fn issue(
    ca_dir: &Path,
    out: &Path,
    kind: Kind,
    cn: &str,
    ips: &[IpAddr],
    dns: &[String],
    days: u32,
) -> Result<()> {
    check_cn(cn)?;
    let (crt_name, key_name) = match kind {
        Kind::Server => (SERVER_CERT, SERVER_KEY),
        Kind::Client => (CLIENT_CERT, CLIENT_KEY),
    };
    if kind == Kind::Server && ips.is_empty() && dns.is_empty() {
        bail!("a server certificate needs at least one --ip or --dns");
    }
    let ca_pem = std::fs::read_to_string(ca_dir.join(CA_CERT))
        .with_context(|| format!("reading {}", ca_dir.join(CA_CERT).display()))?;
    let ca_key_pem = std::fs::read_to_string(ca_dir.join(CA_KEY))
        .with_context(|| format!("reading {}", ca_dir.join(CA_KEY).display()))?;
    let ca_key = KeyPair::from_pem(&ca_key_pem).context("CA key")?;
    let ca_params = CertificateParams::from_ca_cert_pem(&ca_pem).context("CA certificate")?;
    let ca_cert = ca_params.self_signed(&ca_key)?;

    std::fs::create_dir_all(out).with_context(|| format!("creating {}", out.display()))?;
    if out.join(crt_name).exists() || out.join(key_name).exists() {
        bail!(
            "{} already holds {crt_name}/{key_name}; refusing to overwrite",
            out.display()
        );
    }
    let key = KeyPair::generate()?;
    let mut p = CertificateParams::default();
    p.distinguished_name = dn(cn);
    p.is_ca = IsCa::ExplicitNoCa;
    p.use_authority_key_identifier_extension = true;
    p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    p.extended_key_usages = vec![match kind {
        Kind::Server => ExtendedKeyUsagePurpose::ServerAuth,
        Kind::Client => ExtendedKeyUsagePurpose::ClientAuth,
    }];
    let mut sans = Vec::new();
    for ip in ips {
        sans.push(SanType::IpAddress(*ip));
    }
    for d in dns {
        if !crate::check::is_dns_name(d) {
            bail!("--dns {d:?} is not a lowercase DNS name");
        }
        sans.push(SanType::DnsName(d.as_str().try_into()?));
    }
    p.subject_alt_names = sans;
    validity(&mut p, days)?;
    let cert = p.signed_by(&key, &ca_cert, &ca_key)?;
    write_new(&out.join(key_name), &key.serialize_pem(), 0o600)?;
    write_new(&out.join(crt_name), &cert.pem(), 0o644)?;
    copy_ca(&ca_pem, out)?;
    Ok(())
}

/// A DER certificate with nothing after it (trailing bytes are refused).
fn parse_exact(der: &[u8]) -> Option<x509_parser::certificate::X509Certificate<'_>> {
    match x509_parser::parse_x509_certificate(der) {
        Ok(([], cert)) => Some(cert),
        _ => None,
    }
}

/// Subject CN of a DER certificate.
pub fn common_name(der: &[u8]) -> Option<String> {
    let cert = parse_exact(der)?;
    let cn = cert
        .subject()
        .iter_common_name()
        .next()?
        .as_str()
        .ok()?
        .to_string();
    Some(cn)
}

/// `sha256/<base64>` of the SubjectPublicKeyInfo of a DER certificate (the
/// same value as `openssl x509 -pubkey -noout | openssl pkey -pubin -outform
/// der | openssl dgst -sha256 -binary | base64`).
pub fn spki_pin(der: &[u8]) -> Option<String> {
    use sha2::Digest as _;
    let cert = parse_exact(der)?;
    let digest = sha2::Sha256::digest(cert.public_key().raw);
    Some(format!(
        "sha256/{}",
        base64::engine::general_purpose::STANDARD.encode(digest)
    ))
}

/// Syntax of a pin as written in `clients.pins`.
pub fn is_spki_pin(s: &str) -> bool {
    s.strip_prefix("sha256/")
        .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
        .is_some_and(|d| d.len() == 32)
}

/// The `clients.pins` line (`<cn> sha256/<base64>`) of a PEM client
/// certificate.
pub fn pin_line(cert: &Path) -> Result<String> {
    use rustls_pki_types::pem::PemObject;
    let der = rustls_pki_types::CertificateDer::from_pem_file(cert)
        .with_context(|| format!("reading {}", cert.display()))?;
    let cn =
        common_name(der.as_ref()).ok_or_else(|| anyhow!("{}: no subject CN", cert.display()))?;
    check_cn(&cn)?;
    let pin = spki_pin(der.as_ref())
        .ok_or_else(|| anyhow!("{}: unreadable public key", cert.display()))?;
    Ok(format!("{cn} {pin}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls_pki_types::pem::PemObject;
    use rustls_pki_types::CertificateDer;

    #[test]
    fn init_issue_and_modes() {
        let tmp = tempfile::tempdir().unwrap();
        let ca = tmp.path().join("ca");
        init(&ca, "Test CA", 30).unwrap();
        assert!(init(&ca, "Test CA", 30).is_err(), "CA is never replaced");
        let out = tmp.path().join("srv");
        issue(
            &ca,
            &out,
            Kind::Server,
            "gw",
            &["127.0.0.1".parse().unwrap()],
            &["gw.example.test".into()],
            30,
        )
        .unwrap();
        let cli = tmp.path().join("cli");
        issue(&ca, &cli, Kind::Client, "controller", &[], &[], 30).unwrap();
        assert!(issue(&ca, &cli, Kind::Client, "controller", &[], &[], 30).is_err());
        assert!(issue(&ca, &cli, Kind::Client, "bad cn", &[], &[], 30).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [ca.join(CA_KEY), out.join(SERVER_KEY), cli.join(CLIENT_KEY)] {
                let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "{}", p.display());
            }
        }
        let der = CertificateDer::from_pem_file(cli.join(CLIENT_CERT)).unwrap();
        assert_eq!(common_name(&der).as_deref(), Some("controller"));
        assert!(!out.join(CA_KEY).exists(), "the CA key stays in the CA dir");

        // Pins: per key, stable across reads, new with every issue.
        let line = pin_line(&cli.join(CLIENT_CERT)).unwrap();
        let (cn, pin) = line.split_once(' ').unwrap();
        assert_eq!(cn, "controller");
        assert!(is_spki_pin(pin), "{pin}");
        assert_eq!(spki_pin(der.as_ref()).as_deref(), Some(pin));
        let cli2 = tmp.path().join("cli2");
        issue(&ca, &cli2, Kind::Client, "controller", &[], &[], 30).unwrap();
        assert_ne!(pin_line(&cli2.join(CLIENT_CERT)).unwrap(), line);
        assert!(!is_spki_pin("sha256/AAAA"));
        // Trailing bytes after the DER are refused.
        let mut padded = der.as_ref().to_vec();
        padded.push(0);
        assert!(spki_pin(&padded).is_none());
        assert!(common_name(&padded).is_none());
        assert!(!is_spki_pin(&pin.replace("sha256/", "sha1/")));
    }
}
