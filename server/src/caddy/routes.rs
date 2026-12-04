//! Per-host route generation (proxy host schema v2).
//!
//! A host without any v2 field produces exactly the v1 shape
//! (`handle == [reverse_proxy]`); each v2 field adds one well-defined piece:
//!
//! | order | handler | emitted when |
//! |---|---|---|
//! | 1 | `subroute` access control (403 / basic auth) | `access_list` |
//! | 2 | `subroute` exploit filter (403) | `block_exploits` |
//! | 3 | `headers` (request set/delete, response set/delete, HSTS) | any header field or `hsts` |
//! | 4 | `request_body` (`max_size`) | `max_body_bytes` |
//! | 5 | `subroute` (custom routes, path routes, default upstream, `errors` fallback) or the default `reverse_proxy` | always |
//!
//! Redirect hosts (`kind = "redirect"`) replace step 5 with a
//! `static_response` redirect.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::config::{valid_hostname, ConfigError};

/// A path-scoped route inside a host: proxy to another upstream, or redirect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PathRoute {
    /// Caddy `path` matcher: exact match with `*` wildcards (`/api/*`, `/`).
    pub path: String,
    /// `proxy` (default) or `redirect`.
    #[serde(default = "default_kind")]
    pub kind: String,
    /// `host:port` for `proxy` routes.
    #[serde(default)]
    pub upstream: String,
    /// `http` or `https` for `proxy` routes.
    #[serde(default = "default_scheme")]
    pub scheme: String,
    /// Strip the path prefix (without the trailing `/*`) before proxying.
    #[serde(default)]
    pub strip_prefix: bool,
    /// Target for `redirect` routes (absolute URL or path).
    #[serde(default)]
    pub redirect_to: String,
    /// 301/302/307/308 for `redirect` routes (default 302).
    #[serde(default)]
    pub status_code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_host_header: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_sni: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_read_timeout_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_write_timeout_ms: Option<i64>,
}

fn default_kind() -> String {
    "proxy".into()
}

fn default_scheme() -> String {
    "http".into()
}

/// An access list: IP allow/deny ranges and basic-auth users (bcrypt hashes).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AccessListRow {
    pub id: String,
    pub name: String,
    pub allow_cidrs: Vec<String>,
    pub deny_cidrs: Vec<String>,
    /// `(username, bcrypt hash)`.
    pub users: Vec<(String, String)>,
    /// Allowed IP *or* valid credentials (otherwise both are required).
    pub satisfy_any: bool,
}

/// One enabled proxy host, as loaded from `caddy_proxy_hosts`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProxyHostRow {
    pub id: String,
    pub domain: String,
    pub forward_host: String,
    pub forward_port: u16,
    pub forward_scheme: String,
    pub tls_enabled: bool,
    /// `proxy` (default when empty) or `redirect`.
    pub kind: String,
    pub aliases: Vec<String>,
    pub path_routes: Vec<PathRoute>,
    /// Serve plain HTTP too instead of redirecting to HTTPS (NPM
    /// `ssl_forced = false`). Only meaningful for TLS hosts.
    pub http_also: bool,
    pub hsts: bool,
    pub hsts_subdomains: bool,
    pub upstream_tls_insecure: bool,
    /// TLS server name sent to an `https` upstream (placeholders allowed,
    /// e.g. `{http.request.host}`).
    pub upstream_sni: String,
    /// `Host` header sent to the upstream (default: the client's Host).
    pub upstream_host_header: String,
    pub upstream_read_timeout_ms: Option<i64>,
    pub upstream_write_timeout_ms: Option<i64>,
    pub fallback_upstream: String,
    pub fallback_host_header: String,
    pub request_headers: BTreeMap<String, String>,
    pub request_headers_delete: Vec<String>,
    pub extra_headers: BTreeMap<String, String>,
    pub response_headers_delete: Vec<String>,
    pub max_body_bytes: Option<u64>,
    /// Stream responses without buffering (`flush_interval: -1`).
    pub flush_immediately: bool,
    pub block_exploits: bool,
    pub access_list: Option<AccessListRow>,
    pub redirect_to: String,
    pub redirect_code: u16,
    pub redirect_preserve_path: bool,
    /// Raw Caddy route objects inserted before the path routes (escape hatch
    /// for nginx `advanced_config` that has no typed field).
    pub custom_routes: Vec<Value>,
}

