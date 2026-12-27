//! Linux adapters of the **planned** `panoptikon-routerd`.
//!
//! Two of them, and only the first one is used at run time:
//!
//! * [`LinuxReadOnlyAdapter`] reads. It is the subject of this page.
//! * [`LinuxServiceAdapter`] can also change DNS and DHCP, see [`write`]. It is a library with
//!   tests in temporary directories. No program makes one yet.
//!
//! [`LinuxReadOnlyAdapter`] tells the engine what a Linux host can do and what it runs.
//! It cannot change the host and needs no privilege.
//!
//! # What it can start and read
//!
//! [`SystemProbe`] takes a [`ReadCommand`] or a [`SystemFile`], and both are closed
//! enums. There is no way to pass it a program, an argument or a path. [`HostProbe`]
//! runs the commands without a shell, with an absolute path, an empty environment, a
//! timeout and an output limit. A [`Reading`] is the result of all of them, taken once
//! and within one deadline.
//!
//! [`HostSockets`] is not part of the adapter. It reads the two TCP tables of the kernel and
//! tells whether a connection exists, and it lists the addresses of the host, for the path
//! evidence of a confirm.
//!
//! # What it reports
//!
//! * Interfaces and routes are described completely, as far as the v1 schema has a field
//!   for them. The kernel knows no zones, so every interface is in [`UNASSIGNED_ZONE`].
//! * Of the firewall, PPPoE, DHCP and DNS it only reports whether there is a
//!   configuration. Such a section is `Unmanaged`: it belongs to the platform, and this
//!   adapter does not describe it. So is a section that could not be read, because
//!   "none" would be wrong.
//! * [`LinuxState`] has everything else: kernel routes, links without a place in the
//!   schema, nftables tables, conntrack and services.
//!
//! Reading nftables needs `CAP_NET_ADMIN`. Without it the firewall resources have
//! access `none`, with the reason.

#![forbid(unsafe_code)]

mod adapter;
mod host;
mod parse;
mod reading;
mod sockets;
mod state;
mod system;
pub mod write;

pub use adapter::LinuxReadOnlyAdapter;
pub use host::HostProbe;
pub use reading::Reading;
pub use sockets::HostSockets;
pub use state::{
    Address, Conntrack, Firewall, Link, LinuxState, NextHop, RouteEntry, ServiceHealth, Table,
    VlanTag, UNASSIGNED_ZONE,
};
pub use system::{ProbeError, ReadCommand, Service, SystemFile, SystemProbe, Tool};
pub use write::LinuxServiceAdapter;
