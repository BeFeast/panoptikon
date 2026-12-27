//! P-12 on the compiled ruleset: management access in what the kernel would run.
//!
//! `fixtures/ruleset.json` is a ruleset as a compiler should make it, written by hand in
//! the form of `nft -j list ruleset`. Every test changes it.

use routerd_engine::{LocalPolicy, ManagementPath};
use routerd_protocol::common::{IfName, NonEmpty, Port, Prefix};
use routerd_protocol::ErrorCode;
use serde_json::{json, Value};

use crate::support::*;

const FILTER: &str = "/resources/firewall.filter";
const NAT: &str = "/resources/firewall.nat";
/// Management rules at the start of the chains `input` and `output`.
const MANAGEMENT_RULES: usize = 4;

/// The LAN of [`lan_policy`], the same over IPv6, and the way to a remote Core.
fn policy() -> LocalPolicy {
    let path = |interface, port, address: Option<&str>, ports: &[u16], peer| ManagementPath {
        interface: IfName::new(interface).unwrap(),
        hardware: port_address(port),
        address: address.map(|a| Prefix::new(a).unwrap()),
        ports: ports.iter().map(|p| Port::new(*p).unwrap()).collect(),
        peers: NonEmpty::new(vec![Prefix::new(peer).unwrap()]).unwrap(),
    };
    let mut policy = lan_policy();
    policy.management.extend([
        path("eth1", 2, Some("2001:db8::1/64"), &[443], "2001:db8::/64"),
        path("ppp0", 1, None, &[], "203.0.113.10/32"),
    ]);
    policy
}

fn golden() -> Value {
    serde_json::from_str(include_str!("../fixtures/ruleset.json")).unwrap()
}

#[test]
fn management_accepts_numeric_transport_protocols_from_nft_readback() {
    let mut readback = golden();
    for chain in ["input", "output"] {
        let expr = rule(&mut readback, chain, MANAGEMENT_RULES - 1);
        assert_eq!(expr[2]["match"]["left"]["meta"]["key"], "l4proto");
        expr[2]["match"]["right"] = json!(6);
    }
    assert!(findings(&policy(), &readback).is_empty());
    rule(&mut readback, "input", MANAGEMENT_RULES - 1)[2]["match"]["right"] = json!(17);
    assert!(!findings(&policy(), &readback).is_empty());
}

fn objects(ruleset: &mut Value) -> &mut Vec<Value> {
    ruleset["nftables"].as_array_mut().unwrap()
}

/// Positions of the rules of a chain among all objects.
fn rules(ruleset: &Value, chain: &str) -> Vec<usize> {
    let all = ruleset["nftables"].as_array().unwrap().iter();
    all.enumerate()
        .filter(|(_, object)| object["rule"]["chain"] == chain)
        .map(|(i, _)| i)
        .collect()
}

/// Statements of rule `n` of a chain, counted from 0.
fn rule<'a>(ruleset: &'a mut Value, chain: &str, n: usize) -> &'a mut Value {
    let at = rules(ruleset, chain)[n];
    &mut objects(ruleset)[at]["rule"]["expr"]
}

fn chain<'a>(ruleset: &'a mut Value, name: &str) -> &'a mut Value {
    let mut all = objects(ruleset).iter_mut();
    &mut all.find(|o| o["chain"]["name"] == name).unwrap()["chain"]
}

/// Put a rule in front of rule `n` of a chain, or at its end.
fn insert(ruleset: &mut Value, chain: &str, n: usize, expr: Value) {
    let rules = rules(ruleset, chain);
    let end = objects(ruleset).len();
    let at = rules.get(n).copied().unwrap_or(end);
    let rule = json!({"family": "inet", "table": "gateway", "chain": chain, "expr": expr});
    objects(ruleset).insert(at, json!({"rule": rule}));
}

fn remove(ruleset: &mut Value, chain: &str, n: usize) {
    let at = rules(ruleset, chain)[n];
    objects(ruleset).remove(at);
}

fn add_chain(ruleset: &mut Value, name: &str, kind: &str, hook: &str, policy: &str) {
    let chain = json!({"family": "inet", "table": "gateway", "name": name, "type": kind,
        "hook": hook, "prio": 10, "policy": policy});
    objects(ruleset).insert(2, json!({"chain": chain}));
}

