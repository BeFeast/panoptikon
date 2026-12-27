//! The values that a change adds, removes and replaces, as text for a person.
//!
//! ```text
//! ~ firewall.filter.rules[00000000-0000-4000-8000-000000000002].action: "accept" -> "drop"
//! + dns.resolver.host_overrides[nas.example.test]: added as 2 of 2
//! + dns.resolver.host_overrides[nas.example.test].addresses: ["192.0.2.30"]
//! - wan.pppoe.service_name: "isp_1"
//! ~ wan.pppoe.password: <secret in slot pppoe-password> -> <secret in slot pppoe-new>
//! ```
//!
//! The device signs this text, and an operator decides by it. So for one running configuration two
//! different ones never have the same text, except for a field that is not shown and says so:
//!
//! - Every value is on a line of its own, and strings are JSON strings. No value can end a line
//!   or look like the end of another one.
//! - Items have their identity as a name, and their number if there is no unique one. The order
//!   counts for firewall rules, so an item that is new or has moved comes with its place.
//! - The text is complete or there is none. A text that is cut somewhere could end before the
//!   line that matters, and Core decides how much comes before it.
//!
//! The reader has to escape it, for a terminal and for a page: a description can have every
//! character but ASCII control characters, also marks that change the direction (`U+202E`), C1
//! control characters (`U+009B`) and line ends (`U+2028`, `U+2029`).
//!
//! # Secrets
//!
//! A document names the slot of a secret and never has its value. The text does not rely on that.
//! It shows what is in the tables below and nothing else: a field that a later schema adds is
//! [`REDACTED`] until somebody decides about it here.

use std::collections::{BTreeMap, BTreeSet};

use routerd_protocol::common::{ResourceKind, SlotName, Text};
use routerd_protocol::desired_state::Resources;
use routerd_protocol::ProtocolError;
use serde_json::{Map, Value};

use crate::diff::APPLY_ORDER;
use crate::sections::{is_managed, to_map};

/// In place of a value that is not known to be harmless.
pub const REDACTED: &str = "<redacted>";

/// Longest text in the contract, in characters.
const MAX_CHARS: usize = 262_144;

type Fields = &'static [(&'static str, Shape)];

