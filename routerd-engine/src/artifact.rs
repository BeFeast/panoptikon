//! Management access in the compiled ruleset, which is what the kernel will run.
//!
//! [`LocalPolicy::check`] judges a document. A mistake of the compiler is not visible
//! there, so [`LocalPolicy::check_ruleset`] reads the result: a complete nftables ruleset
//! in the JSON form of `nft -j list ruleset`. It is a pure function. Nothing in this
//! repository compiles a document to nftables yet, so nothing calls it at run time.
//!
//! # What has to hold for each management path
//!
//! * There is one filter base chain on the `input` hook, and it accepts the traffic of the
//!   path before any other verdict. The same holds for a filter chain on `output`, if there
//!   is one. There an accept policy without a verdict before it is enough. Only an accept
//!   that covers other management traffic may come earlier.
//! * No other base chain on the way can drop, redirect or change this traffic.
//!
//! The traffic of a path is TCP from its peers to its ports and the replies. For a path
//! without ports it is TCP from the device to the peers and the replies. An IPv6 peer
//! also needs neighbour discovery, without which nobody finds the device.
//!
//! # What it does not understand
//!
//! A match is known to cover the traffic, known to miss it, or neither. Only an accept
//! that covers counts, and only a rule that misses is harmless. Named sets, verdict maps,
//! jumps and limits are "neither". An object, chain or family that is not known here is
//! refused wherever it is. Two things are not looked at, because management traffic never
//! gets there: the `forward` hook, and the rules after the one that accepts.

use std::collections::BTreeSet;

use routerd_protocol::{ErrorCode, ProtocolError};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::net::Net;
use crate::policy::{LocalPolicy, ManagementPath};

const FILTER: &str = "/resources/firewall.filter";
const NAT: &str = "/resources/firewall.nat";

