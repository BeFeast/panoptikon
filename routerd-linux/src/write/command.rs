//! Everything the write adapter may start, as a closed set.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use routerd_protocol::common::ResourceKind;

use crate::host::{capture, find, Stream};
use crate::system::{ProbeError, Service, Tool};

/// Text that a program writes to standard error. More than this is an error of its own.
const MAX_DIAGNOSTICS: usize = 64 * 1024;
/// What is left of it for people.
const MAX_CLEAN: usize = 512;

/// A daemon that the adapter configures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Daemon {
    /// Unbound, for `dns.resolver`.
    Dns,
    /// dnsmasq, for `dhcp.v4`. It answers no DNS.
    Dhcp,
}

impl Daemon {
    pub const ALL: [Self; 2] = [Self::Dns, Self::Dhcp];

    /// `None` for a resource that this adapter cannot change.
    pub fn of(kind: ResourceKind) -> Option<Self> {
        match kind {
            ResourceKind::DnsResolver => Some(Self::Dns),
            ResourceKind::DhcpV4 => Some(Self::Dhcp),
            ResourceKind::Interfaces
            | ResourceKind::Routes
            | ResourceKind::WanPppoe
            | ResourceKind::FirewallFilter
            | ResourceKind::FirewallNat => None,
        }
    }

    pub fn kind(self) -> ResourceKind {
        match self {
            Self::Dns => ResourceKind::DnsResolver,
            Self::Dhcp => ResourceKind::DhcpV4,
        }
    }

    pub fn service(self) -> Service {
        match self {
            Self::Dns => Service::Dns,
            Self::Dhcp => Service::Dhcp,
        }
    }

    /// Unit of the Debian package.
    pub fn unit(self) -> &'static str {
        match self {
            Self::Dns => "unbound.service",
            Self::Dhcp => "dnsmasq.service",
        }
    }

    /// The daemon itself.
    pub fn tool(self) -> Tool {
        match self {
            Self::Dns => Tool::Unbound,
            Self::Dhcp => Tool::Dnsmasq,
        }
    }

    /// The program that checks its configuration.
    pub fn checker(self) -> Tool {
        match self {
            Self::Dns => Tool::UnboundCheckconf,
            Self::Dhcp => Tool::Dnsmasq,
        }
    }

    /// Name of the rendered file.
    pub fn config_name(self) -> &'static str {
        match self {
            Self::Dns => "unbound.conf",
            Self::Dhcp => "dnsmasq.conf",
        }
    }
}

/// The path of a rendered configuration. Only this crate makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigPath(pub(super) PathBuf);

impl ConfigPath {
    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

/// Address family of a conntrack entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConntrackFamily {
    V4,
    V6,
}

impl ConntrackFamily {
    fn as_arg(self) -> &'static str {
        match self {
            Self::V4 => "ipv4",
            Self::V6 => "ipv6",
        }
    }
}