/// What a field has, and so how it is shown.
enum Shape {
    /// A scalar or a list of scalars. The order of such a list counts.
    Plain,
    /// A reference to a secret. Only the name of the slot is shown.
    Secret,
    Object(Fields),
    /// Objects, with the field that tells them apart.
    List(&'static str, Fields),
}

use Shape::{List, Object, Plain, Secret};

const INTERFACES: Fields = &[(
    "items",
    List(
        "name",
        &[
            ("name", Plain),
            ("enabled", Plain),
            ("zone", Plain),
            ("parent", Plain),
            ("vlan", Plain),
            ("addresses", Plain),
            ("mtu", Plain),
        ],
    ),
)];

const ROUTES: Fields = &[(
    "items",
    List(
        "destination",
        &[
            ("destination", Plain),
            ("via", Plain),
            ("interface", Plain),
            ("metric", Plain),
        ],
    ),
)];

const PPPOE: Fields = &[
    ("parent", Plain),
    ("interface", Plain),
    ("username", Secret),
    ("password", Secret),
    ("service_name", Plain),
    ("mtu", Plain),
];

const FILTER: Fields = &[
    ("default_forward", Plain),
    ("default_input", Plain),
    (
        "rules",
        List(
            "id",
            &[
                ("id", Plain),
                ("action", Plain),
                (
                    "match",
                    Object(&[
                        ("from_zone", Plain),
                        ("to_zone", Plain),
                        ("protocol", Plain),
                        ("source", Plain),
                        ("destination", Plain),
                        ("destination_ports", Plain),
                    ]),
                ),
                ("log", Plain),
                ("description", Plain),
            ],
        ),
    ),
];

const NAT: Fields = &[
    ("masquerade_zones", Plain),
    (
        "port_forwards",
        List(
            "id",
            &[
                ("id", Plain),
                ("from_zone", Plain),
                ("protocol", Plain),
                ("port", Plain),
                ("target", Plain),
                ("target_port", Plain),
                ("description", Plain),
            ],
        ),
    ),
];

const DHCP: Fields = &[(
    "scopes",
    List(
        "interface",
        &[
            ("interface", Plain),
            ("range_start", Plain),
            ("range_end", Plain),
            ("lease_seconds", Plain),
            ("gateway", Plain),
            ("dns_servers", Plain),
            ("domain", Plain),
            (
                "reservations",
                List("mac", &[("mac", Plain), ("ip", Plain), ("hostname", Plain)]),
            ),
        ],
    ),
)];

const DNS: Fields = &[
    ("listen", Plain),
    ("dnssec", Plain),
    (
        "upstreams",
        List(
            "address",
            &[("address", Plain), ("port", Plain), ("tls_name", Plain)],
        ),
    ),
    (
        "host_overrides",
        List("name", &[("name", Plain), ("addresses", Plain)]),
    ),
    (
        "domain_overrides",
        List(
            "domain",
            &[("domain", Plain), ("server", Plain), ("port", Plain)],
        ),
    ),
];

fn fields(kind: ResourceKind) -> Fields {
    match kind {
        ResourceKind::Interfaces => INTERFACES,
        ResourceKind::Routes => ROUTES,
        ResourceKind::WanPppoe => PPPOE,
        ResourceKind::FirewallFilter => FILTER,
        ResourceKind::FirewallNat => NAT,
        ResourceKind::DhcpV4 => DHCP,
        ResourceKind::DnsResolver => DNS,
    }
}

/// Differences of the managed sections, in apply order. Empty if there are none.
///
/// As in [`ResourcePlan::between`](crate::diff::ResourcePlan::between), a section of the platform
/// is `Unmanaged` in `current`, whatever is configured there.
///
/// `None` if the text is too long for the contract or for the frames of this device.
pub(crate) fn between(
    current: &Resources,
    desired: &Resources,
    max_frame_bytes: u32,
) -> Result<Option<Text<MAX_CHARS>>, ProtocolError> {
    // The other half is for the rest of the plan.
    let limit = usize::try_from(max_frame_bytes / 2).unwrap_or(MAX_CHARS);
    let mut lines = Lines::new(limit.min(MAX_CHARS));
    let (before, after) = (to_map(current)?, to_map(desired)?);
    for kind in APPLY_ORDER {
        let id = kind.as_str();
        let (is_before, is_after) = (is_managed(current, kind), is_managed(desired, kind));
        match (is_before, is_after) {
            (false, false) => continue,
            (false, true) => lines.push('+', id, "taken over from the platform"),
            (true, false) => lines.push('-', id, "handed back to the platform"),
            (true, true) => {}
        }
        let old = is_before.then(|| section(&before, id)).flatten();
        let new = is_after.then(|| section(&after, id)).flatten();
        lines.object(id, fields(kind), None, old.as_ref(), new.as_ref());
    }
    lines.finish().map(Text::new).transpose()
}

/// A managed section without the word for that.
fn section(resources: &Map<String, Value>, id: &str) -> Option<Map<String, Value>> {
    let mut section = resources.get(id)?.as_object()?.clone();
    section.remove("managed");
    Some(section)
}

struct Lines {
    text: String,
    /// Bytes of the text as a JSON string. It has never fewer than characters.
    encoded: usize,
    limit: usize,
}

impl Lines {
    fn new(limit: usize) -> Self {
        Self {
            text: String::new(),
            encoded: 0,
            limit,
        }
    }

    fn is_too_long(&self) -> bool {
        self.encoded > self.limit
    }

    fn finish(self) -> Option<String> {
        (!self.is_too_long()).then_some(self.text)
    }

    fn push(&mut self, sign: char, path: &str, what: &str) {
        if self.is_too_long() {
            return;
        }
        if !self.text.is_empty() {
            self.text.push('\n');
        }
        let line = format!("{sign} {path}: {what}");
        // The two quotes stand for an escaped line end, and at the last line for themselves.
        self.encoded += Value::from(line.as_str()).to_string().len();
        self.text.push_str(&line);
    }

