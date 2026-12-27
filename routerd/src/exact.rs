//! JSON files with one form only, and text of others for a terminal.

use std::fmt::{self, Write as _};

use anyhow::{anyhow, ensure, Result};
use routerd_engine::canonical::to_canonical;
use routerd_protocol::{ProtocolError, Wire};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Any JSON in which no object has a field twice.
#[derive(Deserialize)]
#[serde(transparent)]
struct Raw(Value);

impl Wire for Raw {}

/// Text of somebody else for a terminal. Everything but printable ASCII is escaped: control
/// characters, line ends, marks that change the direction, and letters that look like others.
pub struct Shown<'a>(pub &'a str);

impl fmt::Display for Shown<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for c in self.0.chars() {
            match c {
                '\\' => f.write_str("\\\\")?,
                ' '..='~' => f.write_char(c)?,
                _ => write!(f, "{}", c.escape_unicode())?,
            }
        }
        Ok(())
    }
}

/// Read a file in which there is nothing that is not understood here, at any depth. An error does
/// not quote the file.
///
/// `what` is the name of the file in an error, and `writer` the one of what makes such files.
pub fn decode_exact<T: Wire + Serialize>(text: &[u8], what: &str, writer: &str) -> Result<T> {
    let failed = |error: ProtocolError| {
        // Both can have the name of a field in the file.
        let message = Shown(&error.message);
        match error.path() {
            Some(place) if !place.is_empty() => {
                anyhow!("this is not {what}: {message} at {}", Shown(place))
            }
            _ => anyhow!("this is not {what}: {message}"),
        }
    };
    let Raw(raw) = Raw::decode(text).map_err(failed)?;
    ensure!(raw.is_object(), "this is not {what}: expected an object");
    let decoded = T::from_value(raw.clone()).map_err(failed)?;
    // For serde an array with the fields in their order is a struct too, and some structs of
    // the contract let unknown fields pass.
    ensure!(
        to_canonical(&raw).ok() == Some(to_canonical(&decoded)?),
        "this is not {what}: some of it has another form than {writer}"
    );
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use routerd_protocol::ErrorCode;

    use super::*;

    const HOSTILE: &str = "\u{1b}[2J\r\n\u{202e}\u{7f}\u{9b}\u{430}\\";
    const ESCAPED: &str = "\\u{1b}[2J\\u{d}\\u{a}\\u{202e}\\u{7f}\\u{9b}\\u{430}\\\\";

    /// Has what is in the file in its error, as a nested decoder can.
    #[derive(Debug, Serialize, Deserialize)]
    struct Quoting {
        message: String,
        path: Option<String>,
    }

    impl Wire for Quoting {
        fn validate(&self) -> Result<(), ProtocolError> {
            Err(match &self.path {
                Some(path) => ProtocolError::at(ErrorCode::SchemaInvalid, path, &self.message),
                None => ProtocolError::new(ErrorCode::SchemaInvalid, &self.message),
            })
        }
    }

    #[test]
    fn the_message_and_the_place_of_an_error_are_escaped() {
        let error = |message: &str, path: Option<&str>| {
            let text = serde_json::json!({"message": message, "path": path}).to_string();
            let error = decode_exact::<Quoting>(text.as_bytes(), "a test", "this test");
            error.unwrap_err().to_string()
        };
        let what = "this is not a test: ";
        assert_eq!(error(HOSTILE, None), format!("{what}{ESCAPED}"));
        assert_eq!(error("x", Some(HOSTILE)), format!("{what}x at {ESCAPED}"));
        assert_eq!(error("x", Some("")), format!("{what}x"));
    }
}
