//! One-shot, idempotent import of Nginx Proxy Manager hosts into
//! `caddy_proxy_hosts` (+ access lists), with a dry-run report and a
//! feature-coverage table.
//!
//! Safety: imported rows are written **disabled**, the handler never pushes
//! to Caddy and never writes to NPM (read-only API calls), and an imported row
//! cannot be enabled until `caddy_managed` is on.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;

use super::{AppError, AppState};
use crate::caddy::config::is_private_tld;
use crate::caddy::routes::{dial, parse_upstream, valid_header_name, valid_timeout_ms};
use crate::caddy::PathRoute;
use crate::npm::client::{NpmAccessList, NpmProxyHost, NpmRedirectionHost};

// ─── nginx advanced_config translation ─────────────────────

/// What a host's `advanced_config` maps to.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Translation {
    pub max_body_bytes: Option<u64>,
    pub flush_immediately: bool,
    pub upstream_tls_insecure: bool,
    pub upstream_sni: Option<String>,
    pub upstream_host_header: Option<String>,
    pub upstream_read_timeout_ms: Option<i64>,
    pub upstream_write_timeout_ms: Option<i64>,
    pub request_headers: BTreeMap<String, String>,
    pub request_headers_delete: Vec<String>,
    pub extra_headers: BTreeMap<String, String>,
    pub response_headers_delete: Vec<String>,
    pub path_routes: Vec<PathRoute>,
    pub custom_routes: Vec<Value>,
    /// Directive → how it was handled (for the review note).
    pub mapped: Vec<String>,
    /// Statements with no Caddy mapping: the host needs a manual review
    /// (custom route) before it is enabled.
    pub unmapped: Vec<String>,
}

/// A parsed nginx statement.
#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    Directive(Vec<String>),
    Block { head: Vec<String>, body: Vec<Stmt> },
}

/// Split nginx text into words (quotes kept as one word, `#` comments dropped).
fn tokenize(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = src.chars().peekable();
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if !cur.is_empty() {
            out.push(std::mem::take(cur));
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '#' => {
                flush(&mut cur, &mut out);
                for n in chars.by_ref() {
                    if n == '\n' {
                        break;
                    }
                }
            }
            '"' | '\'' => {
                let q = c;
                for n in chars.by_ref() {
                    if n == q {
                        break;
                    }
                    cur.push(n);
                }
                out.push(std::mem::take(&mut cur));
            }
            ';' | '{' | '}' => {
                flush(&mut cur, &mut out);
                out.push(c.to_string());
            }
            c if c.is_whitespace() => flush(&mut cur, &mut out),
            c => cur.push(c),
        }
    }
    flush(&mut cur, &mut out);
    out
}

fn parse_stmts(tokens: &[String], pos: &mut usize) -> Vec<Stmt> {
    let mut out = Vec::new();
    let mut words: Vec<String> = Vec::new();
    while *pos < tokens.len() {
        let t = &tokens[*pos];
        *pos += 1;
        match t.as_str() {
            ";" => {
                if !words.is_empty() {
                    out.push(Stmt::Directive(std::mem::take(&mut words)));
                }
            }
            "{" => {
                let body = parse_stmts(tokens, pos);
                out.push(Stmt::Block {
                    head: std::mem::take(&mut words),
                    body,
                });
            }
            "}" => return out,
            _ => words.push(t.clone()),
        }
    }
    if !words.is_empty() {
        out.push(Stmt::Directive(words));
    }
    out
}

pub fn parse_nginx(src: &str) -> Vec<Stmt> {
    // Some hosts store literal "\n" sequences instead of newlines.
    let src = src.replace("\\n", "\n");
    let tokens = tokenize(&src);
    let mut pos = 0;
    parse_stmts(&tokens, &mut pos)
}

/// nginx size (`100M`, `1024m`, `81m`, `0`) → bytes; `Some(0)` = unlimited.
fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_lowercase();
    let (num, mult) = match s.chars().last()? {
        'k' => (&s[..s.len() - 1], 1024),
        'm' => (&s[..s.len() - 1], 1024 * 1024),
        'g' => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s.as_str(), 1),
    };
    num.parse::<u64>().ok().map(|n| n * mult)
}

/// nginx millisecond directives also accept bare seconds and compound values.
fn parse_timeout_ms(mut duration: &str) -> Option<i64> {
    let mut total = 0_i64;
    let mut previous_unit = i64::MAX;
    while !duration.is_empty() {
        let end = duration
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(duration.len());
        let count = duration[..end].parse::<i64>().ok()?;
        let rest = &duration[end..];
        let (unit, suffix_len) = match rest.as_bytes() {
            [b'm', b's', ..] => (1, 2),
            [b's', ..] => (1_000, 1),
            [b'm', ..] => (60_000, 1),
            [b'h', ..] => (3_600_000, 1),
            [b'd', ..] => (86_400_000, 1),
            [b'w', ..] => (604_800_000, 1),
            [] => (1_000, 0),
            _ => return None,
        };
        if unit >= previous_unit {
            return None;
        }
        previous_unit = unit;
        total = total.checked_add(count.checked_mul(unit)?)?;
        duration = rest[suffix_len..].trim_start_matches(' ');
    }
    (total > 0 && valid_timeout_ms(total)).then_some(total)
}

/// Headers NPM/nginx set that Caddy sets on its own (or that are hop-by-hop
/// and handled by Caddy's WebSocket support).
fn is_default_proxy_header(name: &str, value: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let v = value.trim();
    matches!(
        (n.as_str(), v),
        ("host", "$host")
            | ("host", "$http_host")
            | ("x-real-ip", "$remote_addr")
            | ("x-forwarded-for", "$proxy_add_x_forwarded_for")
            | ("x-forwarded-proto", "$scheme")
            | ("x-forwarded-scheme", "$scheme")
            | ("upgrade", "$http_upgrade")
            | ("connection", "upgrade")
            | ("connection", "$http_connection")
    )
}

/// Directives that need nothing in Caddy (its defaults already behave so).
const NOOP_DIRECTIVES: &[(&str, &str)] = &[
    ("proxy_connect_timeout", "Caddy default dial timeout"),
    ("proxy_request_buffering", "Caddy streams request bodies"),
    ("proxy_cache", "no cache in Caddy (off = same)"),
    (
        "chunked_transfer_encoding",
        "Caddy streams; SSE flushes immediately",
    ),
    ("proxy_buffer_size", "Caddy does not buffer responses"),
    ("proxy_buffers", "Caddy does not buffer responses"),
    ("proxy_busy_buffers_size", "Caddy does not buffer responses"),
    ("proxy_http_version", "Caddy speaks HTTP/1.1+ to upstreams"),
    (
        "set_real_ip_from",
        "Caddy matchers use the TCP peer address",
    ),
];

fn header_value(words: &[String]) -> String {
    words.join(" ")
}

pub fn translate_advanced(
    raw: &str,
    forward_scheme: &str,
    forward_host: &str,
    forward_port: u16,
) -> Translation {
    let mut t = Translation::default();
    let mut sni_on = false;
    let stmts = parse_nginx(raw);
    let one_location = stmts
        .iter()
        .filter(|s| matches!(s, Stmt::Block { .. }))
        .count()
        == 1;
    for stmt in stmts {
        match stmt {
            Stmt::Directive(w) => directive(&mut t, &w, &mut sni_on),
            Stmt::Block { head, body } if one_location && head.get(1).is_some_and(|m| m == "~") => {
                if let Some(route) =
                    forgejo_page_guard(&head, &body, forward_scheme, forward_host, forward_port)
                {
                    t.custom_routes.push(route);
                    t.mapped.push(format!(
                        "{} {{…}} → scoped pagination guard",
                        head.join(" ")
                    ));
                } else {
                    t.unmapped.push(format!("{} {{…}}", head.join(" ")));
                }
            }
            Stmt::Block { head, body } => location(
                &mut t,
                &head,
                &body,
                forward_scheme,
                forward_host,
                forward_port,
            ),
        }
    }
    if sni_on && t.upstream_sni.is_none() {
        t.mapped
            .push("proxy_ssl_server_name on → SNI = upstream host (Caddy default)".into());
    }
    // nginx picks exact locations first and then the longest matching prefix.
    t.path_routes
        .sort_by_key(|r| (r.path.ends_with('*'), std::cmp::Reverse(r.path.len())));
    t
}

