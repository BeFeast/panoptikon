//! The command line, and the checks that come before anything is opened.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use clap::{Args, Parser, ValueEnum};
use routerd_protocol::common::{SpkiPin, Uuid};
use routerd_protocol::handshake::Grant;
use routerd_transport::{
    LocalSocketPolicy, RemoteCorePolicy, SocketConfig, SocketMode, TlsCredentials,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};

use crate::co_located::CoLocated;

/// Longest file with a certificate or a key.
const MAX_FILE: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Mode {
    /// A device in memory with commit-confirm. It forwards nothing.
    Simulator,
    /// Reads this host and refuses every change.
    LinuxReadonly,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Simulator => "simulator",
            Self::LinuxReadonly => "linux-readonly",
        }
    }
}

/// Executor of the Core-routerd protocol. It does not change the network of this host in
/// any mode.
#[derive(Debug, Parser)]
#[command(
    name = "panoptikon-routerd",
    version,
    after_help = "`panoptikon-routerd ctl --help` is about a device, its open change and its keys, with the daemon or without it."
)]
pub struct Cli {
    #[arg(long, value_enum, default_value = "simulator")]
    pub mode: Mode,

    /// ID of the one Core that may connect
    #[arg(long, value_name = "UUID", value_parser = uuid)]
    pub core_id: Uuid,

    /// What Core may do, separated by commas
    #[arg(long, value_name = "GRANTS", value_delimiter = ',', default_value = "observe,plan", value_parser = grant)]
    pub grants: Vec<Grant>,

    /// Listen for Core on this socket. Absolute path
    #[arg(long, value_name = "PATH", requires = "allowed_peer_uid")]
    pub unix_socket: Option<PathBuf>,

    /// User that Core runs as. Never 0
    #[arg(long, value_name = "UID", requires = "unix_socket", value_parser = peer_uid)]
    pub allowed_peer_uid: Option<u32>,

    /// Primary group that Core runs as [default: the number of the UID]
    #[arg(long, value_name = "GID", requires = "unix_socket")]
    pub allowed_peer_gid: Option<u32>,

    /// Listen for `panoptikon-routerd ctl --admin-socket` on this socket. Absolute path. Only UID 0
    /// has access to it, and no option changes that
    #[arg(long, value_name = "PATH")]
    pub admin_socket: Option<PathBuf>,

    #[command(flatten)]
    pub mtls: MtlsArgs,

    /// Directory for the ID and the private key of the device, the keys of the approvers and
    /// the store. The simulator needs it. Core must not have access to it, so on a real device
    /// Core has to run as another user
    #[arg(long, value_name = "DIR")]
    pub state_dir: Option<PathBuf>,

    /// Runtime directory that is shared with `panoptikon-guard`, on tmpfs. With it the guard
    /// is a process of its own, and a restart is no reboot of the simulated device. Only
    /// for the simulator
    #[arg(long, value_name = "DIR", requires = "state_dir")]
    pub runtime_dir: Option<PathBuf>,

    /// Core runs on this device, so its own session does not show that an operator can still
    /// reach the device. A confirm then needs the connection of the operator over one of the
    /// management paths in this file. JSON, and only for the simulator with a guard of its own
    #[arg(long, value_name = "FILE", requires = "runtime_dir")]
    pub co_located_policy: Option<PathBuf>,

    /// For tests: connections in a JSON file, in place of the TCP connections of this host.
    /// Only for the simulator, because it says what the socket table would have to prove
    #[arg(long, value_name = "FILE", requires = "co_located_policy", hide = true)]
    pub simulated_connections: Option<PathBuf>,

    /// ID of this device, which it keeps in the state directory [default: the one in the
    /// device certificate, or else a random one]
    #[arg(long, value_name = "UUID", value_parser = uuid)]
    pub device_id: Option<Uuid>,
}

/// The remote transport. routerd dials and Core listens, so there is no address to listen
/// on.
#[derive(Debug, Args)]
pub struct MtlsArgs {
    /// Dial Core at this address over mutual TLS
    #[arg(long, value_name = "ADDR", requires_all = ["mtls_cert", "mtls_key", "mtls_ca", "mtls_core_pin"])]
    pub mtls_connect: Option<SocketAddr>,

    /// Certificate chain of this device, PEM
    #[arg(long, value_name = "FILE", requires = "mtls_connect")]
    pub mtls_cert: Option<PathBuf>,

    /// Private key of this device, PEM. Nobody but the owner may have access to it
    #[arg(long, value_name = "FILE", requires = "mtls_connect")]
    pub mtls_key: Option<PathBuf>,