impl ProxyHostRow {
    pub fn is_redirect(&self) -> bool {
        self.kind == "redirect"
    }
}

/// HSTS value NPM sends (kept identical for imported hosts).
pub fn hsts_value(subdomains: bool) -> String {
    if subdomains {
        "max-age=63072000; includeSubDomains; preload".into()
    } else {
        "max-age=63072000; preload".into()
    }
}

pub fn dial(host: &str, port: u16) -> String {
    match host.trim().parse::<IpAddr>() {
        Ok(ip) => SocketAddr::new(ip, port).to_string(),
        Err(_) => format!("{}:{port}", host.trim()),
    }
}

/// `host:port` | `http://host[:port]` | `https://host[:port]` → (scheme, host, port).
pub fn parse_upstream(s: &str) -> Result<(String, String, u16), String> {
    let s = s.trim();
    let (scheme, rest, default_port) = if let Some(r) = s.strip_prefix("https://") {
        ("https", r, Some(443))
    } else if let Some(r) = s.strip_prefix("http://") {
        ("http", r, Some(80))
    } else {
        ("http", s, None)
    };
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() || rest.contains(['/', ' ', '?', '#']) {
        return Err(format!("invalid upstream {s:?}"));
    }
    let (host, port) = match rest.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() && !h.ends_with(':') => {
            let port: u16 = p.parse().map_err(|_| format!("invalid port in {s:?}"))?;
            (
                h.trim_start_matches('[').trim_end_matches(']').to_string(),
                port,
            )
        }
        _ => match default_port {
            Some(p) => (rest.to_string(), p),
            None => return Err(format!("upstream {s:?} needs a port (host:port)")),
        },
    };
    if port == 0 {
        return Err(format!("invalid port in {s:?}"));
    }
    Ok((scheme.to_string(), host, port))
}

/// Bare `host:port` (path-route upstreams).
pub fn valid_host_port(s: &str) -> bool {
    let s = s.trim();
    if s.contains("://") || s.contains(['/', ' ']) {
        return false;
    }
    matches!(parse_upstream(s), Ok((_, ref h, _)) if !h.is_empty())
}

pub fn valid_header_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

// Caddy's duration is an int64 in nanoseconds. Zero disables the deadline.
pub(crate) fn valid_timeout_ms(ms: i64) -> bool {
    (0..=i64::MAX / 1_000_000).contains(&ms)
}