fn directive(t: &mut Translation, w: &[String], sni_on: &mut bool) {
    let name = w[0].as_str();
    let args = &w[1..];
    let text = w.join(" ");
    if let Some((_, why)) = NOOP_DIRECTIVES.iter().find(|(n, _)| *n == name) {
        t.mapped.push(format!("{text} → no-op ({why})"));
        return;
    }
    match (name, args) {
        ("client_max_body_size", [size]) => match parse_size(size) {
            Some(0) => t.mapped.push(format!("{text} → unlimited (Caddy default)")),
            Some(n) => {
                t.max_body_bytes = Some(n);
                t.mapped.push(format!("{text} → request_body max_size {n}"));
            }
            None => t.unmapped.push(text),
        },
        ("proxy_buffering", [v]) if v == "off" => {
            t.flush_immediately = true;
            t.mapped.push(format!("{text} → flush_interval -1"));
        }
        ("proxy_buffering", _) => t.mapped.push(format!("{text} → no-op")),
        ("proxy_read_timeout" | "proxy_send_timeout", [duration]) => {
            if let Some(ms) = parse_timeout_ms(duration) {
                let transport_key = if name == "proxy_read_timeout" {
                    t.upstream_read_timeout_ms = Some(ms);
                    "read_timeout"
                } else {
                    t.upstream_write_timeout_ms = Some(ms);
                    "write_timeout"
                };
                t.mapped.push(format!("{text} → {transport_key} {ms}ms"));
            } else {
                t.unmapped.push(text);
            }
        }
        ("proxy_ssl_verify", [v]) if v == "off" => {
            t.upstream_tls_insecure = true;
            t.mapped.push(format!("{text} → tls insecure_skip_verify"));
        }
        ("proxy_ssl_server_name", [v]) => {
            *sni_on = v == "on";
            t.mapped.push(format!("{text} → tls server_name"));
        }
        ("proxy_ssl_name", [v]) => {
            t.upstream_sni = Some(if v == "$host" {
                "{http.request.host}".into()
            } else {
                v.clone()
            });
            t.mapped.push(format!("{text} → tls server_name"));
        }
        ("proxy_set_header", [h, rest @ ..]) if !rest.is_empty() => {
            let v = header_value(rest);
            if is_default_proxy_header(h, &v) {
                t.mapped.push(format!("{text} → no-op (Caddy default)"));
            } else if h.eq_ignore_ascii_case("host") && !v.contains('$') {
                t.upstream_host_header = Some(v);
                t.mapped.push(format!("{text} → upstream Host header"));
            } else if !v.contains('$') {
                t.request_headers.insert(h.clone(), v);
                t.mapped.push(format!("{text} → request header set"));
            } else {
                t.unmapped.push(text);
            }
        }
        ("proxy_hide_header", [h]) => {
            t.response_headers_delete.push(h.clone());
            t.mapped.push(format!("{text} → response header delete"));
        }
        ("more_clear_headers", hs) if !hs.is_empty() => {
            t.response_headers_delete.extend(hs.iter().cloned());
            t.mapped.push(format!("{text} → response header delete"));
        }
        ("more_clear_input_headers", hs) if !hs.is_empty() => {
            t.request_headers_delete.extend(hs.iter().cloned());
            t.mapped.push(format!("{text} → request header delete"));
        }
        ("add_header", [h, rest @ ..]) if !rest.is_empty() => {
            let vals: Vec<String> = rest.iter().filter(|r| *r != "always").cloned().collect();
            let v = header_value(&vals);
            if v.contains('$') {
                t.unmapped.push(text);
            } else {
                t.extra_headers.insert(h.clone(), v);
                t.mapped.push(format!("{text} → response header set"));
            }
        }
        _ => t.unmapped.push(text),
    }
}

/// Translate the Forgejo Actions pagination guard only when its nginx statements
/// have the understood shape. The Caddy route rewrites the query and then falls
/// through to the host's standard proxy, so it inherits the normal transport.
fn forgejo_page_guard(
    head: &[String],
    body: &[Stmt],
    scheme: &str,
    host: &str,
    port: u16,
) -> Option<Value> {
    const PATH: &str = r"^/api/v1/repos/[^/]+/[^/]+/actions/(runs|tasks)$";
    const PAGE: &str = r"^[1-9][0-9]{0,8}$";
    if head != ["location", "~", PATH] {
        return None;
    }
    let [Stmt::Directive(header), Stmt::Directive(init), Stmt::Block {
        head: test,
        body: set,
    }, Stmt::Directive(args), headers @ .., Stmt::Directive(pass)] = body
    else {
        return None;
    };
    let ([add, name, value, always], [init_kw, page_var, initial], [args_kw, args_var, query]) =
        (header.as_slice(), init.as_slice(), args.as_slice())
    else {
        return None;
    };
    let [Stmt::Directive(update)] = set.as_slice() else {
        return None;
    };
    if add != "add_header" || !valid_header_name(name) || value.contains(['$', '{', '}'])
        || always != "always" || init_kw != "set" || !page_var.starts_with('$') || initial != "1"
        || test.as_slice() != ["if", "($arg_page", "~", PAGE, ")"]
        || update.as_slice() != ["set", page_var, "$arg_page"]
        || args_kw != "set" || !args_var.starts_with('$') || query != &format!("page={page_var}&$args")
        || !headers.iter().all(|s| matches!(s, Stmt::Directive(w) if matches!(w.as_slice(), [kw, h, v] if kw == "proxy_set_header" && is_default_proxy_header(h, v))))
        || pass.as_slice() != ["proxy_pass", &format!("{scheme}://{}$uri?{args_var}", dial(host, port))]
    {
        return None;
    }
    // The first raw page argument wins in nginx, including duplicates and a
    // case-insensitive name. Capture it before checking whether it is valid.
    let valid = "{http.regexp.npm_page.1}";
    let rewrite = |page: &str| {
        json!({
            "handler": "rewrite",
            "uri": format!("?page={page}&{{http.request.uri.query}}"),
        })
    };
    Some(json!({
        "match": [{ "path_regexp": { "pattern": PATH } }],
        "handle": [
            { "handler": "headers", "response": { "set": { (name): [value] } } },
            { "handler": "subroute", "routes": [
                { "match": [{ "vars_regexp": { "{http.request.uri.query}": {
                    "name": "npm_page", "pattern": r"(?i)^(?:[^&]*&)*?page=([^&]*)",
                } } }] },
                { "group": "npm_page", "match": [{ "vars_regexp": { (valid): { "pattern": PAGE } } }],
                    "handle": [rewrite(valid)] },
                { "group": "npm_page", "handle": [rewrite("1")] }
            ] }
        ]
    }))
}

