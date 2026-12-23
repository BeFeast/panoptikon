//! Session setup, version selection and authorization.
//!
//! routerd sends [`Hello`], Core answers with [`HelloAck`] (`welcome` on the
//! wire), routerd finishes with [`Ready`].

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::capabilities::CapabilityReport;
use crate::common::{ErrorCode, FrameLimit, ProtocolError, Revision, Text, Uuid};
use crate::decode::{present, unique, Wire};
use crate::telemetry::Status;

/// Protocol versions this crate implements.
pub const SUPPORTED_PROTOCOLS: &[ProtocolRange] = &[ProtocolRange {
    major: 1,
    min_minor: 0,
    max_minor: 0,
}];

const MAX_RANGES: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolVersion {
    pub major: u32,
    pub minor: u32,
}

impl fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// The minors of one major that a peer supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolRange {
    pub major: u32,
    pub min_minor: u32,
    pub max_minor: u32,
}

impl ProtocolRange {
    pub fn contains(&self, version: ProtocolVersion) -> bool {
        self.major == version.major && (self.min_minor..=self.max_minor).contains(&version.minor)
    }
}

fn check_ranges(ranges: &[ProtocolRange]) -> Result<(), ProtocolError> {
    let invalid = |path: String, message: &str| {
        Err(ProtocolError::at(ErrorCode::SchemaInvalid, path, message))
    };
    if ranges.len() > MAX_RANGES {
        return invalid(String::new(), "too many protocol ranges");
    }
    let mut majors = BTreeSet::new();
    for (i, range) in ranges.iter().enumerate() {
        if range.major == 0 || range.min_minor > range.max_minor {
            return invalid(format!("/{i}"), "invalid protocol range");
        }
        if !majors.insert(range.major) {
            return invalid(format!("/{i}/major"), "major listed twice");
        }
    }
    Ok(())
}

/// Check the versions a peer or a configuration offers. There must be at least one.
pub(crate) fn check_offer(ranges: &[ProtocolRange]) -> Result<(), ProtocolError> {
    if ranges.is_empty() {
        return Err(ProtocolError::at(
            ErrorCode::SchemaInvalid,
            "",
            "expected at least one item",
        ));
    }
    check_ranges(ranges)
}

/// Core's choice: the highest common major, then the lower of the highest minors.
///
/// There is no fallback to a lower major when the minors of the highest common one
/// do not meet. That case is an incompatible peer, like having no common major.
pub fn select_version(
    core: &[ProtocolRange],
    device: &[ProtocolRange],
) -> Result<ProtocolVersion, ProtocolError> {
    let unsupported = || {
        ProtocolError::new(
            ErrorCode::ProtocolUnsupported,
            "no protocol version is supported by both sides",
        )
    };
    let (c, d) = core
        .iter()
        .flat_map(|c| device.iter().map(move |d| (c, d)))
        .filter(|(c, d)| c.major == d.major)
        .max_by_key(|(c, _)| c.major)
        .ok_or_else(unsupported)?;
    let version = ProtocolVersion {
        major: c.major,
        minor: c.max_minor.min(d.max_minor),
    };
    if c.contains(version) && d.contains(version) {
        Ok(version)
    } else {
        Err(unsupported())
    }
}

/// routerd's check of the version Core selected. `minimum` comes from local policy.
pub fn verify_selection(
    selected: ProtocolVersion,
    supported: &[ProtocolRange],
    minimum: ProtocolVersion,
) -> Result<(), ProtocolError> {
    if selected >= minimum && supported.iter().any(|r| r.contains(selected)) {
        return Ok(());
    }
    Err(ProtocolError::new(
        ErrorCode::ProtocolUnsupported,
        format!("protocol {selected} is not accepted by this device"),
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClockState {
    Synced,
    Unsynced,
}

/// routerd to Core, first frame. The layout is frozen across majors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub device_id: Uuid,
    pub boot_id: Uuid,
    pub protocols: Vec<ProtocolRange>,
    pub max_frame_bytes: FrameLimit,
    pub clock_state: ClockState,
    pub software: Text<64>,
    pub revision: Revision,
}

impl Wire for Hello {
    fn validate(&self) -> Result<(), ProtocolError> {
        check_offer(&self.protocols).map_err(|e| e.within("/protocols"))?;
        self.revision.validate().map_err(|e| e.within("/revision"))
    }
}

/// Core to routerd, `welcome` on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelloAck {
    pub core_id: Uuid,
    /// Random per start of Core. Shows two running copies of one Core.
    pub core_instance_id: Uuid,
    pub protocol: ProtocolVersion,
    pub max_frame_bytes: FrameLimit,
}

impl Wire for HelloAck {}

/// routerd to Core. Requests are valid only after this frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ready {
    pub session_id: Uuid,
    #[serde(deserialize_with = "unique")]
    pub grants: Vec<Grant>,
    pub capabilities: CapabilityReport,
    pub status: Status,
}

