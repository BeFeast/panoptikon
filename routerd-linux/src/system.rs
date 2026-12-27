//! Everything the adapters may ask the host, as closed sets. What the write adapter may change
//! is in [`write`](crate::write).

use std::time::Instant;

use routerd_protocol::{ErrorCode, ProtocolError};

/// A program whose presence matters. The paths are fixed, `PATH` is not used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tool {
    Ip,
    Nft,
    Systemctl,
    UnboundControl,
    Dnsmasq,
    Pppd,
    Unbound,
    UnboundCheckconf,
    Conntrack,
}

impl Tool {
    pub const ALL: [Self; 9] = [
        Self::Ip,
        Self::Nft,
        Self::Systemctl,
        Self::UnboundControl,
        Self::Dnsmasq,
        Self::Pppd,
        Self::Unbound,
        Self::UnboundCheckconf,
        Self::Conntrack,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Ip => "ip",
            Self::Nft => "nft",
            Self::Systemctl => "systemctl",
            Self::UnboundControl => "unbound-control",
            Self::Dnsmasq => "dnsmasq",
            Self::Pppd => "pppd",
            Self::Unbound => "unbound",
            Self::UnboundCheckconf => "unbound-checkconf",
            Self::Conntrack => "conntrack",
        }
    }

    /// Where distributions install it, in order of preference.
    pub fn paths(self) -> &'static [&'static str] {
        match self {
            Self::Ip => &["/usr/sbin/ip", "/usr/bin/ip", "/sbin/ip", "/bin/ip"],
            Self::Nft => &["/usr/sbin/nft", "/usr/bin/nft", "/sbin/nft"],
            Self::Systemctl => &["/usr/bin/systemctl", "/bin/systemctl"],
            Self::UnboundControl => &["/usr/sbin/unbound-control", "/usr/bin/unbound-control"],
            Self::Dnsmasq => &["/usr/sbin/dnsmasq", "/usr/bin/dnsmasq"],
            Self::Pppd => &["/usr/sbin/pppd", "/usr/bin/pppd"],
            Self::Unbound => &["/usr/sbin/unbound", "/usr/bin/unbound"],
            Self::UnboundCheckconf => {
                &["/usr/sbin/unbound-checkconf", "/usr/bin/unbound-checkconf"]
            }
            Self::Conntrack => &[
                "/usr/sbin/conntrack",
                "/usr/bin/conntrack",
                "/sbin/conntrack",
            ],
        }
    }
}

/// A service of the data plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Service {
    Firewall,
    Dns,
    Dhcp,
    Ntp,
    Wan,
}

impl Service {
    /// In the order of the arguments of [`ReadCommand::Services`].
    pub const ALL: [Self; 5] = [Self::Firewall, Self::Dns, Self::Dhcp, Self::Ntp, Self::Wan];

    /// The logical name. The protocol never carries a unit name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Firewall => "firewall",
            Self::Dns => "dns",
            Self::Dhcp => "dhcp",
            Self::Ntp => "ntp",
            Self::Wan => "wan",
        }
    }
}

/// The only commands the adapter runs. None of them changes anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReadCommand {
    Addresses,
    RoutesV4,
    RoutesV6,
    /// Without the elements of sets, which can be large.
    Ruleset,
    /// Complete JSON, including set elements, for the write adapter.
    FullRuleset,
    ConntrackV4,
    ConntrackV6,
    Services,
}

impl ReadCommand {
    pub const ALL: [Self; 8] = [
        Self::Addresses,
        Self::RoutesV4,
        Self::RoutesV6,
        Self::Ruleset,
        Self::FullRuleset,
        Self::ConntrackV4,
        Self::ConntrackV6,
        Self::Services,
    ];

    pub fn tool(self) -> Tool {
        match self {
            Self::Addresses | Self::RoutesV4 | Self::RoutesV6 => Tool::Ip,
            Self::Ruleset | Self::FullRuleset => Tool::Nft,
            Self::ConntrackV4 | Self::ConntrackV6 => Tool::Conntrack,
            Self::Services => Tool::Systemctl,
        }
    }

    pub fn args(self) -> &'static [&'static str] {
        match self {
            // `-d` adds the kind of a link and its VLAN ID.
            Self::Addresses => &["-d", "-j", "addr"],
            Self::RoutesV4 => &["-j", "-4", "route"],
            Self::RoutesV6 => &["-j", "-6", "route"],
            Self::Ruleset => &["-j", "-t", "list", "ruleset"],
            Self::FullRuleset => &["-j", "list", "ruleset"],
            Self::ConntrackV4 => &["-L", "-f", "ipv4", "-o", "xml,ktimestamp,id"],
            Self::ConntrackV6 => &["-L", "-f", "ipv6", "-o", "xml,ktimestamp,id"],
            Self::Services => &[
                "is-active",
                "nftables.service",
                "unbound.service",
                "dnsmasq.service",
                "chrony.service",
                "ppp@wan.service",
            ],
        }
    }

    /// `systemctl is-active` has an exit code for "not all are active".
    pub fn accepts_failure(self) -> bool {
        self == Self::Services
    }
}