/// `location` blocks: exact redirects and prefix proxies map to path routes.
fn location(
    t: &mut Translation,
    head: &[String],
    body: &[Stmt],
    forward_scheme: &str,
    forward_host: &str,
    forward_port: u16,
) {
    let text = format!("{} {{…}}", head.join(" "));
    let (exact, path) = match head {
        [kw, m, p] if kw == "location" && m == "=" => (true, p.clone()),
        [kw, p] if kw == "location" && p.starts_with('/') => (false, p.clone()),
        _ => {
            t.unmapped.push(text);
            return;
        }
    };
    // nginx prefix match `/api/` → Caddy `/api/*`; exact `= /` → `/`.
    let caddy_path = if exact {
        path.clone()
    } else {
        format!("{path}*")
    };
    let mut proxy_pass: Option<String> = None;
    let mut redirect: Option<(u16, String)> = None;
    let mut options = PathRoute::default();
    let mut sni_on = false;
    for s in body {
        match s {
            Stmt::Directive(w) => match (w[0].as_str(), &w[1..]) {
                ("return", [code, to]) => {
                    if let Ok(c) = code.parse::<u16>() {
                        redirect = Some((c, to.clone()));
                    }
                }
                ("proxy_pass", [url]) => proxy_pass = Some(url.clone()),
                ("proxy_set_header", [h, rest @ ..])
                    if is_default_proxy_header(h, &rest.join(" ")) => {}
                ("proxy_set_header", [h, value])
                    if h.eq_ignore_ascii_case("host") && !value.contains(['$', '{', '}', ' ']) =>
                {
                    options.upstream_host_header = Some(value.clone());
                }
                ("proxy_ssl_server_name", [value]) if value == "on" => sni_on = true,
                ("proxy_ssl_name", [value]) if !value.contains(['$', '{', '}', ' ']) => {
                    options.upstream_sni = Some(value.clone());
                }
                ("proxy_read_timeout" | "proxy_send_timeout", [duration]) => {
                    let Some(ms) = parse_timeout_ms(duration) else {
                        t.unmapped.push(format!("{text}: {}", w.join(" ")));
                        return;
                    };
                    if w[0] == "proxy_read_timeout" {
                        options.upstream_read_timeout_ms = Some(ms);
                    } else {
                        options.upstream_write_timeout_ms = Some(ms);
                    }
                }
                (n, _) if NOOP_DIRECTIVES.iter().any(|(x, _)| *x == n) => {}
                _ => {
                    t.unmapped.push(format!("{text}: {}", w.join(" ")));
                    return;
                }
            },
            Stmt::Block { .. } => {
                t.unmapped.push(text);
                return;
            }
        }
    }
    match (redirect, proxy_pass) {
        (Some((code, to)), None) if [301, 302, 307, 308].contains(&code) => {
            t.path_routes.push(PathRoute {
                path: caddy_path,
                kind: "redirect".into(),
                redirect_to: to,
                status_code: Some(code),
                scheme: "http".into(),
                ..Default::default()
            });
            t.mapped.push(format!("{text} → path redirect"));
        }
        (None, Some(url)) => {
            let Some((scheme, rest)) = url.split_once("://") else {
                t.unmapped.push(text);
                return;
            };
            let path_start = rest.find('/').unwrap_or(rest.len());
            let uri = &rest[path_start..];
            if !matches!(scheme, "http" | "https")
                || url.contains('$')
                || (options.upstream_sni.is_some() && (!sni_on || scheme != "https"))
            {
                t.unmapped.push(text);
                return;
            }
            let Ok((scheme, host, port)) = parse_upstream(&url[..url.len() - uri.len()]) else {
                t.unmapped.push(text);
                return;
            };
            let strip = if uri.is_empty() || uri == path {
                false
            } else if uri == "/" && path.ends_with('/') {
                true
            } else {
                t.unmapped
                    .push(format!("{text}: proxy_pass path rewrite {uri}"));
                return;
            };
            let same_upstream =
                scheme == forward_scheme && host == forward_host && port == forward_port && !strip;
            if same_upstream && options == PathRoute::default() {
                // Same upstream as the host (e.g. WebSocket paths): Caddy
                // proxies WebSockets without per-path configuration.
                t.mapped.push(format!(
                    "{text} → no-op (same upstream, WebSockets are automatic)"
                ));
            } else {
                t.path_routes.push(PathRoute {
                    path: caddy_path,
                    kind: "proxy".into(),
                    upstream: dial(&host, port),
                    scheme,
                    strip_prefix: strip,
                    ..options
                });
                t.mapped.push(format!("{text} → path route"));
            }
        }
        _ => t.unmapped.push(text),
    }
}

// ─── Mapping ────────────────────────────────────────────────

/// Columns the import owns, for one NPM host (proxy or redirect).
#[derive(Debug, Clone, Default)]
pub struct MappedHost {
    pub npm_kind: &'static str,
    pub npm_id: i64,
    pub npm_enabled: bool,
    pub domain: String,
    pub aliases: Vec<String>,
    pub kind: &'static str,
    pub forward_host: String,
    pub forward_port: u16,
    pub forward_scheme: String,
    pub tls_enabled: bool,
    pub force_https: bool,
    pub hsts: bool,
    pub hsts_subdomains: bool,
    pub upstream_tls_insecure: bool,
    pub block_exploits: bool,
    pub npm_access_list_id: Option<i64>,
    pub redirect_to: Option<String>,
    pub redirect_code: u16,
    pub redirect_preserve_path: bool,
    pub advanced_config: Option<String>,
    pub translation: Translation,
    pub review_reasons: Vec<String>,
    pub caching_dropped: bool,
}

fn npm_cert(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Number(n)) if n.as_i64().unwrap_or(0) > 0)
}

fn names(list: &[String]) -> Result<(String, Vec<String>), String> {
    let mut all: Vec<String> = Vec::new();
    for n in list {
        let n = n.trim().trim_end_matches('.').to_ascii_lowercase();
        if !n.is_empty() && !all.contains(&n) {
            all.push(n);
        }
    }
    if all.is_empty() {
        return Err("no domain_names".into());
    }
    let domain = all.remove(0);
    Ok((domain, all))
}

pub fn map_npm_host(h: &NpmProxyHost) -> Result<MappedHost, String> {
    let (domain, aliases) = names(&h.domain_names)?;
    let has_cert = npm_cert(h.certificate_id.as_ref());
    let mut review = Vec::new();
    let advanced = h
        .advanced_config
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let translation = advanced
        .as_deref()
        .map(|a| translate_advanced(a, &h.forward_scheme, &h.forward_host, h.forward_port))
        .unwrap_or_default();
    for u in &translation.unmapped {
        review.push(format!("advanced_config not translated: {u}"));
    }
    if has_cert && is_private_tld(&domain) {
        review.push(
            "custom certificate on a private TLD → Caddy internal CA (clients must trust the new CA)"
                .into(),
        );
    }
    let acl = match &h.access_list_id {
        Value::Number(n) if n.as_i64().unwrap_or(0) > 0 => n.as_i64(),
        _ => None,
    };
    Ok(MappedHost {
        npm_kind: "proxy",
        npm_id: h.id,
        npm_enabled: h.enabled,
        domain,
        aliases,
        kind: "proxy",
        forward_host: h.forward_host.trim().to_string(),
        forward_port: h.forward_port,
        forward_scheme: h.forward_scheme.clone(),
        tls_enabled: has_cert,
        force_https: h.ssl_forced || !has_cert,
        hsts: h.hsts_enabled,
        hsts_subdomains: h.hsts_subdomains,
        // nginx does not verify upstream certificates by default.
        upstream_tls_insecure: h.forward_scheme == "https",
        block_exploits: h.block_exploits,
        npm_access_list_id: acl,
        redirect_to: None,
        redirect_code: 301,
        redirect_preserve_path: true,
        advanced_config: advanced,
        translation,
        review_reasons: review,
        caching_dropped: h.caching_enabled,
    })
}

pub fn map_npm_redirect(h: &NpmRedirectionHost) -> Result<MappedHost, String> {
    let (domain, aliases) = names(&h.domain_names)?;
    let has_cert = npm_cert(Some(&h.certificate_id));
    let mut review = Vec::new();
    if ![301, 302, 307, 308].contains(&h.forward_http_code) {
        review.push(format!(
            "redirect code {} mapped to 301",
            h.forward_http_code
        ));
    }
    Ok(MappedHost {
        npm_kind: "redirect",
        npm_id: h.id,
        npm_enabled: h.enabled,
        domain,
        aliases,
        kind: "redirect",
        forward_scheme: "http".into(),
        tls_enabled: has_cert,
        force_https: h.ssl_forced || !has_cert,
        block_exploits: h.block_exploits,
        redirect_to: Some(format!(
            "{}://{}",
            if h.forward_scheme == "http" {
                "http"
            } else {
                "https"
            },
            h.forward_domain_name.trim().trim_end_matches('/')
        )),
        redirect_code: if [301, 302, 307, 308].contains(&h.forward_http_code) {
            h.forward_http_code
        } else {
            301
        },
        redirect_preserve_path: h.preserve_path,
        review_reasons: review,
        ..Default::default()
    })
}

// ─── Report ─────────────────────────────────────────────────

#[derive(Debug, Deserialize, Default)]
pub struct ImportRequest {
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Serialize, Clone)]
pub struct ImportRef {
    pub npm_kind: String,
    pub npm_id: i64,
    pub domain: String,
}