impl Wire for Ready {
    fn validate(&self) -> Result<(), ProtocolError> {
        self.capabilities
            .validate()
            .map_err(|e| e.within("/capabilities"))?;
        self.status.validate().map_err(|e| e.within("/status"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseCode {
    BadFrame,
    PeerNotAuthorized,
    IdentityMismatch,
    ProtocolUnsupported,
    Superseded,
    PostApply,
    SlowConsumer,
    Shutdown,
    Timeout,
}

/// Either side. Open in both directions, because its layout is frozen across majors
/// and incompatible peers use it to say why they stop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Close {
    pub code: CloseCode,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub message: Option<Text<1024>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protocols: Vec<ProtocolRange>,
}

impl Wire for Close {
    fn validate(&self) -> Result<(), ProtocolError> {
        check_ranges(&self.protocols).map_err(|e| e.within("/protocols"))
    }
}

/// Permission of a principal in routerd's local policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grant {
    Observe,
    Plan,
    Change,
    Decide,
    Action,
    Identity,
}

/// Who sent a request, as established by the transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    Core(Uuid),
    /// UID 0 on the device's break-glass socket.
    LocalAdmin,
}

impl fmt::Display for Principal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Core(id) => write!(f, "core:{id}"),
            Self::LocalAdmin => f.write_str("local:admin"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    UnixSocket,
    MutualTls,
}

/// Result of authenticating a peer.
///
/// It has no serde implementation on purpose: it comes from the transport and from
/// local policy, never from a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthContext {
    pub principal: Principal,
    pub grants: BTreeSet<Grant>,
    /// For the audit journal. No decision depends on it.
    pub transport: Transport,
}

impl AuthContext {
    pub fn authorize(&self, required: Grant) -> Result<(), ProtocolError> {
        if self.grants.contains(&required) {
            return Ok(());
        }
        Err(ProtocolError::new(
            ErrorCode::GrantMissing,
            "the principal lacks the grant for this operation",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(major: u32, min_minor: u32, max_minor: u32) -> ProtocolRange {
        ProtocolRange {
            major,
            min_minor,
            max_minor,
        }
    }

    fn version(major: u32, minor: u32) -> ProtocolVersion {
        ProtocolVersion { major, minor }
    }

    #[test]
    fn selects_the_highest_common_version() {
        let core = [range(1, 0, 4), range(2, 0, 1)];
        for (device, expected) in [
            (vec![range(1, 0, 2)], Some(version(1, 2))),
            (vec![range(1, 0, 9)], Some(version(1, 4))),
            (vec![range(1, 0, 4), range(2, 0, 3)], Some(version(2, 1))),
            (vec![range(2, 0, 0), range(3, 0, 0)], Some(version(2, 0))),
            (vec![range(3, 0, 0)], None),
            (vec![range(1, 5, 6)], None),
            // No downgrade to 1.x when the highest common major does not fit.
            (vec![range(1, 0, 4), range(2, 2, 3)], None),
            (vec![], None),
        ] {
            let selected = select_version(&core, &device);
            assert_eq!(selected.as_ref().ok().copied(), expected, "{device:?}");
            if let Err(e) = selected {
                assert_eq!(e.code, ErrorCode::ProtocolUnsupported);
            }
        }
    }

    #[test]
    fn device_refuses_a_version_outside_its_range_or_below_its_minimum() {
        let supported = [range(1, 0, 3)];
        let minimum = version(1, 2);
        assert!(verify_selection(version(1, 2), &supported, minimum).is_ok());
        for bad in [version(1, 1), version(1, 4), version(2, 0), version(0, 9)] {
            let e = verify_selection(bad, &supported, minimum).unwrap_err();
            assert_eq!(e.code, ErrorCode::ProtocolUnsupported, "{bad}");
        }
    }

    #[test]
    fn grants_do_not_imply_each_other() {
        let auth = AuthContext {
            principal: Principal::LocalAdmin,
            grants: BTreeSet::from([Grant::Change]),
            transport: Transport::UnixSocket,
        };
        assert!(auth.authorize(Grant::Change).is_ok());
        for grant in [Grant::Observe, Grant::Decide, Grant::Identity] {
            let e = auth.authorize(grant).unwrap_err();
            assert_eq!(e.code, ErrorCode::GrantMissing);
        }
    }
}
