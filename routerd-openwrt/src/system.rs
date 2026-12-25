//! Everything the adapter may ask the router, as closed sets.

use routerd_protocol::{ErrorCode, ProtocolError};

/// A program whose presence matters. The paths are fixed, `PATH` is not used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tool {
    Ubus,
    Uci,
    Df,
    Netifd,
    Fw4,
    Dnsmasq,
    Rpcd,
    Pppd,
}

impl Tool {
    pub const ALL: [Self; 8] = [
        Self::Ubus,
        Self::Uci,
        Self::Df,
        Self::Netifd,
        Self::Fw4,
        Self::Dnsmasq,
        Self::Rpcd,
        Self::Pppd,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Ubus => "ubus",
            Self::Uci => "uci",
            Self::Df => "df",
            Self::Netifd => "netifd",
            Self::Fw4 => "fw4",
            Self::Dnsmasq => "dnsmasq",
            Self::Rpcd => "rpcd",
            Self::Pppd => "pppd",
        }
    }

    /// Where the OpenWrt package installs it.
    pub fn path(self) -> &'static str {
        match self {
            Self::Ubus => "/bin/ubus",
            Self::Uci => "/sbin/uci",
            Self::Df => "/bin/df",
            Self::Netifd => "/sbin/netifd",
            Self::Fw4 => "/sbin/fw4",
            Self::Dnsmasq => "/usr/sbin/dnsmasq",
            Self::Rpcd => "/sbin/rpcd",
            Self::Pppd => "/usr/sbin/pppd",
        }
    }
}

/// The only commands the adapter runs. None of them changes anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReadCommand {
    Board,
    Info,
    Interfaces,
    Devices,
    Services,
    /// The three packages include edits that nobody has committed yet.
    UciNetwork,
    UciFirewall,
    UciDhcp,
    Overlay,
}

impl ReadCommand {
    pub const ALL: [Self; 9] = [
        Self::Board,
        Self::Info,
        Self::Interfaces,
        Self::Devices,
        Self::Services,
        Self::UciNetwork,
        Self::UciFirewall,
        Self::UciDhcp,
        Self::Overlay,
    ];

    pub fn tool(self) -> Tool {
        match self {
            Self::Board | Self::Info | Self::Interfaces | Self::Devices | Self::Services => {
                Tool::Ubus
            }
            Self::UciNetwork | Self::UciFirewall | Self::UciDhcp => Tool::Uci,
            Self::Overlay => Tool::Df,
        }
    }

    pub fn args(self) -> &'static [&'static str] {
        match self {
            Self::Board => &["call", "system", "board"],
            Self::Info => &["call", "system", "info"],
            Self::Interfaces => &["call", "network.interface", "dump"],
            Self::Devices => &["call", "network.device", "status"],
            Self::Services => &["call", "service", "list"],
            Self::UciNetwork => &["show", "network"],
            Self::UciFirewall => &["show", "firewall"],
            Self::UciDhcp => &["show", "dhcp"],
            Self::Overlay => &["-k", "/overlay"],
        }
    }
}

/// The only files the adapter reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SystemFile {
    Release,
    MemInfo,
    Modules,
    Mounts,
    /// The name servers that `netifd` got from the WAN. `dnsmasq` reads this file.
    Resolvers,
}

impl SystemFile {
    pub fn path(self) -> &'static str {
        match self {
            Self::Release => "/etc/openwrt_release",
            Self::MemInfo => "/proc/meminfo",
            Self::Modules => "/proc/modules",
            Self::Mounts => "/proc/mounts",
            Self::Resolvers => "/tmp/resolv.conf.d/resolv.conf.auto",
        }
    }
}

/// Why something could not be read. It has no output of the program, which could be a
/// password.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProbeError {
    #[error("{0} is not on this device")]
    Missing(&'static str),
    #[error("{0} cannot be read: {1}")]
    Io(&'static str, std::io::ErrorKind),
    /// Also what a `ubus` ACL without this method looks like.
    #[error("{0} failed with exit code {1:?}")]
    Failed(&'static str, Option<i32>),
    #[error("{0} did not finish in time")]
    Timeout(&'static str),
    #[error("{0} returned too much data")]
    TooLarge(&'static str),
    #[error("{0} returned something unexpected: {1}")]
    Malformed(&'static str, &'static str),
}

impl From<ProbeError> for ProtocolError {
    fn from(error: ProbeError) -> Self {
        let code = match error {
            ProbeError::Timeout(_) => ErrorCode::Timeout,
            _ => ErrorCode::AdapterCheckFailed,
        };
        Self::new(code, error.to_string())
    }
}

/// Read access to a router. [`LocalHost`](crate::LocalHost) is the real one, and tests use
/// recorded output. A helper that reads UCI with more rights would be another one.
pub trait OpenWrtHost {
    fn installed(&self, tool: Tool) -> bool;

    /// Standard output of the command. A tool that is not installed is
    /// [`ProbeError::Missing`].
    fn run(&self, command: ReadCommand) -> Result<String, ProbeError>;

    /// A file that does not exist is [`ProbeError::Missing`].
    fn read(&self, file: SystemFile) -> Result<String, ProbeError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new command or argument has to be added here too, on purpose.
    #[test]
    fn the_commands_are_exactly_these() {
        let lines = ReadCommand::ALL.map(|c| format!("{} {}", c.tool().path(), c.args().join(" ")));
        assert_eq!(
            lines,
            [
                "/bin/ubus call system board",
                "/bin/ubus call system info",
                "/bin/ubus call network.interface dump",
                "/bin/ubus call network.device status",
                "/bin/ubus call service list",
                "/sbin/uci show network",
                "/sbin/uci show firewall",
                "/sbin/uci show dhcp",
                "/bin/df -k /overlay",
            ]
        );
    }

    #[test]
    fn every_path_is_absolute_and_names_its_tool() {
        for tool in Tool::ALL {
            assert!(tool.path().starts_with('/'));
            assert_eq!(tool.path().rsplit('/').next(), Some(tool.name()));
        }
    }
}