/// Shape checks for one host; config-level checks (duplicates, zones) live in
/// `config::build_caddy_config`.
pub fn validate_host(h: &ProxyHostRow) -> Result<(), ConfigError> {
    let err = |reason: String| ConfigError::Host {
        domain: h.domain.clone(),
        reason,
    };
    let domain = h.domain.trim().to_ascii_lowercase();
    if !valid_hostname(&domain) {
        return Err(err("domain is not a valid hostname".into()));
    }
    for a in &h.aliases {
        if !valid_hostname(a.trim()) {
            return Err(err(format!("alias {a} is not a valid hostname")));
        }
    }
    match h.kind.as_str() {
        "" | "proxy" => {
            if h.forward_host.trim().is_empty() || h.forward_host.contains(['/', ' ']) {
                return Err(err("forward host must be a bare host or IP".into()));
            }
            if h.forward_port == 0 {
                return Err(err("forward port must be 1-65535".into()));
            }
            if h.forward_scheme != "http" && h.forward_scheme != "https" {
                return Err(err("forward scheme must be http or https".into()));
            }
        }
        "redirect" => {
            if h.redirect_to.trim().is_empty() {
                return Err(err("redirect target is required".into()));
            }
            if ![301, 302, 307, 308].contains(&h.redirect_code) {
                return Err(err("redirect code must be 301, 302, 307 or 308".into()));
            }
        }
        other => return Err(err(format!("unknown host kind {other}"))),
    }
    for r in &h.path_routes {
        if !r.path.starts_with('/') {
            return Err(err(format!("path route {} must start with /", r.path)));
        }
        match r.kind.as_str() {
            "proxy" => {
                if !valid_host_port(&r.upstream) {
                    return Err(err(format!(
                        "path route {} upstream must be host:port",
                        r.path
                    )));
                }
                if r.scheme != "http" && r.scheme != "https" {
                    return Err(err(format!(
                        "path route {} scheme must be http or https",
                        r.path
                    )));
                }
            }
            "redirect" => {
                if r.redirect_to.trim().is_empty() {
                    return Err(err(format!(
                        "path route {} needs a redirect target",
                        r.path
                    )));
                }
            }
            other => return Err(err(format!("unknown path route kind {other}"))),
        }
    }
    let timeouts = [h.upstream_read_timeout_ms, h.upstream_write_timeout_ms];
    if timeouts
        .into_iter()
        .chain(
            h.path_routes
                .iter()
                .flat_map(|r| [r.upstream_read_timeout_ms, r.upstream_write_timeout_ms]),
        )
        .flatten()
        .any(|ms| !valid_timeout_ms(ms))
    {
        return Err(err(
            "upstream timeout is outside Caddy's duration range".into()
        ));
    }
    if !h.fallback_upstream.trim().is_empty() {
        parse_upstream(&h.fallback_upstream).map_err(err)?;
    } else if !h.fallback_host_header.trim().is_empty() {
        return Err(err("fallback Host header needs a fallback upstream".into()));
    }
    for name in h
        .request_headers
        .keys()
        .chain(h.extra_headers.keys())
        .chain(h.request_headers_delete.iter())
        .chain(h.response_headers_delete.iter())
    {
        if !valid_header_name(name) {
            return Err(err(format!("invalid header name {name:?}")));
        }
    }
    if h.max_body_bytes == Some(0) {
        return Err(err(
            "max body size must be positive (leave empty for unlimited)".into(),
        ));
    }
    for r in &h.custom_routes {
        if !r.is_object() {
            return Err(err("custom routes must be Caddy route objects".into()));
        }
    }
    if let Some(acl) = &h.access_list {
        for c in acl.allow_cidrs.iter().chain(acl.deny_cidrs.iter()) {
            if c.parse::<ipnetwork::IpNetwork>().is_err() {
                return Err(err(format!("access list {}: {c} is not a CIDR", acl.name)));
            }
        }
    }
    Ok(())
}

fn status(code: u16) -> Value {
    json!({ "handler": "static_response", "status_code": code })
}

/// `reverse_proxy` to one upstream.
#[allow(clippy::too_many_arguments)]
fn proxy_handler(
    upstream_dial: String,
    scheme: &str,
    insecure: bool,
    sni: &str,
    host_header: &str,
    flush: bool,
    read_timeout_ms: Option<i64>,
    write_timeout_ms: Option<i64>,
) -> Value {
    let mut rp = json!({
        "handler": "reverse_proxy",
        "upstreams": [{ "dial": upstream_dial }],
    });
    let mut transport = Map::new();
    if scheme == "https" {
        let mut tls = Map::new();
        if insecure {
            tls.insert("insecure_skip_verify".into(), json!(true));
        }
        if !sni.trim().is_empty() {
            tls.insert("server_name".into(), json!(sni.trim()));
        }
        transport.insert("tls".into(), Value::Object(tls));
    }
    for (key, ms) in [
        ("read_timeout", read_timeout_ms),
        ("write_timeout", write_timeout_ms),
    ] {
        if let Some(ms) = ms {
            transport.insert(key.into(), json!(format!("{ms}ms")));
        }
    }
    if !transport.is_empty() {
        transport.insert("protocol".into(), json!("http"));
        rp["transport"] = Value::Object(transport);
    }
    if !host_header.trim().is_empty() {
        rp["headers"] = json!({ "request": { "set": { "Host": [host_header.trim()] } } });
    }
    if flush {
        rp["flush_interval"] = json!(-1);
    }
    rp
}

