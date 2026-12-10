//! `panoptikon-gw`: Gateway v0 config importer and renderer.
//!
//! Exit codes: 0 success; 1 the check ran and found something (differences
//! for `diff`, a failed or required-but-skipped validator for `validate`);
//! 2 the command refused or could not do its job (unsupported config,
//! invalid state, I/O error, bad usage).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};

use panoptikon_gw::api::tls::PinPaths;
use panoptikon_gw::model::{DesiredState, SCHEMA_VERSION};
use panoptikon_gw::overlay::{self, Overlay};
use panoptikon_gw::validate::{Status, VALIDATORS};
use panoptikon_gw::{api, apply, diff, import, leases, pki, privileged, render, store, validate};

/// Caller of a CLI write (`cli:<user>`).
fn cli_caller(op: &str) -> store::Caller {
    let user = std::env::var("SUDO_USER")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "root".into());
    store::Caller {
        by: format!("cli:{user}"),
        actor: None,
        op: op.into(),
        target: None,
    }
}

#[derive(Parser)]
#[command(
    name = "panoptikon-gw",
    version,
    about = "Panoptikon Gateway v0: import pfSense config, render standard Linux daemon configs"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Import pfSense config.xml into a desired-state JSON. Fails on anything unsupported.
    ImportPfsense {
        #[arg(long)]
        config_xml: PathBuf,
        /// Directory with pfSense REST API v2 JSON dumps to cross-check against.
        #[arg(long)]
        api_dir: Option<PathBuf>,
        #[arg(long)]
        out: PathBuf,
    },
    /// Render config files from a desired state into an empty directory.
    Render {
        #[arg(long)]
        state: PathBuf,
        /// Overlay JSON merged on top of the state (e.g. extra DHCP reservations).
        #[arg(long)]
        overlay: Option<PathBuf>,
        #[arg(long)]
        out: PathBuf,
    },
    /// Convert active dynamic leases (REST API dump) into a dnsmasq lease file.
    ImportLeases {
        #[arg(long)]
        api_leases: PathBuf,
        #[arg(long)]
        state: PathBuf,
        /// Overlay JSON merged on top of the state before checking reservations.
        #[arg(long)]
        overlay: Option<PathBuf>,
        #[arg(long)]
        out: PathBuf,
        /// Epoch seconds treated as "now" when dropping expired leases (default: system time).
        #[arg(long)]
        now: Option<i64>,
    },
    /// Check a rendered tree with unbound-checkconf, nft -c, dnsmasq --test, sh -n.
    Validate {
        #[arg(long)]
        rendered: PathBuf,
        /// Validator that must PASS (manifest, sh, unbound, nftables, dnsmasq). Repeatable.
        #[arg(long = "require")]
        require: Vec<String>,
    },
    /// Install a rendered tree with automatic rollback unless confirmed in time.
    Apply {
        #[arg(long)]
        rendered: PathBuf,
        /// Seconds to wait for `panoptikon-gw confirm` before rolling back.
        #[arg(long, default_value_t = 300)]
        confirm_timeout: u64,
        /// Install root (tests only; anything but / skips service actions).
        #[arg(long, default_value = "/")]
        root: PathBuf,
        /// Wait for the decision in this process instead of a systemd unit.
        #[arg(long)]
        foreground: bool,
    },
    /// Keep the pending generation.
    Confirm {
        #[arg(long, default_value = "/")]
        root: PathBuf,
        /// Generation printed by `apply`; refused if it is not the pending one.
        #[arg(long = "gen")]
        generation: Option<u64>,
    },
    /// Roll back the pending generation now.
    Rollback {
        #[arg(long, default_value = "/")]
        root: PathBuf,
    },
    /// Record a desired state as a new generation and apply it (render +
    /// apply with confirm deadline). The CLI path: may change protected
    /// sections (host, management, custom options); used for bootstrap and deploys.
    ApplyState {
        #[arg(long)]
        state: PathBuf,
        #[arg(long)]
        overlay: Option<PathBuf>,
        #[arg(long, default_value_t = 300)]
        confirm_timeout: u64,
        /// Refuse unless the current state has this ETag.
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long, default_value = "/")]
        root: PathBuf,
    },
    /// Serve the mTLS management API (run by panoptikon-gw-api.service).
    Serve {
        /// LAN address:port to bind (only this address).
        #[arg(long)]
        listen: std::net::SocketAddr,
        /// Directory with ca.crt, server.pem (or server.crt + server.key) and the optional clients.pins.
        #[arg(long)]
        tls_dir: PathBuf,
        /// Client certificate CN allowed to use the API. Repeatable.
        #[arg(long = "allow-cn", required = true)]
        allow_cn: Vec<String>,
        /// Socket of the privileged helper.
        #[arg(long, default_value = "/run/panoptikon-gw/priv.sock")]
        priv_socket: PathBuf,
        /// Root of the gateway file system (tests only; with a scratch
        /// root the helper runs in-process).
        #[arg(long, default_value = "/")]
        root: PathBuf,
    },
    /// Privileged helper: one request on stdin, answer on stdout (systemd socket unit).
    #[command(name = "_priv", hide = true)]
    Priv {
        #[arg(long, default_value = "/")]
        root: PathBuf,
    },
    /// Private CA and certificates of the management API.
    Pki {
        #[command(subcommand)]
        cmd: PkiCmd,
    },
    /// Runtime DHCP names from the lease file (run by apply, rollback and unbound).
    DhcpNames {
        #[command(subcommand)]
        action: DhcpNamesCmd,
    },
    /// Boot: switch back a generation left pending by an earlier boot (run by systemd).
    #[command(name = "_boot", hide = true, alias = "_recover")]
    Boot {
        #[arg(long)]
        root: PathBuf,
    },
    /// Watcher of a pending generation (run by systemd).
    #[command(name = "_watch", hide = true)]
    Watch {
        #[arg(long)]
        root: PathBuf,
        #[arg(long = "gen")]
        generation: u64,
    },
    /// Rollback guard: watcher ExecStopPost and backstop timer (run by systemd).
    #[command(name = "_post", hide = true, alias = "_deadline")]
    Guard {
        #[arg(long)]
        root: PathBuf,
        #[arg(long = "gen")]
        generation: u64,
    },
    /// Human-readable diff of two desired states.
    Diff {
        #[arg(long)]
        state: PathBuf,
        /// Overlay merged on top of --state.
        #[arg(long)]
        overlay: Option<PathBuf>,
        #[arg(long = "state-b")]
        state_b: PathBuf,
        /// Overlay merged on top of --state-b.
        #[arg(long = "overlay-b")]
        overlay_b: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum DhcpNamesCmd {
    /// Regenerate the runtime names (DHCP lock wait at most 5 s).
    Rebuild {
        #[arg(long, default_value = "/")]
        root: PathBuf,
    },
    /// Rebuild, reload unbound if needed; never blocks long, retries later.
    Settle {
        #[arg(long, default_value = "/")]
        root: PathBuf,
        /// Called by apply/rollback: reset the follow-up budget.
        #[arg(long)]
        first: bool,
    },
}

#[derive(Subcommand)]
enum PkiCmd {
    /// Create a CA (ca.crt, ca.key 0600) in DIR. Keep it OFF the gateway.
    Init {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long, default_value = "Panoptikon Gateway API CA")]
        cn: String,
        #[arg(long, default_value_t = 3650)]
        days: u32,
    },
    /// Sign the gateway's server certificate (server.crt, server.key, ca.crt into OUT_DIR).
    IssueServer {
        #[arg(long)]
        ca_dir: PathBuf,
        #[arg(long)]
        out_dir: PathBuf,
        #[arg(long)]
        cn: String,
        /// IP SAN (the API listen address). Repeatable.
        #[arg(long)]
        ip: Vec<std::net::IpAddr>,
        /// DNS SAN. Repeatable.
        #[arg(long)]
        dns: Vec<String>,
        #[arg(long, default_value_t = pki::SERVER_DAYS)]
        days: u32,
    },
    /// Sign a client certificate (client.crt, client.key, ca.crt into OUT_DIR).
    IssueClient {
        #[arg(long)]
        ca_dir: PathBuf,
        #[arg(long)]
        out_dir: PathBuf,
        /// Must be listed in management.api.allowed_client_cns.
        #[arg(long)]
        cn: String,
        #[arg(long, default_value_t = pki::CLIENT_DAYS)]
        days: u32,
    },
    /// Print the clients.pins line (`<cn> sha256/<base64>`) of a client certificate.
    Pin {
        #[arg(long)]
        cert: PathBuf,
    },
    /// Add pins to TLS_DIR/clients.pins (never replaces the list; a pin
    /// already there is a no-op) and write the marker
    /// ROOT/var/lib/panoptikon-gw/pins-enforced, which keeps pinning in force.
    /// Refuses a key under two CNs, a result over 64 KiB, and any key on
    /// TLS_DIR/clients.pins.revoked (then nothing is added).
    PinsInstall {
        #[arg(long, default_value = panoptikon_gw::render::API_TLS_DIR)]
        tls_dir: PathBuf,
        #[arg(long, default_value = "/")]
        root: PathBuf,
        /// A pin line `<cn> sha256/<base64>` as printed by `pki pin`. Repeatable.
        #[arg(long = "pin", value_name = "LINE")]
        pins: Vec<String>,
        /// A file of pin lines to add.
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// Print the installed clients.pins.
    PinsList {
        #[arg(long, default_value = panoptikon_gw::render::API_TLS_DIR)]
        tls_dir: PathBuf,
        #[arg(long, default_value = "/")]
        root: PathBuf,
    },
    /// Revoke one key: remove every clients.pins entry with this SPKI pin,
    /// under any CN, and add it to clients.pins.revoked so `pins-install`
    /// refuses it. Update the master pin list on the CA host the same way.
    PinsRevoke {
        #[arg(long, default_value = panoptikon_gw::render::API_TLS_DIR)]
        tls_dir: PathBuf,
        #[arg(long, default_value = "/")]
        root: PathBuf,
        /// `sha256/<base64>` as printed by `pki pin`.
        #[arg(long)]
        spki: String,
    },
    /// Emergency deny-all: revoke every client key now (valid empty pin set
    /// plus the marker; the old keys go on clients.pins.revoked). `serve`
    /// still starts; `pins-install` of a new key restores access.
    PinsRevokeAll {
        #[arg(long, default_value = panoptikon_gw::render::API_TLS_DIR)]
        tls_dir: PathBuf,
        #[arg(long, default_value = "/")]
        root: PathBuf,
    },
    /// Take a key off clients.pins.revoked (deliberate re-enable only). It is
    /// not pinned until `pins-install` adds it.
    PinsUnrevoke {
        #[arg(long, default_value = panoptikon_gw::render::API_TLS_DIR)]
        tls_dir: PathBuf,
        #[arg(long, default_value = "/")]
        root: PathBuf,
        /// `sha256/<base64>` as printed by `pki pin`.
        #[arg(long)]
        spki: String,
    },
    /// Install FROM/server.crt and FROM/server.key as TLS_DIR/server.pem in one
    /// rename (pair checked; 0640, group panoptikon-gw-api so the API user can
    /// read it). The replaced identity is kept as server.pem.prev; legacy
    /// server.crt/server.key stay. Run as root on the gateway, then restart
    /// panoptikon-gw-api.
    InstallServer {
        #[arg(long, default_value = panoptikon_gw::render::API_TLS_DIR)]
        tls_dir: PathBuf,
        /// Gateway root, to read the configured API address when no --name
        /// is given.
        #[arg(long, default_value = "/")]
        root: PathBuf,
        #[arg(
            long,
            required_unless_present_any = ["restore_previous", "undo_restore", "restore_legacy"]
        )]
        from: Option<PathBuf>,
        /// Name or address the certificate's SAN must cover. Repeatable.
        /// Default: the management API listen address of the active state.
        #[arg(long)]
        name: Vec<String>,
        /// Put a backup back as server.pem: the newest server.pem.prev.*, or
        /// `--restore-previous=FILE` (a backup file name in TLS_DIR). The
        /// replaced server.pem is kept as server.pem.undo.
        #[arg(
            long,
            num_args = 0..=1,
            default_missing_value = "",
            value_name = "FILE",
            conflicts_with_all = ["from", "name", "undo_restore", "restore_legacy"]
        )]
        restore_previous: Option<String>,
        /// Undo the last restore (server.pem.undo back as server.pem).
        #[arg(long, conflicts_with_all = ["from", "name", "restore_legacy"])]
        undo_restore: bool,
        /// Serve the legacy server.crt + server.key again (server.pem kept as
        /// server.pem.undo). Refused for an expired certificate without --force.
        #[arg(long, conflicts_with_all = ["from", "name"])]
        restore_legacy: bool,
        /// With --restore-legacy: accept an expired legacy certificate.
        #[arg(long, requires = "restore_legacy")]
        force: bool,
    },
    /// Leave pinning: remove the marker and clients.pins. The running API
    /// refuses every client until it is restarted.
    PinsDisable {
        #[arg(long, default_value = panoptikon_gw::render::API_TLS_DIR)]
        tls_dir: PathBuf,
        #[arg(long, default_value = "/")]
        root: PathBuf,
    },
    /// Scripted, verified CA-compromise / CA-rotation cutover in one command.
    /// Stops the API and helper socket, verifies zero helper requests are in
    /// flight, acquires store writer + apply + pins locks, verifies no
    /// pending transaction, failed rollback (`restore`), or failed gateway
    /// unit is open, writes and verifies a pre-cutover backup, atomically
    /// swaps ca.crt, server.pem, and clients.pins (revoking replaced keys),
    /// verifies the on-disk TLS config, and restarts the API. Any failure
    /// restores the verified backup and restarts the API so it is always in
    /// the old or the new state, never a mix.
    Cutover {
        #[arg(long, default_value = panoptikon_gw::render::API_TLS_DIR)]
        tls_dir: PathBuf,
        #[arg(long, default_value = "/")]
        root: PathBuf,
        /// Directory holding the replacement ca.crt, server.crt, and server.key.
        #[arg(long)]
        from: PathBuf,
        /// Optional explicit path to the replacement ca.crt (default: FROM/ca.crt).
        #[arg(long)]
        ca_cert: Option<PathBuf>,
        /// Replacement client pin line `<cn> sha256/<base64>` (repeatable).
        #[arg(long = "pin", value_name = "LINE")]
        pins: Vec<String>,
        /// File of replacement client pin lines.
        #[arg(long)]
        pins_from: Option<PathBuf>,
        /// Allow installing an empty client pin set (deny-all after cutover).
        #[arg(long)]
        deny_all: bool,
        /// Name or address the new server certificate's SAN must cover. Repeatable.
        /// Default: the management API listen address of the active state.
        #[arg(long)]
        name: Vec<String>,
        /// Directory where the verified pre-cutover backup is stored.
        /// Default: ROOT/var/lib/panoptikon-gw/pki-backups.
        #[arg(long)]
        backup_dir: Option<PathBuf>,
        /// Validate inputs, locks, and gateway clearness without changing files or services.
        #[arg(long)]
        dry_run: bool,
    },
}