    /// One value in place of another one.
    fn replace(&mut self, path: &str, old: Option<String>, new: Option<String>) {
        match (old, new) {
            (Some(old), Some(new)) => self.push('~', path, &format!("{old} -> {new}")),
            (Some(old), None) => self.push('-', path, &old),
            (None, Some(new)) => self.push('+', path, &new),
            (None, None) => {}
        }
    }

    fn compare(&mut self, path: &str, shape: &Shape, old: Option<&Value>, new: Option<&Value>) {
        if old == new || self.is_too_long() {
            return;
        }
        // Something with another form than the table says is not left out. It is redacted below.
        let both = |has_form: fn(&Value) -> bool| [old, new].into_iter().flatten().all(has_form);
        match shape {
            Object(known) if both(Value::is_object) => {
                let (before, after) = (
                    old.and_then(Value::as_object),
                    new.and_then(Value::as_object),
                );
                if [before, after].iter().flatten().any(|map| !map.is_empty()) {
                    return self.object(path, known, None, before, after);
                }
            }
            List(key, known) if both(Value::is_array) => {
                let (before, after) = (items(old), items(new));
                if !before.is_empty() || !after.is_empty() {
                    return self.list(path, key, known, before, after);
                }
            }
            _ => {}
        }
        let shown = |value: Option<&Value>| value.map(|value| shown(shape, value));
        self.replace(path, shown(old), shown(new));
    }

    /// `key` is the field that is in the path already.
    fn object(
        &mut self,
        path: &str,
        known: Fields,
        key: Option<&str>,
        old: Option<&Map<String, Value>>,
        new: Option<&Map<String, Value>>,
    ) {
        for (name, shape) in known {
            if key != Some(*name) {
                let old = old.and_then(|map| map.get(*name));
                let new = new.and_then(|map| map.get(*name));
                self.compare(&format!("{path}.{name}"), shape, old, new);
            }
        }
        // Not even the name, which may be one that somebody has chosen.
        if others(old, known) != others(new, known) {
            self.push('~', path, &format!("another field: {REDACTED}"));
        }
    }

    fn list(&mut self, path: &str, key: &str, known: Fields, old: &[Value], new: &[Value]) {
        let (Some(before), Some(after)) = (keys(old, key), keys(new, key)) else {
            for at in 0..old.len().max(new.len()) {
                let path = format!("{path}[#{}]", at + 1);
                self.compare(&path, &Object(known), old.get(at), new.get(at));
            }
            return;
        };
        let was: BTreeMap<&str, usize> = before.iter().copied().zip(0..).collect();
        let is: BTreeSet<&str> = after.iter().copied().collect();
        for (at, name) in before.iter().enumerate() {
            if !is.contains(name) {
                let path = format!("{path}[{name}]");
                let place = format!("removed, was {} of {}", at + 1, old.len());
                self.push('-', &path, &place);
                self.object(&path, known, Some(key), old[at].as_object(), None);
            }
        }
        let kept: Vec<usize> = after
            .iter()
            .filter_map(|name| was.get(name).copied())
            .collect();
        let mut in_order = stay_in_order(&kept).into_iter();
        for (at, name) in after.iter().enumerate() {
            let path = format!("{path}[{name}]");
            let place = format!("{} of {}", at + 1, new.len());
            let before = was.get(name).map(|at| &old[*at]);
            if before.is_none() {
                self.push('+', &path, &format!("added as {place}"));
            } else if in_order.next() == Some(false) {
                self.push(
                    '~',
                    &path,
                    &format!("moved from {} to {place}", was[name] + 1),
                );
            }
            let before = before.and_then(Value::as_object);
            self.object(&path, known, Some(key), before, new[at].as_object());
        }
    }
}

fn items(list: Option<&Value>) -> &[Value] {
    list.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// The fields that are not in the table.
fn others(map: Option<&Map<String, Value>>, known: Fields) -> BTreeMap<&String, &Value> {
    map.into_iter()
        .flatten()
        .filter(|(name, _)| known.iter().all(|(known, _)| known != name))
        .collect()
}

/// The names of the items, or `None` if they do not tell the items apart.
fn keys<'a>(list: &'a [Value], key: &str) -> Option<Vec<&'a str>> {
    // Not `#`, which is for numbers, and nothing that could end the name.
    let is_name = |name: &&str| {
        !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b))
    };
    let names: Option<Vec<&str>> = list
        .iter()
        .map(|item| item.get(key)?.as_str().filter(is_name))
        .collect();
    let names = names?;
    let different: BTreeSet<&str> = names.iter().copied().collect();
    (different.len() == names.len()).then_some(names)
}

