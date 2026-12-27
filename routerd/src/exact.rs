//! JSON files with one form only.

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

/// Read a file in which there is nothing that is not understood here, at any depth. An error does
/// not quote the file.
///
/// `what` is the name of the file in an error, and `writer` the one of what makes such files.
pub fn decode_exact<T: Wire + Serialize>(text: &[u8], what: &str, writer: &str) -> Result<T> {
    let failed = |error: ProtocolError| {
        // It can have the name of a field in the file, which can have control characters.
        let place = error.path().unwrap_or_default().escape_debug().to_string();
        anyhow!("this is not {what}: {} {place}", error.message)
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