#[derive(Debug, Serialize, Clone)]
pub struct ImportSkipped {
    pub npm_kind: String,
    pub npm_id: i64,
    pub domain: String,
    pub reason: String,
    pub existing_forward: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
pub struct ImportReview {
    pub npm_kind: String,
    pub npm_id: i64,
    pub domain: String,
    pub reasons: Vec<String>,
}

#[derive(Debug, Serialize, Clone)]
pub struct CoverageRow {
    pub feature: String,
    pub caddy: String,
    pub hosts: usize,
    /// `mapped` | `caddy-default` | `dropped` | `review` | `blocker`
    pub status: String,
}

#[derive(Debug, Serialize, Default)]
pub struct ImportReport {
    pub dry_run: bool,
    pub npm_proxy_hosts: usize,
    pub npm_redirection_hosts: usize,
    pub npm_access_lists: usize,
    pub npm_streams: usize,
    pub npm_dead_hosts: usize,
    pub created: usize,
    pub updated: usize,
    pub recreated: Vec<ImportRef>,
    pub skipped: Vec<ImportSkipped>,
    pub needs_review: Vec<ImportReview>,
    pub access_lists_created: usize,
    pub access_lists_updated: usize,
    pub coverage: Vec<CoverageRow>,
    pub blockers: Vec<String>,
    /// Registrable domains of TLS hosts the DNS token zones do not cover.
    pub zones_missing: Vec<String>,
}

/// Feature → Caddy mapping → hosts using it, from the NPM data itself.
pub fn coverage(
    hosts: &[NpmProxyHost],
    redirects: &[NpmRedirectionHost],
    acls: &[NpmAccessList],
    streams: usize,
    dead: usize,
    mapped: &[MappedHost],
) -> Vec<CoverageRow> {
    let n = |f: &dyn Fn(&NpmProxyHost) -> bool| hosts.iter().filter(|h| f(h)).count();
    let row = |feature: &str, caddy: &str, hosts: usize, status: &str| CoverageRow {
        feature: feature.into(),
        caddy: caddy.into(),
        hosts,
        status: status.into(),
    };
    let adv = |pred: &dyn Fn(&Translation) -> bool| {
        mapped
            .iter()
            .filter(|m| m.npm_kind == "proxy" && pred(&m.translation))
            .count()
    };
    let mut rows = vec![
        row(
            "proxy host (domain → scheme://host:port)",
            "route host matcher + reverse_proxy",
            hosts.len(),
            "mapped",
        ),
        row(
            "additional domain_names",
            "aliases (same route host matcher)",
            n(&|h| h.domain_names.len() > 1),
            "mapped",
        ),
        row(
            "forward_scheme https",
            "reverse_proxy transport tls + insecure_skip_verify (nginx does not verify)",
            n(&|h| h.forward_scheme == "https"),
            "mapped",
        ),
        row(
            "certificate (Let's Encrypt, public zone)",
            "DNS-01 wildcard automation (apps.tls)",
            n(&|h| npm_cert(h.certificate_id.as_ref()) && !is_private_tld(&h.domain_names[0])),
            "mapped",
        ),
        row(
            "certificate (custom, private TLD)",
            "Caddy internal CA",
            n(&|h| npm_cert(h.certificate_id.as_ref()) && is_private_tld(&h.domain_names[0])),
            "review",
        ),
        row(
            "no certificate (plain HTTP)",
            ":80 server, no automatic HTTPS",
            n(&|h| !npm_cert(h.certificate_id.as_ref())),
            "mapped",
        ),
        row(
            "ssl_forced",
            "Caddy automatic HTTP→HTTPS redirect",
            n(&|h| h.ssl_forced),
            "caddy-default",
        ),
        row(
            "certificate without ssl_forced",
            "host also served on :80 (force_https = false)",
            n(&|h| npm_cert(h.certificate_id.as_ref()) && !h.ssl_forced),
            "mapped",
        ),
        row(
            "http2_support",
            "Caddy serves HTTP/2 (and HTTP/3) by default",
            n(&|h| h.http2_support),
            "caddy-default",
        ),
        row(
            "allow_websocket_upgrade",
            "reverse_proxy proxies WebSockets by default",
            n(&|h| h.allow_websocket_upgrade),
            "caddy-default",
        ),
        row(
            "hsts_enabled / hsts_subdomains",
            "headers: Strict-Transport-Security (same value as NPM)",
            n(&|h| h.hsts_enabled),
            "mapped",
        ),
        row(
            "block_exploits",
            "subroute 403: NPM query/User-Agent rules ported (CEL + header_regexp)",
            n(&|h| h.block_exploits),
            "mapped",
        ),
        row(
            "caching_enabled",
            "none (Caddy core has no proxy cache); assets served uncached",
            n(&|h| h.caching_enabled),
            "dropped",
        ),
        row(
            "access list (IP allow/deny)",
            "subroute: remote_ip 403",
            n(&|h| matches!(&h.access_list_id, Value::Number(x) if x.as_i64().unwrap_or(0) > 0)),
            "mapped",
        ),
        row(
            "NPM default headers X-Real-IP / X-Forwarded-Scheme",
            "request headers set on every imported host",
            hosts.len(),
            "mapped",
        ),
        row(
            "advanced: client_max_body_size",
            "request_body max_size",
            adv(&|t| {
                t.max_body_bytes.is_some()
                    || t.mapped
                        .iter()
                        .any(|m| m.starts_with("client_max_body_size"))
            }),
            "mapped",
        ),
        row(
            "advanced: proxy_buffering off",
            "reverse_proxy flush_interval -1",
            adv(&|t| t.flush_immediately),
            "mapped",
        ),
        row(
            "advanced: proxy_read_timeout / proxy_send_timeout",
            "transport read_timeout / write_timeout",
            adv(&|t| {
                t.upstream_read_timeout_ms.is_some()
                    || t.upstream_write_timeout_ms.is_some()
                    || t.path_routes.iter().any(|r| {
                        r.upstream_read_timeout_ms.is_some()
                            || r.upstream_write_timeout_ms.is_some()
                    })
            }),
            "mapped",
        ),
        row(
            "advanced: connect timeout / buffers / proxy_cache off / chunked off",
            "Caddy defaults (dial timeout, streaming)",
            adv(&|t| t.mapped.iter().any(|m| m.contains("no-op ("))),
            "caddy-default",
        ),
        row(
            "advanced: proxy_ssl_server_name / proxy_ssl_name",
            "transport tls server_name",
            adv(&|t| {
                t.upstream_sni.is_some() || t.path_routes.iter().any(|r| r.upstream_sni.is_some())
            }),
            "mapped",
        ),
        row(
            "advanced: proxy_set_header Host <literal>",
            "reverse_proxy headers.request.set Host",
            adv(&|t| {
                t.upstream_host_header.is_some()
                    || t.path_routes
                        .iter()
                        .any(|r| r.upstream_host_header.is_some())
            }),
            "mapped",
        ),
        row(
            "advanced: Forgejo Actions pagination guard",
            "path regexp and scoped query rewrite",
            adv(&|t| !t.custom_routes.is_empty()),
            "mapped",
        ),
        row(
            "advanced: proxy_hide_header / more_clear_input_headers",
            "headers response/request delete",
            adv(&|t| !t.response_headers_delete.is_empty() || !t.request_headers_delete.is_empty()),
            "mapped",
        ),
        row(
            "advanced: location = / { return 30x }",
            "path route redirect",
            adv(&|t| t.path_routes.iter().any(|r| r.kind == "redirect")),
            "mapped",
        ),
        row(
            "advanced: location /prefix { proxy_pass other upstream }",
            "path route reverse_proxy",
            adv(&|t| t.path_routes.iter().any(|r| r.kind == "proxy")),
            "mapped",
        ),
        row(
            "advanced: anything else (regex locations, if/set, variables)",
            "custom Caddy routes (manual)",
            adv(&|t| !t.unmapped.is_empty()),
            "review",
        ),
        row(
            "redirection hosts",
            "kind = redirect: static_response Location (+ preserve path)",
            redirects.len(),
            "mapped",
        ),
    ];
    let users = acls.iter().filter(|a| !a.items.is_empty()).count();
    rows.push(row(
        "access list basic-auth users",
        "authentication http_basic (passwords must be re-entered: NPM hashes are not bcrypt)",
        users,
        if users > 0 { "review" } else { "mapped" },
    ));
    rows.push(row(
        "streams (TCP/UDP)",
        "not supported (Caddy http app)",
        streams,
        if streams > 0 { "blocker" } else { "mapped" },
    ));
    rows.push(row(
        "404 hosts",
        "not imported",
        dead,
        if dead > 0 { "blocker" } else { "mapped" },
    ));
    rows
}

// ─── Import ─────────────────────────────────────────────────

fn to_json<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

#[derive(Debug, Clone)]
struct Existing {
    id: String,
    source: String,
    forward: String,
    npm: Option<(String, i64)>,
}

/// POST /api/v1/caddy/import-from-npm `{ "dry_run": bool }`
pub async fn import_from_npm(
    State(state): State<AppState>,
    raw: axum::body::Bytes,
) -> Result<Json<ImportReport>, AppError> {
    let req: ImportRequest = if raw.iter().all(u8::is_ascii_whitespace) {
        ImportRequest::default()
    } else {
        serde_json::from_slice(&raw)
            .map_err(|e| AppError::Validation(format!("invalid import request: {e}")))?
    };
    let client = super::npm::get_npm_client(&state)
        .await
        .ok_or_else(|| AppError::ServiceUnavailable("NPM not configured".into()))?;
    let bad = |e: anyhow::Error| AppError::BadGateway(format!("NPM unreachable: {e}"));
    let hosts = client.list_proxy_hosts().await.map_err(bad)?;
    let redirects = client.list_redirection_hosts().await.map_err(bad)?;
    let acls = client.list_access_lists().await.map_err(bad)?;
    let streams = client.list_streams().await.map(|s| s.len()).unwrap_or(0);
    let dead = client.list_dead_hosts().await.map(|s| s.len()).unwrap_or(0);
    let report = run_import(
        &state,
        &hosts,
        &redirects,
        &acls,
        streams,
        dead,
        req.dry_run,
    )
    .await?;
    Ok(Json(report))
}

/// The import itself (separate from the NPM fetch so tests can feed data).
pub async fn run_import(
    state: &AppState,
    hosts: &[NpmProxyHost],
    redirects: &[NpmRedirectionHost],
    acls: &[NpmAccessList],
    streams: usize,
    dead: usize,
    dry_run: bool,
) -> Result<ImportReport, AppError> {
    let db_err = |e: sqlx::Error| AppError::Internal(e.to_string());
    let mut report = ImportReport {
        dry_run,
        npm_proxy_hosts: hosts.len(),
        npm_redirection_hosts: redirects.len(),
        npm_access_lists: acls.len(),
        npm_streams: streams,
        npm_dead_hosts: dead,
        ..Default::default()
    };

    let mut mapped: Vec<MappedHost> = Vec::new();
    for h in hosts {
        match map_npm_host(h) {
            Ok(m) => mapped.push(m),
            Err(reason) => report.skipped.push(ImportSkipped {
                npm_kind: "proxy".into(),
                npm_id: h.id,
                domain: h.domain_names.first().cloned().unwrap_or_default(),
                reason,
                existing_forward: None,
            }),
        }
    }
    for r in redirects {
        match map_npm_redirect(r) {
            Ok(m) => mapped.push(m),
            Err(reason) => report.skipped.push(ImportSkipped {
                npm_kind: "redirect".into(),
                npm_id: r.id,
                domain: r.domain_names.first().cloned().unwrap_or_default(),
                reason,
                existing_forward: None,
            }),
        }
    }
    report.coverage = coverage(hosts, redirects, acls, streams, dead, &mapped);

    let zones = super::caddy_admin::get_setting(state, "caddy_acme_zones")
        .await
        .unwrap_or_default();
    let zones: BTreeSet<String> = zones
        .split([',', ' ', '\n'])
        .map(|z| z.trim().to_ascii_lowercase())
        .filter(|z| !z.is_empty())
        .collect();
    let mut missing = BTreeSet::new();
    for m in mapped.iter().filter(|m| m.tls_enabled) {
        for n in std::iter::once(&m.domain).chain(m.aliases.iter()) {
            if is_private_tld(n) {
                continue;
            }
            let labels: Vec<&str> = n.split('.').collect();
            if labels.len() >= 2 {
                let reg = labels[labels.len() - 2..].join(".");
                if zones.is_empty() || !zones.contains(&reg) {
                    missing.insert(reg);
                }
            }
        }
    }
    report.zones_missing = missing.iter().cloned().collect();
    if !zones.is_empty() && !missing.is_empty() {
        report.blockers.push(format!(
            "TLS hosts in zones the DNS token does not cover (caddy_acme_zones): {}",
            report.zones_missing.join(", ")
        ));
    }
    if streams > 0 {
        report.blockers.push(format!(
            "{streams} NPM stream(s): Caddy's http app cannot serve them"
        ));
    }
    if dead > 0 {
        report
            .blockers
            .push(format!("{dead} NPM 404 host(s) are not imported"));
    }

    let mut tx = state.db.begin().await.map_err(db_err)?;

    // Access lists: upsert by NPM id.
    let mut acl_ids: HashMap<i64, String> = HashMap::new();
    for a in acls {
        let allow: Vec<String> = a
            .clients
            .iter()
            .filter(|c| c.directive == "allow" && c.address != "all")
            .map(|c| c.address.clone())
            .collect();
        let deny: Vec<String> = a
            .clients
            .iter()
            .filter(|c| c.directive == "deny" && c.address != "all")
            .map(|c| c.address.clone())
            .collect();
        let existing: Option<String> =
            sqlx::query_scalar("SELECT id FROM caddy_access_lists WHERE npm_id = ?")
                .bind(a.id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db_err)?;
        let id = match existing {
            Some(id) => {
                sqlx::query(
                    "UPDATE caddy_access_lists SET name = ?, allow_cidrs = ?, deny_cidrs = ?, \
                     satisfy_any = ?, updated_at = datetime('now') WHERE id = ?",
                )
                .bind(&a.name)
                .bind(to_json(&allow))
                .bind(to_json(&deny))
                .bind(a.satisfy_any as i64)
                .bind(&id)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                report.access_lists_updated += 1;
                id
            }
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                sqlx::query(
                    "INSERT INTO caddy_access_lists (id, name, allow_cidrs, deny_cidrs, users, satisfy_any, npm_id) \
                     VALUES (?, ?, ?, ?, '[]', ?, ?)",
                )
                .bind(&id)
                .bind(&a.name)
                .bind(to_json(&allow))
                .bind(to_json(&deny))
                .bind(a.satisfy_any as i64)
                .bind(a.id)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                report.access_lists_created += 1;
                id
            }
        };
        acl_ids.insert(a.id, id);
    }
    let acl_has_users: BTreeSet<i64> = acls
        .iter()
        .filter(|a| !a.items.is_empty())
        .map(|a| a.id)
        .collect();