fn default_proxy(h: &ProxyHostRow) -> Value {
    proxy_handler(
        dial(&h.forward_host, h.forward_port),
        &h.forward_scheme,
        h.upstream_tls_insecure,
        &h.upstream_sni,
        &h.upstream_host_header,
        h.flush_immediately,
        h.upstream_read_timeout_ms,
        h.upstream_write_timeout_ms,
    )
}

fn redirect_handler(to: &str, code: u16) -> Value {
    json!({
        "handler": "static_response",
        "status_code": code,
        "headers": { "Location": [to] },
    })
}

/// Path without the trailing `/*` / `*` / `/` for `strip_path_prefix`.
fn strip_prefix_of(path: &str) -> String {
    let p = path.trim_end_matches('*').trim_end_matches('/');
    if p.is_empty() {
        "/".into()
    } else {
        p.to_string()
    }
}

fn path_route(h: &ProxyHostRow, r: &PathRoute) -> Value {
    let mut handle = Vec::new();
    match r.kind.as_str() {
        "redirect" => handle.push(redirect_handler(
            &r.redirect_to,
            r.status_code.unwrap_or(302),
        )),
        _ => {
            if r.strip_prefix {
                handle.push(
                    json!({ "handler": "rewrite", "strip_path_prefix": strip_prefix_of(&r.path) }),
                );
            }
            let (host, port) = match parse_upstream(&r.upstream) {
                Ok((_, host, port)) => (host, port),
                Err(_) => (r.upstream.clone(), 0),
            };
            handle.push(proxy_handler(
                dial(&host, port),
                &r.scheme,
                h.upstream_tls_insecure,
                r.upstream_sni.as_deref().unwrap_or_default(),
                r.upstream_host_header
                    .as_deref()
                    .unwrap_or(&h.upstream_host_header),
                h.flush_immediately,
                r.upstream_read_timeout_ms.or(h.upstream_read_timeout_ms),
                r.upstream_write_timeout_ms.or(h.upstream_write_timeout_ms),
            ));
        }
    }
    json!({ "match": [{ "path": [r.path] }], "handle": handle })
}

/// NPM's `block-exploits.conf`, ported: query-string patterns (raw query, as
/// nginx's `$query_string`) and User-Agent patterns, both → 403.
const EXPLOIT_QUERY_PATTERNS: &[&str] = &[
    r"union.*select.*\(",
    r"union.*all.*select.*",
    r"concat.*\(",
    r"[a-zA-Z0-9_]=http://",
    r"[a-zA-Z0-9_]=(\.\.//?)+",
    r"[a-zA-Z0-9_]=/([a-z0-9_.]//?)+",
    r"(<|%3C).*script.*(>|%3E)",
    r"GLOBALS(=|\[|\%[0-9A-Z]{0,2})",
    r"_REQUEST(=|\[|\%[0-9A-Z]{0,2})",
    r"proc/self/environ",
    r"mosConfig_[a-zA-Z_]{1,21}(=|\%3D)",
    r"base64_(en|de)code\(.*\)",
    r"\b(ultram|unicauca|valium|viagra|vicodin|xanax|ypxaieo)\b",
    r"\b(erections|hoodia|huronriveracres|impotence|levitra|libido)\b",
    r"\b(ambien|blue\spill|cialis|cocaine|ejaculation|erectile)\b",
    r"\b(lipitor|phentermin|pro[sz]ac|sandyauer|tramadol|troyhamby)\b",
];
const EXPLOIT_USER_AGENTS: &[&str] = &[
    "Indy Library",
    "libwww-perl",
    "GetRight",
    "GetWeb!",
    "Go!Zilla",
    "Download Demon",
    "Go-Ahead-Got-It",
    "TurnitinBot",
    "GrabNet",
];

