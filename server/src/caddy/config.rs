//! Pure generator for the complete Caddy JSON document Panoptikon owns.
//!
//! The document is pushed with `POST /load`, which validates and swaps the
//! whole config atomically (on failure Caddy keeps the old one). Because the
//! push replaces *everything*, the generator must always emit:
//!
//! * `admin.listen` on loopback (the raw admin API never leaves the host);
//! * the `admin-gate` server: the only LAN path back to the admin API,
//!   reproduced exactly as bootstrapped on the production Caddy (host +
//!   `remote_ip` matcher, bcrypt basic auth, reverse proxy to the loopback
//!   admin with the `Host` header rewritten, catch-all 403 that closes);
//! * `apps.tls` automation with a DNS-01 issuer, so no certificate is ever
//!   requested through HTTP-01/TLS-ALPN-01 (there is no port-forward).
//!
//! Nothing here performs I/O; every function is deterministic so two calls
//! with the same input serialise to identical bytes.

use std::collections::BTreeSet;
use std::fmt;
use std::net::{IpAddr, SocketAddr};

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

pub use super::routes::ProxyHostRow;
use super::routes::{host_route, validate_host};

/// Server names inside `apps.http.servers`. They match the production
/// bootstrap so a first push does not rename anything.
pub const GATE_SERVER: &str = "admin-gate";
pub const PROXY_SERVER: &str = "proxy";
pub const HTTP_SERVER: &str = "http";

/// TLDs that can never get a public certificate. TLS hosts on these names are
/// served with Caddy's internal CA (self-signed chain, like NPM's custom
/// certificates for them).
pub const PRIVATE_TLDS: &[&str] = &[
    "ok",
    "main",
    "mox",
    "lan",
    "local",
    "home",
    "internal",
    "arpa",
    "localhost",
    "test",
    "invalid",
];

/// Everything the generator needs. Built by `api::caddy` from the settings
/// table; kept free of DB/HTTP types so it can be unit-tested.
#[derive(Debug, Clone, Default)]
pub struct CaddyConfigInput {
    /// `admin.listen` and the gate's upstream, e.g. `127.0.0.1:2019`.
    pub admin_listen: String,
    /// LAN IP of the Caddy host; the gate listens on `<lan_ip>:<gate_port>`.
    pub lan_ip: String,
    pub gate_port: u16,
    /// TLS name of the gate (e.g. `caddy-admin.oklabs.uk`). Empty = plain
    /// HTTP gate without a host matcher (CI and lab setups only).
    pub gate_host: String,
    /// CIDRs allowed to reach the gate.
    pub allowed_ranges: Vec<String>,
    pub admin_user: String,
    /// Stored bcrypt hash of the admin password (never re-hashed here).
    pub admin_password_hash: String,
    pub acme_email: String,
    /// Optional ACME directory override (empty = Let's Encrypt production).
    pub acme_ca: String,
    /// Registrable domains the DNS token owns; empty = no restriction.
    pub acme_zones: Vec<String>,
    pub dns_provider: String,
    /// Full Caddy placeholder for the DNS API token, e.g.
    /// `{file./etc/caddy/cf_token}` or `{env.CLOUDFLARE_API_TOKEN}`.
    pub dns_token_placeholder: String,
    pub dns_resolvers: Vec<String>,
    /// e.g. `20s`; empty = omit.
    pub dns_propagation_delay: String,
    /// `-1` disables the propagation check; `None` = omit.
    pub dns_propagation_timeout: Option<i64>,
    /// Verification lane zone, e.g. `c.oklabs.uk`: every enabled host also
    /// answers on `<name>.c.oklabs.uk` over TLS. Empty = no lane.
    pub lane_zone: String,
    /// Stream access logs of the host servers to this address (`udp/ip:port`);
    /// empty = no access logs.
    pub access_log_target: String,
    /// Enabled hosts only, any order (the generator sorts).
    pub hosts: Vec<ProxyHostRow>,
}

