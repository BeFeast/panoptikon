//! "Check an address" for Ingress access lists: which lists let a client IP
//! through, which refuse it, and which hosts that affects. The verdict
//! mirrors the generated Caddy routes (`crate::caddy::routes::access_control`):
//! denied ranges first (403), then the allowed ranges, then basic auth.

use std::net::IpAddr;

use axum::{
    extract::{Query, State},
    Json,
};
use serde::{Deserialize, Serialize};

use super::caddy::{load_access_lists, load_hosts};
use super::{AppError, AppState};
use crate::caddy::AccessListRow;

/// What Caddy does with a request from the address.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AclVerdict {
    /// Passes without a password.
    Allow,
    /// Gets 403.
    Deny,
    /// Gets the basic-auth prompt.
    Auth,
}

/// The verdict and the rule that decided it.
pub fn evaluate(acl: &AccessListRow, ip: IpAddr) -> (AclVerdict, String) {
    let hit = |ranges: &[String]| {
        ranges
            .iter()
            .filter_map(|c| c.parse::<ipnetwork::IpNetwork>().ok())
            .find(|n| n.contains(ip))
            .map(|n| n.to_string())
    };
    if let Some(r) = hit(&acl.deny_cidrs) {
        return (AclVerdict::Deny, format!("matches denied range {r}: 403"));
    }
    let users = !acl.users.is_empty();
    if acl.allow_cidrs.is_empty() {
        return if users {
            (AclVerdict::Auth, "no IP rules: password required".into())
        } else {
            (AclVerdict::Allow, "no IP rules".into())
        };
    }
    match (hit(&acl.allow_cidrs), users) {
        (Some(r), false) => (AclVerdict::Allow, format!("matches allowed range {r}")),
        (Some(r), true) if acl.satisfy_any => (
            AclVerdict::Allow,
            format!("matches allowed range {r} (IP or password)"),
        ),
        (Some(r), true) => (
            AclVerdict::Auth,
            format!("matches allowed range {r}, then a password is required"),
        ),
        (None, true) if acl.satisfy_any => (
            AclVerdict::Auth,
            "no allowed range matches: password required".into(),
        ),
        (None, _) => (AclVerdict::Deny, "no allowed range matches: 403".into()),
    }
}

#[derive(Debug, Deserialize)]
pub struct CheckQuery {
    pub ip: String,
}

#[derive(Debug, Serialize)]
pub struct AclHostRef {
    pub id: String,
    pub domain: String,
    pub enabled: bool,
}

#[derive(Debug, Serialize)]
pub struct AclCheckList {
    pub id: String,
    pub name: String,
    pub verdict: AclVerdict,
    pub reason: String,
    pub hosts: Vec<AclHostRef>,
}

#[derive(Debug, Serialize)]
pub struct AclCheck {
    pub ip: String,
    pub lists: Vec<AclCheckList>,
    /// Hosts without an access list (open to every client that reaches Caddy).
    pub open_hosts: usize,
}

