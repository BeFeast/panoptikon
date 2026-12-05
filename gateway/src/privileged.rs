//! Root helper of the gateway API (`panoptikon-gw _priv`).
//!
//! The API server runs unprivileged. Everything that needs root (apply,
//! confirm, rollback, reading the firewall ruleset and conntrack table,
//! restarting services) is one JSON request over a Unix socket that only
//! the API user's group can open (`panoptikon-gw-priv.socket`, one root
//! process per connection, `Accept=yes`).
//!
//! The helper trusts nothing it receives: operations are a closed enum,
//! service names are allow-listed, and every state change goes through
//! [`Store::apply_state`] with the protected-field check forced on, so a
//! compromised API process can do no more than an authenticated API client.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::changes::{self, ChangeRequest};
use crate::cmd::{self, CommandResult};
use crate::model::DesiredState;
use crate::store::{Caller, Decision, SResult, Store, StoreError};

/// Largest request accepted on the socket.
pub const MAX_REQUEST: u64 = 8 * 1024 * 1024;

/// Services the API may restart. nftables is left out on purpose: the
/// ruleset changes only through an apply with rollback.
pub const RESTARTABLE: &[&str] = &[
    "unbound",
    "dnsmasq",
    "chrony",
    "ppp@wan",
    "systemd-resolved",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// Resolve a decided transaction (cheap; called by readers).
    Sync,
    ExportPage {
        after: u64,
        limit: usize,
    },
    SubmitChange {
        request: ChangeRequest,
        if_match: Option<String>,
        key: String,
        caller: Caller,
    },
    DecideChange {
        id: String,
        key: String,
        keep: bool,
        caller: Caller,
    },
    DryRun {
        state: Box<DesiredState>,
    },
    Observe,
    Ruleset,
    Logs {
        unit: String,
        since: Option<String>,
        lines: u32,
    },
    Conntrack {
        top: usize,
    },
    /// Record a write the API refused itself (bad request, If-Match, CN, ...).
    Audit {
        caller: Caller,
        result: String,
        #[serde(default)]
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<StoreError>,
}

impl Response {
    fn from(r: SResult<Value>) -> Self {
        match r {
            Ok(v) => Response {
                ok: true,
                result: Some(v),
                error: None,
            },
            Err(e) => Response {
                ok: false,
                result: None,
                error: Some(e),
            },
        }
    }
}

fn to_value<T: Serialize>(v: T) -> SResult<Value> {
    serde_json::to_value(v).map_err(|e| StoreError::internal(e.into()))
}

fn live(root: &Path) -> bool {
    root == Path::new("/")
}

fn need_live(root: &Path) -> SResult<()> {
    if live(root) {
        Ok(())
    } else {
        Err(StoreError::new(
            503,
            "unavailable",
            "not available on a scratch root",
        ))
    }
}

/// Handle one request against `root` (`/` on the gateway).
pub fn handle(root: &Path, req: Request) -> Response {
    let store = Store::new(root);
    Response::from(match req {
        Request::Sync => store
            .sync_locked()
            .map_err(StoreError::internal)
            .and_then(to_value),
        Request::ExportPage { after, limit } => store
            .prepare_export_page(after, limit.clamp(1, 500))
            .and_then(to_value),
        Request::SubmitChange {
            request,
            if_match,
            key,
            caller,
        } => changes::submit(&store, request, if_match, &key, &caller),
        Request::DecideChange {
            id,
            key,
            keep,
            caller,
        } => {
            let what = if keep {
                Decision::Confirm
            } else {
                Decision::Rollback
            };
            changes::decide(&store, &id, &key, what, &caller)
        }
        Request::DryRun { state } => store
            .dry_run(*state, true)
            .map_err(StoreError::internal)
            .and_then(to_value),
        Request::Observe => Ok(observe(&store)),
        Request::Ruleset => ruleset(root),
        Request::Logs { unit, since, lines } => logs(root, &unit, since.as_deref(), lines),
        Request::Conntrack { top } => conntrack(root, top.clamp(1, 100)).and_then(to_value),
        Request::Audit {
            caller,
            result,
            message,
        } => {
            let result: String = result.chars().take(64).collect();
            let message: String = message.chars().take(1024).collect();
            store.audit_refusal(&caller, &result, &message);
            Ok(Value::Null)
        }
    })
}

fn logs(root: &Path, unit: &str, since: Option<&str>, lines: u32) -> SResult<Value> {
    use crate::api::live;
    let argv = live::journal_argv(unit, since, lines)?;
    need_live(root)?;
    let result = cmd::run(&argv, Duration::from_secs(20));
    if result.timed_out {
        return Err(StoreError::new(504, "timeout", "journal query timed out"));
    }
    if result.exit_code.is_none() {
        return Err(StoreError::new(502, "helper_failed", result.output));
    }
    Ok(serde_json::json!({ "unit": unit, "lines": live::parse_journal(&result.output) }))
}

fn ruleset(root: &Path) -> SResult<Value> {
    need_live(root)?;
    let r = cmd::run(
        &cmd::argv(&["nft", "-j", "list", "ruleset"]),
        Duration::from_secs(15),
    );
    if !r.success() {
        return Err(StoreError::new(502, "helper_failed", r.output));
    }
    let v: Value = serde_json::from_str(&r.output)
        .map_err(|e| StoreError::new(502, "helper_failed", format!("nft -j: {e}")))?;
    Ok(json!({ "ruleset": v }))
}

pub(crate) fn firewall_fingerprint() -> Option<String> {
    fn remove_counters(value: &mut Value) {
        match value {
            Value::Array(items) => {
                items.retain(|item| item.get("metainfo").is_none());
                for item in items {
                    remove_counters(item);
                }
            }
            Value::Object(fields) => {
                fields.remove("handle");
                if let Some(Value::Object(counter)) = fields.get_mut("counter") {
                    counter.remove("packets");
                    counter.remove("bytes");
                }
                for item in fields.values_mut() {
                    remove_counters(item);
                }
            }
            _ => {}
        }
    }
    let mut ruleset = ruleset(Path::new("/")).ok()?;
    remove_counters(&mut ruleset);
    Some(crate::import::sha256_hex(ruleset.to_string().as_bytes()))
}

fn observe(store: &Store) -> Value {
    let mut observed = crate::apply::observe(store.root());
    let baseline = observed["generation"]
        .as_u64()
        .and_then(|n| store.firewall_observation(n));
    let actual = if baseline.is_some() && live(store.root()) {
        firewall_fingerprint()
    } else {
        None
    };
    let mut checks = vec!["managed_files"];
    if live(store.root()) {
        checks.push("systemd_units");
    }
    if let (Some(expected), Some(actual)) = (baseline, actual) {
        checks.push("nftables_ruleset");
        if expected != actual {
            if let Some(drift) = observed["drift"].as_array_mut() {
                drift.push(json!({"component":"nftables","code":"live_ruleset_drift","message":"The loaded ruleset differs from the one observed after apply."}));
            }
        }
        observed["matches_applied"] =
            json!(observed["drift"].as_array().is_some_and(Vec::is_empty));
    }
    observed["checks"] = json!(checks);
    observed
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Talker {
    pub ip: String,
    pub connections: u64,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConntrackSummary {
    pub count: u64,
    pub max: u64,
    pub by_protocol: BTreeMap<String, u64>,
    pub by_state: BTreeMap<String, u64>,
    pub top_sources: Vec<Talker>,
    pub top_destinations: Vec<Talker>,
}

fn read_num(p: &Path) -> u64 {
    std::fs::read_to_string(p)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// Parse conntrack entries in `/proc/net/nf_conntrack` or `conntrack -L` form.
pub fn summarize_conntrack(text: &str, top: usize) -> ConntrackSummary {
    let mut s = ConntrackSummary::default();
    let mut src: BTreeMap<String, u64> = BTreeMap::new();
    let mut dst: BTreeMap<String, u64> = BTreeMap::new();
    for line in text.lines() {
        let mut t: Vec<&str> = line.split_whitespace().collect();
        if t.first().is_some_and(|x| *x == "ipv4" || *x == "ipv6") {
            t.drain(..2.min(t.len()));
        }
        if t.len() < 3 {
            continue;
        }
        *s.by_protocol.entry(t[0].to_string()).or_default() += 1;
        if let Some(st) = t
            .get(3)
            .filter(|x| x.chars().all(|c| c.is_ascii_uppercase() || c == '_'))
        {
            *s.by_state.entry(st.to_string()).or_default() += 1;
        }
        if let Some(v) = t.iter().find_map(|x| x.strip_prefix("src=")) {
            *src.entry(v.to_string()).or_default() += 1;
        }
        if let Some(v) = t.iter().find_map(|x| x.strip_prefix("dst=")) {
            *dst.entry(v.to_string()).or_default() += 1;
        }
    }
    let rank = |m: BTreeMap<String, u64>| {
        let mut v: Vec<Talker> = m
            .into_iter()
            .map(|(ip, connections)| Talker { ip, connections })
            .collect();
        v.sort_by(|a, b| b.connections.cmp(&a.connections).then(a.ip.cmp(&b.ip)));
        v.truncate(top);
        v
    };
    s.top_sources = rank(src);
    s.top_destinations = rank(dst);
    s
}

fn conntrack(root: &Path, top: usize) -> SResult<ConntrackSummary> {
    let entries = match std::fs::read_to_string(root.join("proc/net/nf_conntrack")) {
        Ok(t) => t,
        Err(_) if live(root) => {
            let r = cmd::run(
                &cmd::argv(&["conntrack", "-L", "-o", "extended"]),
                Duration::from_secs(15),
            );
            if r.exit_code.is_none() {
                return Err(StoreError::new(
                    502,
                    "helper_failed",
                    format!(
                        "no /proc/net/nf_conntrack and `conntrack` failed: {}",
                        r.output
                    ),
                ));
            }
            r.output
        }
        Err(_) => String::new(),
    };
    let mut s = summarize_conntrack(&entries, top);
    let nf = root.join("proc/sys/net/netfilter");
    s.count = read_num(&nf.join("nf_conntrack_count"));
    s.max = read_num(&nf.join("nf_conntrack_max"));
    Ok(s)
}

fn audit_cmd(store: &Store, caller: &Caller, r: &CommandResult) {
    let rec = crate::store::AuditRecord {
        time: crate::store::now(),
        by: caller.by.clone(),
        actor: caller.actor.clone(),
        op: caller.op.clone(),
        target: caller.target.clone(),
        result: if r.success() {
            "ok".into()
        } else {
            "failed".into()
        },
        generation: None,
        transaction_id: None,
        diff: None,
    };
    let _ = store.audit(&rec);
}

/// Audit a refusal of a helper-side write and mark it audited.
fn refused(store: &Store, caller: &Caller, mut e: StoreError) -> StoreError {
    store.audit_refusal(caller, &e.error, &e.message);
    e.audited = true;
    e
}

pub(crate) fn restart(store: &Store, name: &str, caller: &Caller) -> SResult<Value> {
    restart_inner(store, name, caller).map_err(|e| {
        if e.audited {
            e
        } else {
            refused(store, caller, e)
        }
    })
}

fn restart_inner(store: &Store, name: &str, caller: &Caller) -> SResult<Value> {
    if !RESTARTABLE.contains(&name) {
        return Err(StoreError::bad_request(format!(
            "service {name:?} is not restartable (allowed: {})",
            RESTARTABLE.join(", ")
        )));
    }
    let _lock = lock_while_idle(store)?;
    need_live(store.root())?;
    let r = cmd::run(
        &cmd::argv(&["systemctl", "restart", &format!("{name}.service")]),
        Duration::from_secs(90),
    );
    audit_cmd(store, caller, &r);
    to_value(r)
}

pub const DDNS_FORCE_UNIT: &str = "panoptikon-gw-ddns-force.service";

fn lock_while_idle(store: &Store) -> SResult<std::fs::File> {
    let lock = store.writer_lock()?;
    if store.sync_under_writer_lock()?.is_some()
        || crate::apply::read_state(store.root())?.pending.is_some()
    {
        return Err(StoreError::new(
            409,
            "transaction_pending",
            "a generation waits for confirm or rollback",
        ));
    }
    Ok(lock)
}

pub(crate) fn ddns_update(store: &Store, caller: &Caller) -> SResult<Value> {
    ddns_update_inner(store, caller).map_err(|e| refused(store, caller, e))
}

fn ddns_update_inner(store: &Store, caller: &Caller) -> SResult<Value> {
    let _lock = lock_while_idle(store)?;
    if !store
        .root()
        .join("etc/systemd/system")
        .join(DDNS_FORCE_UNIT)
        .exists()
    {
        return Err(StoreError::not_found("no DDNS record is configured"));
    }
    need_live(store.root())?;
    let r = cmd::run(
        &cmd::argv(&["systemctl", "start", DDNS_FORCE_UNIT]),
        Duration::from_secs(90),
    );
    audit_cmd(store, caller, &r);
    to_value(r)
}

/// Held (shared) by every helper process for its whole life, so the console
/// can tell whether a request is still being handled (`panoptikon-gw
/// pending` tries it exclusively).
pub const IN_FLIGHT_LOCK: &str = "var/lib/panoptikon-gw/helper-inflight.lock";

/// Take the shared in-flight lock. `None` (logged) if the lock file cannot
/// be used; the request still runs.
pub fn hold_in_flight(root: &Path) -> Option<std::fs::File> {
    let path = root.join(IN_FLIGHT_LOCK);
    let r = (|| -> std::io::Result<std::fs::File> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)?;
        f.lock_shared()?;
        Ok(f)
    })();
    match r {
        Ok(f) => Some(f),
        Err(e) => {
            eprintln!(
                "panoptikon-gw _priv: in-flight lock {}: {e}",
                path.display()
            );
            None
        }
    }
}

/// `_priv`: one request on stdin (the accepted socket), one response on stdout.
pub fn serve_stdio(root: PathBuf) -> anyhow::Result<()> {
    let _in_flight = hold_in_flight(&root);
    let mut raw = Vec::new();
    std::io::stdin()
        .take(MAX_REQUEST + 1)
        .read_to_end(&mut raw)?;
    let resp = if raw.len() as u64 > MAX_REQUEST {
        Response::from(Err(StoreError::bad_request("request too large")))
    } else {
        match serde_json::from_slice::<Request>(&raw) {
            Ok(req) => handle(&root, req),
            Err(e) => Response::from(Err(StoreError::bad_request(format!(
                "not a helper request: {e}"
            )))),
        }
    };
    // The client may be gone (API restarted mid-request): the work is done
    // and audited, so a broken pipe is not a failure of this instance.
    let mut out = std::io::stdout().lock();
    if let Err(e) = serde_json::to_writer(&mut out, &resp)
        .map_err(std::io::Error::from)
        .and_then(|_| out.flush())
    {
        eprintln!("panoptikon-gw _priv: could not send the answer: {e}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conntrack_proc_and_tool_formats() {
        let text = "ipv4     2 tcp      6 431999 ESTABLISHED src=10.99.0.20 dst=198.51.100.7 sport=50000 dport=443 src=198.51.100.7 dst=203.0.113.9 sport=443 dport=50000 [ASSURED] mark=0 use=1\n\
ipv4     2 udp      17 29 src=10.99.0.20 dst=10.99.0.1 sport=5353 dport=53 src=10.99.0.1 dst=10.99.0.20 sport=53 dport=5353 mark=0 use=1\n\
tcp      6 117 TIME_WAIT src=10.99.0.21 dst=198.51.100.7 sport=40000 dport=80 src=198.51.100.7 dst=203.0.113.9 sport=80 dport=40000 [ASSURED] mark=0 use=1\n";
        let s = summarize_conntrack(text, 1);
        assert_eq!(s.by_protocol.get("tcp"), Some(&2));
        assert_eq!(s.by_protocol.get("udp"), Some(&1));
        assert_eq!(s.by_state.get("ESTABLISHED"), Some(&1));
        assert_eq!(s.by_state.get("TIME_WAIT"), Some(&1));
        assert_eq!(
            s.top_sources,
            vec![Talker {
                ip: "10.99.0.20".into(),
                connections: 2
            }]
        );
        assert_eq!(s.top_destinations[0].ip, "198.51.100.7");
    }

    #[test]
    fn unknown_service_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let r = restart(&Store::new(tmp.path()), "nftables", &Caller::default());
        assert_eq!(r.unwrap_err().status, 400);
    }

    #[test]
    fn requests_are_closed_json() {
        let bad: Result<Request, _> = serde_json::from_str(r#"{"op":"run_shell","cmd":"id"}"#);
        assert!(bad.is_err());
    }
}