    /// CA of the installation, PEM
    #[arg(long, value_name = "FILE", requires = "mtls_connect")]
    pub mtls_ca: Option<PathBuf>,

    /// Pin of the key of Core, `sha256/<base64>`. Two while the key changes
    #[arg(long, value_name = "PIN", requires = "mtls_connect", value_parser = pin)]
    pub mtls_core_pin: Vec<SpkiPin>,

    /// Name in the certificate of Core [default: the address]
    #[arg(long, value_name = "NAME", requires = "mtls_connect")]
    pub mtls_server_name: Option<String>,
}

fn uuid(text: &str) -> Result<Uuid, String> {
    Uuid::new(text).map_err(|_| "expected a UUID in lowercase".to_owned())
}

fn pin(text: &str) -> Result<SpkiPin, String> {
    SpkiPin::new(text).map_err(|_| "expected sha256/<base64>".to_owned())
}

fn grant(text: &str) -> Result<Grant, String> {
    serde_json::from_value(text.into())
        .map_err(|_| "expected observe, plan, change, decide, action or identity".to_owned())
}

fn peer_uid(text: &str) -> Result<u32, String> {
    match text.parse() {
        Ok(0) => Err("UID 0 has no access to the Core socket".to_owned()),
        Ok(uid) => Ok(uid),
        Err(_) => Err("expected a number".to_owned()),
    }
}

/// How to reach Core over mutual TLS.
pub struct RemoteConfig {
    pub address: SocketAddr,
    pub name: ServerName<'static>,
    pub credentials: TlsCredentials,
    pub policy: RemoteCorePolicy,
}

/// The device behind the engine.
pub enum DeviceConfig {
    Simulator {
        state_dir: PathBuf,
        /// `None` if the guard is in this process.
        runtime_dir: Option<PathBuf>,
        /// From the command line or the device certificate.
        device_id: Option<Uuid>,
        /// `None` if Core runs elsewhere.
        co_located: Option<CoLocated>,
    },
    LinuxReadOnly {
        /// For the ID and the key of the device. The store and the approvers are not used.
        state_dir: Option<PathBuf>,
        /// From the command line or the device certificate.
        device_id: Option<Uuid>,
    },
}

/// A command line that makes sense. There is at least one transport.
pub struct Config {
    pub device: DeviceConfig,
    pub local: Option<(SocketConfig, LocalSocketPolicy)>,
    /// For the local administrator. It does not count as a transport.
    pub admin: Option<SocketConfig>,
    pub remote: Option<RemoteConfig>,
}

/// `closed` are the permissions that nobody but the owner may have.
fn read(path: &Path, what: &str, closed: u32) -> Result<Vec<u8>> {
    // The path stays out of the message, because messages end up in the log.
    let file = File::open(path).with_context(|| format!("cannot open the {what}"))?;
    let found = file
        .metadata()
        .with_context(|| format!("cannot read the {what}"))?;
    ensure!(found.is_file(), "the {what} is not a file");
    let is_closed = found.permissions().mode() & closed == 0;
    if closed & 0o044 == 0 {
        ensure!(
            is_closed,
            "others can write to the {what}, set its mode to 0644 or a stricter one"
        );
    } else {
        ensure!(
            is_closed,
            "others have access to the {what}, set its mode to 0600"
        );
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("cannot read the {what}"))?;
    ensure!(bytes.len() as u64 <= MAX_FILE, "the {what} is too long");
    Ok(bytes)
}

fn certificates(path: Option<PathBuf>, what: &str) -> Result<Vec<CertificateDer<'static>>> {
    let path = path.with_context(|| format!("the {what} is missing"))?;
    let found: Vec<_> = CertificateDer::pem_slice_iter(&read(&path, what, 0)?)
        .collect::<Result<_, _>>()
        .with_context(|| format!("the {what} is not valid PEM"))?;
    ensure!(!found.is_empty(), "the {what} has no certificate");
    Ok(found)
}