/// The only files the adapter reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SystemFile {
    ConntrackCount,
    ConntrackMax,
    ConntrackTimestamp,
    /// Exists exactly if the kernel has IPv6.
    Ipv6Addresses,
    /// `0` if the kernel forwards no IPv4 packets.
    Ipv4Forwarding,
    /// The same for IPv6. It does not exist on a kernel without IPv6.
    Ipv6Forwarding,
    KernelRelease,
    OsRelease,
}

impl SystemFile {
    pub const ALL: [Self; 8] = [
        Self::ConntrackCount,
        Self::ConntrackMax,
        Self::ConntrackTimestamp,
        Self::Ipv6Addresses,
        Self::Ipv4Forwarding,
        Self::Ipv6Forwarding,
        Self::KernelRelease,
        Self::OsRelease,
    ];

    pub fn path(self) -> &'static str {
        match self {
            Self::ConntrackCount => "/proc/sys/net/netfilter/nf_conntrack_count",
            Self::ConntrackMax => "/proc/sys/net/netfilter/nf_conntrack_max",
            Self::ConntrackTimestamp => "/proc/sys/net/netfilter/nf_conntrack_timestamp",
            Self::Ipv6Addresses => "/proc/net/if_inet6",
            Self::Ipv4Forwarding => "/proc/sys/net/ipv4/ip_forward",
            Self::Ipv6Forwarding => "/proc/sys/net/ipv6/conf/all/forwarding",
            Self::KernelRelease => "/proc/sys/kernel/osrelease",
            Self::OsRelease => "/etc/os-release",
        }
    }
}

/// Why something could not be read. It has no output of the program, which could
/// contain anything.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProbeError {
    #[error("{0} is not on this host")]
    Missing(&'static str),
    #[error("{0} cannot be read: {1}")]
    Io(&'static str, std::io::ErrorKind),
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

/// Read access to a host. [`HostProbe`](crate::HostProbe) is the real one, and tests use
/// recorded output.
pub trait SystemProbe {
    /// The first of [`Tool::paths`] at which the program is, `None` if it is not installed.
    fn location(&self, tool: Tool) -> Option<&'static str>;

    fn installed(&self, tool: Tool) -> bool {
        self.location(tool).is_some()
    }

    /// Standard output of the command. A tool that is not installed is
    /// [`ProbeError::Missing`].
    fn run(&self, command: ReadCommand) -> Result<String, ProbeError>;

    /// Run within the caller's step deadline as well as the probe's own limits. Probes
    /// that execute commands implement this method. A probe with recorded answers only
    /// has to check the deadline before reading its snapshot.
    fn run_until(&self, command: ReadCommand, deadline: Instant) -> Result<String, ProbeError> {
        if Instant::now() >= deadline {
            return Err(ProbeError::Timeout(command.tool().name()));
        }
        self.run(command)
    }

    /// A file that does not exist is [`ProbeError::Missing`].
    fn read(&self, file: SystemFile) -> Result<String, ProbeError>;

    /// Realtime and boottime nanoseconds, sampled together for conntrack timestamps.
    fn conntrack_clock(&self) -> Option<(u64, u64)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new command or argument has to be added here too, on purpose.
    #[test]
    fn the_commands_are_exactly_these() {
        let lines = ReadCommand::ALL.map(|c| format!("{} {}", c.tool().name(), c.args().join(" ")));
        assert_eq!(
            lines,
            [
                "ip -d -j addr",
                "ip -j -4 route",
                "ip -j -6 route",
                "nft -j -t list ruleset",
                "nft -j list ruleset",
                "conntrack -L -f ipv4 -o xml,ktimestamp,id",
                "conntrack -L -f ipv6 -o xml,ktimestamp,id",
                "systemctl is-active nftables.service unbound.service dnsmasq.service \
                 chrony.service ppp@wan.service",
            ]
        );
        assert_eq!(ReadCommand::Services.args().len(), 1 + Service::ALL.len());
    }

    #[test]
    fn every_path_is_absolute_and_names_its_tool() {
        for tool in Tool::ALL {
            for path in tool.paths() {
                assert!(path.starts_with('/'), "{path}");
                assert_eq!(path.rsplit('/').next(), Some(tool.name()));
            }
        }
    }
}