fn is(left: Value, right: Value) -> Value {
    json!({"match": {"op": "==", "left": left, "right": right}})
}

fn meta(key: &str, right: &str) -> Value {
    is(json!({"meta": {"key": key}}), json!(right))
}

fn header(protocol: &str, field: &str, right: Value) -> Value {
    is(
        json!({"payload": {"protocol": protocol, "field": field}}),
        right,
    )
}

fn drop() -> Value {
    json!({"drop": null})
}

fn accept() -> Value {
    json!({"accept": null})
}

fn dnat() -> Value {
    json!({"dnat": {"family": "ip", "addr": "192.0.2.20", "port": 8443}})
}

/// Path and message of the findings.
fn findings(policy: &LocalPolicy, ruleset: &Value) -> Vec<(String, String)> {
    let found = policy.check_ruleset(&ruleset.to_string());
    found
        .into_iter()
        .map(|e| {
            assert_eq!(e.code, ErrorCode::LocalPolicyViolation);
            (e.path().unwrap().to_owned(), e.message)
        })
        .collect()
}

type Edit = fn(&mut Value);

fn assert_refused(cases: &[(&str, Edit, &str, &str)]) {
    for (name, edit, path, message) in cases {
        let mut ruleset = golden();
        edit(&mut ruleset);
        let found = findings(&policy(), &ruleset);
        assert!(
            found.iter().any(|(p, m)| p == path && m.contains(message)),
            "{name}: {found:?}"
        );
    }
}

fn assert_accepted(cases: &[(&str, Edit)]) {
    for (name, edit) in cases {
        let mut ruleset = golden();
        edit(&mut ruleset);
        assert_eq!(findings(&policy(), &ruleset), [], "{name}");
    }
}

#[test]
fn p12_correct_rulesets_are_accepted() {
    assert_accepted(&[
        ("unchanged", |_| {}),
        ("one rule per port", |r| {
            let mut ssh = rule(r, "input", 0).clone();
            ssh[3] = header("tcp", "dport", json!(22));
            rule(r, "input", 0)[3] = header("tcp", "dport", json!({"range": [440, 450]}));
            insert(r, "input", 2, ssh);
        }),
        ("no filter on output", |r| {
            let rules = rules(r, "output").len();
            (0..rules).for_each(|_| remove(r, "output", 0));
            objects(r).retain(|o| o["chain"]["name"] != "output");
        }),
        ("nothing decided on output", |r| {
            let rules = rules(r, "output").len();
            (0..rules).for_each(|_| remove(r, "output", 0));
            chain(r, "output")["policy"] = json!("accept");
        }),
        ("counted before it is accepted", |r| {
            insert(
                r,
                "input",
                0,
                json!([{"counter": null}, {"log": {"prefix": "in "}}]),
            )
        }),
        ("a port forward of another port", |r| {
            insert(
                r,
                "port_forwards",
                0,
                json!([header("tcp", "dport", json!(8022)), dnat()]),
            )
        }),
        ("a port forward of another address", |r| {
            insert(
                r,
                "port_forwards",
                0,
                json!([header("ip", "daddr", json!("192.0.2.9")), dnat()]),
            )
        }),
        ("everything but the LAN dropped early", |r| {
            let others = json!({"match": {"op": "!=", "left": {"meta": {"key": "iifname"}},
                "right": {"set": ["eth1", "ppp0"]}}});
            insert(r, "antispoof", 0, json!([others, drop()]));
        }),
        ("UDP dropped early", |r| {
            insert(
                r,
                "antispoof",
                0,
                json!([header("udp", "dport", json!(443)), drop()]),
            )
        }),
    ]);
}

