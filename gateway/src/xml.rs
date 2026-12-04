//! Small helpers over `roxmltree` and a strict per-element policy checker.
//!
//! pfSense booleans are element presence: `<dnssec></dnssec>` (or `<dnssec/>`)
//! means "on", absence means "off". Everything the importer does not know is
//! an error, so new pfSense features cannot slip through unnoticed.

use roxmltree::Node;

use crate::check::Issues;

pub type XNode<'a> = Node<'a, 'a>;

pub fn el<'a>(n: XNode<'a>, name: &str) -> Option<XNode<'a>> {
    n.children()
        .find(|c| c.is_element() && c.tag_name().name() == name)
}

pub fn els<'a>(n: XNode<'a>, name: &'a str) -> impl Iterator<Item = XNode<'a>> + 'a {
    n.children()
        .filter(move |c| c.is_element() && c.tag_name().name() == name)
}

pub fn elements<'a>(n: XNode<'a>) -> impl Iterator<Item = XNode<'a>> {
    n.children().filter(|c| c.is_element())
}

/// Concatenated, trimmed text content of a node (CDATA included).
pub fn node_text(n: XNode<'_>) -> String {
    n.children()
        .filter(|c| c.is_text())
        .filter_map(|c| c.text())
        .collect::<String>()
        .trim()
        .to_string()
}

/// Trimmed text of child `name`, empty when absent.
pub fn txt(n: XNode<'_>, name: &str) -> String {
    el(n, name).map(node_text).unwrap_or_default()
}

/// Non-empty trimmed text of child `name`.
pub fn opt_txt(n: XNode<'_>, name: &str) -> Option<String> {
    Some(txt(n, name)).filter(|s| !s.is_empty())
}

/// pfSense boolean: element present.
pub fn has(n: XNode<'_>, name: &str) -> bool {
    el(n, name).is_some()
}

/// No element children and no text.
pub fn is_blank(n: XNode<'_>) -> bool {
    elements(n).next().is_none() && node_text(n).is_empty()
}

/// What the importer does with a child element.
#[derive(Debug, Clone, Copy)]
pub enum P {
    /// Read by the importer; at most one occurrence.
    One,
    /// Read by the importer; may repeat.
    Many,
    /// Cosmetic or host administration; ignored.
    Ignore,
    /// Unsupported boolean feature: presence is an error.
    Flag,
    /// Unsupported value: any content is an error, empty is fine.
    Value,
    /// Unsupported secret (TSIG key, password): presence is an error; the
    /// value is never formatted into a message.
    Secret,
    /// Tunable that must keep one of these values (`""` = empty/absent).
    Default(&'static [&'static str]),
}

/// Check every element child of `n` against `table`. In non-strict mode,
/// children missing from the table are ignored instead of rejected.
pub fn check_children(
    n: XNode<'_>,
    path: &str,
    table: &[(&str, P)],
    strict: bool,
    issues: &mut Issues,
) {
    let mut seen: Vec<&str> = Vec::new();
    for c in elements(n) {
        let name = c.tag_name().name();
        let Some((_, policy)) = table.iter().find(|(k, _)| *k == name) else {
            if strict {
                issues.error(format!(
                    "{path}/{name}: element not understood by the importer"
                ));
            }
            continue;
        };
        match policy {
            P::One => {
                if seen.contains(&name) {
                    issues.error(format!("{path}/{name}: appears more than once"));
                }
                seen.push(name);
            }
            P::Many | P::Ignore => {}
            P::Flag => issues.error(format!("{path}/{name}: unsupported feature is enabled")),
            P::Value => {
                if !is_blank(c) {
                    issues.error(format!(
                        "{path}/{name}: unsupported setting is in use ({})",
                        preview(c)
                    ));
                }
            }
            P::Secret => {
                if !is_blank(c) {
                    issues.error(format!(
                        "{path}/{name}: unsupported secret is set (value not shown)"
                    ));
                }
            }
            P::Default(allowed) => {
                let v = node_text(c);
                if elements(c).next().is_some() || !allowed.contains(&v.as_str()) {
                    issues.error(format!(
                        "{path}/{name}: value {v:?} is not supported (supported: {})",
                        allowed
                            .iter()
                            .map(|a| format!("{a:?}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
            }
        }
    }
}

/// Short description of an element's content for error messages. Never
/// prints text of elements that may hold secrets.
fn preview(n: XNode<'_>) -> String {
    // Never echo anything that may be a credential, whatever the policy.
    let lname = n.tag_name().name().to_ascii_lowercase();
    if [
        "key",
        "pass",
        "secret",
        "psk",
        "token",
        "community",
        "cert",
        "prv",
    ]
    .iter()
    .any(|w| lname.contains(w))
    {
        return "value not shown".to_string();
    }
    let kids: Vec<&str> = elements(n).map(|c| c.tag_name().name()).collect();
    if !kids.is_empty() {
        let mut k = kids;
        k.dedup();
        return format!("contains <{}>", k.join(">, <"));
    }
    let t = node_text(n);
    if t.len() > 40 {
        format!(
            "{:?}...",
            &t[..t.char_indices().nth(40).map_or(t.len(), |(i, _)| i)]
        )
    } else {
        format!("{t:?}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policies() {
        let doc = roxmltree::Document::parse(
            "<r><a>1</a><a>2</a><f/><v></v><w>x</w><d>4</d><z/><m/><m/></r>",
        )
        .unwrap();
        let mut i = Issues::default();
        check_children(
            doc.root_element(),
            "r",
            &[
                ("a", P::One),
                ("f", P::Flag),
                ("v", P::Value),
                ("w", P::Value),
                ("d", P::Default(&["", "4"])),
                ("m", P::Many),
            ],
            true,
            &mut i,
        );
        // a twice, f present, w non-empty, z unknown
        assert_eq!(i.errors.len(), 4, "{:?}", i.errors);
        let mut lax = Issues::default();
        check_children(doc.root_element(), "r", &[("a", P::Many)], false, &mut lax);
        assert!(lax.errors.is_empty());
    }

    #[test]
    fn presence_booleans_and_cdata() {
        let doc = roxmltree::Document::parse("<r><on></on><t><![CDATA[ hi ]]></t></r>").unwrap();
        let r = doc.root_element();
        assert!(has(r, "on"));
        assert!(!has(r, "off"));
        assert_eq!(txt(r, "t"), "hi");
        assert_eq!(opt_txt(r, "on"), None);
    }
}