/// The management API listen address of the active desired state, the name
/// a server certificate must cover; empty (and `install-server` warns) when
/// it cannot be read.
fn configured_api_name(root: &Path) -> Vec<String> {
    store::Store::new(root)
        .serving_state()
        .ok()
        .and_then(|s| s.api().map(|a| a.listen_addr(&s.lan).to_string()))
        .into_iter()
        .collect()
}

fn epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli.cmd) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("panoptikon-gw: {e:#}");
            ExitCode::from(2)
        }
    }
}

/// Write via a temporary file in the same directory, then rename.
fn write_atomic(path: &Path, content: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let name = path
        .file_name()
        .ok_or_else(|| anyhow!("{} has no file name", path.display()))?
        .to_string_lossy();
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    std::fs::write(&tmp, content).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("renaming to {}", path.display()))?;
    Ok(())
}

fn load_state(path: &Path) -> Result<DesiredState> {
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let v: serde_json::Value =
        serde_json::from_str(&raw).with_context(|| format!("{} is not JSON", path.display()))?;
    let version = v.get("schema_version").and_then(|x| x.as_u64());
    if version != Some(u64::from(SCHEMA_VERSION)) {
        bail!(
            "{}: schema_version {:?} is not supported (expected {SCHEMA_VERSION})",
            path.display(),
            version
        );
    }
    serde_json::from_value(v)
        .with_context(|| format!("{} is not a valid desired state", path.display()))
}