pub fn exploit_filter() -> Value {
    let expr = EXPLOIT_QUERY_PATTERNS
        .iter()
        .map(|p| format!("{{http.request.uri.query}}.matches(r\"{p}\")"))
        .collect::<Vec<_>>()
        .join(" || ");
    let ua = EXPLOIT_USER_AGENTS
        .iter()
        .map(|u| regex_escape(u))
        .collect::<Vec<_>>()
        .join("|");
    json!({
        "handler": "subroute",
        "routes": [{
            "match": [
                { "expression": expr },
                { "header_regexp": { "User-Agent": { "pattern": ua } } }
            ],
            "handle": [status(403)],
        }]
    })
}

fn regex_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.+*?()|[]{}^$".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn access_control(acl: &AccessListRow) -> Option<Value> {
    let mut routes = Vec::new();
    if !acl.deny_cidrs.is_empty() {
        routes.push(json!({
            "match": [{ "remote_ip": { "ranges": acl.deny_cidrs } }],
            "handle": [status(403)],
        }));
    }
    let auth = (!acl.users.is_empty()).then(|| {
        json!({
            "handler": "authentication",
            "providers": { "http_basic": {
                "accounts": acl.users.iter().map(|(u, p)| json!({ "username": u, "password": p })).collect::<Vec<_>>(),
                "hash": { "algorithm": "bcrypt" },
                "hash_cache": {},
                "realm": acl.name,
            } }
        })
    });
    let not_allowed = json!([{ "not": [{ "remote_ip": { "ranges": acl.allow_cidrs } }] }]);
    match (acl.allow_cidrs.is_empty(), auth) {
        (true, None) => {}
        (false, None) => routes.push(json!({ "match": not_allowed, "handle": [status(403)] })),
        (true, Some(auth)) => routes.push(json!({ "handle": [auth] })),
        (false, Some(auth)) => {
            if acl.satisfy_any {
                routes.push(json!({ "match": not_allowed, "handle": [auth] }));
            } else {
                routes.push(json!({ "match": not_allowed, "handle": [status(403)] }));
                routes.push(json!({ "handle": [auth] }));
            }
        }
    }
    (!routes.is_empty()).then(|| json!({ "handler": "subroute", "routes": routes }))
}

fn headers_handler(h: &ProxyHostRow) -> Option<Value> {
    let mut request = Map::new();
    if !h.request_headers.is_empty() {
        let set: Map<String, Value> = h
            .request_headers
            .iter()
            .map(|(k, v)| (k.clone(), json!([v])))
            .collect();
        request.insert("set".into(), Value::Object(set));
    }
    if !h.request_headers_delete.is_empty() {
        request.insert("delete".into(), json!(h.request_headers_delete));
    }
    let mut response = Map::new();
    let mut set: Map<String, Value> = Map::new();
    if h.hsts {
        set.insert(
            "Strict-Transport-Security".into(),
            json!([hsts_value(h.hsts_subdomains)]),
        );
    }
    for (k, v) in &h.extra_headers {
        set.insert(k.clone(), json!([v]));
    }
    if !set.is_empty() {
        response.insert("set".into(), Value::Object(set));
    }
    if !h.response_headers_delete.is_empty() {
        response.insert("delete".into(), json!(h.response_headers_delete));
    }
    if request.is_empty() && response.is_empty() {
        return None;
    }
    let mut handler = Map::new();
    handler.insert("handler".into(), json!("headers"));
    if !request.is_empty() {
        handler.insert("request".into(), Value::Object(request));
    }
    if !response.is_empty() {
        // Deferred: applied after the upstream answered, so these values
        // replace (or remove) whatever the upstream sent.
        response.insert("deferred".into(), json!(true));
        handler.insert("response".into(), Value::Object(response));
    }
    Some(Value::Object(handler))
}