/// GET /api/v1/caddy/access-lists/check?ip= — the verdict of every access
/// list for one client address and the hosts behind each list.
pub async fn check(
    State(state): State<AppState>,
    Query(q): Query<CheckQuery>,
) -> Result<Json<AclCheck>, AppError> {
    let ip: IpAddr =
        q.ip.trim()
            .parse()
            .map_err(|_| AppError::Validation(format!("{} is not an IP address", q.ip.trim())))?;
    let acls = load_access_lists(&state)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let hosts = load_hosts(&state, false)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let mut lists: Vec<AclCheckList> = acls
        .values()
        .map(|acl| {
            let (verdict, reason) = evaluate(acl, ip);
            AclCheckList {
                id: acl.id.clone(),
                name: acl.name.clone(),
                verdict,
                reason,
                hosts: hosts
                    .iter()
                    .filter(|h| h.access_list_id.as_deref() == Some(acl.id.as_str()))
                    .map(|h| AclHostRef {
                        id: h.id.clone(),
                        domain: h.domain.clone(),
                        enabled: h.enabled,
                    })
                    .collect(),
            }
        })
        .collect();
    lists.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Json(AclCheck {
        ip: ip.to_string(),
        lists,
        open_hosts: hosts.iter().filter(|h| h.access_list_id.is_none()).count(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acl(allow: &[&str], deny: &[&str], users: bool, any: bool) -> AccessListRow {
        AccessListRow {
            id: "a".into(),
            name: "lan".into(),
            allow_cidrs: allow.iter().map(|s| s.to_string()).collect(),
            deny_cidrs: deny.iter().map(|s| s.to_string()).collect(),
            users: if users {
                vec![("u".into(), "$2b$hash".into())]
            } else {
                vec![]
            },
            satisfy_any: any,
        }
    }

    fn v(a: &AccessListRow, ip: &str) -> AclVerdict {
        evaluate(a, ip.parse().unwrap()).0
    }

    #[test]
    fn deny_wins_over_allow() {
        let a = acl(&["192.0.2.0/24"], &["192.0.2.20/32"], false, false);
        assert_eq!(v(&a, "192.0.2.20"), AclVerdict::Deny);
        assert!(evaluate(&a, "192.0.2.20".parse().unwrap())
            .1
            .contains("192.0.2.20/32"));
        // A bare address is shown as a /32 range.
        let bare = acl(&["192.0.2.0/24"], &["192.0.2.20"], false, false);
        assert!(evaluate(&bare, "192.0.2.20".parse().unwrap())
            .1
            .contains("192.0.2.20/32"));
        assert_eq!(v(&a, "192.0.2.21"), AclVerdict::Allow);
        assert_eq!(v(&a, "198.51.100.1"), AclVerdict::Deny);
    }

    #[test]
    fn users_and_satisfy_modes() {
        let all = acl(&["192.0.2.0/24"], &[], true, false);
        assert_eq!(v(&all, "192.0.2.5"), AclVerdict::Auth);
        assert_eq!(v(&all, "198.51.100.1"), AclVerdict::Deny);
        let any = acl(&["192.0.2.0/24"], &[], true, true);
        assert_eq!(v(&any, "192.0.2.5"), AclVerdict::Allow);
        assert_eq!(v(&any, "198.51.100.1"), AclVerdict::Auth);
        let only_users = acl(&[], &[], true, false);
        assert_eq!(v(&only_users, "198.51.100.1"), AclVerdict::Auth);
        let empty = acl(&[], &[], false, false);
        assert_eq!(v(&empty, "198.51.100.1"), AclVerdict::Allow);
    }

    #[test]
    fn ipv6_and_single_addresses() {
        let a = acl(&["2001:db8::/32", "203.0.113.7"], &[], false, false);
        assert_eq!(v(&a, "2001:db8::1"), AclVerdict::Allow);
        assert_eq!(v(&a, "203.0.113.7"), AclVerdict::Allow);
        assert_eq!(v(&a, "203.0.113.8"), AclVerdict::Deny);
    }

    #[tokio::test]
    async fn check_lists_hosts_per_list() {
        let pool = crate::db::init(":memory:").await.unwrap();
        let state = AppState::new(pool, crate::config::AppConfig::default());
        let lists = super::super::caddy::create_access_list(
            State(state.clone()),
            Json(
                serde_json::from_value(serde_json::json!({
                    "name": "lan", "allow_cidrs": ["192.0.2.0/24"], "deny_cidrs": ["192.0.2.20"]
                }))
                .unwrap(),
            ),
        )
        .await
        .unwrap();
        let acl_id = lists.1 .0[0].id.clone();
        let req: super::super::caddy::CaddyProxyHostRequest =
            serde_json::from_value(serde_json::json!({
                "domain": "lan.example.com", "forward_host": "10.0.0.5", "forward_port": 80,
                "forward_scheme": "http", "tls_enabled": false, "access_list_id": acl_id
            }))
            .unwrap();
        super::super::caddy::create_host(&state, &req, false, "test")
            .await
            .unwrap();
        let open: super::super::caddy::CaddyProxyHostRequest =
            serde_json::from_value(serde_json::json!({
                "domain": "open.example.com", "forward_host": "10.0.0.5", "forward_port": 80,
                "forward_scheme": "http", "tls_enabled": false
            }))
            .unwrap();
        super::super::caddy::create_host(&state, &open, false, "test")
            .await
            .unwrap();

        let r = check(
            State(state.clone()),
            Query(CheckQuery {
                ip: "192.0.2.20".into(),
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(r.lists.len(), 1);
        assert_eq!(r.lists[0].verdict, AclVerdict::Deny);
        assert_eq!(r.lists[0].hosts.len(), 1);
        assert_eq!(r.lists[0].hosts[0].domain, "lan.example.com");
        assert_eq!(r.open_hosts, 1);

        let ok = check(
            State(state.clone()),
            Query(CheckQuery {
                ip: " 192.0.2.21 ".into(),
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(ok.lists[0].verdict, AclVerdict::Allow);

        assert!(matches!(
            check(State(state), Query(CheckQuery { ip: "nope".into() })).await,
            Err(AppError::Validation(_))
        ));
    }
}
