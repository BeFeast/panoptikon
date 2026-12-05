//! LAN cutover NPM → Caddy: a read-only plan and a dry-run simulation.
//!
//! The plan is computed from the data Panoptikon already has: the Caddy
//! hosts and their last checks (lane verdicts), the NPM host list (read-only)
//! and the local DNS records. Hosts that pass move to Caddy; names with a
//! FAIL, without a check, or without a Caddy route stay on NPM.
//!
//! The DNS switch itself is a manual, owner-approved step. Nothing here
//! writes DNS, NPM or Caddy: `simulate` opens a change of module `cutover`
//! in the shared change workflow so the operator can walk the banner
//! (countdown, Diff, Confirm / Roll back); its rollback has nothing to
//! restore.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;

use super::caddy::{load_hosts, CaddyProxyHost};
use super::caddy_admin::CaddySettings;
use super::caddy_ops::{resolve_ips, Health, HostCheck};
use super::changes::{self, Change, ChangeStep, FieldChange, NewChange, STATUS_PENDING};
use super::{AppError, AppState};

pub const MODULE: &str = "cutover";
/// The simulated rollback timer (the Gateway change timer of the real run).
pub const SIMULATE_CONFIRM_SECS: i64 = 300;
const NPM_TIMEOUT: Duration = Duration::from_secs(8);
const DIFF_AFTER: &str = "+++ resolvers (after the run)\n";

/// Lane verdict of one host (same rules as the Hosts list).
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail,
    /// The upstream refuses connections: NPM cannot serve it either.
    Broken,
    Disabled,
    Unchecked,
}

pub fn verdict(h: &CaddyProxyHost, check: Option<&HostCheck>, health: Option<&Health>) -> Verdict {
    if !h.enabled {
        return Verdict::Disabled;
    }
    let upstream = check.map(|c| &c.upstream).or(health);
    if h.kind != "redirect" && upstream.is_some_and(|u| !u.reachable) {
        return Verdict::Broken;
    }
    match check {
        Some(c) if c.caddy_ready || c.lane.as_ref().is_some_and(|l| l.ok) => Verdict::Pass,
        Some(_) => Verdict::Fail,
        None => Verdict::Unchecked,
    }
}