/// The `handle` array for a host.
pub fn host_handlers(h: &ProxyHostRow) -> Vec<Value> {
    let mut handle = Vec::new();
    if let Some(acl) = h.access_list.as_ref().and_then(access_control) {
        handle.push(acl);
    }
    if h.block_exploits {
        handle.push(exploit_filter());
    }
    if let Some(headers) = headers_handler(h) {
        handle.push(headers);
    }
    if let Some(max) = h.max_body_bytes {
        handle.push(json!({ "handler": "request_body", "max_size": max }));
    }
    if h.is_redirect() {
        let mut to = h.redirect_to.trim().trim_end_matches('/').to_string();
        if h.redirect_preserve_path {
            to.push_str("{http.request.uri}");
        }
        handle.push(redirect_handler(&to, h.redirect_code));
        return handle;
    }
    let has_fallback = !h.fallback_upstream.trim().is_empty();
    if h.path_routes.is_empty() && h.custom_routes.is_empty() && !has_fallback {
        handle.push(default_proxy(h));
        return handle;
    }
    let mut routes: Vec<Value> = h.custom_routes.clone();
    routes.extend(h.path_routes.iter().map(|r| path_route(h, r)));
    let mut primary = default_proxy(h);
    if has_fallback {
        primary["health_checks"] = json!({ "passive": { "fail_duration": "30s", "max_fails": 1 } });
    }
    routes.push(json!({ "handle": [primary] }));
    let mut sub = json!({ "handler": "subroute", "routes": routes });
    if has_fallback {
        if let Ok((scheme, host, port)) = parse_upstream(&h.fallback_upstream) {
            let sni = if scheme == "https" {
                h.fallback_host_header.as_str()
            } else {
                ""
            };
            let fb = proxy_handler(
                dial(&host, port),
                &scheme,
                false,
                sni,
                &h.fallback_host_header,
                h.flush_immediately,
                h.upstream_read_timeout_ms,
                h.upstream_write_timeout_ms,
            );
            sub["errors"] = json!({ "routes": [{ "handle": [fb] }] });
        }
    }
    handle.push(sub);
    handle
}