#[test]
fn p12_a_missing_rule_is_refused() {
    assert_refused(&[
        (
            "IPv4",
            |r| remove(r, "input", 0),
            FILTER,
            "comes after the verdict of rule 4",
        ),
        ("IPv6", |r| remove(r, "input", 1), FILTER, "comes after"),
        (
            "neighbour discovery",
            |r| remove(r, "input", 2),
            FILTER,
            "on eth1 comes after",
        ),
        (
            "replies from Core",
            |r| remove(r, "input", 3),
            FILTER,
            "on ppp0 comes after",
        ),
        (
            "replies to the LAN",
            |r| remove(r, "output", 0),
            FILTER,
            "in chain gateway output",
        ),
        (
            "requests to Core",
            |r| remove(r, "output", 3),
            FILTER,
            "on ppp0 comes after",
        ),
        (
            "no rule at all, with an open policy",
            |r| {
                let rules = rules(r, "input").len();
                (0..rules).for_each(|_| remove(r, "input", 0));
                chain(r, "input")["policy"] = json!("accept");
            },
            FILTER,
            "has no rule",
        ),
        (
            "no input chain",
            |r| {
                objects(r)
                    .retain(|o| o["chain"]["name"] != "input" && o["rule"]["chain"] != "input")
            },
            FILTER,
            "no input chain",
        ),
        (
            "an input chain for the other family",
            |r| {
                objects(r)
                    .retain(|o| o["chain"]["name"] != "input" && o["rule"]["chain"] != "input");
                objects(r).extend([
                    json!({"table": {"family": "ip6", "name": "six"}}),
                    json!({"chain": {"family": "ip6", "table": "six", "name": "input",
                        "type": "filter", "hook": "input", "prio": 0, "policy": "accept"}}),
                ]);
            },
            FILTER,
            "no input chain",
        ),
    ]);
}

/// A rule that accepts only a part is as bad as none.
#[test]
fn p12_a_rule_that_does_not_cover_the_path_is_refused() {
    let lan = [("one port", 3, header("tcp", "dport", json!(22)))]
        .into_iter()
        .chain([
            ("another interface", 0, meta("iifname", "eth0")),
            ("a wildcard", 0, meta("iifname", "eth*")),
            (
                "a named set of peers",
                1,
                header("ip", "saddr", json!("@admins")),
            ),
            (
                "half of the peers",
                1,
                header(
                    "ip",
                    "saddr",
                    json!({"prefix": {"addr": "192.0.2.0", "len": 25}}),
                ),
            ),
            (
                "a range of peers",
                1,
                header(
                    "ip",
                    "saddr",
                    json!({"range": ["192.0.2.1", "192.0.2.254"]}),
                ),
            ),
            (
                "another address",
                2,
                header("ip", "daddr", json!("192.0.2.2")),
            ),
            ("UDP", 3, header("udp", "dport", json!(443))),
            (
                "the wrong direction",
                3,
                header("tcp", "sport", json!({"set": [22, 443]})),
            ),
            (
                "only new connections",
                4,
                json!({"match": {"op": "in", "left": {"ct": {"key": "state"}},
                    "right": ["new", "established"]}}),
            ),
            ("a limit", 4, json!({"limit": {"rate": 1, "per": "second"}})),
            (
                "an unknown operator",
                0,
                json!({"match": {"op": "<", "left": {"meta": {"key": "iifname"}},
                    "right": "eth1"}}),
            ),
        ]);
    for (name, statement, replacement) in lan {
        let mut ruleset = golden();
        rule(&mut ruleset, "input", 0)[statement] = replacement;
        assert_ne!(findings(&lan_policy(), &ruleset), [], "{name}");
    }
    // The whole network as a range is the same as its prefix.
    let mut ruleset = golden();
    rule(&mut ruleset, "input", 0)[1] = header(
        "ip",
        "saddr",
        json!({"range": ["192.0.2.0", "192.0.2.255"]}),
    );
    assert_eq!(findings(&lan_policy(), &ruleset), []);
}

