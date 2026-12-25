//! What one device can do, and the check of a document against it.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::common::{CapabilityId, ErrorCode, ProtocolError, Sha256};
use crate::decode::{present, unique, Wire};
use crate::desired_state::DesiredState;
use crate::transaction::EvidenceType;

/// Adapter family. Open, because a new adapter must not break an older Core.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum BackendKind {
    /// `linux_netlink`
    NativeLinux,
    /// `openwrt_uci`
    OpenWrtUci,
    /// `simulator`
    Simulator,
    Other(String),
}

impl From<String> for BackendKind {
    fn from(name: String) -> Self {
        match name.as_str() {
            "linux_netlink" => Self::NativeLinux,
            "openwrt_uci" => Self::OpenWrtUci,
            "simulator" => Self::Simulator,
            _ => Self::Other(name),
        }
    }
}

impl From<BackendKind> for String {
    fn from(kind: BackendKind) -> Self {
        match kind {
            BackendKind::NativeLinux => "linux_netlink".to_owned(),
            BackendKind::OpenWrtUci => "openwrt_uci".to_owned(),
            BackendKind::Simulator => "simulator".to_owned(),
            BackendKind::Other(name) => name,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backend {
    pub family: BackendKind,
    pub adapter_version: String,
    pub arch: String,
    pub os: String,
    pub kernel: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    None,
    Read,
    Write,
}

/// What an apply interrupts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disruption {
    None,
    Sessions,
    Link,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceCapability {
    pub id: CapabilityId,
    pub access: Access,
    #[serde(deserialize_with = "unique")]
    pub features: Vec<CapabilityId>,
    pub constraints: BTreeMap<String, i64>,
    pub disruption: Disruption,
    /// Why access is reduced on this device.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub reason: Option<String>,
}

/// Event that a pending revert survives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevertSurvives {
    CoreCrash,
    RouterdCrash,
    Reboot,
    PowerLoss,
}

impl RevertSurvives {
    pub const ALL: [Self; 4] = [
        Self::CoreCrash,
        Self::RouterdCrash,
        Self::Reboot,
        Self::PowerLoss,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutOfBand {
    Serial,
    HypervisorConsole,
    LocalConsole,
    Failsafe,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recovery {
    #[serde(deserialize_with = "unique")]
    pub revert_survives: Vec<RevertSurvives>,
    pub out_of_band: Vec<OutOfBand>,
    /// Evidence types the device can check.
    pub confirm_evidence: Vec<EvidenceType>,
    pub watchdog: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmWindow {
    pub min: u32,
    pub default: u32,
    pub max: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub max_frame_bytes: u32,
    pub confirm_window_seconds: ConfirmWindow,
    pub event_buffer_bytes: u64,
    pub sample_buffer_bytes: u64,
    pub generations_kept: u32,
    pub max_open_transactions: u32,
}

/// The `Capabilities` object. routerd builds it from probes, Core only reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityReport {
    /// Over this object without `digest`.
    pub digest: Sha256,
    pub backend: Backend,
    #[serde(deserialize_with = "unique")]
    pub desired_state_schemas: Vec<String>,
    /// Open strings: Core ignores operations it does not know.
    #[serde(deserialize_with = "unique")]
    pub operations: Vec<String>,
    pub resources: Vec<ResourceCapability>,
    pub recovery: Recovery,
    pub limits: Limits,
}

impl Wire for CapabilityReport {
    fn validate(&self) -> Result<(), ProtocolError> {
        let invalid = |path: &str, message: &str| {
            Err(ProtocolError::at(ErrorCode::SchemaInvalid, path, message))
        };

        let mut ids = BTreeSet::new();
        if !self.resources.iter().all(|r| ids.insert(&r.id)) {
            return invalid("/resources", "resource listed twice");
        }
        let writes = self.operations.iter().any(|op| op.starts_with("tx."))
            || self.resources.iter().any(|r| r.access == Access::Write);
        let safe = RevertSurvives::ALL
            .iter()
            .all(|event| self.recovery.revert_survives.contains(event));
        if writes && !safe {
            return invalid(
                "/recovery/revert_survives",
                "write access needs a revert that survives every listed event",
            );
        }
        let window = self.limits.confirm_window_seconds;
        if !(window.min <= window.default && window.default <= window.max) {
            return invalid("/limits/confirm_window_seconds", "bounds are not in order");
        }
        if self.limits.generations_kept < 5 {
            return invalid("/limits/generations_kept", "must be at least 5");
        }
        if self.limits.max_open_transactions != 1 {
            return invalid("/limits/max_open_transactions", "must be 1");
        }
        Ok(())
    }
}

impl CapabilityReport {
    pub fn resource(&self, id: &str) -> Option<&ResourceCapability> {
        self.resources.iter().find(|r| r.id.as_str() == id)
    }

    pub fn supports_operation(&self, name: &str) -> bool {
        self.operations.iter().any(|op| op == name)
    }

    /// An ID is a resource, or a resource and one of its features joined by a dot.
    fn offers(&self, id: &str) -> bool {
        self.resources
            .iter()
            .filter(|r| r.access != Access::None)
            .any(|r| {
                id == r.id.as_str()
                    || id
                        .strip_prefix(r.id.as_str())
                        .and_then(|rest| rest.strip_prefix('.'))
                        .is_some_and(|feature| r.features.iter().any(|f| f.as_str() == feature))
            })
    }

    /// Refuse a document this device cannot carry out completely.
    ///
    /// routerd runs this before it allocates a generation and again before the
    /// apply. Core runs it to avoid offering what will be refused. Constraints with
    /// names this crate does not know are left to the adapter's validator.
    pub fn check_desired_state(&self, state: &DesiredState) -> Result<(), ProtocolError> {
        let schema = state.schema.as_str();
        if !self.desired_state_schemas.iter().any(|s| s == schema) {
            return Err(ProtocolError::at(
                ErrorCode::SchemaUnsupported,
                "/schema",
                "the device does not support this desired-state schema",
            ));
        }

        let mut missing: BTreeSet<CapabilityId> = state
            .requires
            .iter()
            .filter(|id| !self.offers(id.as_str()))
            .cloned()
            .collect();
        for usage in state.resources.usage() {
            let resource = self.resource(usage.kind.as_str());
            if !resource.is_some_and(|r| r.access == Access::Write) {
                missing.insert(CapabilityId::new(usage.kind.as_str())?);
                continue;
            }
            for feature in &usage.features {
                let id = format!("{}.{feature}", usage.kind.as_str());
                if !self.offers(&id) {
                    missing.insert(CapabilityId::new(id)?);
                }
            }
            for (constraint, used) in &usage.counts {
                let limit = resource.and_then(|r| r.constraints.get(*constraint));
                if limit.is_some_and(|max| i64::try_from(*used).map_or(true, |used| used > *max)) {
                    missing.insert(CapabilityId::new(format!(
                        "{}.{constraint}",
                        usage.kind.as_str()
                    ))?);
                }
            }
        }
        if !missing.is_empty() {
            return Err(ProtocolError::capabilities_missing(missing));
        }

        // A missing section could mean "empty", "unchanged" or "unmanaged", so it is
        // refused. That includes resources the v1 schema has no section for.
        for resource in &self.resources {
            if resource.access == Access::Write && !state.resources.contains(resource.id.as_str()) {
                return Err(ProtocolError::at(
                    ErrorCode::SchemaInvalid,
                    format!("/resources/{}", resource.id),
                    "every writable resource needs a section, managed or not",
                ));
            }
        }
        Ok(())
    }

    /// Check a requested confirm window against the bounds of this device.
    pub fn check_confirm_window(&self, seconds: u32) -> Result<(), ProtocolError> {
        let window = self.limits.confirm_window_seconds;
        if (window.min..=window.max).contains(&seconds) {
            return Ok(());
        }
        Err(ProtocolError::at(
            ErrorCode::ConfirmWindowOutOfRange,
            "/confirm_window_seconds",
            format!("expected {} to {} seconds", window.min, window.max),
        ))
    }
}