/// A complete route for the given host names.
pub fn host_route(hosts: Vec<String>, h: &ProxyHostRow) -> Value {
    json!({
        "match": [{ "host": hosts }],
        "handle": host_handlers(h),
        "terminal": true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> ProxyHostRow {
        ProxyHostRow {
            id: "x".into(),
            domain: "app.example.com".into(),
            forward_host: "192.0.2.11".into(),
            forward_port: 3000,
            forward_scheme: "http".into(),
            tls_enabled: true,
            kind: "proxy".into(),
            redirect_code: 301,
            redirect_preserve_path: true,
            ..Default::default()
        }
    }

    #[test]
    fn v1_host_is_a_single_reverse_proxy() {
        let route = host_route(vec!["app.example.com".into()], &base());
        assert_eq!(
            route,
            json!({
                "match": [{ "host": ["app.example.com"] }],
                "handle": [{ "handler": "reverse_proxy", "upstreams": [{ "dial": "192.0.2.11:3000" }] }],
                "terminal": true
            })
        );
    }

    #[test]
    fn hsts_only_yields_headers_then_reverse_proxy() {
        let mut h = base();
        h.hsts = true;
        h.hsts_subdomains = true;
        let handle = host_handlers(&h);
        assert_eq!(handle[0]["handler"], "headers");
        assert_eq!(
            handle[0]["response"]["set"]["Strict-Transport-Security"],
            json!(["max-age=63072000; includeSubDomains; preload"])
        );
        assert_eq!(handle[0]["response"]["deferred"], true);
        assert_eq!(handle[1]["handler"], "reverse_proxy");
    }

    #[test]
    fn insecure_https_upstream_with_sni_and_host_override() {
        let mut h = base();
        h.forward_scheme = "https".into();
        h.upstream_tls_insecure = true;
        h.upstream_sni = "{http.request.host}".into();
        h.upstream_host_header = "portfolio.example.com".into();
        let rp = &host_handlers(&h)[0];
        assert_eq!(
            rp["transport"],
            json!({ "protocol": "http", "tls": { "insecure_skip_verify": true, "server_name": "{http.request.host}" } })
        );
        assert_eq!(
            rp["headers"]["request"]["set"]["Host"],
            json!(["portfolio.example.com"])
        );
        // http upstream: no transport at all
        let mut plain = base();
        plain.upstream_tls_insecure = true;
        assert!(host_handlers(&plain)[0].get("transport").is_none());
    }

    #[test]
    fn all_fields_host_matches_reference_json() {
        let mut h = base();
        h.aliases = vec!["app.c.example.com".into()];
        h.path_routes = vec![PathRoute {
            path: "/api/*".into(),
            kind: "proxy".into(),
            upstream: "192.0.2.11:8081".into(),
            scheme: "http".into(),
            strip_prefix: false,
            ..Default::default()
        }];
        h.hsts = true;
        h.extra_headers = BTreeMap::from([("X-Frame-Options".into(), "SAMEORIGIN".into())]);
        h.fallback_upstream = "https://backup.example.net".into();
        h.fallback_host_header = "backup.example.net".into();
        let route = host_route(
            vec!["app.example.com".into(), "app.c.example.com".into()],
            &h,
        );
        assert_eq!(
            route,
            json!({
              "match": [{ "host": ["app.example.com", "app.c.example.com"] }],
              "terminal": true,
              "handle": [
                { "handler": "headers", "response": { "deferred": true, "set": {
                    "Strict-Transport-Security": ["max-age=63072000; preload"],
                    "X-Frame-Options": ["SAMEORIGIN"] } } },
                { "handler": "subroute",
                  "routes": [
                    { "match": [{ "path": ["/api/*"] }],
                      "handle": [{ "handler": "reverse_proxy", "upstreams": [{ "dial": "192.0.2.11:8081" }] }] },
                    { "handle": [{ "handler": "reverse_proxy", "upstreams": [{ "dial": "192.0.2.11:3000" }],
                                   "health_checks": { "passive": { "fail_duration": "30s", "max_fails": 1 } } }] }
                  ],
                  "errors": { "routes": [{ "handle": [{
                      "handler": "reverse_proxy",
                      "upstreams": [{ "dial": "backup.example.net:443" }],
                      "headers": { "request": { "set": { "Host": ["backup.example.net"] } } },
                      "transport": { "protocol": "http", "tls": { "server_name": "backup.example.net" } } }] }] } }
              ]
            })
        );
    }

    #[test]
    fn path_route_strip_prefix_and_redirect() {
        let mut h = base();
        h.path_routes = vec![
            PathRoute {
                path: "/".into(),
                kind: "redirect".into(),
                redirect_to: "/vnc.html".into(),
                status_code: Some(302),
                ..Default::default()
            },
            PathRoute {
                path: "/api/*".into(),
                kind: "proxy".into(),
                upstream: "10.0.0.1:8000".into(),
                scheme: "http".into(),
                strip_prefix: true,
                ..Default::default()
            },
        ];
        let sub = &host_handlers(&h)[0];
        assert_eq!(sub["handler"], "subroute");
        assert_eq!(sub["routes"][0]["match"][0]["path"], json!(["/"]));
        assert_eq!(sub["routes"][0]["handle"][0]["status_code"], 302);
        assert_eq!(
            sub["routes"][0]["handle"][0]["headers"]["Location"],
            json!(["/vnc.html"])
        );
        assert_eq!(
            sub["routes"][1]["handle"][0],
            json!({ "handler": "rewrite", "strip_path_prefix": "/api" })
        );
        assert!(sub["routes"][2].get("match").is_none());
    }

    #[test]
    fn redirect_host_preserves_path() {
        let mut h = base();
        h.kind = "redirect".into();
        h.redirect_to = "https://meet.example.com/".into();
        let handle = host_handlers(&h);
        assert_eq!(handle.len(), 1);
        assert_eq!(handle[0]["status_code"], 301);
        assert_eq!(
            handle[0]["headers"]["Location"],
            json!(["https://meet.example.com{http.request.uri}"])
        );
    }

    #[test]
    fn access_list_ip_allow_only() {
        let mut h = base();
        h.access_list = Some(AccessListRow {
            name: "lan".into(),
            allow_cidrs: vec!["192.0.2.0/24".into()],
            ..Default::default()
        });
        let acl = &host_handlers(&h)[0];
        assert_eq!(acl["handler"], "subroute");
        assert_eq!(
            acl["routes"][0],
            json!({ "match": [{ "not": [{ "remote_ip": { "ranges": ["192.0.2.0/24"] } }] }],
                    "handle": [{ "handler": "static_response", "status_code": 403 }] })
        );
        assert_eq!(host_handlers(&h)[1]["handler"], "reverse_proxy");
    }

    #[test]
    fn access_list_users_satisfy_any() {
        let mut h = base();
        h.access_list = Some(AccessListRow {
            name: "lan".into(),
            allow_cidrs: vec!["192.0.2.0/24".into()],
            users: vec![("u".into(), "$2b$04$hash".into())],
            satisfy_any: true,
            ..Default::default()
        });
        let acl = &host_handlers(&h)[0];
        assert_eq!(acl["routes"].as_array().unwrap().len(), 1);
        assert_eq!(acl["routes"][0]["handle"][0]["handler"], "authentication");
    }

    #[test]
    fn body_limit_flush_and_header_ops() {
        let mut h = base();
        h.max_body_bytes = Some(104_857_600);
        h.flush_immediately = true;
        h.request_headers =
            BTreeMap::from([("X-Real-IP".into(), "{http.request.remote.host}".into())]);
        h.request_headers_delete = vec!["X-Brain-User".into()];
        h.response_headers_delete = vec!["X-Powered-By".into()];
        let handle = host_handlers(&h);
        assert_eq!(handle[0]["request"]["delete"], json!(["X-Brain-User"]));
        assert_eq!(
            handle[0]["request"]["set"]["X-Real-IP"],
            json!(["{http.request.remote.host}"])
        );
        assert_eq!(handle[0]["response"]["delete"], json!(["X-Powered-By"]));
        assert_eq!(
            handle[1],
            json!({ "handler": "request_body", "max_size": 104857600u64 })
        );
        assert_eq!(handle[2]["flush_interval"], -1);
    }

    #[test]
    fn exploit_filter_has_query_and_user_agent_matchers() {
        let mut h = base();
        h.block_exploits = true;
        let f = &host_handlers(&h)[0];
        let m = &f["routes"][0]["match"];
        assert!(m[0]["expression"]
            .as_str()
            .unwrap()
            .contains("union.*select"));
        assert!(m[1]["header_regexp"]["User-Agent"]["pattern"]
            .as_str()
            .unwrap()
            .contains("Go!Zilla"));
    }

    #[test]
    fn parse_upstream_forms() {
        assert_eq!(
            parse_upstream("10.0.0.1:80").unwrap(),
            ("http".into(), "10.0.0.1".into(), 80)
        );
        assert_eq!(
            parse_upstream("http://x:8080").unwrap(),
            ("http".into(), "x".into(), 8080)
        );
        assert_eq!(
            parse_upstream("https://x").unwrap(),
            ("https".into(), "x".into(), 443)
        );
        assert!(parse_upstream("x").is_err());
        assert!(parse_upstream("http://x/path").is_err());
        assert!(valid_host_port("10.0.0.1:80"));
        assert!(!valid_host_port("http://x:80"));
    }

    #[test]
    fn validate_rejects_bad_fields() {
        let mut h = base();
        h.path_routes = vec![PathRoute {
            path: "api".into(),
            upstream: "x:1".into(),
            kind: "proxy".into(),
            scheme: "http".into(),
            ..Default::default()
        }];
        assert!(validate_host(&h).is_err());
        let mut h = base();
        h.fallback_host_header = "x".into();
        assert!(validate_host(&h).is_err());
        let mut h = base();
        h.extra_headers = BTreeMap::from([("Bad Header".into(), "v".into())]);
        assert!(validate_host(&h).is_err());
        let mut h = base();
        h.kind = "redirect".into();
        assert!(validate_host(&h).is_err());
        assert!(validate_host(&base()).is_ok());
    }
}