fn refuse(path: &str, message: impl Into<String>) -> ProtocolError {
    ProtocolError::at(ErrorCode::LocalPolicyViolation, path, message)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Family {
    Inet,
    Ip,
    Ip6,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ChainType {
    Filter,
    Nat,
    Route,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Hook {
    Prerouting,
    Input,
    Forward,
    Output,
    Postrouting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Policy {
    Accept,
    Drop,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRuleset {
    nftables: Vec<Map<String, Value>>,
}

/// It has no `flags`: a dormant table filters nothing, whatever its rules say.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTable {
    family: Family,
    name: String,
    #[serde(rename = "handle")]
    _handle: Option<u64>,
    #[serde(rename = "comment")]
    _comment: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawChain {
    family: Family,
    table: String,
    name: String,
    #[serde(rename = "type")]
    kind: Option<ChainType>,
    hook: Option<Hook>,
    policy: Option<Policy>,
    #[serde(rename = "prio")]
    _prio: Option<i64>,
    #[serde(rename = "handle")]
    _handle: Option<u64>,
    #[serde(rename = "comment")]
    _comment: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    family: Family,
    table: String,
    chain: String,
    expr: Vec<Map<String, Value>>,
    #[serde(rename = "handle")]
    _handle: Option<u64>,
    #[serde(rename = "comment")]
    _comment: Option<String>,
}

struct Chain {
    family: Family,
    table: String,
    name: String,
    /// `None` for a chain that only a jump reaches.
    base: Option<(ChainType, Hook)>,
    policy: Policy,
    rules: Vec<Vec<Map<String, Value>>>,
}

impl Chain {
    /// Path of a finding in this chain.
    fn path(&self) -> &'static str {
        match self.base {
            Some((ChainType::Nat, _)) => NAT,
            _ => FILTER,
        }
    }
}

/// The only entry of an object.
fn single(map: &Map<String, Value>) -> Option<(&str, &Value)> {
    let mut entries = map.iter();
    let (key, value) = entries.next()?;
    entries.next().is_none().then_some((key, value))
}

fn parse(text: &str) -> Result<Vec<Chain>, &'static str> {
    fn known<T: serde::de::DeserializeOwned>(
        value: &Value,
        message: &'static str,
    ) -> Result<T, &'static str> {
        T::deserialize(value).map_err(|_| message)
    }
    let raw: RawRuleset = serde_json::from_str(text).map_err(|_| "it is not a ruleset")?;
    let mut tables = BTreeSet::new();
    let mut chains: Vec<Chain> = Vec::new();
    for object in &raw.nftables {
        let (kind, value) = single(object).ok_or("an entry is not one object")?;
        match kind {
            "metainfo" if value["json_schema_version"] == 1 => {}
            "table" => {
                let table: RawTable = known(value, "a table is not understood")?;
                if !tables.insert((table.family, table.name)) {
                    return Err("a table is listed twice");
                }
            }
            "chain" => {
                let raw: RawChain = known(value, "a chain is not understood")?;
                let base = match (raw.kind, raw.hook) {
                    (Some(kind), Some(hook)) => Some((kind, hook)),
                    (None, None) => None,
                    _ => return Err("a chain has only a type or only a hook"),
                };
                let twice = chains.iter().any(|chain| {
                    (chain.family, &chain.table, &chain.name) == (raw.family, &raw.table, &raw.name)
                });
                if twice || !tables.contains(&(raw.family, raw.table.clone())) {
                    return Err("a chain is listed twice or has no table");
                }
                chains.push(Chain {
                    family: raw.family,
                    table: raw.table,
                    name: raw.name,
                    base,
                    policy: raw.policy.unwrap_or(Policy::Accept),
                    rules: Vec::new(),
                });
            }
            "rule" => {
                let rule: RawRule = known(value, "a rule is not understood")?;
                chains
                    .iter_mut()
                    .find(|chain| {
                        (chain.family, &chain.table, &chain.name)
                            == (rule.family, &rule.table, &rule.chain)
                    })
                    .ok_or("a rule has no chain")?
                    .rules
                    .push(rule.expr);
            }
            // They do nothing until a rule uses them, and the rule is judged.
            "set" | "map" | "element" | "flowtable" | "counter" | "quota" | "limit"
            | "ct helper" | "ct timeout" | "ct expectation" => {}
            _ => return Err("it has an object that is not understood"),
        }
    }
    Ok(chains)
}

/// How much of the traffic a match applies to. The order matters: all matches of a rule
/// together are the smallest, all elements of a set the largest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Cover {
    None,
    /// Some of it, or nobody knows.
    Unknown,
    All,
}

impl Cover {
    fn exact(equal: bool) -> Self {
        if equal {
            Self::All
        } else {
            Self::None
        }
    }

    fn not(self) -> Self {
        match self {
            Self::None => Self::All,
            Self::Unknown => Self::Unknown,
            Self::All => Self::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Payload {
    /// With the port of the device, if policy knows it.
    Tcp(Option<u16>),
    /// Neighbour discovery with this message type.
    Neighbour(&'static str),
}

/// One kind of packet of a management path, in one direction.
#[derive(Clone, Copy)]
struct Flow<'a> {
    path: &'a ManagementPath,
    inbound: bool,
    /// It belongs to a connection that the other side has answered.
    reply: bool,
    peer: Net,
    payload: Payload,
}

fn flows(path: &ManagementPath) -> Vec<Flow<'_>> {
    let mut flows = Vec::new();
    for peer in path.peers.iter().filter_map(Net::parse) {
        let mut add = |inbound, reply, payload| {
            flows.push(Flow {
                path,
                inbound,
                reply,
                peer,
                payload,
            });
        };
        for port in path.ports.iter() {
            let payload = Payload::Tcp(Some(port.get()));
            add(true, false, payload);
            add(false, true, payload);
        }
        if path.ports.is_empty() {
            add(false, false, Payload::Tcp(None));
            add(true, true, Payload::Tcp(None));
        }
        if !peer.is_v4() {
            for message in ["nd-neighbor-solicit", "nd-neighbor-advert"] {
                add(true, false, Payload::Neighbour(message));
                add(false, false, Payload::Neighbour(message));
            }
        }
    }
    flows
}

/// The best cover of a value or of the elements of a set.
fn any_of(right: &Value, test: impl Fn(&Value) -> Cover) -> Cover {
    match right.as_object().and_then(single) {
        Some(("set", Value::Array(items))) => items.iter().map(test).max().unwrap_or(Cover::None),
        _ => test(right),
    }
}

/// Compare a word, such as an interface name. A wildcard, an escape and a named set are
/// not understood.
fn word(value: &Value, is: impl Fn(&str) -> bool) -> Cover {
    match value.as_str() {
        Some(text) if !text.contains(['*', '\\', '@']) => Cover::exact(is(text)),
        _ => Cover::Unknown,
    }
}

/// First and last value of an interval, which `parse` reads one end of.
fn interval<T>(value: &Value, parse: impl Fn(&Value) -> Option<T>) -> Option<(T, T)> {
    match value.as_object().and_then(single) {
        Some(("range", Value::Array(ends))) => match ends.as_slice() {
            [first, last] => Some((parse(first)?, parse(last)?)),
            _ => None,
        },
        _ => Some((parse(value)?, parse(value)?)),
    }
}

fn within<T: Ord>(inner: (T, T), outer: (T, T)) -> Cover {
    if outer.0 <= inner.0 && inner.1 <= outer.1 {
        Cover::All
    } else if inner.1 < outer.0 || outer.1 < inner.0 {
        Cover::None
    } else {
        Cover::Unknown
    }
}

fn port(value: &Value, own: u16) -> Cover {
    let own = u64::from(own);
    interval(value, Value::as_u64).map_or(Cover::Unknown, |range| within((own, own), range))
}

/// The families are the same: another one never gets here.
fn address(value: &Value, own: &Net) -> Cover {
    let parse = |text: &Value| Net::new(text.as_str()?.parse().ok()?, None);
    let bounds = match value.as_object().and_then(single) {
        Some(("prefix", prefix)) => prefix["addr"]
            .as_str()
            .and_then(|text| text.parse().ok())
            .zip(
                prefix["len"]
                    .as_u64()
                    .and_then(|len| u8::try_from(len).ok()),
            )
            .and_then(|(ip, len)| Net::new(ip, Some(len)))
            .filter(|net| net.is_v4() == own.is_v4())
            .map(|net| net.bounds()),
        _ => interval(value, parse)
            .filter(|(first, last)| [first, last].iter().all(|n| n.is_v4() == own.is_v4()))
            .map(|(first, last)| (first.address(), last.address())),
    };
    bounds.map_or(Cover::Unknown, |bounds| within(own.bounds(), bounds))
}

impl Flow<'_> {
    fn own(&self) -> Option<Net> {
        let own = self.path.address.as_ref().and_then(Net::parse)?;
        (own.is_v4() == self.peer.is_v4()).then(|| own.to_host())
    }

    fn is_protocol(&self, name: &str) -> bool {
        match self.payload {
            Payload::Tcp(_) => name == "tcp",
            Payload::Neighbour(_) => ["ipv6-icmp", "icmpv6"].contains(&name),
        }
    }

    fn protocol_match(&self, value: &Value) -> Cover {
        if let Some(number) = value.as_u64().and_then(|number| u8::try_from(number).ok()) {
            let expected = match self.payload {
                Payload::Tcp(_) => 6,
                Payload::Neighbour(_) => 58,
            };
            return Cover::exact(number == expected);
        }
        word(value, |name| self.is_protocol(name))
    }

    /// How much of this traffic a `match` lets through.
    fn cover(&self, matches: &Value) -> Cover {
        let (Some(left), Some(op)) = (
            matches["left"].as_object().and_then(single),
            matches["op"].as_str(),
        ) else {
            return Cover::Unknown;
        };
        let right = &matches["right"];
        let fields = |names: [&str; 2]| {
            // Another field, such as the one for a tunnel, changes the meaning.
            let map = left.1.as_object().filter(|map| map.len() == 2)?;
            Some((map.get(names[0])?.as_str()?, map.get(names[1])?.as_str()?))
        };
        let key = left
            .1
            .as_object()
            .and_then(single)
            .filter(|(name, _)| *name == "key")
            .and_then(|(_, key)| key.as_str());
        let found = match left.0 {
            "ct" if key == Some("state") => return self.state(op, right),
            "meta" => match key {
                Some("iifname" | "iif") if self.inbound => any_of(right, |v| {
                    word(v, |name| name == self.path.interface.as_str())
                }),
                Some("oifname" | "oif") if !self.inbound => any_of(right, |v| {
                    word(v, |name| name == self.path.interface.as_str())
                }),
                Some("l4proto") => any_of(right, |value| self.protocol_match(value)),
                Some("nfproto") => {
                    let own = if self.peer.is_v4() { "ipv4" } else { "ipv6" };
                    any_of(right, |v| word(v, |name| name == own))
                }
                _ => Cover::Unknown,
            },
            "payload" => match fields(["protocol", "field"]) {
                Some((protocol, field)) => match self.header(protocol, field, right) {
                    Some(found) => found,
                    // nft tests for the header first, also for a negated comparison.
                    None => return Cover::None,
                },
                None => Cover::Unknown,
            },
            _ => Cover::Unknown,
        };
        match op {
            "==" => found,
            "!=" => found.not(),
            _ => Cover::Unknown,
        }
    }

    /// `None` if the packet does not have this header.
    fn header(&self, protocol: &str, field: &str, right: &Value) -> Option<Cover> {
        let is_tcp = matches!(self.payload, Payload::Tcp(_));
        Some(match (protocol, field) {
            ("ip", _) if !self.peer.is_v4() => return None,
            ("ip6", _) if self.peer.is_v4() => return None,
            ("ip" | "ip6", "saddr" | "daddr") if is_tcp => {
                let of_peer = (field == "saddr") == self.inbound;
                match if of_peer { Some(self.peer) } else { self.own() } {
                    Some(net) => any_of(right, |v| address(v, &net)),
                    None => Cover::Unknown,
                }
            }
            ("ip", "protocol") => any_of(right, |value| self.protocol_match(value)),
            ("tcp" | "th", "sport" | "dport") if is_tcp => {
                let of_device = (field == "dport") == self.inbound;
                match self.payload {
                    Payload::Tcp(Some(own)) if of_device => any_of(right, |v| port(v, own)),
                    _ => Cover::Unknown,
                }
            }
            ("icmpv6", "type") if !is_tcp => {
                any_of(right, |v| word(v, |name| self.is_message(name)))
            }
            ("tcp" | "udp" | "udplite" | "sctp" | "dccp" | "icmp" | "icmpv6", _)
                if !self.is_protocol(protocol) =>
            {
                return None
            }
            _ => Cover::Unknown,
        })
    }

    fn is_message(&self, message: &str) -> bool {
        matches!(self.payload, Payload::Neighbour(own) if own == message)
    }

    /// Only a reply has a known state. A new connection can also be `invalid` for
    /// conntrack, which is why the management rules come before that verdict.
    fn state(&self, op: &str, right: &Value) -> Cover {
        let established = |value: &Value| value == "established";
        let listed = match (op, right) {
            ("in", Value::Array(states)) => states.iter().any(established),
            ("in" | "==", _) => any_of(right, |v| Cover::exact(established(v))) == Cover::All,
            _ => false,
        };
        if self.reply && listed {
            Cover::All
        } else {
            Cover::Unknown
        }
    }

    /// What a rule does, and to how much of this traffic. The first statement that is not
    /// a match ends it, because the matches after it come too late.
    fn judge(&self, rule: &[Map<String, Value>]) -> (Cover, Effect) {
        let mut cover = Cover::All;
        for statement in rule {
            let effect = match single(statement) {
                Some(("match", matches)) => {
                    cover = cover.min(self.cover(matches));
                    continue;
                }
                Some(("counter" | "log", _)) => continue,
                Some(("accept", _)) => Effect::Accept,
                Some(("drop" | "reject", _)) => Effect::Deny,
                Some(("dnat" | "redirect", _)) => Effect::Redirect,
                Some(("masquerade", _)) => Effect::Masquerade,
                _ => Effect::Other,
            };
            return (cover, effect);
        }
        (cover, Effect::Nothing)
    }

    fn passes(&self, chain: &Chain) -> bool {
        let family = match chain.family {
            Family::Inet => true,
            Family::Ip => self.peer.is_v4(),
            Family::Ip6 => !self.peer.is_v4(),
        };
        family
            && match chain.base {
                // NAT sees the first packet of a connection and nothing without one.
                Some((ChainType::Nat, _))
                    if self.reply || matches!(self.payload, Payload::Neighbour(_)) =>
                {
                    false
                }
                Some((_, Hook::Prerouting | Hook::Input)) => self.inbound,
                Some((_, Hook::Output | Hook::Postrouting)) => !self.inbound,
                Some((_, Hook::Forward)) | None => false,
            }
    }

    /// The filter on `input` or `output`: the management rules come first.
    fn check_first(&self, chain: &Chain, all: &[Flow<'_>]) -> Result<(), String> {
        for (i, rule) in chain.rules.iter().enumerate() {
            match self.judge(rule) {
                (_, Effect::Nothing) => {}
                (Cover::All, Effect::Accept) => return Ok(()),
                // A rule for other management traffic.
                (_, Effect::Accept)
                    if all.iter().any(|flow| {
                        flow.passes(chain) && flow.judge(rule) == (Cover::All, Effect::Accept)
                    }) => {}
                _ => return Err(format!("comes after the verdict of rule {}", i + 1)),
            }
        }
        // On input a rule is required, whatever the policy says.
        if !self.inbound && chain.policy == Policy::Accept {
            Ok(())
        } else {
            Err("has no rule".to_owned())
        }
    }

    /// Any other chain: nothing in it may stop or change the traffic.
    fn check_unharmed(&self, chain: &Chain) -> Result<(), String> {
        for (i, rule) in chain.rules.iter().enumerate() {
            let what = match self.judge(rule) {
                (Cover::None, _) | (_, Effect::Nothing) => continue,
                (Cover::All, Effect::Accept | Effect::Masquerade) => return Ok(()),
                // It only hides the address of the device from Core.
                (_, Effect::Accept | Effect::Masquerade) => continue,
                (_, Effect::Deny) => "can be dropped",
                (_, Effect::Redirect) => "can be redirected",
                (_, Effect::Other) => "meets something that is not understood",
            };
            return Err(format!("{what} by rule {}", i + 1));
        }
        match chain.policy {
            Policy::Accept => Ok(()),
            Policy::Drop => Err("can be dropped by the policy".to_owned()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Effect {
    Nothing,
    Accept,
    Deny,
    Redirect,
    Masquerade,
    /// Everything else: a jump, a limit, a mark, a verdict map.
    Other,
}

fn is_input_filter(chain: &&Chain) -> bool {
    matches!(chain.base, Some((kind, Hook::Input)) if kind != ChainType::Nat)
}

fn check_path(
    path: &ManagementPath,
    chains: &[Chain],
    all: &[Flow<'_>],
) -> Result<(), ProtocolError> {
    let name = &path.interface;
    for flow in flows(path) {
        if flow.inbound
            && !chains
                .iter()
                .filter(is_input_filter)
                .any(|c| flow.passes(c))
        {
            return Err(refuse(
                FILTER,
                format!("no input chain has a rule for management on {name}"),
            ));
        }
        for chain in chains.iter().filter(|chain| flow.passes(chain)) {
            let first = matches!(
                chain.base,
                Some((
                    ChainType::Filter | ChainType::Route,
                    Hook::Input | Hook::Output
                ))
            );
            let result = if first {
                flow.check_first(chain, all)
            } else {
                flow.check_unharmed(chain)
            };
            result.map_err(|problem| {
                let (table, chain_name) = (&chain.table, &chain.name);
                refuse(
                    chain.path(),
                    format!("management on {name} {problem} in chain {table} {chain_name}"),
                )
            })?;
        }
    }
    Ok(())
}

impl LocalPolicy {
    /// Refuse a compiled ruleset that would take a management path away. At most one
    /// finding per path, always `local_policy_violation`. See the
    /// [module documentation](crate::artifact).
    ///
    /// `ruleset` is the **complete** ruleset as JSON, as `nft -j list ruleset` prints it.
    /// Use it next to [`check`](Self::check), not in its place.
    pub fn check_ruleset(&self, ruleset: &str) -> Vec<ProtocolError> {
        let chains = match parse(ruleset) {
            Ok(chains) => chains,
            Err(problem) => {
                let message = format!("the compiled ruleset cannot be judged: {problem}");
                return vec![refuse(FILTER, message)];
            }
        };
        if chains.iter().filter(is_input_filter).count() > 1 {
            return vec![refuse(
                FILTER,
                "more than one filter chain on the input hook",
            )];
        }
        let all: Vec<Flow<'_>> = self.management.iter().flat_map(flows).collect();
        self.management
            .iter()
            .filter_map(|path| check_path(path, &chains, &all).err())
            .collect()
    }
}
