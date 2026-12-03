//! Panoptikon Gateway v0: pfSense `config.xml` -> versioned desired state ->
//! deterministic configs for standard Debian daemons (pppd, nftables,
//! unbound, dnsmasq, chrony). This crate renders files only; it never applies
//! them to a host.

pub mod api_check;
pub mod check;
pub mod custom_options;
pub mod diff;
pub mod import;
pub mod leases;
pub mod model;
pub mod overlay;
pub mod render;
pub mod validate;
pub mod xml;