fn load_overlay(path: &Path) -> Result<Overlay> {
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("{} is not a valid overlay", path.display()))
}

/// State with the optional overlay merged; `Err(code)` after reporting.
fn merged(state: &DesiredState, overlay: Option<&Overlay>) -> Result<DesiredState, ExitCode> {
    match overlay {
        None => Ok(state.clone()),
        Some(o) => match overlay::apply(state, o) {
            Ok((s, issues)) => {
                eprint!("{}", issues.report());
                Ok(s)
            }
            Err(issues) => {
                eprint!("{}", issues.report());
                eprintln!("overlay refused; nothing written");
                Err(ExitCode::from(2))
            }
        },
    }
}

fn run(cmd: Cmd) -> Result<ExitCode> {
    match cmd {
        Cmd::ImportPfsense {
            config_xml,
            api_dir,
            out,
        } => {
            let xml = std::fs::read(&config_xml)
                .with_context(|| format!("reading {}", config_xml.display()))?;
            let opts = import::ImportOptions::default();
            match import::import_pfsense(&xml, api_dir.as_deref(), &opts) {
                Ok((state, issues)) => {
                    eprint!("{}", issues.report());
                    write_atomic(&out, render::canonical_json(&state).as_bytes())?;
                    eprintln!("wrote {}", out.display());
                    Ok(ExitCode::SUCCESS)
                }
                Err(issues) => {
                    eprint!("{}", issues.report());
                    eprintln!("import refused: config.xml uses something this importer does not support; nothing written");
                    Ok(ExitCode::from(2))
                }
            }
        }
        Cmd::Render {
            state,
            overlay,
            out,
        } => {
            let s = load_state(&state)?;
            let o = overlay.as_deref().map(load_overlay).transpose()?;
            // Report warnings of the merged state (render itself stays quiet).
            match merged(&s, o.as_ref()) {
                Ok(m) if o.is_none() => {
                    eprint!("{}", panoptikon_gw::check::validate_state(&m).report())
                }
                Ok(_) => {}
                Err(code) => return Ok(code),
            }
            match render::render(&s, o.as_ref()) {
                Ok(files) => {
                    render::write_tree(&files, &out)?;
                    eprintln!("rendered {} files into {}", files.len(), out.display());
                    Ok(ExitCode::SUCCESS)
                }
                Err(issues) => {
                    eprint!("{}", issues.report());
                    eprintln!("render refused: desired state is invalid; nothing written");
                    Ok(ExitCode::from(2))
                }
            }
        }
        Cmd::ImportLeases {
            api_leases,
            state,
            overlay,
            out,
            now,
        } => {
            let s = load_state(&state)?;
            let o = overlay.as_deref().map(load_overlay).transpose()?;
            let s = match merged(&s, o.as_ref()) {
                Ok(s) => s,
                Err(code) => return Ok(code),
            };
            let now = match now {
                Some(n) => n,
                None => std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .context("system clock before 1970")?
                    .as_secs() as i64,
            };
            match leases::convert(&api_leases, &s, now) {
                Ok((text, report, issues)) => {
                    eprint!("{}", issues.report());
                    write_atomic(&out, text.as_bytes())?;
                    eprintln!(
                        "wrote {}: {} active dynamic leases (skipped: {} static, {} expired, {} now reserved, {} moving to a reservation)",
                        out.display(),
                        report.converted,
                        report.skipped_static,
                        report.skipped_expired,
                        report.skipped_reserved,
                        report.moved_to_reservation
                    );
                    Ok(ExitCode::SUCCESS)
                }
                Err(issues) => {
                    eprint!("{}", issues.report());
                    eprintln!("lease import refused; nothing written");
                    Ok(ExitCode::from(2))
                }
            }
        }
        Cmd::Validate { rendered, require } => {
            for r in &require {
                if !VALIDATORS.contains(&r.as_str()) {
                    bail!(
                        "--require {r:?}: unknown validator (known: {})",
                        VALIDATORS.join(", ")
                    );
                }
            }
            let outcomes = validate::validate(&rendered)?;
            let mut bad = false;
            for o in &outcomes {
                println!("{}", o.line());
                match &o.status {
                    Status::Fail(_) => bad = true,
                    // PARTIAL ran and found nothing wrong in what it could check;
                    // the printed line says what it could not check.
                    Status::Pass | Status::Partial(_) => {}
                    _ if require.iter().any(|r| r == o.name) => {
                        println!("         ^ required validator did not pass");
                        bad = true;
                    }
                    _ => {}
                }
            }
            Ok(if bad {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            })
        }
        Cmd::Apply {
            rendered,
            confirm_timeout,
            root,
            foreground,
        } => {
            let store = store::Store::new(&root);
            let opts = apply::ApplyOptions {
                root,
                confirm_timeout,
                foreground,
            };
            let result = apply::apply(&rendered, &opts, || {
                let lock = store.writer_lock()?;
                if let Some(p) = store.sync_under_writer_lock()? {
                    bail!(
                        "store transaction {} is pending; confirm or roll it back first",
                        p.id
                    );
                }
                Ok(lock)
            })?;
            // The store lock is released before foreground apply waits for a
            // decision, so the CLI can take that lock to confirm or roll back.
            let result = match result {
                apply::ApplyResult::Armed(n) if foreground => apply::watch(&opts.root, n)?,
                result => result,
            };
            Ok(match result {
                apply::ApplyResult::NothingToDo => {
                    eprintln!("apply: nothing changed");
                    ExitCode::SUCCESS
                }
                apply::ApplyResult::Armed(id) => {
                    println!("{id}");
                    ExitCode::SUCCESS
                }
                apply::ApplyResult::Confirmed(id) => {
                    eprintln!("apply: generation {id} confirmed");
                    ExitCode::SUCCESS
                }
                apply::ApplyResult::RolledBack(id) => {
                    eprintln!("apply: generation {id} rolled back");
                    ExitCode::from(1)
                }
            })
        }
        Cmd::Confirm { root, generation } => {
            let store = store::Store::new(&root);
            println!(
                "{}",
                store.decide_cli(store::Decision::Confirm, generation, &cli_caller("confirm"))?
            );
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Rollback { root } => {
            let store = store::Store::new(&root);
            println!(
                "{}",
                store.decide_cli(store::Decision::Rollback, None, &cli_caller("rollback"))?
            );
            Ok(ExitCode::SUCCESS)
        }
        Cmd::ApplyState {
            state,
            overlay,
            confirm_timeout,
            if_match,
            root,
        } => {
            let s = load_state(&state)?;
            let o = overlay.as_deref().map(load_overlay).transpose()?;
            let s = match merged(&s, o.as_ref()) {
                Ok(s) => s,
                Err(code) => return Ok(code),
            };
            let out = store::Store::new(&root).apply_state(
                store::ApplyRequest {
                    state: s,
                    if_match,
                    plan_digest: None,
                    confirm_timeout,
                    source: store::ChangeSource::Cli,
                    restored_from: None,
                    enforce_protected: false,
                },
                &cli_caller("apply_state"),
            )?;
            eprint!("{}", out.state_diff);
            for f in &out.files_changed {
                eprintln!("changed: {f}");
            }
            match &out.transaction {
                Some(t) => eprintln!(
                    "generation {}: transaction {} installed; confirm before {} with `panoptikon-gw confirm`",
                    out.generation, t.id, t.deadline
                ),
                None => eprintln!("generation {}: {:?}", out.generation, out.status),
            }
            println!("{}", serde_json::to_string(&out)?);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Serve {
            listen,
            tls_dir,
            allow_cn,
            priv_socket,
            root,
        } => {
            for cn in &allow_cn {
                if !panoptikon_gw::check::is_client_cn(cn) {
                    bail!("--allow-cn {cn:?}: 1..64 of letters, digits, . - _ @");
                }
            }
            let allowed_cns: std::collections::BTreeSet<_> = allow_cn.into_iter().collect();
            let helper = if root == Path::new("/") {
                let state = store::Store::new(&root).serving_state()?;
                let api = state.api().context("management API is disabled")?;
                let expected = std::net::SocketAddr::from((api.listen_addr(&state.lan), api.port));
                if listen != expected
                    || listen.ip().is_unspecified()
                    || !api
                        .allowed_client_cns
                        .iter()
                        .cloned()
                        .collect::<std::collections::BTreeSet<_>>()
                        .eq(&allowed_cns)
                {
                    bail!("serve address or allowed client names differ from the active LAN management settings");
                }
                api::Priv::Socket(priv_socket)
            } else {
                if !listen.ip().is_loopback() {
                    bail!("a scratch root may only serve on loopback");
                }
                api::Priv::InProcess(root.clone())
            };
            let cfg = api::tls::server_config(&tls_dir, &root)?;
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?;
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::bind(listen)
                    .await
                    .with_context(|| format!("binding {listen}"))?;
                eprintln!("panoptikon-gw serve: listening on https://{listen} (mTLS)");
                let st = api::AppState::new(root, helper, allowed_cns);
                tokio::spawn(api::retention_task(st.clone()));
                let shutdown = async {
                    let mut term =
                        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                            .expect("SIGTERM handler");
                    tokio::select! {
                        _ = term.recv() => {}
                        _ = tokio::signal::ctrl_c() => {}
                    }
                };
                api::tls::serve(listener, cfg, api::router(st), shutdown).await
            })?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Priv { root } => {
            privileged::serve_stdio(root)?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Pki { cmd } => {
            match cmd {
                PkiCmd::Init { dir, cn, days } => {
                    pki::init(&dir, &cn, days)?;
                    eprintln!(
                        "CA written to {} (ca.key 0600: keep this directory off the gateway)",
                        dir.display()
                    );
                }
                PkiCmd::IssueServer {
                    ca_dir,
                    out_dir,
                    cn,
                    ip,
                    dns,
                    days,
                } => {
                    pki::issue(&ca_dir, &out_dir, pki::Kind::Server, &cn, &ip, &dns, days)?;
                    eprintln!(
                        "server.crt, server.key, ca.crt written to {}",
                        out_dir.display()
                    );
                }
                PkiCmd::IssueClient {
                    ca_dir,
                    out_dir,
                    cn,
                    days,
                } => {
                    pki::issue(&ca_dir, &out_dir, pki::Kind::Client, &cn, &[], &[], days)?;
                    eprintln!(
                        "client.crt, client.key, ca.crt written to {}",
                        out_dir.display()
                    );
                    eprintln!(
                        "clients.pins line: {}",
                        pki::pin_line(&out_dir.join(pki::CLIENT_CERT))?
                    );
                }
                PkiCmd::Pin { cert } => {
                    println!("{}", pki::pin_line(&cert)?);
                }
                PkiCmd::PinsInstall {
                    tls_dir,
                    root,
                    pins,
                    from,
                } => {
                    let (added, total) = api::tls::install_pins(
                        &PinPaths::new(&tls_dir, &root),
                        from.as_deref(),
                        &pins,
                    )?;
                    eprintln!(
                        "{added} pin(s) added, {total} pinned in {}; pinning is enforced",
                        tls_dir.display()
                    );
                }
                PkiCmd::PinsList { tls_dir, root } => {
                    match api::tls::list_pins(&PinPaths::new(&tls_dir, &root))? {
                        Some(text) => print!("{text}"),
                        None => eprintln!("no clients.pins: pinning is not enabled"),
                    }
                }
                PkiCmd::PinsRevoke {
                    tls_dir,
                    root,
                    spki,
                } => {
                    let paths = PinPaths::new(&tls_dir, &root);
                    let cns = api::tls::revoke_pin(&paths, &spki)?;
                    eprintln!(
                        "{spki} revoked (was pinned under {}); remove it from the master pin list on the CA host too",
                        cns.join(", ")
                    );
                }
                PkiCmd::PinsRevokeAll { tls_dir, root } => {
                    let paths = PinPaths::new(&tls_dir, &root);
                    let (listed, warning) = api::tls::revoke_all_pins(&paths)?;
                    eprintln!(
                        "every client key is revoked in {} (deny-all, {listed} key(s) added to the revoked list); restore access with `pki pins-install` of a new key",
                        tls_dir.display()
                    );
                    if let Some(w) = warning {
                        eprintln!("warning: {w}");
                    }
                }
                PkiCmd::PinsUnrevoke {
                    tls_dir,
                    root,
                    spki,
                } => {
                    api::tls::unrevoke_pin(&PinPaths::new(&tls_dir, &root), &spki)?;
                    eprintln!(
                        "{spki} is off the revoked list; `pki pins-install` can pin it again"
                    );
                }
                PkiCmd::InstallServer {
                    tls_dir,
                    root,
                    from,
                    name,
                    restore_previous,
                    undo_restore,
                    restore_legacy,
                    force,
                } => {
                    let restored = if let Some(which) = restore_previous {
                        let which = (!which.is_empty()).then_some(which.as_str());
                        Some(api::tls::restore_previous_server(&tls_dir, which)?)
                    } else if undo_restore {
                        Some(api::tls::undo_restore_server(&tls_dir)?)
                    } else if restore_legacy {
                        Some(api::tls::restore_legacy_server(&tls_dir, force)?)
                    } else {
                        None
                    };
                    if let Some(msg) = restored {
                        eprintln!("{msg}; restart panoptikon-gw-api");
                        return Ok(ExitCode::SUCCESS);
                    }
                    let from = from.context("--from is required")?;
                    let group = std::ffi::CString::new(panoptikon_gw::render::API_USER)?;
                    // SAFETY: getgrnam returns a pointer into static storage or null.
                    let gr = unsafe { libc::getgrnam(group.as_ptr()) };
                    if gr.is_null() {
                        bail!(
                            "group {} does not exist (run on the gateway)",
                            panoptikon_gw::render::API_USER
                        );
                    }
                    let gid = unsafe { (*gr).gr_gid };
                    let names = if name.is_empty() {
                        configured_api_name(&root)
                    } else {
                        name
                    };
                    let report = api::tls::install_server(&tls_dir, &from, Some(gid), &names)?;
                    for w in &report.warnings {
                        eprintln!("\n*** WARNING: {w} ***\n");
                    }
                    let kept = match &report.backup {
                        Some(name) => format!("the replaced identity is {name}"),
                        None => "nothing was replaced (no backup)".into(),
                    };
                    eprintln!(
                        "server.pem (0640, group {}) installed in {}; {kept}; restart panoptikon-gw-api",
                        panoptikon_gw::render::API_USER,
                        tls_dir.display()
                    );
                }
                PkiCmd::PinsDisable { tls_dir, root } => {
                    api::tls::disable_pins(&PinPaths::new(&tls_dir, &root))?;
                    eprintln!(
                        "pinning removed; restart panoptikon-gw-api to return to CA + CN checks (it refuses every client until then)"
                    );
                }
                PkiCmd::Cutover {
                    tls_dir,
                    root,
                    from,
                    ca_cert,
                    pins,
                    pins_from,
                    deny_all,
                    name,
                    backup_dir,
                    dry_run,
                } => {
                    let group = std::ffi::CString::new(panoptikon_gw::render::API_USER)?;
                    // SAFETY: getgrnam returns a pointer into static storage or null.
                    let gr = unsafe { libc::getgrnam(group.as_ptr()) };
                    let key_gid = if !gr.is_null() {
                        Some(unsafe { (*gr).gr_gid })
                    } else if root == Path::new("/") {
                        bail!(
                            "group {} does not exist (run on the gateway)",
                            panoptikon_gw::render::API_USER
                        );
                    } else {
                        None
                    };
                    let expected_names = if name.is_empty() {
                        configured_api_name(&root)
                    } else {
                        name
                    };
                    let report = api::cutover::cutover(&api::cutover::CutoverOptions {
                        tls_dir: tls_dir.clone(),
                        root,
                        from,
                        ca_cert,
                        pins,
                        pins_from,
                        deny_all,
                        expected_names,
                        key_gid,
                        backup_root: backup_dir,
                        dry_run,
                    })?;
                    for w in &report.warnings {
                        eprintln!("\n*** WARNING: {w} ***\n");
                    }
                    if report.dry_run {
                        eprintln!(
                            "dry-run OK: {} pin(s) ready, {} old key(s) would be revoked; nothing changed",
                            report.installed_pins, report.revoked_old_keys
                        );
                    } else {
                        let backup = report
                            .backup_dir
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "none".into());
                        eprintln!(
                            "cutover complete in {}: {} pin(s) installed, {} old key(s) revoked; verified backup at {backup}",
                            tls_dir.display(),
                            report.installed_pins,
                            report.revoked_old_keys
                        );
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::DhcpNames { action } => {
            match action {
                DhcpNamesCmd::Rebuild { root } => {
                    match panoptikon_gw::dhcpnames::rebuild(&root, epoch())? {
                        panoptikon_gw::dhcpnames::Rebuild::Busy => {
                            eprintln!("dhcp-names: DHCP lock busy for 5 s");
                            return Ok(ExitCode::from(75));
                        }
                        r => eprintln!("dhcp-names: {r:?}"),
                    }
                }
                DhcpNamesCmd::Settle { root, first } => {
                    panoptikon_gw::dhcpnames::settle(&root, epoch(), first)?
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Boot { root } => {
            apply::boot(&root)?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Watch { root, generation } => {
            apply::watch(&root, generation)?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Guard { root, generation } => {
            apply::guard(&root, generation)?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Diff {
            state,
            overlay,
            state_b,
            overlay_b,
        } => {
            let oa = overlay.as_deref().map(load_overlay).transpose()?;
            let ob = overlay_b.as_deref().map(load_overlay).transpose()?;
            let a = match merged(&load_state(&state)?, oa.as_ref()) {
                Ok(s) => s,
                Err(code) => return Ok(code),
            };
            let b = match merged(&load_state(&state_b)?, ob.as_ref()) {
                Ok(s) => s,
                Err(code) => return Ok(code),
            };
            let d = diff::diff(&a, &b);
            if d.is_empty() {
                println!("no differences");
                Ok(ExitCode::SUCCESS)
            } else {
                print!("{d}");
                Ok(ExitCode::from(1))
            }
        }
    }
}