#[test]
fn p12_a_shadowed_rule_is_refused() {
    assert_refused(&[
        (
            "invalid packets dropped first",
            |r| {
                let at = rules(r, "input");
                objects(r).swap(at[0], at[MANAGEMENT_RULES]);
            },
            FILTER,
            "comes after the verdict of rule 1",
        ),
        (
            "established connections accepted first",
            |r| {
                let at = rules(r, "input");
                objects(r).swap(at[0], at[MANAGEMENT_RULES + 1]);
            },
            FILTER,
            // Rule 1 is a good rule for the replies from Core, so the next one is named.
            "management on eth1 comes after the verdict of rule 5",
        ),
        (
            "a rule of the document first",
            |r| insert(r, "input", 0, json!([meta("iifname", "eth1.20"), drop()])),
            FILTER,
            "comes after the verdict of rule 1",
        ),
        (
            "a jump first",
            |r| insert(r, "input", 0, json!([{"jump": {"target": "from_guest"}}])),
            FILTER,
            "comes after the verdict of rule 1",
        ),
        (
            "replies dropped first",
            |r| insert(r, "output", 0, json!([meta("oifname", "eth1"), drop()])),
            FILTER,
            "in chain gateway output",
        ),
    ]);
}

#[test]
fn p12_another_chain_on_the_way_is_refused() {
    assert_refused(&[
        (
            "a second input filter that does nothing",
            |r| add_chain(r, "late", "filter", "input", "accept"),
            FILTER,
            "more than one filter chain",
        ),
        (
            "a policy before input",
            |r| add_chain(r, "early", "filter", "prerouting", "drop"),
            FILTER,
            "dropped by the policy",
        ),
        (
            "a policy after output",
            |r| add_chain(r, "late", "filter", "postrouting", "drop"),
            FILTER,
            "dropped by the policy",
        ),
        (
            "a rule before input",
            |r| insert(r, "antispoof", 0, json!([meta("iifname", "eth1"), drop()])),
            FILTER,
            "can be dropped by rule 1 in chain gateway antispoof",
        ),
        (
            "one peer",
            |r| {
                let peer = header("ip", "saddr", json!("192.0.2.7"));
                insert(r, "antispoof", 1, json!([peer, {"reject": null}]))
            },
            FILTER,
            "can be dropped by rule 2",
        ),
        (
            "a wildcard that the interface matches",
            |r| insert(r, "antispoof", 0, json!([meta("iifname", "eth*"), drop()])),
            FILTER,
            "can be dropped by rule 1",
        ),
        (
            "a jump that nobody follows",
            |r| {
                insert(
                    r,
                    "antispoof",
                    0,
                    json!([{"jump": {"target": "from_guest"}}]),
                )
            },
            FILTER,
            "not understood",
        ),
        (
            "another route by mark",
            |r| {
                let mark = json!({"mangle": {"key": {"meta": {"key": "mark"}}, "value": 1}});
                insert(r, "antispoof", 0, json!([mark]))
            },
            FILTER,
            "not understood",
        ),
        (
            "a mark that is set before the match",
            |r| {
                let mark = json!({"mangle": {"key": {"meta": {"key": "mark"}}, "value": 1}});
                insert(r, "antispoof", 0, json!([mark, meta("iifname", "ppp9")]))
            },
            FILTER,
            "not understood",
        ),
        (
            "neighbour discovery",
            |r| {
                let all = header("icmpv6", "type", json!("nd-neighbor-solicit"));
                insert(r, "antispoof", 0, json!([all, drop()]))
            },
            FILTER,
            "can be dropped",
        ),
    ]);
}

/// nft looks for the header first, so a negated match of another family matches nothing.
#[test]
fn p12_a_negated_match_needs_its_header() {
    let mut ruleset = golden();
    let others = json!({"match": {"op": "!=", "right": "2001:db8:1::1",
        "left": {"payload": {"protocol": "ip6", "field": "saddr"}}}});
    insert(&mut ruleset, "antispoof", 0, json!([others, drop()]));
    assert_eq!(findings(&lan_policy(), &ruleset), []);
    assert_eq!(findings(&policy(), &ruleset).len(), 1);
}

