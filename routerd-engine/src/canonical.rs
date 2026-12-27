//! Canonical JSON (RFC 8785) and the digests over it.

use std::fmt::Write;

use routerd_protocol::common::{Sha256, MAX_SAFE_INTEGER};
use routerd_protocol::{ErrorCode, ProtocolError};
use serde::Serialize;
use serde_json::Value;
use sha2::Digest;

fn internal(message: &str) -> ProtocolError {
    ProtocolError::new(ErrorCode::Internal, message)
}

/// Canonical text of a value.
///
/// Contract documents contain integers only. A fraction, or an integer that not every
/// JSON implementation represents exactly, is an error and never a guess.
pub fn to_canonical(value: &impl Serialize) -> Result<String, ProtocolError> {
    let value = serde_json::to_value(value).map_err(|_| internal("the value does not encode"))?;
    let mut out = String::new();
    write_value(&mut out, &value)?;
    Ok(out)
}

/// SHA-256 over the canonical form.
pub fn digest(value: &impl Serialize) -> Result<Sha256, ProtocolError> {
    sha256(to_canonical(value)?.as_bytes())
}

/// SHA-256 over bytes as they are.
pub(crate) fn sha256(bytes: &[u8]) -> Result<Sha256, ProtocolError> {
    let mut hex = String::with_capacity(64);
    for byte in sha2::Sha256::digest(bytes) {
        write!(hex, "{byte:02x}").map_err(|_| internal("the digest does not format"))?;
    }
    Sha256::new(hex)
}

fn write_string(out: &mut String, text: &str) -> Result<(), ProtocolError> {
    // serde_json escapes exactly what RFC 8785 asks for.
    out.push_str(&serde_json::to_string(text).map_err(|_| internal("the text does not encode"))?);
    Ok(())
}

fn write_value(out: &mut String, value: &Value) -> Result<(), ProtocolError> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            let safe = n.as_u64().is_some_and(|n| n <= MAX_SAFE_INTEGER)
                || n.as_i64()
                    .is_some_and(|n| n.unsigned_abs() <= MAX_SAFE_INTEGER);
            if !safe {
                return Err(internal("the value has a number without a canonical form"));
            }
            out.push_str(&n.to_string());
        }
        Value::String(s) => write_string(out, s)?,
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_value(out, item)?;
            }
            out.push(']');
        }
        Value::Object(fields) => {
            // Sorted here, because the map order depends on a serde_json feature that
            // any crate of the build can switch on. RFC 8785 compares UTF-16 units.
            let mut fields: Vec<_> = fields.iter().collect();
            fields.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            out.push('{');
            for (i, (key, item)) in fields.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(out, key)?;
                out.push(':');
                write_value(out, item)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keys_are_sorted_by_utf16_units_at_every_level() {
        // U+FB33 sorts before U+1F600 by code point and after it in UTF-16.
        let value = json!({"\u{fb33}": 1, "\u{1f600}": 2, "b": {"z": [], "a": null}, "a": true});
        assert_eq!(
            to_canonical(&value).unwrap(),
            "{\"a\":true,\"b\":{\"a\":null,\"z\":[]},\"\u{1f600}\":2,\"\u{fb33}\":1}"
        );
    }

    #[test]
    fn strings_use_the_short_escapes() {
        assert_eq!(
            to_canonical(&json!("\u{8}\t\n\u{c}\r\"\\/\u{1}\u{7f}é")).unwrap(),
            "\"\\b\\t\\n\\f\\r\\\"\\\\/\\u0001\u{7f}é\""
        );
    }

    #[test]
    fn numbers_without_a_canonical_form_are_refused() {
        for bad in [json!(1.5), json!(1u64 << 53), json!(-(1i64 << 53))] {
            assert_eq!(to_canonical(&bad).unwrap_err().code, ErrorCode::Internal);
        }
        assert_eq!(to_canonical(&json!([-7, 0, 42])).unwrap(), "[-7,0,42]");
    }

    #[test]
    fn digest_matches_a_known_vector() {
        // printf '{}' | sha256sum
        assert_eq!(
            digest(&json!({})).unwrap().as_str(),
            "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
        );
    }
}