/// A name NPM serves (proxy or redirection host).
#[derive(Debug, Clone)]
pub struct NpmName {
    pub name: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CutoverHost {
    pub id: String,
    pub domain: String,
    /// Domain and aliases (the names whose DNS answer changes).
    pub names: Vec<String>,
    pub verdict: Verdict,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct StayName {
    pub name: String,
    pub host_id: Option<String>,
    /// `lane_fail` | `unchecked` | `no_caddy_route` | `dns_record`
    pub reason: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Default, PartialEq, Eq)]
pub struct CutoverCounts {
    pub ready: usize,
    pub fail: usize,
    pub broken: usize,
    pub unchecked: usize,
    pub disabled: usize,
    /// Names served by NPM without a Caddy route.
    pub npm_only: usize,
    /// Disabled NPM hosts (not counted anywhere else).
    pub npm_disabled: usize,
    /// Names whose DNS answer the run would change.
    pub moving_names: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PlanStep {
    pub key: String,
    pub label: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Readiness {
    pub key: String,
    /// `ok` | `warn` | `blocked` | `manual`
    pub state: String,
    pub label: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CutoverPlan {
    pub caddy_ip: Option<String>,
    pub npm_ip: Option<String>,
    pub counts: CutoverCounts,
    pub hosts: Vec<CutoverHost>,
    pub stays_on_npm: Vec<StayName>,
    pub readiness: Vec<Readiness>,
    pub steps: Vec<PlanStep>,
    pub rollback: Vec<PlanStep>,
    pub ttl_note: String,
    /// Unified-diff view of the records the run would change.
    pub dns_diff: String,
    /// Why the NPM host list is missing, if it is.
    pub npm_error: Option<String>,
    /// The switch is never run from Panoptikon.
    pub manual_only: bool,
}

pub struct PlanInput<'a> {
    pub hosts: &'a [CaddyProxyHost],
    pub checks: &'a HashMap<String, HostCheck>,
    pub health: &'a HashMap<String, Health>,
    pub npm_names: &'a [NpmName],
    /// Local DNS records `(hostname, ip)` that are enabled.
    pub dns_records: &'a [(String, String)],
    pub caddy_ip: Option<String>,
    pub npm_ip: Option<String>,
    pub npm_error: Option<String>,
}

fn step(key: &str, label: &str, detail: String) -> PlanStep {
    PlanStep {
        key: key.into(),
        label: label.into(),
        detail,
    }
}

fn ready(key: &str, state: &str, label: String, detail: &str) -> Readiness {
    Readiness {
        key: key.into(),
        state: state.into(),
        label,
        detail: detail.into(),
    }
}

/// Build the plan from loaded data (pure; no network).
pub fn build_plan(i: PlanInput<'_>) -> CutoverPlan {
    let mut counts = CutoverCounts::default();
    let mut hosts = Vec::new();
    let mut stays: Vec<StayName> = Vec::new();
    let mut covered: HashSet<String> = HashSet::new();
    let mut moving: Vec<String> = Vec::new();

    for h in i.hosts {
        let names: Vec<String> = std::iter::once(h.domain.to_ascii_lowercase())
            .chain(h.aliases.iter().map(|a| a.to_ascii_lowercase()))
            .collect();
        covered.extend(names.iter().cloned());
        let check = i.checks.get(&h.id);
        let v = verdict(h, check, i.health.get(&h.id));
        let detail = match v {
            Verdict::Broken => check
                .map(|c| &c.upstream)
                .or(i.health.get(&h.id))
                .and_then(|u| u.error.clone()),
            Verdict::Fail => check.and_then(|c| {
                c.via_caddy
                    .as_ref()
                    .and_then(|p| p.error.clone().or(p.status.map(|s| format!("HTTP {s}"))))
                    .or_else(|| c.lane.as_ref().and_then(|p| p.error.clone()))
            }),
            _ => None,
        };
        match v {
            Verdict::Pass => {
                counts.ready += 1;
                moving.extend(names.iter().cloned());
            }
            Verdict::Fail => {
                counts.fail += 1;
                for n in &names {
                    stays.push(StayName {
                        name: n.clone(),
                        host_id: Some(h.id.clone()),
                        reason: "lane_fail".into(),
                        detail: detail
                            .clone()
                            .map(|d| format!("FAIL through Caddy: {d}"))
                            .unwrap_or_else(|| "FAIL through Caddy".into()),
                    });
                }
            }
            Verdict::Unchecked => {
                counts.unchecked += 1;
                for n in &names {
                    stays.push(StayName {
                        name: n.clone(),
                        host_id: Some(h.id.clone()),
                        reason: "unchecked".into(),
                        detail: "not checked through Caddy yet".into(),
                    });
                }
            }
            Verdict::Broken => counts.broken += 1,
            Verdict::Disabled => counts.disabled += 1,
        }
        hosts.push(CutoverHost {
            id: h.id.clone(),
            domain: h.domain.clone(),
            names,
            verdict: v,
            detail,
        });
    }

    let mut seen: HashSet<String> = stays.iter().map(|s| s.name.clone()).collect();
    for n in i.npm_names {
        let name = n.name.to_ascii_lowercase();
        if covered.contains(&name) {
            continue;
        }
        if !n.enabled {
            counts.npm_disabled += 1;
            continue;
        }
        if seen.insert(name.clone()) {
            counts.npm_only += 1;
            stays.push(StayName {
                name,
                host_id: None,
                reason: "no_caddy_route".into(),
                detail: "served by NPM, no Caddy host".into(),
            });
        }
    }
    if let Some(npm_ip) = &i.npm_ip {
        for (name, ip) in i.dns_records {
            let name = name.to_ascii_lowercase();
            if ip == npm_ip && !covered.contains(&name) && seen.insert(name.clone()) {
                counts.npm_only += 1;
                stays.push(StayName {
                    name,
                    host_id: None,
                    reason: "dns_record".into(),
                    detail: "local DNS record to NPM without a Caddy route".into(),
                });
            }
        }
    }
    stays.sort_by(|a, b| a.reason.cmp(&b.reason).then(a.name.cmp(&b.name)));
    moving.sort();
    moving.dedup();
    counts.moving_names = moving.len();

    let caddy = i.caddy_ip.clone().unwrap_or_else(|| "<Caddy IP>".into());
    let npm = i.npm_ip.clone().unwrap_or_else(|| "<NPM IP>".into());
    let mut diff = format!("--- resolvers (today)\n{DIFF_AFTER}");
    for n in &moving {
        diff.push_str(&format!("-{n}  A  {npm}\n"));
    }
    for n in &moving {
        diff.push_str(&format!("+{n}  A  {caddy}\n"));
    }
    for s in &stays {
        diff.push_str(&format!(" {}  A  {npm}  (stays on NPM)\n", s.name));
    }

    let mut readiness = Vec::new();
    readiness.push(if i.caddy_ip.is_some() {
        ready(
            "caddy_ip",
            "ok",
            format!("Caddy address {caddy}"),
            "the records point here after the run",
        )
    } else {
        ready(
            "caddy_ip",
            "blocked",
            "Caddy address not set".into(),
            "set the Caddy LAN IP in Caddy settings",
        )
    });
    readiness.push(if i.npm_ip.is_some() {
        ready(
            "npm_ip",
            "ok",
            format!("NPM address {npm}"),
            "the rollback target",
        )
    } else {
        ready(
            "npm_ip",
            "warn",
            "NPM address unknown".into(),
            "set the NPM URL in settings to compare and roll back",
        )
    });
    readiness.push(if counts.ready > 0 {
        ready(
            "ready",
            "ok",
            format!("{} hosts pass through Caddy", counts.ready),
            &format!("{} names change their answer", counts.moving_names),
        )
    } else {
        ready(
            "ready",
            "blocked",
            "No host passes through Caddy yet".into(),
            "check hosts on the Hosts page",
        )
    });
    if counts.unchecked > 0 {
        readiness.push(ready(
            "unchecked",
            "warn",
            format!("{} hosts not checked", counts.unchecked),
            "they stay on NPM until a check passes",
        ));
    }
    if counts.fail > 0 {
        readiness.push(ready(
            "fail",
            "warn",
            format!("{} FAIL stay on NPM", counts.fail),
            "fix them and re-check, or keep them on NPM",
        ));
    }
    if counts.broken > 0 {
        readiness.push(ready(
            "broken",
            "warn",
            format!("{} hosts dead on NPM too", counts.broken),
            "owner decision: delete, disable or keep",
        ));
    }
    if counts.npm_only > 0 {
        readiness.push(ready(
            "npm_only",
            "warn",
            format!("{} names without a Caddy route", counts.npm_only),
            "they keep pointing at NPM",
        ));
    }
    if let Some(e) = &i.npm_error {
        readiness.push(ready(
            "npm_list",
            "warn",
            "NPM host list unavailable".into(),
            e,
        ));
    }
    readiness.push(ready(
        "owner",
        "manual",
        "Owner approval".into(),
        "the LAN DNS switch is a manual, owner-approved step; Panoptikon only shows the plan",
    ));

    let steps = vec![
        step(
            "snapshot",
            "Snapshot",
            "save the current resolver records and the Gateway state".into(),
        ),
        step(
            "render",
            "Render desired records",
            format!(
                "{} names → Caddy ({caddy}); {} names stay on NPM ({npm})",
                counts.moving_names,
                stays.len()
            ),
        ),
        step(
            "manifest",
            "Check the live manifest",
            "every moving name answers through Caddy (pinned to its address) and on the lane"
                .into(),
        ),
        step(
            "apply",
            "Apply with the rollback timer",
            "records change on the resolvers; the timer is armed".into(),
        ),
        step("canary", "Canary", "one name first, then the rest".into()),
        step(
            "health",
            "Health via Caddy",
            "every moved name is checked again through Caddy".into(),
        ),
        step(
            "confirm",
            "Confirm",
            "confirm before the timer ends, or the records go back".into(),
        ),
    ];
    let rollback = vec![
        step(
            "restore",
            "Restore the records",
            format!("the same names point back to NPM ({npm})"),
        ),
        step(
            "recheck",
            "Run the same checks",
            "health of every name through NPM".into(),
        ),
        step(
            "keep",
            "Keep both proxies up",
            "NPM and Caddy both serve until the longest TTL has passed after the last change"
                .into(),
        ),
    ];
    let ttl_note =
        "Resolvers and clients cache answers for the record TTL. Lower the TTL ahead of \
        the run, keep NPM and Caddy both serving until the longest TTL has passed after the last \
        change, and expect clients on the old address until then. A rollback takes the same time \
        to reach every client."
            .to_string();

    CutoverPlan {
        caddy_ip: i.caddy_ip,
        npm_ip: i.npm_ip,
        counts,
        hosts,
        stays_on_npm: stays,
        readiness,
        steps,
        rollback,
        ttl_note,
        dns_diff: diff,
        npm_error: i.npm_error,
        manual_only: true,
    }
}

/// NPM proxy + redirection host names (read-only API calls).
async fn npm_names(state: &AppState) -> Result<Vec<NpmName>, String> {
    let client = super::npm::get_npm_client(state)
        .await
        .ok_or_else(|| "NPM is not configured".to_string())?;
    let fetch = async {
        let proxies = client.list_proxy_hosts().await.map_err(|e| e.to_string())?;
        let redirects = client
            .list_redirection_hosts()
            .await
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for p in proxies {
            out.extend(p.domain_names.into_iter().map(|name| NpmName {
                name,
                enabled: p.enabled,
            }));
        }
        for r in redirects {
            out.extend(r.domain_names.into_iter().map(|name| NpmName {
                name,
                enabled: r.enabled,
            }));
        }
        Ok::<_, String>(out)
    };
    tokio::time::timeout(NPM_TIMEOUT, fetch)
        .await
        .map_err(|_| format!("NPM did not answer in {} s", NPM_TIMEOUT.as_secs()))?
}

async fn npm_ip(state: &AppState) -> Option<String> {
    let url = super::caddy_admin::get_setting(state, "npm_url").await?;
    let host = reqwest::Url::parse(&url).ok()?.host_str()?.to_string();
    resolve_ips(host.trim_matches(|c| c == '[' || c == ']'))
        .await
        .into_iter()
        .next()
        .map(|ip| ip.to_string())
}

pub async fn load_plan(state: &AppState) -> Result<CutoverPlan, AppError> {
    let hosts = load_hosts(state, false)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let s = CaddySettings::load(state).await;
    let checks = state.caddy_ops.checks.read().await.clone();
    let health = state.caddy_ops.health.read().await.clone();
    let (npm_names, npm_error) = match npm_names(state).await {
        Ok(v) => (v, None),
        Err(e) => (vec![], Some(e)),
    };
    let dns_records: Vec<(String, String)> =
        sqlx::query("SELECT hostname, ip_address FROM unbound_dns_records WHERE enabled = 1")
            .fetch_all(&state.db)
            .await
            .map(|rows| {
                rows.iter()
                    .map(|r| (r.get("hostname"), r.get("ip_address")))
                    .collect()
            })
            .unwrap_or_default();
    let caddy_ip = Some(s.lan_ip.trim().to_string()).filter(|v| !v.is_empty());
    Ok(build_plan(PlanInput {
        hosts: &hosts,
        checks: &checks,
        health: &health,
        npm_names: &npm_names,
        dns_records: &dns_records,
        caddy_ip,
        npm_ip: npm_ip(state).await,
        npm_error,
    }))
}

/// GET /api/v1/ingress/cutover — the read-only plan.
pub async fn plan(State(state): State<AppState>) -> Result<Json<CutoverPlan>, AppError> {
    load_plan(&state).await.map(Json)
}

#[derive(Debug, Deserialize, Default)]
pub struct SimulateRequest {
    /// Tests only; the UI never sends it.
    #[serde(default)]
    pub confirm_timeout_secs: Option<i64>,
}

/// The change row of a simulation: computed checks are real, the resolver
/// steps are marked as not run.
pub fn simulation_change(p: &CutoverPlan, timeout: i64) -> NewChange {
    let manifest_ok = p.counts.ready > 0 && p.counts.fail == 0 && p.counts.unchecked == 0;
    let caddy = p.caddy_ip.clone().unwrap_or_else(|| "Caddy".into());
    let npm = p.npm_ip.clone().unwrap_or_else(|| "NPM".into());
    let steps = vec![
        ChangeStep::new(
            "snapshot",
            "Snapshot DNS and Gateway state",
            "ok",
            Some("simulation: read only".into()),
        ),
        ChangeStep::new(
            "render",
            "Render desired records",
            "ok",
            Some(format!(
                "{} names → {caddy}, {} stay on NPM",
                p.counts.moving_names,
                p.stays_on_npm.len()
            )),
        ),
        ChangeStep::new(
            "manifest",
            "Check live manifest",
            if manifest_ok { "ok" } else { "warn" },
            Some(format!(
                "{} ready, {} FAIL, {} not checked (last checks)",
                p.counts.ready, p.counts.fail, p.counts.unchecked
            )),
        ),
        ChangeStep::new(
            "apply",
            "Resolver apply (dry run)",
            "skipped",
            Some("simulation: no DNS record was written".into()),
        ),
        ChangeStep::new(
            "canary",
            "Canary (dry run)",
            "skipped",
            Some("simulation: nothing was switched".into()),
        ),
        ChangeStep::new(
            "health",
            "Health via Caddy (dry run)",
            "skipped",
            Some("simulation".into()),
        ),
        ChangeStep::new("confirm", "Awaiting confirm", "active", None),
    ];
    let names: BTreeMap<&str, ()> = p
        .hosts
        .iter()
        .filter(|h| h.verdict == Verdict::Pass)
        .flat_map(|h| h.names.iter().map(|n| (n.as_str(), ())))
        .collect();
    let fields = names
        .keys()
        .map(|n| FieldChange {
            host: (*n).to_string(),
            field: "A".into(),
            before: json!(npm),
            after: json!(caddy),
        })
        .collect();
    NewChange {
        module: MODULE.into(),
        target: "LAN DNS (simulation)".into(),
        op: "simulate".into(),
        title: "LAN cutover to Caddy (simulation)".into(),
        summary: format!(
            "Dry run: DNS is not touched. {} names would move to Caddy, {} stay on NPM.",
            p.counts.moving_names,
            p.stays_on_npm.len()
        ),
        status: STATUS_PENDING.into(),
        resolved_by: None,
        result: String::new(),
        host_ids: p
            .hosts
            .iter()
            .filter(|h| h.verdict == Verdict::Pass)
            .map(|h| h.id.clone())
            .collect(),
        steps,
        fields,
        diff: p.dns_diff.replacen(
            DIFF_AFTER,
            &format!("{DIFF_AFTER} # Simulation only: the resolvers are not changed.\n"),
            1,
        ),
        before: json!({ "simulation": true }),
        confirm_timeout_secs: timeout,
    }
}

/// POST /api/v1/ingress/cutover/simulate — open a dry-run change in the
/// shared workflow. Never touches DNS, NPM or Caddy.
pub async fn simulate(
    State(state): State<AppState>,
    body: Option<Json<SimulateRequest>>,
) -> Result<Json<Change>, AppError> {
    let req = body.map(|b| b.0).unwrap_or_default();
    let timeout = req
        .confirm_timeout_secs
        .unwrap_or(SIMULATE_CONFIRM_SECS)
        .clamp(
            super::ingress::MIN_CONFIRM_SECS,
            super::ingress::MAX_CONFIRM_SECS,
        );
    let p = load_plan(&state).await?;
    let _guard = state.change_lock.lock().await;
    changes::insert(&state, simulation_change(&p, timeout))
        .await
        .map(Json)
}

/// Rollback of a simulation: nothing was written.
pub fn restore(_before: &Value) -> Result<String, String> {
    Ok("simulation: no DNS record was changed, nothing to restore".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::caddy_ops::HttpProbe;

    fn host(id: &str, domain: &str, aliases: &[&str], enabled: bool) -> CaddyProxyHost {
        let mut h: CaddyProxyHost = serde_json::from_value(json!({
            "id": id, "domain": domain, "forward_host": "10.0.0.5", "forward_port": 80,
            "forward_scheme": "http", "enabled": enabled, "tls_enabled": true, "kind": "proxy",
            "aliases": aliases, "path_routes": [], "force_https": true, "hsts": false,
            "hsts_subdomains": false, "upstream_tls_insecure": false,
            "request_headers": {}, "request_headers_delete": [], "extra_headers": {},
            "response_headers_delete": [], "flush_immediately": false, "block_exploits": false,
            "redirect_code": 301, "redirect_preserve_path": true, "custom_routes": [],
            "tags": [], "source": "manual", "needs_review": false, "review_reasons": [],
            "created_at": "", "updated_at": ""
        }))
        .unwrap_or_else(|e| panic!("host fixture: {e}"));
        h.aliases = aliases.iter().map(|a| a.to_string()).collect();
        h
    }

    fn check(ready: bool, reachable: bool) -> HostCheck {
        HostCheck {
            upstream: Health {
                reachable,
                error: (!reachable).then(|| "connection refused".into()),
                ..Default::default()
            },
            via_caddy: Some(HttpProbe {
                ok: ready,
                status: Some(if ready { 200 } else { 502 }),
                ..Default::default()
            }),
            caddy_ready: ready,
            ..Default::default()
        }
    }

    fn plan_for(npm: &[(&str, bool)], dns: &[(&str, &str)]) -> CutoverPlan {
        let hosts = vec![
            host("1", "git.example.com", &["code.example.com"], true),
            host("2", "mov.example.com", &[], true),
            host("3", "dead.example.com", &[], true),
            host("4", "new.example.com", &[], true),
            host("5", "off.example.com", &[], false),
        ];
        let mut checks = HashMap::new();
        checks.insert("1".to_string(), check(true, true));
        checks.insert("2".to_string(), check(false, true));
        checks.insert("3".to_string(), check(false, false));
        let npm: Vec<NpmName> = npm
            .iter()
            .map(|(n, e)| NpmName {
                name: n.to_string(),
                enabled: *e,
            })
            .collect();
        let dns: Vec<(String, String)> = dns
            .iter()
            .map(|(n, i)| (n.to_string(), i.to_string()))
            .collect();
        build_plan(PlanInput {
            hosts: &hosts,
            checks: &checks,
            health: &HashMap::new(),
            npm_names: &npm,
            dns_records: &dns,
            caddy_ip: Some("192.0.2.32".into()),
            npm_ip: Some("192.0.2.20".into()),
            npm_error: None,
        })
    }

    #[test]
    fn verdicts_split_moving_and_staying_names() {
        let p = plan_for(
            &[
                ("git.example.com", true),
                ("tv.example.com", true),
                ("old.example.com", false),
            ],
            &[
                ("docker.ok", "192.0.2.20"),
                ("other.ok", "192.0.2.99"),
                ("git.example.com", "192.0.2.20"),
            ],
        );
        assert_eq!(
            p.counts,
            CutoverCounts {
                ready: 1,
                fail: 1,
                broken: 1,
                unchecked: 1,
                disabled: 1,
                npm_only: 2,
                npm_disabled: 1,
                moving_names: 2,
            }
        );
        let stay: Vec<(&str, &str)> = p
            .stays_on_npm
            .iter()
            .map(|s| (s.name.as_str(), s.reason.as_str()))
            .collect();
        assert_eq!(
            stay,
            vec![
                ("docker.ok", "dns_record"),
                ("mov.example.com", "lane_fail"),
                ("tv.example.com", "no_caddy_route"),
                ("new.example.com", "unchecked"),
            ]
        );
        assert!(p.dns_diff.contains("-code.example.com  A  192.0.2.20"));
        assert!(p.dns_diff.contains("+git.example.com  A  192.0.2.32"));
        assert!(!p.dns_diff.contains("+mov.example.com"));
        assert!(!p.dns_diff.contains("dead.example.com"));
        assert!(p.manual_only);
        let broken = p.hosts.iter().find(|h| h.id == "3").unwrap();
        assert_eq!(broken.verdict, Verdict::Broken);
        assert_eq!(broken.detail.as_deref(), Some("connection refused"));
        assert!(p
            .readiness
            .iter()
            .any(|r| r.key == "owner" && r.state == "manual"));
        assert!(p
            .readiness
            .iter()
            .any(|r| r.key == "fail" && r.state == "warn"));
    }

    #[test]
    fn simulation_change_marks_resolver_steps_not_run() {
        let p = plan_for(&[], &[]);
        let c = simulation_change(&p, 300);
        assert_eq!(c.module, MODULE);
        assert_eq!(c.status, STATUS_PENDING);
        assert_eq!(c.confirm_timeout_secs, 300);
        for key in ["apply", "canary", "health"] {
            let s = c.steps.iter().find(|s| s.key == key).unwrap();
            assert_eq!(s.state, "skipped", "{key}");
        }
        assert_eq!(
            c.steps.iter().find(|s| s.key == "manifest").unwrap().state,
            "warn"
        );
        assert_eq!(c.fields.len(), 2);
        assert!(c
            .diff
            .lines()
            .nth(2)
            .unwrap()
            .starts_with(" # Simulation only"));
    }

    #[tokio::test]
    async fn simulate_opens_a_pending_change_and_rolls_back_without_effects() {
        let pool = crate::db::init(":memory:").await.unwrap();
        let state = AppState::new(pool, crate::config::AppConfig::default());
        let c = simulate(
            State(state.clone()),
            Some(Json(SimulateRequest {
                confirm_timeout_secs: Some(60),
            })),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(c.module, MODULE);
        assert_eq!(c.status, STATUS_PENDING);
        assert_eq!(c.confirm_timeout_secs, 60);
        // One pending change at a time across modules.
        assert!(matches!(
            simulate(State(state.clone()), None).await,
            Err(AppError::Conflict(_))
        ));
        let rolled = changes::rollback_change(&state, &c.id, changes::BY_OPERATOR)
            .await
            .unwrap();
        assert_eq!(rolled.status, changes::STATUS_ROLLED_BACK);
        let step = rolled.steps.iter().find(|s| s.key == "rollback").unwrap();
        assert_eq!(step.state, "ok");
        assert!(step
            .detail
            .as_deref()
            .unwrap()
            .contains("nothing to restore"));

        let again = simulate(State(state.clone()), None).await.unwrap().0;
        assert_eq!(again.confirm_timeout_secs, SIMULATE_CONFIRM_SECS);
        let confirmed = changes::confirm_change(&state, &again.id).await.unwrap();
        assert_eq!(confirmed.status, changes::STATUS_CONFIRMED);
    }
}