/// Which of these different numbers can stay where they are, so that as few as possible have to
/// move to get this order: a longest increasing subsequence.
fn stay_in_order(numbers: &[usize]) -> Vec<bool> {
    // For each length the place where the subsequence with the smallest last number ends.
    let mut ends: Vec<usize> = Vec::new();
    let mut previous = Vec::with_capacity(numbers.len());
    for (at, number) in numbers.iter().enumerate() {
        let shorter = ends.partition_point(|end| numbers[*end] < *number);
        previous.push(shorter.checked_sub(1).map(|last| ends[last]));
        match ends.get_mut(shorter) {
            Some(end) => *end = at,
            None => ends.push(at),
        }
    }
    let mut stay = vec![false; numbers.len()];
    let mut next = ends.last().copied();
    while let Some(at) = next {
        stay[at] = true;
        next = previous[at];
    }
    stay
}

/// A value that has no lines of its own.
fn shown(shape: &Shape, value: &Value) -> String {
    let is_scalar = |value: &Value| !value.is_object() && !value.is_array();
    let is_harmless = match (shape, value) {
        (Secret, Value::Object(reference)) => {
            let slot = reference.get("secret_ref").and_then(Value::as_str);
            return match slot.and_then(|slot| SlotName::new(slot).ok()) {
                Some(slot) if reference.len() == 1 => format!("<secret in slot {slot}>"),
                _ => REDACTED.to_owned(),
            };
        }
        (Plain, Value::Array(items)) => items.iter().all(is_scalar),
        (Plain, value) => is_scalar(value),
        // An empty one says something: a rule with an empty match is for all traffic.
        (Object(_), Value::Object(fields)) => fields.is_empty(),
        (List(..), Value::Array(items)) => items.is_empty(),
        _ => false,
    };
    if is_harmless {
        value.to_string()
    } else {
        REDACTED.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use routerd_protocol::desired_state::DesiredState;
    use routerd_protocol::Wire;
    use serde_json::json;

    use super::*;

    const FRAME: u32 = 8 * 1024 * 1024;

    fn full() -> Value {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../routerd-protocol/tests/fixtures/valid/desired_state/linux-full.json"
        ))
        .unwrap();
        fixture["state"].clone()
    }

    fn resources(doc: &Value) -> Resources {
        DesiredState::from_value(doc.clone()).unwrap().resources
    }

    fn text(old: &Value, new: &Value) -> String {
        let text = between(&resources(old), &resources(new), FRAME).unwrap();
        text.unwrap().as_str().to_owned()
    }

    fn edited(place: &str, new: Value) -> Value {
        let mut doc = full();
        *doc["resources"].pointer_mut(place).unwrap() = new;
        doc
    }

    /// Lines for an edit of the full document.
    fn lines(place: &str, new: Value) -> Vec<String> {
        let text = text(&full(), &edited(place, new));
        text.lines().map(str::to_owned).collect()
    }

    const RULE: &str = "firewall.filter.rules[00000000-0000-4000-8000-00000000000";

    #[test]
    fn nothing_is_different() {
        assert_eq!(text(&full(), &full()), "");
        let mut none = full();
        none["resources"] = json!({});
        let mut unmanaged = none.clone();
        unmanaged["resources"] = json!({"routes": {"managed": false}});
        assert_eq!(text(&none, &unmanaged), "");
    }

    #[test]
    fn a_changed_field_has_both_values() {
        for (place, new, expected) in [
            (
                "/firewall.filter/rules/3/action",
                json!("accept"),
                format!("~ {RULE}4].action: \"drop\" -> \"accept\""),
            ),
            (
                "/firewall.filter/rules/1/match/destination_ports",
                json!([53, 22]),
                format!("~ {RULE}2].match.destination_ports: [53,67] -> [53,22]"),
            ),
            (
                "/firewall.filter/rules/3/match",
                json!({"to_zone": "wan"}),
                format!("+ {RULE}4].match.to_zone: \"wan\""),
            ),
            (
                "/firewall.nat/port_forwards/0/target",
                json!("192.0.2.66"),
                "~ firewall.nat.port_forwards[8d6a3f0c-1c1d-4c55-8a5b-7e0f1a2b3c4d].target: \
                 \"192.0.2.20\" -> \"192.0.2.66\""
                    .to_owned(),
            ),
            (
                "/dns.resolver/host_overrides/0/addresses",
                json!(["192.0.2.66"]),
                "~ dns.resolver.host_overrides[web.home.example.test].addresses: \
                 [\"192.0.2.20\"] -> [\"192.0.2.66\"]"
                    .to_owned(),
            ),
            (
                "/dhcp.v4/scopes/0/reservations/1/ip",
                json!("192.0.2.66"),
                "~ dhcp.v4.scopes[eth1].reservations[02:00:00:00:00:02].ip: \
                 \"192.0.2.21\" -> \"192.0.2.66\""
                    .to_owned(),
            ),
            (
                "/routes/items/0/via",
                json!("192.0.2.66"),
                "~ routes.items[203.0.113.0/24].via: \"192.0.2.254\" -> \"192.0.2.66\"".to_owned(),
            ),
            (
                "/interfaces/items/1/mtu",
                json!(1400),
                "~ interfaces.items[eth1].mtu: 1500 -> 1400".to_owned(),
            ),
            (
                "/wan.pppoe/mtu",
                json!(1480),
                "~ wan.pppoe.mtu: 1492 -> 1480".to_owned(),
            ),
        ] {
            assert_eq!(lines(place, new), [expected], "{place}");
        }
    }

    #[test]
    fn an_optional_field_comes_and_goes() {
        let rule = json!({"id": "00000000-0000-4000-8000-000000000003", "match": {},
            "action": "reject"});
        let lines = lines("/firewall.filter/rules/2", rule);
        let expected = [
            format!("- {RULE}3].match.source: [\"198.51.100.0/24\"]"),
            format!("- {RULE}3].match.destination: [\"192.0.2.0/24\"]"),
            format!("- {RULE}3].log: true"),
        ];
        assert_eq!(lines, expected);
    }

    /// The first rule that fits decides, so the place of a rule is as important as the rule.
    #[test]
    fn a_new_or_moved_item_has_its_place() {
        let rules = |doc: &Value| doc["resources"]["firewall.filter"]["rules"].clone();
        let rules = rules(&full()).as_array().unwrap().clone();
        let open = json!({"id": "00000000-0000-4000-8000-000000000009", "match": {},
            "action": "accept"});
        let place = "/firewall.filter/rules";
        let insert = |at: usize| {
            let mut rules = rules.clone();
            rules.insert(at, open.clone());
            lines(place, json!(rules))
        };
        for (at, shown) in [(0, "1 of 5"), (4, "5 of 5")] {
            let expected = [
                format!("+ {RULE}9]: added as {shown}"),
                format!("+ {RULE}9].action: \"accept\""),
                format!("+ {RULE}9].match: {{}}"),
            ];
            assert_eq!(insert(at), expected);
        }
        let mut moved = rules.clone();
        moved.rotate_right(1);
        assert_eq!(
            lines(place, json!(moved)),
            [format!("~ {RULE}4]: moved from 4 to 1 of 4")]
        );
        let mut removed = rules.clone();
        removed.remove(3);
        let expected = [
            format!("- {RULE}4]: removed, was 4 of 4"),
            format!("- {RULE}4].action: \"drop\""),
            format!("- {RULE}4].match: {{}}"),
        ];
        assert_eq!(lines(place, json!(removed)), expected);
    }

    #[test]
    fn as_few_items_as_possible_move() {
        for (numbers, stay) in [
            (&[][..], &[][..]),
            (&[0, 1, 2], &[true, true, true]),
            (&[3, 0, 1, 2], &[false, true, true, true]),
            (&[1, 2, 3, 0], &[true, true, true, false]),
            (&[2, 0, 3, 1, 4], &[false, true, false, true, true]),
        ] {
            assert_eq!(stay_in_order(numbers), stay, "{numbers:?}");
        }
    }

    /// Two items with one identity would share a path, and one could hide behind the other.
    #[test]
    fn items_that_cannot_be_told_apart_have_numbers() {
        let route = |via: &str| json!({"destination": "0.0.0.0/0", "via": via});
        let place = "/routes/items";
        let old = edited(place, json!([route("192.0.2.1"), route("192.0.2.2")]));
        let new = edited(place, json!([route("192.0.2.1"), route("192.0.2.3")]));
        assert_eq!(
            text(&old, &new),
            "~ routes.items[#2].via: \"192.0.2.2\" -> \"192.0.2.3\""
        );
        let fewer = edited(place, json!([route("192.0.2.1")]));
        assert_eq!(
            text(&old, &fewer),
            "- routes.items[#2].destination: \"0.0.0.0/0\"\n- routes.items[#2].via: \"192.0.2.2\""
        );
    }

    #[test]
    fn a_section_that_changes_hands_has_all_its_values() {
        let without = edited("/wan.pppoe", json!({"managed": false}));
        let values = "wan.pppoe.parent: \"eth0\"\n\
                      wan.pppoe.interface: \"ppp0\"\n\
                      wan.pppoe.username: <secret in slot pppoe-user>\n\
                      wan.pppoe.password: <secret in slot pppoe-password>\n\
                      wan.pppoe.service_name: \"isp_1\"\n\
                      wan.pppoe.mtu: 1492";
        let with = |sign: &str, first: &str| {
            let all = [first].into_iter().chain(values.lines());
            let all: Vec<_> = all.map(|line| format!("{sign} {line}")).collect();
            all.join("\n")
        };
        assert_eq!(
            text(&without, &full()),
            with("+", "wan.pppoe: taken over from the platform")
        );
        assert_eq!(
            text(&full(), &without),
            with("-", "wan.pppoe: handed back to the platform")
        );
    }

    #[test]
    fn a_text_of_somebody_cannot_make_a_line() {
        let hostile = "x\" -> \"y\\n~ firewall.filter: \u{2028}";
        let lines = lines("/firewall.filter/rules/1/description", json!(hostile));
        let expected = format!(
            "~ {RULE}2].description: \"Guest DNS and DHCP\" -> \
             \"x\\\" -> \\\"y\\\\n~ firewall.filter: \u{2028}\""
        );
        assert_eq!(lines, [expected]);
    }

    #[test]
    fn a_secret_is_the_name_of_its_slot() {
        let new = json!({"secret_ref": "pppoe-new"});
        assert_eq!(
            lines("/wan.pppoe/password", new),
            ["~ wan.pppoe.password: <secret in slot pppoe-password> -> \
              <secret in slot pppoe-new>"]
        );
    }

    /// The types of the contract have no place for these. A later version could have one.
    #[test]
    fn what_is_not_known_to_be_harmless_is_redacted() {
        const MARKER: &str = "MARKER hunter2\nx";
        let show = |known: Fields, old: Value, new: Value| {
            let mut lines = Lines::new(MAX_CHARS);
            lines.object("x", known, None, old.as_object(), new.as_object());
            let text = lines.finish().unwrap();
            assert!(
                !text.contains("MARKER") && !text.contains("hunter2"),
                "{text}"
            );
            text
        };
        for reference in [
            json!(MARKER),
            json!([MARKER]),
            json!({ "secret_ref": MARKER }),
            json!({"secret_ref": "slot", "value": MARKER}),
            json!({ "value": MARKER }),
            json!({"secret_ref": {"value": MARKER}}),
        ] {
            let old = json!({"password": {"secret_ref": "slot"}});
            let new = json!({ "password": reference });
            assert_eq!(
                show(PPPOE, old, new.clone()),
                "~ x.password: <secret in slot slot> -> <redacted>"
            );
            assert_eq!(show(PPPOE, json!({}), new), "+ x.password: <redacted>");
        }
        // A new field, also deep inside, and a value with another form than the table says.
        for field in ["psk", MARKER] {
            let new = json!({ field: MARKER });
            assert_eq!(
                show(PPPOE, json!({}), new),
                "~ x: another field: <redacted>"
            );
        }
        let rule = |more: Value| json!({"rules": [{"id": "1", "match": more}]});
        let deep = show(FILTER, rule(json!({})), rule(json!({ "key": MARKER })));
        assert_eq!(deep, "~ x.rules[1].match: another field: <redacted>");
        let nested = show(PPPOE, json!({"mtu": 1}), json!({"mtu": {"key": MARKER}}));
        assert_eq!(nested, "~ x.mtu: 1 -> <redacted>");
        let listed = show(DNS, json!({}), json!({"listen": [{"key": MARKER}]}));
        assert_eq!(listed, "+ x.listen: <redacted>");
        // An identity that is no name is not in a path.
        let named = show(
            FILTER,
            json!({}),
            json!({"rules": [{"id": "a]b", "action": 1}]}),
        );
        assert!(named.starts_with("+ x.rules[#1].id: "), "{named}");
        let unnamed = show(FILTER, json!({}), json!({"rules": [{"id": ""}]}));
        assert_eq!(unnamed, "+ x.rules[#1].id: \"\"");

        // An object or a list on one side, and something else on the other one or on both.
        let rules = |rules: Value| json!({ "rules": rules });
        let item = json!({"id": "1", "action": "drop"});
        for (old, new, expected) in [
            (json!([]), json!([MARKER]), "+ x.rules[#1]: <redacted>"),
            (json!([MARKER]), json!([]), "- x.rules[#1]: <redacted>"),
            (
                json!(["a"]),
                json!([MARKER]),
                "~ x.rules[#1]: <redacted> -> <redacted>",
            ),
            (
                json!([item]),
                json!([MARKER]),
                "~ x.rules[#1]: <redacted> -> <redacted>",
            ),
            (
                json!([item]),
                json!([item, [MARKER]]),
                "+ x.rules[#2]: <redacted>",
            ),
            (
                json!(MARKER),
                json!([item]),
                "~ x.rules: <redacted> -> <redacted>",
            ),
            (
                json!([item]),
                json!(MARKER),
                "~ x.rules: <redacted> -> <redacted>",
            ),
            (
                json!([]),
                json!({ "a": MARKER }),
                "~ x.rules: [] -> <redacted>",
            ),
        ] {
            assert_eq!(show(FILTER, rules(old), rules(new)), expected);
        }
        let zone = json!({"from_zone": "lan"});
        for (old, new, expected) in [
            (json!(MARKER), zone.clone(), "<redacted> -> <redacted>"),
            (zone, json!([MARKER]), "<redacted> -> <redacted>"),
            (json!({}), json!(MARKER), "{} -> <redacted>"),
        ] {
            let text = show(FILTER, rule(old), rule(new));
            assert_eq!(text, format!("~ x.rules[1].match: {expected}"));
        }
    }

    /// The full document uses every field of the schema.
    #[test]
    fn every_field_of_the_schema_is_shown() {
        fn all(value: &Value, names: &mut BTreeSet<String>) {
            for (name, value) in value.as_object().into_iter().flatten() {
                names.insert(name.clone());
                all(value, names);
            }
            value
                .as_array()
                .into_iter()
                .flatten()
                .for_each(|item| all(item, names));
        }
        let mut names = BTreeSet::new();
        let resources = full()["resources"].clone();
        resources
            .as_object()
            .unwrap()
            .values()
            .for_each(|section| all(section, &mut names));
        // Identities are in the paths, and the others have words of their own.
        for name in ["managed", "secret_ref", "id", "mac", "name", "address"] {
            assert!(names.remove(name), "{name}");
        }
        let mut empty = full();
        empty["resources"] = json!({});
        for text in [text(&empty, &full()), text(&full(), &empty)] {
            assert!(!text.contains(REDACTED), "{text}");
            for name in &names {
                let has = |end: char| text.contains(&format!(".{name}{end}"));
                assert!(has(':') || has('[') || has('.'), "{name}: {text}");
            }
        }
    }

    /// A text that ends somewhere could hide the rest.
    #[test]
    fn a_text_is_complete_or_there_is_none() {
        let hosts = |count: usize| {
            let hosts: Vec<_> = (0..count)
                .map(|n| json!({"name": format!("h{n}"), "addresses": ["192.0.2.1"]}))
                .collect();
            resources(&edited("/dns.resolver/host_overrides", json!(hosts)))
        };
        let show = |count, frame| between(&hosts(0), &hosts(count), frame).unwrap();
        let last = |count: usize| format!("[h{}].addresses: [\"192.0.2.1\"]", count - 1);
        for (frame, some, too_many) in [(FRAME, 1500, 4000), (256 * 1024, 800, 1500)] {
            let text = show(some, frame).unwrap();
            assert!(text.as_str().ends_with(&last(some)));
            let encoded = serde_json::to_string(&text).unwrap().len();
            assert!(encoded <= MAX_CHARS.min((frame / 2) as usize));
            assert_eq!(show(too_many, frame), None);
        }
        // To the byte.
        let text = |limit| {
            let mut lines = Lines::new(limit);
            lines.push('+', "x", "\u{e9}\"");
            lines.push('+', "y", "z");
            lines.finish()
        };
        let encoded = Value::from("+ x: \u{e9}\"\n+ y: z").to_string().len();
        assert!(text(encoded).is_some());
        assert_eq!(text(encoded - 1), None);
    }

    /// Any two documents that differ have different texts, also if only the order differs.
    #[test]
    fn another_document_has_another_text() {
        fn places(value: &Value, path: &str, found: &mut Vec<String>) {
            match value {
                Value::Object(map) => {
                    for (name, value) in map {
                        places(value, &format!("{path}/{name}"), found);
                    }
                }
                Value::Array(items) => {
                    found.push(path.to_owned());
                    for (at, value) in items.iter().enumerate() {
                        places(value, &format!("{path}/{at}"), found);
                    }
                }
                _ => {}
            }
        }
        let base = full();
        let mut lists = Vec::new();
        places(&base["resources"], "", &mut lists);
        let mut documents = vec![base.clone()];
        for place in &lists {
            let list = base["resources"].pointer(place).unwrap();
            let list = list.as_array().unwrap().clone();
            for at in 0..list.len() {
                let mut fewer = list.clone();
                let item = fewer.remove(at);
                for to in 0..list.len() {
                    let mut moved = fewer.clone();
                    moved.insert(to, item.clone());
                    documents.push(edited(place, json!(moved)));
                }
                documents.push(edited(place, json!(fewer)));
            }
        }
        // Some lists may not be empty.
        documents.retain(|doc| DesiredState::from_value(doc.clone()).is_ok());
        let mut texts: BTreeMap<String, String> = BTreeMap::new();
        for doc in documents {
            let same = texts.entry(text(&base, &doc)).or_insert(doc.to_string());
            assert_eq!(*same, doc.to_string());
        }
        assert!(texts.len() > 40, "{}", texts.len());
    }
}
