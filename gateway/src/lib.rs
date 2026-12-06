//! Panoptikon Gateway v0: pfSense `config.xml` -> versioned desired state ->
//! deterministic configs for standard Debian daemons (pppd, nftables,
//! unbound, dnsmasq, chrony), an `apply` with timed automatic rollback, and
//! the mTLS management API (`serve`) on top of it.

pub mod api;
pub mod api_check;
pub mod apply;
pub mod changes;
pub mod check;
pub mod cmd;
pub mod custom_options;
pub mod dhcpnames;
pub mod diff;
pub mod dnsq;
pub mod import;
pub mod leases;
pub mod model;
pub mod overlay;
pub mod pki;
pub mod privileged;
pub mod render;
pub mod retention;
pub mod store;
pub mod validate;
pub mod xml;