impl MtlsArgs {
    fn check(self, core_id: &Uuid, grants: &BTreeSet<Grant>) -> Result<Option<RemoteConfig>> {
        let Some(address) = self.mtls_connect else {
            return Ok(None);
        };
        let name = match self.mtls_server_name {
            Some(name) => {
                ServerName::try_from(name).context("the name of Core is not a DNS name")?
            }
            None => ServerName::from(address.ip()),
        };
        let pins: BTreeSet<SpkiPin> = self.mtls_core_pin.into_iter().collect();
        ensure!(
            (1..=2).contains(&pins.len()),
            "Core has one pin, or two while its key changes"
        );
        let key = self.mtls_key.context("the device key is missing")?;
        let key = PrivateKeyDer::from_pem_slice(&read(&key, "device key", 0o077)?)
            // The reason could quote the file.
            .map_err(|_| anyhow::anyhow!("the device key is not valid PEM"))?;
        Ok(Some(RemoteConfig {
            address,
            name,
            credentials: TlsCredentials {
                chain: certificates(self.mtls_cert, "device certificate")?,
                key,
                ca: certificates(self.mtls_ca, "CA certificate")?,
            },
            policy: RemoteCorePolicy {
                core_id: core_id.clone(),
                pins,
                grants: grants.clone(),
            },
        }))
    }
}

/// The ID that the command line and the device certificate agree on. Core lets a device in
/// under the ID of its certificate only.
fn given_id(argument: Option<Uuid>, remote: Option<&RemoteConfig>) -> Result<Option<Uuid>> {
    let Some(remote) = remote else {
        return Ok(argument);
    };
    let certified = remote
        .credentials
        .device_id()
        .context("the device certificate does not name one routerd")?;
    ensure!(
        argument.is_none_or(|id| id == certified),
        "--device-id is not the ID in the device certificate"
    );
    Ok(Some(certified))
}

