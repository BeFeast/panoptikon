//! Read-only OpenWrt adapter of the **planned** Panoptikon Edge.
//!
//! [`OpenWrtReadOnlyAdapter`] tells the engine what an OpenWrt router can do and what it
//! runs. It cannot change the router, and no daemon or package uses it yet. The daemon
//! waits for the runtime gate of the Edge ADR, which may still select another language.
//! No hardware has run this code.
//!
//! # What it can start and read
//!
//! [`OpenWrtHost`] takes a [`ReadCommand`] or a [`SystemFile`], and both are closed enums:
//! `ubus call` of five read methods, `uci show` of three packages, `df`, and five files.
//! There is no way to pass it a program, an argument or a path. [`LocalHost`] runs the
//! commands without a shell, with an absolute path, an empty environment, a timeout and
//! an output limit.
//!
//! [`LocalHost`] has the rights of its process. The Edge ADR gives the network-facing
//! process less than that: a root helper will read UCI for it. That helper is another
//! implementation of [`OpenWrtHost`].
//!
//! # Secrets
//!
//! UCI has passwords and keys next to everything else. The parser keeps the values of a
//! fixed list of options, and only the names of all others. The `wireless` package is not
//! read. No error contains output of a program.
//!
//! # What it reports
//!
//! * **Interfaces and routes** as `netifd` has them, one interface per device. An entry
//!   without a form in the v1 schema is left out.
//! * **Port forwards and masquerading, DHCPv4 and DNS** from UCI, but only if the schema
//!   has a field for every option that is set. Otherwise the section is `Unmanaged`.
//! * **PPPoE and firewall rules** only as present, which is `Unmanaged` too.
//!
//! [`OpenWrtState::undescribed`] has the reason for everything that is missing. A section
//! that cannot be read is `Unmanaged`, and its access is `none`.
//!
//! This is the configuration in UCI, with edits that wait for a commit. Files outside of
//! UCI can add to it, such as `/etc/dnsmasq.conf`, `/etc/ethers` or `/etc/nftables.d`, and
//! the adapter does not see them.

#![forbid(unsafe_code)]

mod adapter;
mod contract;
mod host;
mod parse;
mod state;
mod system;
mod uci;

pub use adapter::OpenWrtReadOnlyAdapter;
pub use contract::{PppoeSession, UNASSIGNED_ZONE};
pub use host::LocalHost;
pub use state::{
    Address, Board, Device, LogicalInterface, Memory, OpenWrtState, Overlay, Release,
    ResourceProfile, Route, ServiceHealth, SystemInfo, Target,
};
pub use system::{OpenWrtHost, ProbeError, ReadCommand, SystemFile, Tool};
pub use uci::{UciPackage, UciSection};
