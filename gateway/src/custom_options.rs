//! Read-only parser for unbound "custom options" text as stored by pfSense.
//!
//! The text itself is rendered verbatim; this view exists only to validate it
//! and to report what it contains (local zones, local data, clauses).

use std::net::Ipv6Addr;

use crate::model::{CustomOptionsView, LocalZone};

/// Clauses that may appear in custom options.
pub const ALLOWED_CLAUSES: &[&str] = &["server", "forward-zone", "stub-zone", "auth-zone"];

/// Unbound local-zone types (unbound.conf(5)).
pub const LOCAL_ZONE_TYPES: &[&str] = &[
    "deny",
    "refuse",
    "static",
    "transparent",
    "typetransparent",
    "redirect",
    "inform",
    "inform_deny",
    "inform_redirect",
    "always_transparent",
    "block_a",
    "always_refuse",
    "always_nxdomain",
    "always_nodata",
    "always_deny",
    "always_null",
    "noview",
    "nodefault",
    "ipset",
];

/// Remove a `#` comment that is not inside double quotes.
fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..i],
            _ => {}
        }
    }
    line
}

/// Normalize a DNS name: lowercase, trailing dot.
pub fn normalize_name(name: &str) -> String {
    let mut n = name.trim().to_ascii_lowercase();
    if !n.ends_with('.') {
        n.push('.');
    }
    n
}

/// Split `key: value` (value may be empty). Returns `None` for non-directive lines.
fn split_directive(line: &str) -> Option<(&str, &str)> {
    let (key, rest) = line.split_once(':')?;
    let key = key.trim();
    if key.is_empty()
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    Some((key, rest.trim()))
}

/// Extract the quoted strings of a value, e.g. `"a b" c` -> (["a b"], "c").
fn first_quoted(value: &str) -> Option<(String, String)> {
    let v = value.trim();
    let rest = v.strip_prefix('"')?;
    let mut escaped = false;
    for (i, c) in rest.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            return Some((rest[..i].to_string(), rest[i + 1..].trim().to_string()));
        }
    }
    None
}

/// Problems found while parsing; all are fatal for import.
#[derive(Debug, Default)]
pub struct ParseOutcome {
    pub view: CustomOptionsView,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

pub fn parse(text: &str) -> ParseOutcome {
    let mut out = ParseOutcome::default();
    for (idx, raw) in text.lines().enumerate() {
        let lineno = idx + 1;
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, value)) = split_directive(line) else {
            out.errors.push(format!(
                "unbound custom_options line {lineno}: not a `key: value` line: {line:?}"
            ));
            continue;
        };
        if value.is_empty() {
            // Clause header.
            if !ALLOWED_CLAUSES.contains(&key) {
                out.errors.push(format!(
                    "unbound custom_options line {lineno}: clause `{key}:` is not supported (allowed: {})",
                    ALLOWED_CLAUSES.join(", ")
                ));
            }
            out.view.clauses.push(key.to_string());
            continue;
        }
        // Unbound accepts RFC 4007 scope IDs in these address directives.
        // They refer to interfaces on the machine that supplied the config.
        if matches!(
            key,
            "forward-addr"
                | "stub-addr"
                | "primary"
                | "master"
                | "allow-notify"
                | "interface"
                | "outgoing-interface"
                | "control-interface"
                | "access-control"
                | "access-control-view"
                | "access-control-tags"
                | "access-control-tag-action"
                | "access-control-tag-data"
                | "tcp-connection-limit"
                | "allow-proxy"
                | "private-address"
                | "do-not-query-address"
        ) && value
            .trim_start_matches('"')
            .split_once('%')
            .is_some_and(|(ip, _)| ip.parse::<Ipv6Addr>().is_ok())
        {
            out.warnings.push(format!(
                "unbound custom_options line {lineno}: the IPv6 zone ID in {key} must match an interface on the Gateway"
            ));
        }
        match key {
            "local-zone" => match first_quoted(value)
                .or_else(|| value.split_once(' ').map(|(a, b)| (a.into(), b.trim().into())))
            {
                Some((name, zone_type)) => {
                    let zone_type = zone_type.trim().to_string();
                    if !LOCAL_ZONE_TYPES.contains(&zone_type.as_str()) {
                        out.errors.push(format!(
                            "unbound custom_options line {lineno}: unknown local-zone type {zone_type:?}"
                        ));
                    }
                    out.view.local_zones.push(LocalZone {
                        name: normalize_name(&name),
                        zone_type,
                    });
                }
                None => out.errors.push(format!(
                    "unbound custom_options line {lineno}: cannot parse local-zone {value:?}"
                )),
            },
            "local-data" => match first_quoted(value) {
                Some((data, rest)) if rest.is_empty() => out.view.local_data.push(data),
                _ => out.errors.push(format!(
                    "unbound custom_options line {lineno}: local-data must be one quoted string: {value:?}"
                )),
            },
            "include" | "include-toplevel" => out.errors.push(format!(
                "unbound custom_options line {lineno}: `{key}` references files outside the snapshot and is not supported"
            )),
            other => out.view.other_directives.push(other.to_string()),
        }
    }
    if out.view.clauses.is_empty() && has_directives(&out.view) {
        // pfSense places custom options inside its own `server:` clause.
        out.view.clauses.insert(0, "server".to_string());
    }

    // Duplicate zones are an unbound error.
    let mut seen = std::collections::BTreeSet::new();
    for z in &out.view.local_zones {
        if !seen.insert(z.name.clone()) {
            out.errors.push(format!(
                "unbound custom_options: local-zone {} is defined more than once",
                z.name
            ));
        }
    }
    // A redirect zone answers every name below it with the apex data.
    for z in out
        .view
        .local_zones
        .iter()
        .filter(|z| z.zone_type == "redirect")
    {
        let has_apex = out
            .view
            .local_data
            .iter()
            .any(|d| d.split_whitespace().next().map(normalize_name) == Some(z.name.clone()));
        if !has_apex {
            out.warnings.push(format!(
                "unbound custom_options: redirect zone {} has no local-data at its apex",
                z.name
            ));
        }
    }
    out
}