/// Why a document could not be generated. Nothing is pushed in that case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Missing(&'static str),
    Invalid { key: &'static str, reason: String },
    Host { domain: String, reason: String },
    ZoneNotAllowed(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Missing(key) => write!(f, "{key} is required"),
            ConfigError::Invalid { key, reason } => write!(f, "{key} is invalid: {reason}"),
            ConfigError::Host { domain, reason } => write!(f, "proxy host {domain}: {reason}"),
            ConfigError::ZoneNotAllowed(host) => write!(
                f,
                "proxy host {host}: its zone is not in caddy_acme_zones (the DNS token cannot issue a certificate for it)"
            ),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Is the last label of `name` a private TLD?
pub fn is_private_tld(name: &str) -> bool {
    name.rsplit('.')
        .next()
        .map(|tld| PRIVATE_TLDS.contains(&tld.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Lowercased, trimmed, without a trailing dot.
fn norm(name: &str) -> String {
    name.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// RFC 1123 hostname, optionally with a leading `*.` label.
pub fn valid_hostname(name: &str) -> bool {
    let name = name.strip_prefix("*.").unwrap_or(name);
    if name.is_empty() || name.len() > 253 {
        return false;
    }
    name.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

/// The lane name a host answers on, e.g. `git.oklabs.uk` → `git.c.oklabs.uk`
/// and `cv.kossoy.com` → `cv-kossoy-com.c.oklabs.uk` (flattened, so the lane
/// wildcard `*.c.oklabs.uk` covers it). `None` when no lane is configured,
/// the host already lives in the lane, or the flattened label is too long.
pub fn lane_alias(domain: &str, lane_zone: &str) -> Option<String> {
    let lane_zone = norm(lane_zone);
    if lane_zone.is_empty() {
        return None;
    }
    let domain = norm(domain);
    if domain.starts_with("*.") || domain == lane_zone || domain.ends_with(&format!(".{lane_zone}"))
    {
        return None;
    }
    let lane_parent = lane_zone.split_once('.').map(|(_, p)| p).unwrap_or("");
    let label = match domain.strip_suffix(&format!(".{lane_parent}")) {
        Some(prefix) if !lane_parent.is_empty() && !prefix.contains('.') => prefix.to_string(),
        _ => domain.replace('.', "-"),
    };
    if label.len() > 63 {
        return None;
    }
    Some(format!("{label}.{lane_zone}"))
}

/// Certificate subjects for the names served over TLS.
///
/// * `a.b.zone.tld` → `*.b.zone.tld` (one wildcard per parent);
/// * an apex (`zone.tld`) → the apex itself (only when a host *is* the apex);
/// * an explicit wildcard name (`*.x.zone.tld`) → itself.
///
/// With a non-empty `zones` list, each name's registrable domain (its last
/// two labels) must be in the list. Result is sorted and de-duplicated.
pub fn tls_subjects(names: &[String], zones: &[String]) -> Result<Vec<String>, ConfigError> {
    let zones: BTreeSet<String> = zones
        .iter()
        .map(|z| norm(z))
        .filter(|z| !z.is_empty())
        .collect();
    let mut out = BTreeSet::new();
    for raw in names {
        let name = norm(raw);
        let labels: Vec<&str> = name.split('.').collect();
        if labels.len() < 2 || labels.iter().any(|l| l.is_empty()) {
            return Err(ConfigError::Host {
                domain: name.clone(),
                reason: "a TLS host needs at least two labels".into(),
            });
        }
        if labels[1..].iter().any(|l| l.contains('*'))
            || (labels[0].contains('*') && labels[0] != "*")
        {
            return Err(ConfigError::Host {
                domain: name.clone(),
                reason: "only a leading `*.` wildcard label is allowed".into(),
            });
        }
        let registrable = labels[labels.len() - 2..].join(".");
        if !zones.is_empty() && !zones.contains(&registrable) {
            return Err(ConfigError::ZoneNotAllowed(name));
        }
        if labels[0] == "*" || labels.len() == 2 {
            out.insert(name);
        } else {
            out.insert(format!("*.{}", labels[1..].join(".")));
        }
    }
    Ok(out.into_iter().collect())
}

fn trimmed_list(items: &[String]) -> Vec<String> {
    items
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Is `placeholder` a Caddy `{env.X}` / `{file.X}` placeholder (and therefore
/// not a literal secret)?
pub fn valid_token_placeholder(placeholder: &str) -> bool {
    let p = placeholder.trim();
    let inner = match p.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
        Some(inner) => inner,
        None => return false,
    };
    let rest = match inner
        .strip_prefix("env.")
        .or_else(|| inner.strip_prefix("file."))
    {
        Some(rest) => rest,
        None => return false,
    };
    !rest.is_empty()
        && !rest
            .chars()
            .any(|c| c.is_whitespace() || c == '{' || c == '}')
}

fn validate_gate(input: &CaddyConfigInput) -> Result<(), ConfigError> {
    if input.admin_listen.trim().is_empty() {
        return Err(ConfigError::Missing("caddy_admin_listen"));
    }
    if input.lan_ip.trim().is_empty() {
        return Err(ConfigError::Missing("caddy_lan_ip"));
    }
    input
        .lan_ip
        .trim()
        .parse::<IpAddr>()
        .map_err(|e| ConfigError::Invalid {
            key: "caddy_lan_ip",
            reason: e.to_string(),
        })?;
    if input.gate_port == 0 {
        return Err(ConfigError::Invalid {
            key: "caddy_admin_gate_port",
            reason: "must be 1-65535".into(),
        });
    }
    if !input.gate_host.trim().is_empty() && !valid_hostname(input.gate_host.trim()) {
        return Err(ConfigError::Invalid {
            key: "caddy_admin_gate_host",
            reason: "not a hostname".into(),
        });
    }
    let ranges = trimmed_list(&input.allowed_ranges);
    if ranges.is_empty() {
        return Err(ConfigError::Missing("caddy_admin_allowed_ranges"));
    }
    for r in &ranges {
        r.parse::<ipnetwork::IpNetwork>()
            .map_err(|e| ConfigError::Invalid {
                key: "caddy_admin_allowed_ranges",
                reason: format!("{r}: {e}"),
            })?;
        if !r.contains('/') {
            return Err(ConfigError::Invalid {
                key: "caddy_admin_allowed_ranges",
                reason: format!("{r}: expected CIDR notation (a.b.c.d/nn)"),
            });
        }
    }
    if input.admin_user.trim().is_empty() {
        return Err(ConfigError::Missing("caddy_admin_user"));
    }
    let hash = input.admin_password_hash.trim();
    if hash.is_empty() {
        return Err(ConfigError::Missing("caddy_admin_password_hash"));
    }
    if !hash.starts_with("$2") {
        return Err(ConfigError::Invalid {
            key: "caddy_admin_password_hash",
            reason: "not a bcrypt hash".into(),
        });
    }
    Ok(())
}

/// Routes with a wildcard host go last so a `terminal` wildcard never shadows
/// an exact name; inside each group the order is by first host.
fn sort_routes(routes: &mut [(Vec<String>, Value)]) {
    routes.sort_by(|(a, _), (b, _)| {
        let aw = a.iter().any(|n| n.starts_with("*."));
        let bw = b.iter().any(|n| n.starts_with("*."));
        aw.cmp(&bw).then_with(|| a.cmp(b))
    });
}

fn gate_server(input: &CaddyConfigInput) -> Value {
    let listen = SocketAddr::new(
        input.lan_ip.trim().parse().expect("validated"),
        input.gate_port,
    )
    .to_string();
    let admin = input.admin_listen.trim().to_string();
    let mut matcher = Map::new();
    if !input.gate_host.trim().is_empty() {
        matcher.insert("host".into(), json!([norm(&input.gate_host)]));
    }
    matcher.insert(
        "remote_ip".into(),
        json!({ "ranges": trimmed_list(&input.allowed_ranges) }),
    );
    json!({
        "listen": [listen],
        "automatic_https": { "disable_redirects": true },
        "routes": [
            {
                "match": [Value::Object(matcher)],
                "handle": [
                    {
                        "handler": "authentication",
                        "providers": {
                            "http_basic": {
                                "accounts": [{
                                    "username": input.admin_user.trim(),
                                    "password": input.admin_password_hash.trim(),
                                }],
                                "hash": { "algorithm": "bcrypt" },
                                "hash_cache": {},
                            }
                        }
                    },
                    {
                        "handler": "reverse_proxy",
                        "headers": { "request": { "set": { "Host": [admin] } } },
                        "upstreams": [{ "dial": admin }],
                    }
                ],
                "terminal": true,
            },
            {
                "handle": [{ "handler": "static_response", "status_code": 403, "close": true }],
                "terminal": true,
            }
        ]
    })
}

fn acme_issuer(input: &CaddyConfigInput) -> Value {
    let mut dns = json!({
        "provider": {
            "name": input.dns_provider.trim(),
            "api_token": input.dns_token_placeholder.trim(),
        },
        "resolvers": trimmed_list(&input.dns_resolvers),
    });
    if !input.dns_propagation_delay.trim().is_empty() {
        dns["propagation_delay"] = json!(input.dns_propagation_delay.trim());
    }
    if let Some(t) = input.dns_propagation_timeout {
        dns["propagation_timeout"] = json!(t);
    }
    let mut issuer = json!({
        "module": "acme",
        "email": input.acme_email.trim(),
        "challenges": { "dns": dns },
    });
    if !input.acme_ca.trim().is_empty() {
        issuer["ca"] = json!(input.acme_ca.trim());
    }
    issuer
}

/// Build the complete Caddy document. Fails closed: any invalid setting or
/// host aborts generation and nothing is pushed.
pub fn build_caddy_config(input: &CaddyConfigInput) -> Result<Value, ConfigError> {
    validate_gate(input)?;

    let mut tls_routes: Vec<(Vec<String>, Value)> = Vec::new();
    let mut http_routes: Vec<(Vec<String>, Value)> = Vec::new();
    // Names served by the :443 server, split by who issues their certificate.
    let mut acme_names: Vec<String> = Vec::new();
    let mut internal_names: BTreeSet<String> = BTreeSet::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    let mut hosts = input.hosts.clone();
    hosts.sort_by_key(|a| norm(&a.domain));

    let mut claim = |name: &str, domain: &str| -> Result<(), ConfigError> {
        if !seen.insert(name.to_string()) {
            return Err(ConfigError::Host {
                domain: domain.to_string(),
                reason: format!("hostname {name} is served by more than one enabled host"),
            });
        }
        Ok(())
    };

    for h in &hosts {
        validate_host(h)?;
        let domain = norm(&h.domain);
        let mut names = vec![domain.clone()];
        for a in &h.aliases {
            let a = norm(a);
            if !names.contains(&a) {
                names.push(a);
            }
        }
        for n in &names {
            claim(n, &domain)?;
        }
        let lane = lane_alias(&domain, &input.lane_zone);
        if let Some(ref l) = lane {
            claim(l, &domain)?;
        }

        if h.tls_enabled {
            for n in &names {
                if is_private_tld(n) {
                    internal_names.insert(n.clone());
                } else {
                    acme_names.push(n.clone());
                }
            }
            if h.http_also {
                // NPM `ssl_forced = false`: plain HTTP is served as well.
                http_routes.push((names.clone(), host_route(names.clone(), h)));
            }
            let mut tls_names = names;
            if let Some(l) = lane {
                acme_names.push(l.clone());
                tls_names.push(l);
            }
            tls_routes.push((tls_names.clone(), host_route(tls_names, h)));
        } else {
            http_routes.push((names.clone(), host_route(names, h)));
            if let Some(l) = lane {
                // The lane is always TLS, so a plain-HTTP host can be checked
                // through Caddy before its canonical name moves.
                acme_names.push(l.clone());
                tls_routes.push((vec![l.clone()], host_route(vec![l], h)));
            }
        }
    }

    let gate_host = norm(&input.gate_host);
    if !gate_host.is_empty() {
        if is_private_tld(&gate_host) {
            internal_names.insert(gate_host);
        } else {
            acme_names.push(gate_host);
        }
    }

    let acme_subjects = tls_subjects(&acme_names, &input.acme_zones)?;
    if !acme_subjects.is_empty() {
        if input.acme_email.trim().is_empty() {
            return Err(ConfigError::Missing("caddy_acme_email"));
        }
        if input.dns_provider.trim() != "cloudflare" {
            return Err(ConfigError::Invalid {
                key: "caddy_dns_provider",
                reason: "only cloudflare is supported".into(),
            });
        }
        if !valid_token_placeholder(&input.dns_token_placeholder) {
            return Err(ConfigError::Invalid {
                key: "caddy_dns_token_placeholder",
                reason: "must be a Caddy placeholder such as {env.CLOUDFLARE_API_TOKEN} or {file./etc/caddy/cf_token}; the token itself never goes into the config".into(),
            });
        }
        if trimmed_list(&input.dns_resolvers).is_empty() {
            return Err(ConfigError::Missing("caddy_dns_resolvers"));
        }
    }

    sort_routes(&mut tls_routes);
    sort_routes(&mut http_routes);

    let mut servers = Map::new();
    servers.insert(GATE_SERVER.into(), gate_server(input));
    if !tls_routes.is_empty() {
        servers.insert(
            PROXY_SERVER.into(),
            json!({
                "listen": [":443"],
                "routes": tls_routes.into_iter().map(|(_, r)| r).collect::<Vec<_>>(),
            }),
        );
    }
    if !http_routes.is_empty() {
        // Only the HTTP port: Caddy applies no automatic HTTPS to this server
        // (no certificate attempts for fake-TLD names) and still inserts its
        // HTTP→HTTPS redirects for the TLS hosts after these host routes.
        servers.insert(
            HTTP_SERVER.into(),
            json!({
                "listen": [":80"],
                "routes": http_routes.into_iter().map(|(_, r)| r).collect::<Vec<_>>(),
            }),
        );
    }

    let mut apps = Map::new();
    apps.insert("http".into(), json!({ "servers": servers }));

    let internal: Vec<String> = internal_names.into_iter().collect();
    if !acme_subjects.is_empty() || !internal.is_empty() {
        let mut automate: Vec<String> = acme_subjects.clone();
        automate.extend(internal.iter().cloned());
        automate.sort();
        automate.dedup();
        let mut policies = Vec::new();
        if !acme_subjects.is_empty() {
            policies.push(json!({ "subjects": acme_subjects, "issuers": [acme_issuer(input)] }));
        }
        if !internal.is_empty() {
            policies.push(json!({ "subjects": internal, "issuers": [{ "module": "internal" }] }));
            // The internal CA must not try to install its root into the
            // Caddy host's trust store (it runs unprivileged and would fail).
            apps.insert(
                "pki".into(),
                json!({ "certificate_authorities": { "local": { "install_trust": false } } }),
            );
        }
        if !acme_subjects.is_empty() {
            // Base policy: anything Caddy decides to manage on its own also
            // uses DNS-01, never HTTP-01/TLS-ALPN-01.
            policies.push(json!({ "issuers": [acme_issuer(input)] }));
        }
        apps.insert(
            "tls".into(),
            json!({
                "certificates": { "automate": automate },
                "automation": { "policies": policies },
            }),
        );
    }

    let mut logging = json!({ "logs": { "default": { "level": "INFO" } } });
    let target = input.access_log_target.trim();
    if !target.is_empty() {
        let logger = crate::caddy_logs::LOGGER;
        let include = format!("http.log.access.{logger}");
        if let Some(Value::Object(servers)) =
            apps.get_mut("http").and_then(|h| h.get_mut("servers"))
        {
            for (name, srv) in servers.iter_mut() {
                if name != GATE_SERVER {
                    srv["logs"] = json!({ "default_logger_name": logger });
                }
            }
        }
        logging["logs"]["default"]["exclude"] = json!([include]);
        logging["logs"][logger] = json!({
            "writer": { "output": "net", "address": target, "soft_start": true },
            "encoder": { "format": "json" },
            "include": [include],
        });
    }

    Ok(json!({
        "admin": { "listen": input.admin_listen.trim() },
        "apps": apps,
        "logging": logging,
    }))
}

/// SHA-256 (hex) over every setting that changes how Panoptikon reaches the
/// admin API. A difference from the value stored at the last successful push
/// means the next push could lock Panoptikon out.
pub fn gate_fingerprint(input: &CaddyConfigInput, admin_url: &str) -> String {
    let mut hasher = Sha256::new();
    let mut ranges = trimmed_list(&input.allowed_ranges);
    ranges.sort();
    for part in [
        admin_url.trim().to_string(),
        input.admin_listen.trim().to_string(),
        input.lan_ip.trim().to_string(),
        input.gate_port.to_string(),
        norm(&input.gate_host),
        ranges.join(","),
        input.admin_user.trim().to_string(),
        input.admin_password_hash.trim().to_string(),
    ] {
        hasher.update(part.as_bytes());
        hasher.update([0u8]);
    }
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Copy of `doc` with basic-auth password hashes replaced, for previews and
/// diffs shown in the UI.
pub fn redact_secrets(doc: &Value) -> Value {
    fn walk(v: &mut Value) {
        match v {
            Value::Object(map) => {
                if map.contains_key("username") && map.contains_key("password") {
                    map.insert("password".into(), json!("<bcrypt hash redacted>"));
                }
                for child in map.values_mut() {
                    walk(child);
                }
            }
            Value::Array(items) => items.iter_mut().for_each(walk),
            _ => {}
        }
    }
    let mut out = doc.clone();
    walk(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "$2b$04$abcdefghijklmnopqrstuuABCDEFGHIJKLMNOPQRSTUVWXYZ01234";

    fn host(domain: &str, tls: bool) -> ProxyHostRow {
        ProxyHostRow {
            id: domain.to_string(),
            domain: domain.to_string(),
            forward_host: "10.10.0.24".into(),
            forward_port: 24010,
            forward_scheme: "http".into(),
            tls_enabled: tls,
            ..Default::default()
        }
    }

    /// The production settings (LXC 118 bootstrap) with the given hosts.
    fn prod(hosts: Vec<ProxyHostRow>) -> CaddyConfigInput {
        CaddyConfigInput {
            admin_listen: "127.0.0.1:2019".into(),
            lan_ip: "10.10.0.32".into(),
            gate_port: 2019,
            gate_host: "caddy-admin.oklabs.uk".into(),
            allowed_ranges: vec![
                "10.10.0.22/32".into(),
                "10.10.0.32/32".into(),
                "127.0.0.1/32".into(),
            ],
            admin_user: "panoptikon".into(),
            admin_password_hash: HASH.into(),
            acme_email: "ops@example.com".into(),
            acme_ca: String::new(),
            acme_zones: vec!["oklabs.uk".into(), "kossoy.com".into()],
            dns_provider: "cloudflare".into(),
            dns_token_placeholder: "{file./etc/caddy/cf_token}".into(),
            dns_resolvers: vec!["1.1.1.1:53".into(), "8.8.8.8:53".into()],
            dns_propagation_delay: "20s".into(),
            dns_propagation_timeout: Some(-1),
            lane_zone: "c.oklabs.uk".into(),
            access_log_target: String::new(),
            hosts,
        }
    }

    #[test]
    fn subjects_wildcard_per_parent_apex_only_when_host_is_apex() {
        let names = vec![
            "git.oklabs.uk".to_string(),
            "a.b.oklabs.uk".to_string(),
            "GIT.oklabs.uk.".to_string(),
        ];
        assert_eq!(
            tls_subjects(&names, &[]).unwrap(),
            vec!["*.b.oklabs.uk", "*.oklabs.uk"]
        );
        assert_eq!(
            tls_subjects(&["pomoi.co".to_string()], &[]).unwrap(),
            vec!["pomoi.co"]
        );
        assert_eq!(
            tls_subjects(&["*.x.oklabs.uk".to_string()], &[]).unwrap(),
            vec!["*.x.oklabs.uk"]
        );
    }

    #[test]
    fn subjects_reject_single_label_and_foreign_zone() {
        assert!(tls_subjects(&["localhost".to_string()], &[]).is_err());
        assert_eq!(
            tls_subjects(&["plex.ok".to_string()], &["oklabs.uk".to_string()]),
            Err(ConfigError::ZoneNotAllowed("plex.ok".into()))
        );
        assert!(tls_subjects(&["plex.ok".to_string()], &[]).is_ok());
        assert!(tls_subjects(&["a.*.oklabs.uk".to_string()], &[]).is_err());
    }

    #[test]
    fn lane_alias_rules() {
        assert_eq!(
            lane_alias("git.oklabs.uk", "c.oklabs.uk").as_deref(),
            Some("git.c.oklabs.uk")
        );
        assert_eq!(
            lane_alias("cv.kossoy.com", "c.oklabs.uk").as_deref(),
            Some("cv-kossoy-com.c.oklabs.uk")
        );
        assert_eq!(
            lane_alias("a.b.oklabs.uk", "c.oklabs.uk").as_deref(),
            Some("a-b-oklabs-uk.c.oklabs.uk")
        );
        assert_eq!(lane_alias("x.c.oklabs.uk", "c.oklabs.uk"), None);
        assert_eq!(lane_alias("git.oklabs.uk", ""), None);
        assert_eq!(
            lane_alias("plex.ok", "c.oklabs.uk").as_deref(),
            Some("plex-ok.c.oklabs.uk")
        );
    }

    /// The gate, TLS automation and the one live route must come out exactly
    /// as bootstrapped on the production Caddy (fields that differ only in
    /// the redacted hash and the added `terminal` / base policy are covered by
    /// the explicit assertions below).
    #[test]
    fn production_gate_and_tls_match_bootstrap() {
        let mut input = prod(vec![host("caddy-test.oklabs.uk", true)]);
        input.lane_zone = String::new();
        let doc = build_caddy_config(&input).unwrap();

        assert_eq!(doc["admin"], json!({ "listen": "127.0.0.1:2019" }));
        let gate = &doc["apps"]["http"]["servers"][GATE_SERVER];
        let expected_gate = json!({
            "automatic_https": { "disable_redirects": true },
            "listen": ["10.10.0.32:2019"],
            "routes": [
                {
                    "handle": [
                        { "handler": "authentication", "providers": { "http_basic": {
                            "accounts": [{ "password": HASH, "username": "panoptikon" }],
                            "hash": { "algorithm": "bcrypt" },
                            "hash_cache": {} } } },
                        { "handler": "reverse_proxy",
                          "headers": { "request": { "set": { "Host": ["127.0.0.1:2019"] } } },
                          "upstreams": [{ "dial": "127.0.0.1:2019" }] }
                    ],
                    "match": [{ "host": ["caddy-admin.oklabs.uk"],
                                "remote_ip": { "ranges": ["10.10.0.22/32", "10.10.0.32/32", "127.0.0.1/32"] } }],
                    "terminal": true
                },
                { "handle": [{ "close": true, "handler": "static_response", "status_code": 403 }], "terminal": true }
            ]
        });
        assert_eq!(gate, &expected_gate);

        let tls = &doc["apps"]["tls"];
        assert_eq!(tls["certificates"]["automate"], json!(["*.oklabs.uk"]));
        assert_eq!(
            tls["automation"]["policies"][0],
            json!({
                "issuers": [{
                    "challenges": { "dns": {
                        "propagation_delay": "20s",
                        "propagation_timeout": -1,
                        "provider": { "api_token": "{file./etc/caddy/cf_token}", "name": "cloudflare" },
                        "resolvers": ["1.1.1.1:53", "8.8.8.8:53"]
                    } },
                    "email": "ops@example.com",
                    "module": "acme"
                }],
                "subjects": ["*.oklabs.uk"]
            })
        );
        let serialized = serde_json::to_string(&doc).unwrap();
        assert!(!serialized.contains("prefer_wildcard"));
        assert_eq!(
            doc["apps"]["http"]["servers"][PROXY_SERVER]["routes"][0]["handle"][0]["upstreams"][0]
                ["dial"],
            "10.10.0.24:24010"
        );
    }

    #[test]
    fn lane_zone_adds_lane_wildcard_and_lane_names() {
        let doc = build_caddy_config(&prod(vec![
            host("caddy-test.oklabs.uk", true),
            host("plex.ok", false),
        ]))
        .unwrap();
        assert_eq!(
            doc["apps"]["tls"]["certificates"]["automate"],
            json!(["*.c.oklabs.uk", "*.oklabs.uk"])
        );
        let routes = doc["apps"]["http"]["servers"][PROXY_SERVER]["routes"]
            .as_array()
            .unwrap();
        assert_eq!(
            routes[0]["match"][0]["host"],
            json!(["caddy-test.oklabs.uk", "caddy-test.c.oklabs.uk"])
        );
        // plain-HTTP host: canonical name on :80, lane name on :443
        assert_eq!(
            routes[1]["match"][0]["host"],
            json!(["plex-ok.c.oklabs.uk"])
        );
        let http = &doc["apps"]["http"]["servers"][HTTP_SERVER];
        assert_eq!(http["listen"], json!([":80"]));
        assert_eq!(http["routes"][0]["match"][0]["host"], json!(["plex.ok"]));
    }

    #[test]
    fn empty_host_list_still_has_admin_and_gate_and_no_tls_policy() {
        let mut input = prod(vec![]);
        input.gate_host = String::new();
        input.acme_email = String::new();
        let doc = build_caddy_config(&input).unwrap();
        assert_eq!(doc["admin"]["listen"], "127.0.0.1:2019");
        assert!(doc["apps"]["http"]["servers"][GATE_SERVER].is_object());
        assert!(doc["apps"].get("tls").is_none());
        assert!(doc["apps"]["http"]["servers"].get(PROXY_SERVER).is_none());
        // without a gate host the matcher only has the remote_ip allow-list
        assert!(
            doc["apps"]["http"]["servers"][GATE_SERVER]["routes"][0]["match"][0]
                .get("host")
                .is_none()
        );
    }

    #[test]
    fn http_only_hosts_get_no_acme_policy() {
        let mut input = prod(vec![host("plex.ok", false)]);
        input.lane_zone = String::new();
        input.gate_host = String::new();
        let doc = build_caddy_config(&input).unwrap();
        assert!(doc["apps"].get("tls").is_none());
        assert!(doc["apps"]["http"]["servers"].get(PROXY_SERVER).is_none());
        assert_eq!(
            doc["apps"]["http"]["servers"][HTTP_SERVER]["routes"][0]["match"][0]["host"],
            json!(["plex.ok"])
        );
    }

    #[test]
    fn private_tld_tls_host_uses_internal_issuer() {
        let mut input = prod(vec![host("prox.mox", true)]);
        input.lane_zone = String::new();
        input.acme_zones = vec![];
        let doc = build_caddy_config(&input).unwrap();
        let policies = doc["apps"]["tls"]["automation"]["policies"]
            .as_array()
            .unwrap();
        assert!(policies
            .iter()
            .any(|p| p
                == &json!({ "subjects": ["prox.mox"], "issuers": [{ "module": "internal" }] })));
    }

    #[test]
    fn https_upstream_keeps_tls_transport_and_ipv6_dial() {
        let mut h = host("pve.oklabs.uk", true);
        h.forward_scheme = "https".into();
        h.forward_host = "fd00::2".into();
        h.forward_port = 8006;
        let doc = build_caddy_config(&prod(vec![h])).unwrap();
        let rp = &doc["apps"]["http"]["servers"][PROXY_SERVER]["routes"][0]["handle"][0];
        assert_eq!(rp["transport"], json!({ "protocol": "http", "tls": {} }));
        assert_eq!(rp["upstreams"][0]["dial"], "[fd00::2]:8006");
    }

    #[test]
    fn every_missing_gate_field_is_a_config_error() {
        let base = prod(vec![host("caddy-test.oklabs.uk", true)]);
        type Mutate = Box<dyn Fn(&mut CaddyConfigInput)>;
        let cases: Vec<(&str, Mutate)> = vec![
            ("caddy_admin_listen", Box::new(|i| i.admin_listen.clear())),
            ("caddy_lan_ip", Box::new(|i| i.lan_ip.clear())),
            ("caddy_lan_ip", Box::new(|i| i.lan_ip = "nope".into())),
            ("caddy_admin_gate_port", Box::new(|i| i.gate_port = 0)),
            (
                "caddy_admin_allowed_ranges",
                Box::new(|i| i.allowed_ranges.clear()),
            ),
            (
                "caddy_admin_allowed_ranges",
                Box::new(|i| i.allowed_ranges = vec!["not-a-cidr".into()]),
            ),
            ("caddy_admin_user", Box::new(|i| i.admin_user.clear())),
            (
                "caddy_admin_password_hash",
                Box::new(|i| i.admin_password_hash.clear()),
            ),
            ("caddy_acme_email", Box::new(|i| i.acme_email.clear())),
            (
                "caddy_dns_token_placeholder",
                Box::new(|i| i.dns_token_placeholder = "abcd1234realtoken".into()),
            ),
            (
                "caddy_dns_provider",
                Box::new(|i| i.dns_provider = "route53".into()),
            ),
        ];
        for (key, mutate) in cases {
            let mut input = base.clone();
            mutate(&mut input);
            let err = build_caddy_config(&input).expect_err(key).to_string();
            assert!(err.contains(key), "{key}: {err}");
        }
    }

    #[test]
    fn duplicate_hostnames_are_rejected() {
        let err = build_caddy_config(&prod(vec![
            host("a.oklabs.uk", true),
            host("A.oklabs.uk", false),
        ]))
        .unwrap_err();
        assert!(err.to_string().contains("more than one"));
    }

    #[test]
    fn generator_is_deterministic() {
        let hosts = vec![
            host("z.oklabs.uk", true),
            host("a.oklabs.uk", true),
            host("plex.ok", false),
        ];
        let a = build_caddy_config(&prod(hosts.clone())).unwrap();
        let mut reversed = hosts;
        reversed.reverse();
        let b = build_caddy_config(&prod(reversed)).unwrap();
        assert_eq!(a, b);
        assert_eq!(
            serde_json::to_vec(&a).unwrap(),
            serde_json::to_vec(&b).unwrap()
        );
    }

    #[test]
    fn fingerprint_tracks_gate_settings_only() {
        let a = prod(vec![]);
        let mut b = a.clone();
        b.hosts.push(host("x.oklabs.uk", true));
        assert_eq!(gate_fingerprint(&a, "u"), gate_fingerprint(&b, "u"));
        b.allowed_ranges.push("10.0.0.0/8".into());
        assert_ne!(gate_fingerprint(&a, "u"), gate_fingerprint(&b, "u"));
        assert_ne!(gate_fingerprint(&a, "u"), gate_fingerprint(&a, "v"));
    }

    #[test]
    fn redaction_hides_hash_only() {
        let doc = build_caddy_config(&prod(vec![])).unwrap();
        let red = redact_secrets(&doc);
        let s = serde_json::to_string(&red).unwrap();
        assert!(!s.contains(HASH));
        assert!(s.contains("panoptikon"));
    }

    #[test]
    fn access_logs_stream_to_target() {
        let mut input = prod(vec![host("a.example.com", true)]);
        input.acme_zones.push("example.com".into());
        input.access_log_target = "udp/192.0.2.22:5514".into();
        let doc = build_caddy_config(&input).unwrap();
        assert_eq!(
            doc["apps"]["http"]["servers"][PROXY_SERVER]["logs"]["default_logger_name"],
            "panoptikon"
        );
        assert!(doc["apps"]["http"]["servers"][GATE_SERVER]
            .get("logs")
            .is_none());
        assert_eq!(
            doc["logging"]["logs"]["panoptikon"]["writer"]["address"],
            "udp/192.0.2.22:5514"
        );
        assert_eq!(
            doc["logging"]["logs"]["default"]["exclude"],
            json!(["http.log.access.panoptikon"])
        );
    }

    #[test]
    fn placeholder_validation() {
        assert!(valid_token_placeholder("{env.CLOUDFLARE_API_TOKEN}"));
        assert!(valid_token_placeholder("{file./etc/caddy/cf_token}"));
        assert!(!valid_token_placeholder("cf-raw-token"));
        assert!(!valid_token_placeholder("{env.}"));
        assert!(!valid_token_placeholder("{http.request.host}"));
    }
}