/// The only commands the write adapter runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteCommand<'a> {
    /// Offline check of a file. It changes nothing.
    Check(Daemon, &'a ConfigPath),
    /// Kernel validation without installing the batch.
    CheckFirewall(&'a ConfigPath),
    /// One atomic nftables transaction.
    ApplyFirewall(&'a ConfigPath),
    /// Conntrack ID from a kernel dump, never from a document.
    DeleteConntrack(ConntrackFamily, u32),
    FlushConntrack,
    /// Make systemd read the units again.
    ReloadUnits,
    /// Several restarts in a row, as a revert needs them, are no reason to refuse one.
    ForgetFailures(Daemon),
    /// It returns after the daemon has said that it runs, or has failed. A reload with a signal
    /// returns at once and tells nothing.
    Restart(Daemon),
    Stop(Daemon),
}

impl WriteCommand<'_> {
    pub fn tool(&self) -> Tool {
        match self {
            Self::Check(daemon, _) => daemon.checker(),
            Self::CheckFirewall(_) | Self::ApplyFirewall(_) => Tool::Nft,
            Self::DeleteConntrack(..) | Self::FlushConntrack => Tool::Conntrack,
            Self::ReloadUnits | Self::ForgetFailures(_) | Self::Restart(_) | Self::Stop(_) => {
                Tool::Systemctl
            }
        }
    }

    pub fn args(&self) -> Vec<OsString> {
        let unit = |verb: &str, daemon: &Daemon| {
            ["--no-ask-password", verb, daemon.unit()]
                .map(OsString::from)
                .to_vec()
        };
        match self {
            Self::Check(Daemon::Dns, config) => vec![config.0.clone().into()],
            Self::Check(Daemon::Dhcp, config) => {
                let mut file = OsString::from("--conf-file=");
                file.push(&config.0);
                vec!["--test".into(), file]
            }
            Self::CheckFirewall(config) => vec![
                "-j".into(),
                "-c".into(),
                "-f".into(),
                config.0.clone().into(),
            ],
            Self::ApplyFirewall(config) => vec!["-j".into(), "-f".into(), config.0.clone().into()],
            Self::DeleteConntrack(family, id) => vec![
                "-D".into(),
                "-f".into(),
                family.as_arg().into(),
                format!("--id={id}").into(),
            ],
            Self::FlushConntrack => vec!["-F".into()],
            Self::ReloadUnits => vec!["--no-ask-password".into(), "daemon-reload".into()],
            Self::ForgetFailures(daemon) => unit("reset-failed", daemon),
            Self::Restart(daemon) => unit("restart", daemon),
            Self::Stop(daemon) => unit("stop", daemon),
        }
    }
}

/// Why a command did not work.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CommandError {
    /// It did not run, or did not end by itself.
    #[error(transparent)]
    Unavailable(#[from] ProbeError),
    /// It ran and said no.
    #[error("{tool} refuses it: {diagnostics}")]
    Refused {
        tool: &'static str,
        /// What it wrote, not cleaned.
        diagnostics: String,
    },
}

impl CommandError {
    /// For people, on one line. `config` is the path in the text that nobody needs to see.
    pub(super) fn describe(&self, config: Option<&ConfigPath>) -> String {
        match self {
            Self::Unavailable(error) => error.to_string(),
            Self::Refused { tool, diagnostics } => {
                format!("{tool} refuses it: {}", clean(diagnostics, config))
            }
        }
    }
}

/// Printable ASCII on one line, without the path and cut to a length.
fn clean(text: &str, config: Option<&ConfigPath>) -> String {
    let path = config.and_then(|config| config.0.to_str());
    let text = path.map_or_else(|| text.to_owned(), |path| text.replace(path, "<config>"));
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            let safe = |c: char| {
                if c == ' ' || c.is_ascii_graphic() {
                    c
                } else {
                    '?'
                }
            };
            line.trim().chars().map(safe).collect::<String>()
        })
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return "no reason given".to_owned();
    }
    // It is ASCII, so every index is the start of a character.
    let mut line = lines.join("; ");
    line.truncate(MAX_CLEAN);
    line
}

/// A place where the adapter can fail, right after it has done this. For tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WritePoint {
    Rendered,
    Written,
    Checked,
    Swapped,
    UnitsReloaded,
    Restarted,
}

impl WritePoint {
    pub const ALL: [Self; 6] = [
        Self::Rendered,
        Self::Written,
        Self::Checked,
        Self::Swapped,
        Self::UnitsReloaded,
        Self::Restarted,
    ];
}