#[test]
fn p12_a_redirect_is_refused() {
    assert_refused(&[
        (
            "the port",
            |r| {
                insert(
                    r,
                    "port_forwards",
                    0,
                    json!([header("tcp", "dport", json!(443)), dnat()]),
                )
            },
            NAT,
            "can be redirected by rule 1",
        ),
        (
            "the address",
            |r| {
                let own = header("ip", "daddr", json!("192.0.2.1"));
                insert(
                    r,
                    "port_forwards",
                    0,
                    json!([own, {"redirect": {"port": 80}}]),
                )
            },
            NAT,
            "can be redirected",
        ),
        (
            "every interface but the WAN",
            |r| {
                let others = json!({"match": {"op": "!=", "left": {"meta": {"key": "iifname"}},
                    "right": "ppp0"}});
                insert(r, "port_forwards", 0, json!([others, dnat()]))
            },
            NAT,
            "can be redirected",
        ),
        (
            "a verdict map",
            |r| {
                let map = json!({"vmap": {"key": {"payload": {"protocol": "tcp",
                    "field": "dport"}}, "data": "@forwards"}});
                insert(r, "port_forwards", 0, json!([map]))
            },
            NAT,
            "not understood",
        ),
        (
            "the way to Core",
            |r| {
                add_chain(r, "local", "nat", "output", "accept");
                insert(
                    r,
                    "local",
                    0,
                    json!([header("tcp", "dport", json!(443)), dnat()]),
                );
            },
            NAT,
            "on ppp0 can be redirected",
        ),
        (
            "a NAT policy that drops",
            |r| chain(r, "port_forwards")["policy"] = json!("drop"),
            NAT,
            "dropped by the policy",
        ),
    ]);
}

/// What the validator does not know is refused, also in places without management traffic.
#[test]
fn p12_what_is_not_understood_is_refused() {
    let cannot = "cannot be judged";
    assert_refused(&[
        (
            "a flush in between",
            |r| objects(r).push(json!({"flush": {"ruleset": null}})),
            FILTER,
            cannot,
        ),
        (
            "a table of another family",
            |r| objects(r).push(json!({"table": {"family": "netdev", "name": "x"}})),
            FILTER,
            cannot,
        ),
        (
            "a dormant table",
            |r| objects(r)[1]["table"]["flags"] = json!(["dormant"]),
            FILTER,
            cannot,
        ),
        (
            "an unknown hook",
            |r| chain(r, "forward")["hook"] = json!("ingress"),
            FILTER,
            cannot,
        ),
        (
            "an unknown chain type",
            |r| chain(r, "forward")["type"] = json!("new"),
            FILTER,
            cannot,
        ),
        (
            "a hook without a type",
            |r| {
                chain(r, "input").as_object_mut().unwrap().remove("type");
            },
            FILTER,
            cannot,
        ),
        (
            "a rule with a position",
            |r| {
                let at = rules(r, "input")[5];
                objects(r)[at]["rule"]["index"] = json!(0);
            },
            FILTER,
            cannot,
        ),
        (
            "a rule without a chain",
            |r| insert(r, "typo", 0, json!([accept()])),
            FILTER,
            cannot,
        ),
        (
            "the same chain twice",
            |r| {
                let again = objects(r)[2].clone();
                objects(r).push(again);
            },
            FILTER,
            cannot,
        ),
        (
            "another JSON schema",
            |r| objects(r)[0]["metainfo"]["json_schema_version"] = json!(2),
            FILTER,
            cannot,
        ),
    ]);
    let whole = golden().to_string();
    for cut in (0..whole.len()).step_by(97) {
        assert_eq!(policy().check_ruleset(&whole[..cut]).len(), 1, "{cut}");
    }
}

/// A rule of the property test, with an own idea of what it matches.
#[derive(Debug, Clone, Copy)]
struct Foreign {
    interface: Option<&'static str>,
    /// Network and length, all in 192.0.2.0/24 or outside of it.
    source: Option<(&'static str, u8)>,
    destination: Option<&'static str>,
    ports: Option<(u16, u16)>,
}

impl Foreign {
    fn random(random: &mut Random) -> Self {
        fn pick<T: Copy>(random: &mut Random, from: &[T]) -> Option<T> {
            from.get(random.below(from.len() * 2)).copied()
        }
        Self {
            interface: pick(random, &["eth0", "eth1", "eth1.20", "ppp9"]),
            source: pick(
                random,
                &[
                    ("192.0.2.0", 24),
                    ("192.0.2.128", 25),
                    ("192.0.2.7", 32),
                    ("192.0.0.0", 16),
                    ("198.51.100.0", 24),
                ],
            ),
            destination: pick(random, &["192.0.2.1", "192.0.2.2"]),
            ports: pick(
                random,
                &[(22, 22), (443, 443), (1, 1023), (80, 80), (8000, 9000)],
            ),
        }
    }