impl Cli {
    /// Check what clap cannot, and read the files.
    pub fn check(self) -> Result<Config> {
        // Not in the branch of a mode, so that it holds for every mode to come.
        ensure!(
            self.simulated_connections.is_none() || self.mode == Mode::Simulator,
            "--simulated-connections is only for the simulator"
        );
        ensure!(
            self.admin_socket.is_none() || self.admin_socket != self.unix_socket,
            "--admin-socket and --unix-socket are two sockets"
        );
        let grants: BTreeSet<Grant> = self.grants.into_iter().collect();
        let local = self
            .unix_socket
            .zip(self.allowed_peer_uid)
            .map(|(path, uid)| {
                let socket = SocketConfig {
                    path,
                    mode: SocketMode::Group,
                };
                let policy = LocalSocketPolicy {
                    core_id: self.core_id.clone(),
                    allowed_uid: uid,
                    allowed_gid: self.allowed_peer_gid.unwrap_or(uid),
                    grants: grants.clone(),
                };
                (socket, policy)
            });
        let remote = self.mtls.check(&self.core_id, &grants)?;
        if local.is_none() && remote.is_none() {
            bail!("Core has no way to connect: use --unix-socket or --mtls-connect");
        }
        let device_id = given_id(self.device_id, remote.as_ref())?;
        let device = match self.mode {
            Mode::Simulator => DeviceConfig::Simulator {
                state_dir: self
                    .state_dir
                    .context("the simulator needs --state-dir for its store")?,
                runtime_dir: self.runtime_dir,
                device_id,
                co_located: self
                    .co_located_policy
                    .map(|path| {
                        // Who can write it decides which connection counts.
                        let policy = read(&path, "management policy", 0o022)?;
                        CoLocated::new(&policy, self.simulated_connections)
                    })
                    .transpose()?,
            },
            Mode::LinuxReadonly => {
                ensure!(
                    self.runtime_dir.is_none(),
                    "--runtime-dir is only for the simulator"
                );
                ensure!(
                    device_id.is_some() || self.state_dir.is_some(),
                    "the device needs an ID: use --device-id or --state-dir"
                );
                DeviceConfig::LinuxReadOnly {
                    state_dir: self.state_dir,
                    device_id,
                }
            }
        };
        Ok(Config {
            device,
            local,
            admin: self.admin_socket.map(|path| SocketConfig {
                path,
                mode: SocketMode::Owner,
            }),
            remote,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{set_permissions, Permissions};

    use clap::CommandFactory;

    use super::*;

    const ID: &str = "00000000-0000-4000-8000-000000000001";

    fn parse(args: &[&str]) -> Result<Config> {
        let base = ["panoptikon-routerd", "--core-id", ID];
        Cli::try_parse_from(base.iter().chain(args))?.check()
    }

    fn refused(args: &[&str]) -> String {
        match parse(args) {
            Ok(_) => panic!("{args:?} was accepted"),
            Err(error) => format!("{error:#}"),
        }
    }

    #[test]
    fn the_defaults_are_the_simulator_and_reading() {
        let args = [
            "--unix-socket",
            "/run/x/s",
            "--allowed-peer-uid",
            "7",
            "--state-dir",
            "/x",
        ];
        let config = parse(&args).unwrap();
        assert!(matches!(config.device, DeviceConfig::Simulator { .. }));
        let (_, policy) = config.local.unwrap();
        assert_eq!((policy.allowed_uid, policy.allowed_gid), (7, 7));
        assert_eq!(policy.grants, BTreeSet::from([Grant::Observe, Grant::Plan]));
        assert!(config.remote.is_none());
    }

    #[test]
    fn root_and_incomplete_command_lines_are_refused() {
        let root = refused(&["--unix-socket", "/run/x/s", "--allowed-peer-uid", "0"]);
        assert!(root.contains("UID 0"), "{root}");
        refused(&["--unix-socket", "/run/x/s"]);
        refused(&["--mtls-connect", "127.0.0.1:1"]);
        assert!(refused(&["--state-dir", "/x"]).contains("no way to connect"));
        let admin = ["--state-dir", "/x", "--admin-socket", "/run/x/a"];
        assert!(refused(&admin).contains("no way to connect"));
        let socket = ["--unix-socket", "/run/x/s", "--allowed-peer-uid", "7"];
        assert!(refused(&socket).contains("--state-dir"));
        let linux = [&socket[..], &["--mode", "linux-readonly"]].concat();
        assert!(refused(&linux).contains("--device-id"));
        let runtime = ["--state-dir", "/x", "--runtime-dir", "/y"];
        assert!(refused(&[&linux[..], &runtime].concat()).contains("--runtime-dir"));
        parse(&[&socket[..], &runtime].concat()).unwrap();
        refused(&[&socket[..], &runtime[2..]].concat());
        // The clock of the connections is the one of the host, and that of a simulated device
        // without a runtime directory is another one.
        let co_located = ["--co-located-policy", "/z"];
        refused(&[&socket[..], &runtime[..2], &co_located].concat());
        refused(&[&socket[..], &runtime, &["--simulated-connections", "/z"]].concat());
    }

    /// Whoever could name another user here could give it the console.
    #[test]
    fn the_admin_socket_has_a_path_and_nothing_else() {
        let core = ["--unix-socket", "/run/x/s", "--allowed-peer-uid", "7"];
        let base = [&core[..], &["--state-dir", "/x", "--admin-socket"]].concat();
        let config = parse(&[&base[..], &["/run/x/a"]].concat()).unwrap();
        let expected = SocketConfig {
            path: "/run/x/a".into(),
            mode: SocketMode::Owner,
        };
        assert_eq!(config.admin, Some(expected));
        assert!(refused(&[&base[..], &["/run/x/s"]].concat()).contains("two sockets"));
        let command = Cli::command();
        let options = command.get_arguments().filter_map(|a| a.get_long());
        let about_it: Vec<_> = options.filter(|name| name.contains("admin")).collect();
        assert_eq!(about_it, ["admin-socket"]);
    }

    #[test]
    fn simulated_connections_are_hidden_and_only_for_the_simulator() {
        const OPTION: &str = "--simulated-connections";
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("--co-located-policy") && !help.contains(OPTION));

        let args = |mode| {
            let paths = ["--state-dir", "/x", "--runtime-dir", "/y"];
            let socket = ["--unix-socket", "/run/x/s", "--allowed-peer-uid", "7"];
            let policy = ["--co-located-policy", "/z/none", OPTION, "/z/none"];
            [&["--mode", mode][..], &socket, &paths, &policy].concat()
        };
        let text = refused(&args("linux-readonly"));
        assert_eq!(text, "--simulated-connections is only for the simulator");
        // This gets as far as the policy, which is not there.
        let text = refused(&args("simulator"));
        assert!(text.contains("cannot open the management policy"), "{text}");
    }

    #[test]
    fn the_message_about_a_mode_is_about_what_was_checked() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let read = |mode, closed| {
            set_permissions(file.path(), Permissions::from_mode(mode)).unwrap();
            read(file.path(), "file", closed).map_err(|error| error.to_string())
        };
        for mode in [0o600, 0o644] {
            read(mode, 0o022).unwrap();
        }
        for mode in [0o664, 0o646] {
            let text = read(mode, 0o022).unwrap_err();
            assert!(
                text.contains("can write") && text.contains("0644"),
                "{text}"
            );
            assert!(!text.contains("0600"), "{text}");
        }
        let text = read(0o644, 0o077).unwrap_err();
        assert!(
            text.contains("have access") && text.contains("0600"),
            "{text}"
        );
    }
}
