//! Panoptikon Gateway v0: pfSense `config.xml` -> versioned desired state ->
//! deterministic configs for standard Debian daemons (pppd, nftables,
//! unbound, dnsmasq, chrony), and an `apply` with timed automatic rollback.

pub mod api_check;
pub mod apply;
pub mod check;
pub mod custom_options;
pub mod dhcpnames;
pub mod diff;
pub mod import;
pub mod leases;
pub mod model;
pub mod overlay;
pub mod render;
pub mod validate;
pub mod xml;