/// Runs the commands. [`HostRunner`] is the real one.
pub trait CommandRunner {
    /// It gives up after `limit`. A tool that is not installed is [`ProbeError::Missing`].
    fn run(&self, command: WriteCommand<'_>, limit: Duration) -> Result<(), CommandError>;

    /// Failpoint for tests. An error means that this step failed.
    fn reached(&self, _daemon: Daemon, _point: WritePoint) -> Result<(), CommandError> {
        Ok(())
    }
}

/// Changes the host this process runs on. Only
/// [`LinuxServiceAdapter::host`](super::LinuxServiceAdapter::host) makes one, so it is never used
/// together with another root directory.
#[derive(Debug)]
pub struct HostRunner(pub(super) ());

impl CommandRunner for HostRunner {
    fn run(&self, command: WriteCommand<'_>, limit: Duration) -> Result<(), CommandError> {
        run_on_host(command, limit)
    }
}

/// Ask the checker of this host about a file. It changes nothing, so a test can use it.
pub fn check_on_host(
    daemon: Daemon,
    config: &ConfigPath,
    limit: Duration,
) -> Result<(), CommandError> {
    run_on_host(WriteCommand::Check(daemon, config), limit)
}

fn run_on_host(command: WriteCommand<'_>, limit: Duration) -> Result<(), CommandError> {
    let tool = command.tool();
    let path = find(tool).ok_or(ProbeError::Missing(tool.name()))?;
    if limit.is_zero() {
        return Err(ProbeError::Timeout(tool.name()).into());
    }
    let (diagnostics, code) = capture(
        Path::new(path),
        &command.args(),
        Stream::Error,
        tool.name(),
        limit,
        MAX_DIAGNOSTICS,
    )?;
    match code {
        Some(0) => Ok(()),
        Some(1)
            if matches!(command, WriteCommand::DeleteConntrack(..))
                && already_gone(&diagnostics) =>
        {
            Ok(())
        }
        Some(_) => Err(CommandError::Refused {
            tool: tool.name(),
            diagnostics,
        }),
        None => Err(ProbeError::Failed(tool.name(), None).into()),
    }
}

/// conntrack-tools exits 1 when a dump succeeds but has no matching flow to delete.
/// Real failures may also exit 1, so accept only the exact zero-deletion receipt.
fn already_gone(diagnostics: &str) -> bool {
    let line = diagnostics.trim();
    line.starts_with("conntrack v")
        && line.lines().count() == 1
        && line.ends_with(" (conntrack-tools): 0 flow entries have been deleted.")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new command or argument has to be added here too, on purpose.
    #[test]
    fn the_commands_are_exactly_these() {
        let config = ConfigPath("/x/file.conf".into());
        let mut lines = Vec::new();
        for daemon in Daemon::ALL {
            for command in [
                WriteCommand::Check(daemon, &config),
                WriteCommand::ForgetFailures(daemon),
                WriteCommand::Restart(daemon),
                WriteCommand::Stop(daemon),
            ] {
                let args = command.args().into_iter().map(|a| a.into_string().unwrap());
                let args = args.collect::<Vec<_>>().join(" ");
                lines.push(format!("{} {args}", command.tool().name()));
            }
        }
        assert_eq!(
            lines,
            [
                "unbound-checkconf /x/file.conf",
                "systemctl --no-ask-password reset-failed unbound.service",
                "systemctl --no-ask-password restart unbound.service",
                "systemctl --no-ask-password stop unbound.service",
                "dnsmasq --test --conf-file=/x/file.conf",
                "systemctl --no-ask-password reset-failed dnsmasq.service",
                "systemctl --no-ask-password restart dnsmasq.service",
                "systemctl --no-ask-password stop dnsmasq.service",
            ]
        );
        assert_eq!(WriteCommand::ReloadUnits.tool(), Tool::Systemctl);
        let reload: Vec<OsString> = ["--no-ask-password", "daemon-reload"]
            .map(Into::into)
            .into();
        assert_eq!(WriteCommand::ReloadUnits.args(), reload);
        for (command, tool, args) in [
            (
                WriteCommand::CheckFirewall(&config),
                Tool::Nft,
                vec!["-j", "-c", "-f", "/x/file.conf"],
            ),
            (
                WriteCommand::ApplyFirewall(&config),
                Tool::Nft,
                vec!["-j", "-f", "/x/file.conf"],
            ),
            (
                WriteCommand::DeleteConntrack(ConntrackFamily::V4, 128),
                Tool::Conntrack,
                vec!["-D", "-f", "ipv4", "--id=128"],
            ),
            (
                WriteCommand::DeleteConntrack(ConntrackFamily::V6, 129),
                Tool::Conntrack,
                vec!["-D", "-f", "ipv6", "--id=129"],
            ),
            (WriteCommand::FlushConntrack, Tool::Conntrack, vec!["-F"]),
        ] {
            assert_eq!(command.tool(), tool);
            assert_eq!(
                command.args(),
                args.into_iter().map(OsString::from).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn only_a_confirmed_zero_deletion_is_benign() {
        let no_match = "conntrack v1.4.8 (conntrack-tools): 0 flow entries have been deleted.\n";
        assert!(already_gone(no_match));
        assert!(!already_gone(
            "conntrack v1.4.8 (conntrack-tools): Operation failed\n"
        ));
        assert!(!already_gone(&format!("Permission denied\n{no_match}")));
        assert!(!already_gone(&no_match.replace("0 flow", "1 flow")));
    }

    #[test]
    fn diagnostics_are_one_short_line_without_the_path() {
        let config = ConfigPath("/secret/place/unbound.conf".into());
        let refused = |text: &str| CommandError::Refused {
            tool: "unbound-checkconf",
            diagnostics: text.to_owned(),
        };
        let text = "/secret/place/unbound.conf:3: error\u{1b}[31m\r\n\n\tsyntax \u{202e}error\n";
        assert_eq!(
            refused(text).describe(Some(&config)),
            "unbound-checkconf refuses it: <config>:3: error?[31m; syntax ?error"
        );
        assert!(refused("").describe(None).ends_with("no reason given"));
        let long = refused(&"\u{e9}".repeat(10_000)).describe(None);
        assert!(long.len() < MAX_CLEAN + 50 && long.is_ascii());
    }
}