    fn expr(&self, effect: Value) -> Value {
        let mut expr = Vec::new();
        expr.extend(self.interface.map(|name| meta("iifname", name)));
        expr.extend(self.source.map(|(addr, len)| {
            header("ip", "saddr", json!({"prefix": {"addr": addr, "len": len}}))
        }));
        expr.extend(self.destination.map(|a| header("ip", "daddr", json!(a))));
        expr.extend(
            self.ports
                .map(|(first, last)| header("tcp", "dport", json!({"range": [first, last]}))),
        );
        expr.push(effect);
        Value::Array(expr)
    }

    /// Whether some LAN peer reaches a management port through this rule.
    fn hits_management(&self) -> bool {
        self.interface.is_none_or(|name| name == "eth1")
            && self.source.is_none_or(|(addr, _)| addr != "198.51.100.0")
            && self.destination.is_none_or(|a| a == "192.0.2.1")
            && self
                .ports
                .is_none_or(|(a, b)| [22, 443].iter().any(|p| (a..=b).contains(p)))
    }
}

/// Rules moved and inserted at random. The expected answer comes from the position and from
/// [`Foreign::hits_management`], not from the validator.
#[test]
fn p12_moved_and_inserted_rules() {
    let mut random = Random::new(1064);
    let golden_input = golden();
    let original: Vec<Value> = rules(&golden_input, "input")
        .into_iter()
        .map(|i| golden_input["nftables"][i]["rule"]["handle"].clone())
        .collect();
    let (mut refused, mut accepted) = (0, 0);
    for round in 0..4000 {
        let mut ruleset = golden();
        let what = random.below(4);
        let bad = match what {
            // Move a rule of the input chain.
            0 => {
                let at = rules(&ruleset, "input");
                let (from, to) = (random.below(at.len()), random.below(at.len()));
                let moved = objects(&mut ruleset).remove(at[from]);
                objects(&mut ruleset).insert(at[to], moved);
                let order: Vec<usize> = at
                    .iter()
                    .map(|i| {
                        let handle = &ruleset["nftables"][*i]["rule"]["handle"];
                        original.iter().position(|h| h == handle).unwrap()
                    })
                    .collect();
                // Rule 3 is for the replies from Core, and so is rule 5, which accepts every
                // established connection. The other management rules have no substitute.
                let place = |rule| order.iter().position(|r| *r == rule).unwrap();
                let needed = [place(0), place(1), place(2), place(3).min(place(5))];
                let last = *needed.iter().max().unwrap();
                order[..last].iter().any(|r| ![0, 1, 2, 3, 5].contains(r))
            }
            // Insert a verdict into the input chain.
            1 => {
                let verdict = [accept(), drop(), json!({"reject": null})][random.below(3)].clone();
                let at = random.below(rules(&ruleset, "input").len() + 1);
                // An accept that covers a whole path is a management rule itself.
                let mut foreign = Foreign::random(&mut random);
                foreign.ports = Some((80, 80));
                insert(&mut ruleset, "input", at, foreign.expr(verdict));
                at < MANAGEMENT_RULES
            }
            // Drop or redirect somewhere on the way.
            n => {
                let (chain, effect) =
                    [("antispoof", drop()), ("port_forwards", dnat())][n - 2].clone();
                let foreign = Foreign::random(&mut random);
                let at = random.below(2);
                insert(&mut ruleset, chain, at, foreign.expr(effect));
                foreign.hits_management()
            }
        };
        let mut policy = policy();
        if what >= 2 {
            // Policy has no port for the replies from Core, so every port could be theirs.
            policy.management.truncate(2);
        }
        let found = findings(&policy, &ruleset);
        assert_eq!(
            !found.is_empty(),
            bad,
            "round {round}: {found:?}\n{ruleset}"
        );
        *(if bad { &mut refused } else { &mut accepted }) += 1;
    }
    assert!(refused > 500 && accepted > 500, "{refused} {accepted}");
}
