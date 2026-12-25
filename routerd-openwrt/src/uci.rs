//! `uci show`, without the secrets.
//!
//! UCI has PPPoE passwords and tunnel keys in the same files as everything else. Only the
//! values of the options in [`READABLE`] are kept. Of any other option only the name is
//! kept, so that nobody can take the section for a simpler one.

use std::collections::{BTreeMap, BTreeSet};

use crate::system::ProbeError;

const UCI: &str = "uci";

/// Package, section type, and the options whose values the adapter needs.
const READABLE: &[(&str, &str, &[&str])] = &[
    ("network", "interface", &["device", "mtu", "proto"]),
    ("firewall", "defaults", &["forward", "input", "output"]),
    (
        "firewall",
        "zone",
        &[
            "device", "enabled", "forward", "input", "masq", "name", "network", "output",
        ],
    ),
    ("firewall", "forwarding", &["dest", "enabled", "src"]),
    (
        "firewall",
        "redirect",
        &[
            "dest",
            "dest_ip",
            "dest_port",
            "enabled",
            "family",
            "name",
            "proto",
            "src",
            "src_dport",
            "target",
        ],
    ),
    (
        "dhcp",
        "dnsmasq",
        &[
            "dnssec",
            "domain",
            "filter_a",
            "filter_aaaa",
            "filterwin2k",
            "interface",
            "noresolv",
            "notinterface",
            "resolvfile",
            "server",
        ],
    ),
    (
        "dhcp",
        "dhcp",
        &[
            "dhcp_option",
            "dhcpv4",
            "ignore",
            "interface",
            "leasetime",
            "limit",
            "start",
        ],
    ),
    ("dhcp", "host", &["dns", "enable", "ip", "mac", "name"]),
    ("dhcp", "domain", &["ip", "name"]),
    ("dhcp", "odhcpd", &["maindhcp"]),
];

fn is_readable(package: &str, kind: &str, option: &str) -> bool {
    READABLE
        .iter()
        .any(|(p, k, options)| *p == package && *k == kind && options.contains(&option))
}

/// One section of a UCI package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UciSection {
    /// Its name, or `@type[index]` if it has none.
    pub name: String,
    /// `interface`, `zone`, `host` and so on.
    pub kind: String,
    values: BTreeMap<String, Vec<String>>,
    withheld: BTreeSet<String>,
}

impl UciSection {
    /// Values of a list, or the one of an option. Empty if it is not set or withheld.
    pub fn list(&self, option: &str) -> &[String] {
        self.values.get(option).map_or(&[], Vec::as_slice)
    }

    /// The value of an option that is no list.
    pub fn get(&self, option: &str) -> Option<&str> {
        match self.list(option) {
            [value] => Some(value),
            _ => None,
        }
    }

    /// OpenWrt accepts a list, or one option with spaces.
    pub(crate) fn words(&self, option: &str) -> impl Iterator<Item = &str> {
        self.list(option)
            .iter()
            .flat_map(|value| value.split_whitespace())
    }

    /// Names of all options, including those whose values are withheld.
    pub fn options(&self) -> impl Iterator<Item = &str> {
        self.values.keys().chain(&self.withheld).map(String::as_str)
    }

    /// Names of the options that are set, but whose values were not kept.
    pub fn withheld(&self) -> impl Iterator<Item = &str> {
        self.withheld.iter().map(String::as_str)
    }
}

/// The sections of a package in the order of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UciPackage {
    pub sections: Vec<UciSection>,
}

impl UciPackage {
    pub fn of_kind<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = &'a UciSection> {
        self.sections.iter().filter(move |s| s.kind == kind)
    }
}

fn malformed(what: &'static str) -> ProbeError {
    ProbeError::Malformed(UCI, what)
}

/// `'a' 'b'` up to the end of the line. A quote in a value is `'\''`, and a value can have
/// line breaks. Returns the values and the rest of the text.
fn values(text: &str) -> Option<(Vec<String>, &str)> {
    let mut found = Vec::new();
    let mut rest = text;
    loop {
        let mut value = String::new();
        rest = rest.strip_prefix('\'')?;
        loop {
            let (part, after) = rest.split_once('\'')?;
            value.push_str(part);
            match after.strip_prefix("\\''") {
                Some(after) => {
                    value.push('\'');
                    rest = after;
                }
                None => {
                    rest = after;
                    break;
                }
            }
        }
        found.push(value);
        if let Some(after) = rest.strip_prefix(' ') {
            rest = after;
        } else if rest.is_empty() {
            return Some((found, rest));
        } else {
            return Some((found, rest.strip_prefix('\n')?));
        }
    }
}