    // Every hostname already served by a row.
    let rows = sqlx::query(
        "SELECT id, domain, aliases, source, forward_scheme, forward_host, forward_port, npm_kind, npm_id \
         FROM caddy_proxy_hosts",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(db_err)?;
    let mut by_name: HashMap<String, Existing> = HashMap::new();
    for r in &rows {
        let e = Existing {
            id: r.get("id"),
            source: r.get("source"),
            forward: format!(
                "{}://{}:{}",
                r.get::<String, _>("forward_scheme"),
                r.get::<String, _>("forward_host"),
                r.get::<i64, _>("forward_port")
            ),
            npm: r
                .get::<Option<String>, _>("npm_kind")
                .zip(r.get::<Option<i64>, _>("npm_id")),
        };
        let aliases: Vec<String> = r
            .get::<Option<String>, _>("aliases")
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        for n in std::iter::once(r.get::<String, _>("domain")).chain(aliases) {
            by_name.insert(n.to_ascii_lowercase(), e.clone());
        }
    }
    let seen: BTreeSet<(String, i64)> =
        sqlx::query_as::<_, (String, i64)>("SELECT npm_kind, npm_id FROM caddy_npm_import_seen")
            .fetch_all(&mut *tx)
            .await
            .map_err(db_err)?
            .into_iter()
            .collect();

    for m in &mapped {
        let mut reasons = m.review_reasons.clone();
        if let Some(a) = m.npm_access_list_id {
            if acl_has_users.contains(&a) {
                reasons.push("access list has basic-auth users: re-enter their passwords".into());
            }
        }
        let acl_id = m.npm_access_list_id.and_then(|a| acl_ids.get(&a).cloned());
        let all_names: Vec<String> = std::iter::once(m.domain.clone())
            .chain(m.aliases.iter().cloned())
            .collect();
        let key = (m.npm_kind.to_string(), m.npm_id);
        let existing_row: Option<(String, i64, Option<String>)> = sqlx::query_as(
            "SELECT id, needs_review, npm_advanced_config FROM caddy_proxy_hosts \
             WHERE npm_kind = ? AND npm_id = ?",
        )
        .bind(m.npm_kind)
        .bind(m.npm_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;

        // A hostname owned by another row blocks this one.
        let owner_id = existing_row.as_ref().map(|r| r.0.clone());
        if let Some((name, other)) = all_names.iter().find_map(|n| {
            by_name
                .get(n)
                .filter(|e| Some(&e.id) != owner_id.as_ref())
                .map(|e| (n.clone(), e.clone()))
        }) {
            let reason = match (&other.npm, other.source.as_str()) {
                (_, "manual") => format!("domain {name} already exists (manual)"),
                (Some((k, id)), _) => format!("domain {name} already exists ({k} npm_id={id})"),
                _ => format!("domain {name} already exists (id={})", other.id),
            };
            report.skipped.push(ImportSkipped {
                npm_kind: m.npm_kind.into(),
                npm_id: m.npm_id,
                domain: m.domain.clone(),
                reason,
                existing_forward: Some(other.forward.clone()),
            });
            continue;
        }

        let t = &m.translation;
        let mut request_headers = t.request_headers.clone();
        if m.kind == "proxy" {
            // NPM sends these on every proxied request; Caddy does not.
            request_headers
                .entry("X-Real-IP".into())
                .or_insert_with(|| "{http.request.remote.host}".into());
            request_headers
                .entry("X-Forwarded-Scheme".into())
                .or_insert_with(|| "{http.request.scheme}".into());
        }
        let mut tags: Vec<String> = vec!["npm".into()];
        if !m.npm_enabled {
            tags.push("npm-disabled".into());
        }

        match existing_row {
            Some((id, prev_review, prev_adv)) => {
                // Import-owned columns only; operator-owned ones (enabled,
                // path routes, headers, notes, tags, custom routes, …) stay.
                let changed_adv =
                    prev_adv.as_deref().map(str::trim) != m.advanced_config.as_deref();
                if changed_adv {
                    reasons.push("advanced_config changed in NPM since the last import".into());
                }
                // Raised when the nginx text changed; never lowered by an import.
                let needs_review = prev_review != 0 || changed_adv;
                sqlx::query(
                    "UPDATE caddy_proxy_hosts SET domain = ?, aliases = ?, kind = ?, forward_host = ?, \
                     forward_port = ?, forward_scheme = ?, tls_enabled = ?, force_https = ?, hsts = ?, \
                     hsts_subdomains = ?, upstream_tls_insecure = ?, block_exploits = ?, access_list_id = ?, \
                     redirect_to = ?, redirect_code = ?, redirect_preserve_path = ?, npm_advanced_config = ?, \
                     needs_review = ?, review_reasons = CASE WHEN ? THEN ? ELSE review_reasons END, \
                     updated_at = datetime('now') WHERE id = ?",
                )
                .bind(&m.domain)
                .bind(to_json(&m.aliases))
                .bind(m.kind)
                .bind(&m.forward_host)
                .bind(m.forward_port as i64)
                .bind(&m.forward_scheme)
                .bind(m.tls_enabled as i64)
                .bind(m.force_https as i64)
                .bind(m.hsts as i64)
                .bind(m.hsts_subdomains as i64)
                .bind((m.upstream_tls_insecure || t.upstream_tls_insecure) as i64)
                .bind(m.block_exploits as i64)
                .bind(&acl_id)
                .bind(&m.redirect_to)
                .bind(m.redirect_code as i64)
                .bind(m.redirect_preserve_path as i64)
                .bind(&m.advanced_config)
                .bind(needs_review as i64)
                .bind(changed_adv)
                .bind(to_json(&reasons))
                .bind(&id)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                report.updated += 1;
            }
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                let notes = format!(
                    "Imported from NPM ({} host #{}){}",
                    m.npm_kind,
                    m.npm_id,
                    if t.mapped.is_empty() {
                        String::new()
                    } else {
                        format!(".\nadvanced_config mapping:\n- {}", t.mapped.join("\n- "))
                    }
                );
                sqlx::query(
                    "INSERT INTO caddy_proxy_hosts (id, domain, aliases, kind, forward_host, forward_port, \
                     forward_scheme, enabled, tls_enabled, force_https, hsts, hsts_subdomains, \
                     upstream_tls_insecure, upstream_sni, upstream_host_header, request_headers, \
                     request_headers_delete, extra_headers, response_headers_delete, max_body_bytes, \
                     flush_immediately, block_exploits, access_list_id, path_routes, redirect_to, \
                     redirect_code, redirect_preserve_path, tags, notes, source, npm_kind, npm_id, \
                     npm_advanced_config, needs_review, review_reasons, custom_routes, \
                     upstream_read_timeout_ms, upstream_write_timeout_ms) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, 0, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'npm-import', ?, ?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(&id)
                .bind(&m.domain)
                .bind(to_json(&m.aliases))
                .bind(m.kind)
                .bind(&m.forward_host)
                .bind(m.forward_port as i64)
                .bind(&m.forward_scheme)
                .bind(m.tls_enabled as i64)
                .bind(m.force_https as i64)
                .bind(m.hsts as i64)
                .bind(m.hsts_subdomains as i64)
                .bind((m.upstream_tls_insecure || t.upstream_tls_insecure) as i64)
                .bind(&t.upstream_sni)
                .bind(&t.upstream_host_header)
                .bind(to_json(&request_headers))
                .bind(to_json(&t.request_headers_delete))
                .bind(to_json(&t.extra_headers))
                .bind(to_json(&t.response_headers_delete))
                .bind(t.max_body_bytes.map(|v| v as i64))
                .bind(t.flush_immediately as i64)
                .bind(m.block_exploits as i64)
                .bind(&acl_id)
                .bind(to_json(&t.path_routes))
                .bind(&m.redirect_to)
                .bind(m.redirect_code as i64)
                .bind(m.redirect_preserve_path as i64)
                .bind(to_json(&tags))
                .bind(notes)
                .bind(m.npm_kind)
                .bind(m.npm_id)
                .bind(&m.advanced_config)
                .bind(!reasons.is_empty() as i64)
                .bind(to_json(&reasons))
                .bind(to_json(&t.custom_routes))
                .bind(t.upstream_read_timeout_ms)
                .bind(t.upstream_write_timeout_ms)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                report.created += 1;
                if seen.contains(&key) {
                    report.recreated.push(ImportRef {
                        npm_kind: m.npm_kind.into(),
                        npm_id: m.npm_id,
                        domain: m.domain.clone(),
                    });
                }
                for n in &all_names {
                    by_name.insert(
                        n.clone(),
                        Existing {
                            id: id.clone(),
                            source: "npm-import".into(),
                            forward: format!(
                                "{}://{}:{}",
                                m.forward_scheme, m.forward_host, m.forward_port
                            ),
                            npm: Some((m.npm_kind.into(), m.npm_id)),
                        },
                    );
                }
            }
        }
        if !reasons.is_empty() {
            report.needs_review.push(ImportReview {
                npm_kind: m.npm_kind.into(),
                npm_id: m.npm_id,
                domain: m.domain.clone(),
                reasons,
            });
        }
        sqlx::query(
            "INSERT INTO caddy_npm_import_seen (npm_kind, npm_id, domain, last_seen) \
             VALUES (?, ?, ?, datetime('now')) ON CONFLICT(npm_kind, npm_id) \
             DO UPDATE SET domain = excluded.domain, last_seen = excluded.last_seen",
        )
        .bind(m.npm_kind)
        .bind(m.npm_id)
        .bind(&m.domain)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
    }

    if dry_run {
        tx.rollback().await.map_err(db_err)?;
    } else {
        tx.commit().await.map_err(db_err)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn npm_host(v: Value) -> NpmProxyHost {
        let mut base = json!({
            "id": 1, "domain_names": ["a.example.com"], "forward_host": "10.0.0.1", "forward_port": 80,
            "forward_scheme": "http", "enabled": true, "ssl_forced": true, "certificate_id": 20,
            "access_list_id": 0, "hsts_enabled": false, "http2_support": true, "block_exploits": false,
            "allow_websocket_upgrade": true, "advanced_config": "", "meta": {}
        });
        for (k, val) in v.as_object().unwrap() {
            base[k] = val.clone();
        }
        serde_json::from_value(base).unwrap()
    }

    #[test]
    fn certificate_and_acl_variants() {
        for (cert, tls) in [
            (Value::Null, false),
            (json!(0), false),
            (json!(7), true),
            (json!("new"), false),
        ] {
            let m = map_npm_host(&npm_host(json!({ "certificate_id": cert }))).unwrap();
            assert_eq!(m.tls_enabled, tls, "{cert}");
        }
        for (acl, expect) in [(json!(0), None), (json!(3), Some(3)), (json!("0"), None)] {
            let m = map_npm_host(&npm_host(json!({ "access_list_id": acl }))).unwrap();
            assert_eq!(m.npm_access_list_id, expect);
        }
        // caching_enabled missing → false (serde default)
        assert!(!npm_host(json!({})).caching_enabled);
        let m = map_npm_host(&npm_host(
            json!({"domain_names": ["prox.mox"], "certificate_id": 12}),
        ))
        .unwrap();
        assert!(m.tls_enabled);
        assert_eq!(m.review_reasons, [
            "custom certificate on a private TLD → Caddy internal CA (clients must trust the new CA)"
        ]);
        assert!(map_npm_host(&npm_host(json!({"domain_names": []}))).is_err());
    }

    #[test]
    fn names_and_https_upstream() {
        let m = map_npm_host(&npm_host(json!({
            "domain_names": ["Cv.Example.com", "cv.profile.example.com", "cv.example.com"],
            "forward_scheme": "https", "forward_port": 443, "forward_host": "oleg-cv.pages.dev",
            "ssl_forced": false,
            "advanced_config": "proxy_ssl_server_name on;\nproxy_ssl_name $host;\n"
        })))
        .unwrap();
        assert_eq!(m.domain, "cv.example.com");
        assert_eq!(m.aliases, vec!["cv.profile.example.com"]);
        assert!(m.upstream_tls_insecure);
        assert!(!m.force_https);
        assert_eq!(
            m.translation.upstream_sni.as_deref(),
            Some("{http.request.host}")
        );
        assert!(m.translation.unmapped.is_empty());
    }

    #[test]
    fn live_advanced_configs_translate() {
        // Every pattern seen in the live NPM inventory.
        let t = translate_advanced(
            "client_max_body_size 1024m;\\nproxy_read_timeout 3600;\\nproxy_buffering off;",
            "http",
            "10.0.0.1",
            80,
        );
        assert_eq!(t.max_body_bytes, Some(1024 * 1024 * 1024));
        assert!(t.flush_immediately);
        assert!(t.unmapped.is_empty(), "{:?}", t.unmapped);

        let t = translate_advanced("client_max_body_size 0;", "http", "h", 1);
        assert_eq!(t.max_body_bytes, None);

        let t = translate_advanced(
            "# comment\nset_real_ip_from unix:;\nproxy_buffering off;\nproxy_cache off;\nproxy_request_buffering off;\nproxy_read_timeout 300s;\nproxy_hide_header X-Powered-By;\nmore_clear_input_headers X-Brain-Person X-Brain-User X-Brain-Vault;\n",
            "http", "10.0.0.2", 23460,
        );
        assert_eq!(t.response_headers_delete, vec!["X-Powered-By"]);
        assert_eq!(
            t.request_headers_delete,
            vec!["X-Brain-Person", "X-Brain-User", "X-Brain-Vault"]
        );
        assert!(t.unmapped.is_empty(), "{:?}", t.unmapped);

        let t = translate_advanced("location = / { return 302 /vnc.html; }", "http", "h", 1);
        assert_eq!(t.path_routes[0].kind, "redirect");
        assert_eq!(t.path_routes[0].path, "/");
        assert_eq!(t.path_routes[0].redirect_to, "/vnc.html");

        let t = translate_advanced(
            "location /api/ {\n    proxy_pass http://192.0.2.13:8000/api/;\n    proxy_http_version 1.1;\n    proxy_set_header Host $host;\n    proxy_set_header X-Real-IP $remote_addr;\n    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;\n    proxy_set_header X-Forwarded-Proto $scheme;\n}",
            "http", "192.0.2.13", 13040,
        );
        assert_eq!(t.path_routes.len(), 1);
        assert_eq!(t.path_routes[0].path, "/api/*");
        assert_eq!(t.path_routes[0].upstream, "192.0.2.13:8000");
        assert!(!t.path_routes[0].strip_prefix);
        assert!(t.unmapped.is_empty(), "{:?}", t.unmapped);

        // An upgraded path can override a timeout on the same upstream.
        let t = translate_advanced(
            "location /xmpp-websocket {\n proxy_pass http://10.0.0.29:13252;\n proxy_http_version 1.1;\n proxy_set_header Upgrade $http_upgrade;\n proxy_set_header Connection \"upgrade\";\n proxy_set_header Host $host;\n proxy_read_timeout 3600s;\n}\nclient_max_body_size 50M;",
            "http", "10.0.0.29", 13252,
        );
        assert_eq!(t.path_routes[0].upstream_read_timeout_ms, Some(3_600_000));
        assert_eq!(t.upstream_read_timeout_ms, None);
        assert_eq!(t.max_body_bytes, Some(50 * 1024 * 1024));
        assert!(t.unmapped.is_empty(), "{:?}", t.unmapped);

        let t = translate_advanced(
            "proxy_ssl_server_name on;\nproxy_ssl_name portfolio.example.com;\nproxy_set_header Host portfolio.example.com;",
            "https", "203.0.113.18", 443,
        );
        assert_eq!(t.upstream_sni.as_deref(), Some("portfolio.example.com"));
        assert_eq!(
            t.upstream_host_header.as_deref(),
            Some("portfolio.example.com")
        );

        let t = translate_advanced(
            "proxy_set_header Upgrade $http_upgrade;\n proxy_set_header Connection \"upgrade\";\n proxy_ssl_verify off;\n proxy_buffer_size 128k;\n proxy_buffers 4 256k;\n proxy_busy_buffers_size 256k;",
            "https", "10.0.0.10", 8006,
        );
        assert!(t.upstream_tls_insecure);
        assert!(t.unmapped.is_empty(), "{:?}", t.unmapped);

        // Forgejo page guard: regex location with if/set → review.
        let t = translate_advanced(
            "client_max_body_size 0;\nlocation ~ ^/api/v1/repos/[^/]+/[^/]+/actions/(runs|tasks)$ {\n add_header X-Guard \"v2\" always;\n set $p 1;\n if ($arg_page ~ \"^[1-9]$\") { set $p $arg_page; }\n proxy_pass http://10.0.0.27:3000$uri?$p;\n}",
            "http", "10.0.0.27", 3000,
        );
        assert_eq!(t.unmapped.len(), 1);
    }

    #[test]
    fn nginx_upstream_timeout_units_and_invalid_values() {
        assert_eq!(parse_timeout_ms("3600"), Some(3_600_000));
        assert_eq!(parse_timeout_ms("3600s"), Some(3_600_000));
        assert_eq!(parse_timeout_ms("1m30s 250ms"), Some(90_250));
        for invalid in ["", "0", "$timeout", "4sm", "1s2m", "9999999999999999999h"] {
            assert_eq!(parse_timeout_ms(invalid), None, "{invalid}");
        }
    }

    #[tokio::test]
    async fn imported_host_timeouts_survive_reimport_and_render_transport() {
        let pool = crate::db::init(":memory:").await.unwrap();
        let state = AppState::new(pool.clone(), crate::config::AppConfig::default());
        let hosts = [npm_host(json!({
            "advanced_config": "proxy_buffering off; proxy_read_timeout 3600s; proxy_send_timeout 3600s;"
        }))];
        for (created, updated) in [(1, 0), (0, 1)] {
            let report = run_import(&state, &hosts, &[], &[], 0, 0, false)
                .await
                .unwrap_or_else(|_| panic!("import failed"));
            assert_eq!((report.created, report.updated), (created, updated));
            assert!(report.needs_review.is_empty());
        }
        sqlx::query("UPDATE caddy_proxy_hosts SET enabled = 1")
            .execute(&pool)
            .await
            .unwrap();
        let rows = super::super::caddy::load_generator_rows(&state)
            .await
            .unwrap();
        let handlers = crate::caddy::routes::host_handlers(&rows[0]);
        let proxy = handlers.last().unwrap();
        assert_eq!(
            proxy["transport"],
            json!({
                "protocol": "http", "read_timeout": "3600000ms", "write_timeout": "3600000ms"
            })
        );
        assert_eq!(proxy["flush_interval"], -1);
    }

    #[test]
    fn origin_location_keeps_literal_host_and_tls_sni() {
        for origin in ["example.workers.dev", "example.pages.dev"] {
            let advanced = format!("location / {{ proxy_pass https://{origin}; proxy_set_header Host {origin}; proxy_ssl_server_name on; proxy_ssl_name {origin}; }}");
            let m = map_npm_host(&npm_host(json!({
                "forward_host": origin, "forward_scheme": "https", "forward_port": 443,
                "advanced_config": advanced,
            })))
            .unwrap();
            assert!(m.review_reasons.is_empty(), "{:?}", m.review_reasons);
            let handlers = crate::caddy::routes::host_handlers(&crate::caddy::ProxyHostRow {
                path_routes: m.translation.path_routes,
                forward_host: m.forward_host,
                forward_scheme: m.forward_scheme,
                forward_port: m.forward_port,
                ..Default::default()
            });
            let route = &handlers[0]["routes"][0];
            assert_eq!(route["match"][0]["path"], json!(["/*"]));
            let proxy = &route["handle"][0];
            assert_eq!(proxy["headers"]["request"]["set"]["Host"], json!([origin]));
            assert_eq!(proxy["transport"]["tls"]["server_name"], origin);
        }
    }

    #[test]
    fn forgejo_page_guard_is_scoped_and_preserves_the_raw_query() {
        let advanced = r#"
            client_max_body_size 0;
            location ~ ^/api/v1/repos/[^/]+/[^/]+/actions/(runs|tasks)$ {
                add_header X-Forgejo-Page-Guard "v2" always;
                set $page 1;
                if ($arg_page ~ "^[1-9][0-9]{0,8}$") { set $page $arg_page; }
                set $paged_args "page=$page&$args";
                proxy_set_header Host $host;
                proxy_pass http://192.0.2.10:3000$uri?$paged_args;
            }
        "#;
        let translation = translate_advanced(advanced, "http", "192.0.2.10", 3000);
        assert!(
            translation.unmapped.is_empty(),
            "{:?}",
            translation.unmapped
        );
        let route = &translation.custom_routes[0];
        assert_eq!(
            route["match"][0]["path_regexp"]["pattern"],
            r"^/api/v1/repos/[^/]+/[^/]+/actions/(runs|tasks)$"
        );
        assert_eq!(
            route["handle"][0]["response"]["set"]["X-Forgejo-Page-Guard"],
            json!(["v2"])
        );
        let mux = &route["handle"][1]["routes"];
        assert_eq!(
            mux[1]["handle"][0]["uri"],
            "?page={http.regexp.npm_page.1}&{http.request.uri.query}"
        );
        assert_eq!(
            mux[2]["handle"][0]["uri"],
            "?page=1&{http.request.uri.query}"
        );
        let unsupported = advanced.replace("set $page 1;", "set $page 2;");
        assert_eq!(
            translate_advanced(&unsupported, "http", "192.0.2.10", 3000)
                .unmapped
                .len(),
            1
        );
    }

    #[test]
    fn redirect_mapping() {
        let r: NpmRedirectionHost = serde_json::from_value(json!({
            "id": 2, "domain_names": ["meet.example.com"], "forward_http_code": 301, "forward_scheme": "https",
            "forward_domain_name": "meet.example.net", "preserve_path": true, "certificate_id": 20,
            "ssl_forced": true, "block_exploits": false, "enabled": true, "meta": {}
        }))
        .unwrap();
        let m = map_npm_redirect(&r).unwrap();
        assert_eq!(m.kind, "redirect");
        assert_eq!(m.redirect_to.as_deref(), Some("https://meet.example.net"));
        assert!(m.tls_enabled);
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("100M"), Some(100 * 1024 * 1024));
        assert_eq!(parse_size("81m"), Some(81 * 1024 * 1024));
        assert_eq!(parse_size("0"), Some(0));
        assert_eq!(parse_size("x"), None);
    }

    /// Dry run against a saved NPM inventory (not part of CI):
    /// `NPM_INVENTORY_DIR=<dir with npm_hosts.json npm_redir.json npm_acl.json>
    ///  cargo test --lib live_inventory_dry_run -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_inventory_dry_run() {
        let dir = std::env::var("NPM_INVENTORY_DIR").expect("NPM_INVENTORY_DIR");
        let read = |f: &str| std::fs::read_to_string(format!("{dir}/{f}")).expect(f);
        let hosts: Vec<NpmProxyHost> = serde_json::from_str(&read("npm_hosts.json")).unwrap();
        let redirects: Vec<NpmRedirectionHost> =
            serde_json::from_str(&read("npm_redir.json")).unwrap();
        let acls: Vec<NpmAccessList> = serde_json::from_str(&read("npm_acl.json")).unwrap();
        let pool = crate::db::init(":memory:").await.unwrap();
        // Seed manual rows to exercise collision handling.
        sqlx::query(
            "INSERT INTO caddy_proxy_hosts (id, domain, forward_host, forward_port, forward_scheme, enabled, tls_enabled) VALUES \
             ('r1', 'manual.example.net', '192.0.2.15', 30070, 'http', 0, 1), \
             ('r2', 'caddy-test.example.com', '192.0.2.24', 24010, 'http', 1, 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        if let Ok(z) = std::env::var("ACME_ZONES") {
            sqlx::query("INSERT INTO settings (key, value) VALUES ('caddy_acme_zones', ?)")
                .bind(z)
                .execute(&pool)
                .await
                .unwrap();
        }
        let state = crate::api::AppState::new(pool.clone(), crate::config::AppConfig::default());
        let report = run_import(&state, &hosts, &redirects, &acls, 0, 0, true)
            .await
            .unwrap_or_else(|_| panic!("import failed"));
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM caddy_proxy_hosts")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 2, "dry run wrote nothing");
        println!("REPORT_JSON {}", serde_json::to_string(&report).unwrap());
        // A real run, then generate the config with every imported host enabled.
        let report = run_import(&state, &hosts, &redirects, &acls, 0, 0, false)
            .await
            .unwrap_or_else(|_| panic!("import failed"));
        println!(
            "REAL_RUN created={} updated={} skipped={}",
            report.created,
            report.updated,
            report.skipped.len()
        );
        let again = run_import(&state, &hosts, &redirects, &acls, 0, 0, false)
            .await
            .unwrap_or_else(|_| panic!("import failed"));
        println!(
            "RERUN created={} updated={} skipped={}",
            again.created,
            again.updated,
            again.skipped.len()
        );
        sqlx::query("UPDATE caddy_proxy_hosts SET enabled = 1 WHERE source = 'npm-import' AND tags NOT LIKE '%npm-disabled%'")
            .execute(&pool)
            .await
            .unwrap();
        let rows = crate::api::caddy::load_generator_rows(&state)
            .await
            .unwrap();
        let input = crate::caddy::CaddyConfigInput {
            admin_listen: "127.0.0.1:2019".into(),
            lan_ip: "127.0.0.1".into(),
            gate_port: 12029,
            allowed_ranges: vec!["127.0.0.1/32".into()],
            admin_user: "panoptikon".into(),
            admin_password_hash: "$2b$04$Xx5tE8Q0q1vKqH8Q7l6l8eW5Zr7p3t5o2h9a8b7c6d5e4f3g2h1iu"
                .into(),
            acme_email: "ops@example.com".into(),
            acme_ca: "https://127.0.0.1:9/directory".into(),
            dns_provider: "cloudflare".into(),
            dns_token_placeholder: "{env.CLOUDFLARE_API_TOKEN}".into(),
            dns_resolvers: vec!["1.1.1.1:53".into()],
            dns_propagation_delay: "20s".into(),
            dns_propagation_timeout: Some(-1),
            lane_zone: "c.example.com".into(),
            hosts: rows,
            ..Default::default()
        };
        let doc = crate::caddy::build_caddy_config(&input).unwrap();
        std::fs::write(
            format!("{dir}/generated.json"),
            serde_json::to_vec_pretty(&doc).unwrap(),
        )
        .unwrap();
        println!("GENERATED ok");
    }
}
