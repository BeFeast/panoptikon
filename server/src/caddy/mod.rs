//! Caddy configuration ownership.
//!
//! `config` is a pure generator: it turns Panoptikon settings and proxy-host
//! rows into one complete Caddy JSON document that `api::caddy::sync_to_caddy`
//! pushes with `POST /load`. Nothing in this module does I/O.

pub mod config;
pub mod routes;

pub use config::{
    build_caddy_config, gate_fingerprint, redact_secrets, tls_subjects, CaddyConfigInput,
    ConfigError, ProxyHostRow, GATE_SERVER, HTTP_SERVER, PROXY_SERVER,
};
pub use routes::{AccessListRow, PathRoute};