fn has_directives(v: &CustomOptionsView) -> bool {
    !v.local_zones.is_empty() || !v.local_data.is_empty() || !v.other_directives.is_empty()
}

/// True when the first meaningful line is not a clause header, i.e. pfSense
/// relied on its own surrounding `server:` clause.
pub fn needs_server_header(text: &str) -> bool {
    for raw in text.lines() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        return !matches!(split_directive(line), Some((_, v)) if v.is_empty());
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_zones_data_and_comments() {
        let text = "server:\n# comment\nlocal-zone: \"Lab.Example.Test\" redirect # trailing\n\nlocal-data: \"lab.example.test. A 10.99.0.30\"\nlocal-zone: \"direct.lab.example.test.\" transparent\nprefetch: yes\n";
        let out = parse(text);
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
        assert_eq!(out.view.clauses, vec!["server"]);
        assert_eq!(out.view.local_zones.len(), 2);
        assert_eq!(out.view.local_zones[0].name, "lab.example.test.");
        assert_eq!(out.view.local_zones[0].zone_type, "redirect");
        assert_eq!(out.view.local_data, vec!["lab.example.test. A 10.99.0.30"]);
        assert_eq!(out.view.other_directives, vec!["prefetch"]);
        assert!(!needs_server_header(text));
    }

    #[test]
    fn hash_inside_quotes_is_not_a_comment() {
        let out = parse("local-data: \"x.test. TXT \\\"a#b\\\"\" # c\n");
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(out.view.local_data, vec!["x.test. TXT \\\"a#b\\\""]);
    }

    #[test]
    fn warns_about_ipv6_zone_ids_in_address_directives() {
        for directive in [
            "forward-addr",
            "stub-addr",
            "primary",
            "interface",
            "outgoing-interface",
            "control-interface",
        ] {
            let scoped = parse(&format!("{directive}: \"fe80::1%eth0\""));
            assert!(scoped.errors.is_empty());
            assert_eq!(scoped.warnings.len(), 1);
            assert!(scoped.warnings[0].contains("IPv6 zone ID"));
            let unscoped = parse(&format!("{directive}: fe80::1"));
            assert!(unscoped.errors.is_empty() && unscoped.warnings.is_empty());
        }
        let txt = parse(r#"local-data: "example.test. TXT \"100%\"""#);
        assert!(txt.errors.is_empty() && txt.warnings.is_empty());
    }

    #[test]
    fn rejects_unknown_clause_include_and_bad_type() {
        let out = parse("remote-control:\ninclude: \"/etc/x\"\nlocal-zone: \"a.\" weird\n");
        assert_eq!(out.errors.len(), 3, "{:?}", out.errors);
    }

    #[test]
    fn headerless_text_needs_server_header() {
        assert!(needs_server_header("# c\nlocal-zone: \"a.\" static\n"));
        assert!(!needs_server_header(""));
    }

    #[test]
    fn duplicate_zone_is_an_error_and_redirect_without_apex_warns() {
        let out =
            parse("server:\nlocal-zone: \"a.test\" redirect\nlocal-zone: \"a.test.\" static\n");
        assert_eq!(out.errors.len(), 1);
        assert_eq!(out.warnings.len(), 1);
    }
}