/// Everything `uci show` prints for one package.
pub(crate) fn package(name: &'static str, text: &str) -> Result<UciPackage, ProbeError> {
    let mut sections: Vec<UciSection> = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let (key, after) = rest
            .split_once('=')
            .ok_or(malformed("a line without a value"))?;
        let path = key
            .strip_prefix(name)
            .and_then(|key| key.strip_prefix('.'))
            .filter(|path| !path.contains(char::is_whitespace))
            .ok_or(malformed("a line of another package"))?;
        let Some((section, option)) = path.split_once('.') else {
            let (kind, after) = after
                .split_once('\n')
                .ok_or(malformed("a section that is cut off"))?;
            if kind.is_empty() || sections.iter().any(|s| s.name == path) {
                return Err(malformed("a section without a type, or twice"));
            }
            sections.push(UciSection {
                name: path.to_owned(),
                kind: kind.to_owned(),
                values: BTreeMap::new(),
                withheld: BTreeSet::new(),
            });
            rest = after;
            continue;
        };
        let (found, after) = values(after).ok_or(malformed("a value without its quotes"))?;
        let current = sections
            .last_mut()
            .filter(|current| current.name == section)
            .ok_or(malformed("an option outside of its section"))?;
        if current.options().any(|known| known == option) {
            return Err(malformed("an option that is set twice"));
        }
        if is_readable(name, &current.kind, option) {
            current.values.insert(option.to_owned(), found);
        } else {
            current.withheld.insert(option.to_owned());
        }
        rest = after;
    }
    if sections.is_empty() {
        // No router works without these packages, so this is no empty configuration.
        return Err(malformed("no sections"));
    }
    Ok(UciPackage { sections })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_lists_and_line_breaks() {
        let text = "firewall.@zone[0]=zone\n\
             firewall.@zone[0].name='it'\\''s\n= '\n\
             firewall.@zone[0].network='a' 'b c' ''\n\
             firewall.x=zone\n";
        let parsed = package("firewall", text).unwrap();
        let zone = &parsed.sections[0];
        assert_eq!(zone.get("name"), Some("it's\n= "));
        assert_eq!(zone.list("network"), ["a", "b c", ""]);
        assert_eq!(zone.get("network"), None);
        assert_eq!(zone.words("network").collect::<Vec<_>>(), ["a", "b", "c"]);
        assert_eq!(parsed.sections[1].name, "x");
        assert_eq!(parsed.of_kind("zone").count(), 2);
    }

    #[test]
    fn a_value_that_is_not_needed_is_not_kept() {
        let text = "network.wan=interface\nnetwork.wan.proto='pppoe'\n\
             network.wan.password='MARKER'\n";
        let parsed = package("network", text).unwrap();
        assert!(!format!("{parsed:?}").contains("MARKER"));
        let wan = &parsed.sections[0];
        assert_eq!(wan.withheld().collect::<Vec<_>>(), ["password"]);
        assert_eq!(wan.get("password"), None);
        assert_eq!(wan.options().collect::<Vec<_>>(), ["proto", "password"]);
    }

    #[test]
    fn damaged_output_is_an_error() {
        for text in [
            "",
            "\n",
            "uci: Entry not found\n",
            "network.lan",
            "network.lan=\n",
            "network.lan=interface",
            "dhcp.lan=dhcp\n",
            "network.lan.proto='static'\n",
            "network.lan=interface\nnetwork.wan.proto='static'\n",
            "network.lan=interface\nnetwork.lan=interface\n",
            "network.lan=interface\nnetwork.lan.proto=static\n",
            "network.lan=interface\nnetwork.lan.proto='static\n",
            "network.lan=interface\nnetwork.lan.proto='static'x\n",
            "network.lan=interface\nnetwork.lan.proto='a'\nnetwork.lan.proto='b'\n",
        ] {
            assert!(package("network", text).is_err(), "{text:?}");
        }
    }
}
