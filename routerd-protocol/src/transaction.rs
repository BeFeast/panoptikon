//! Plan, stage, apply, confirm and revert.
//!
//! The device owns every decision. These types carry requests and results, and the
//! checks here are the ones that need no store, clock or key.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capabilities::Disruption;
use crate::common::{
    Actor, CapabilityId, Challenge, ErrorCode, Generation, Ip, Label, Port, ProtocolError,
    Revision, Sha256, Text, Uuid,
};
use crate::decode::{nullable, present, Wire};
use crate::desired_state::DesiredState;
use crate::handshake::Principal;

fn invalid(path: impl Into<String>, message: &str) -> ProtocolError {
    ProtocolError::at(ErrorCode::SchemaInvalid, path, message)
}

/// On the wire `applied-pending` is `applied_pending`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransactionState {
    /// Every transaction starts here.
    Staged,
    Validated,
    AppliedPending,
    Confirmed,
    Reverted,
    Failed,
}

/// A step the state machine does not have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a transaction cannot go from {from:?} to {to:?}")]
pub struct InvalidTransition {
    pub from: TransactionState,
    pub to: TransactionState,
}

impl From<InvalidTransition> for ProtocolError {
    fn from(e: InvalidTransition) -> Self {
        use TransactionState as S;
        let code = match (e.from, e.to) {
            (from, _) if from.is_decided() => ErrorCode::TransactionDecided,
            (_, S::Confirmed) => ErrorCode::ConfirmNotReady,
            // `tx.apply` while validation still runs.
            (S::Staged, S::AppliedPending) => ErrorCode::Busy,
            // No request asks for the remaining steps, so the engine is at fault.
            _ => ErrorCode::Internal,
        };
        Self::new(code, e.to_string())
    }
}

impl TransactionState {
    pub const ALL: [Self; 6] = [
        Self::Staged,
        Self::Validated,
        Self::AppliedPending,
        Self::Confirmed,
        Self::Reverted,
        Self::Failed,
    ];

    /// Confirmed, reverted and failed are final.
    pub fn is_decided(self) -> bool {
        matches!(self, Self::Confirmed | Self::Reverted | Self::Failed)
    }

    pub fn transition_to(self, to: Self) -> Result<Self, InvalidTransition> {
        use TransactionState as S;
        match (self, to) {
            (S::Staged, S::Validated | S::Failed)
            | (S::Validated, S::AppliedPending | S::Reverted | S::Failed)
            | (S::AppliedPending, S::Confirmed | S::Reverted | S::Failed) => Ok(to),
            _ => Err(InvalidTransition { from: self, to }),
        }
    }
}

/// Phase inside `applied_pending`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Applying,
    Applied,
    Reverting,
}

/// Computed by routerd from the compiled difference. Core cannot set it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskClass {
    Low,
    High,
}

/// Where the wanted configuration comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawDesiredSource", into = "RawDesiredSource")]
pub enum DesiredSource {
    Document {
        state: Box<DesiredState>,
        /// Core's digest of the document. Not verified in this crate.
        digest: Sha256,
    },
    /// Stage a copy of a stored generation. Generation 0 has no document.
    Restore(Generation),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDesiredSource {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    state: Option<Box<DesiredState>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    digest: Option<Sha256>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    restore_generation: Option<Generation>,
}

impl TryFrom<RawDesiredSource> for DesiredSource {
    type Error = &'static str;

    fn try_from(raw: RawDesiredSource) -> Result<Self, Self::Error> {
        match (raw.state, raw.digest, raw.restore_generation) {
            (Some(state), Some(digest), None) => Ok(Self::Document { state, digest }),
            (None, None, Some(generation)) if generation > Generation::MIN => {
                Ok(Self::Restore(generation))
            }
            _ => Err("expected state with digest, or restore_generation of at least 1"),
        }
    }
}

impl From<DesiredSource> for RawDesiredSource {
    fn from(source: DesiredSource) -> Self {
        match source {
            DesiredSource::Document { state, digest } => Self {
                state: Some(state),
                digest: Some(digest),
                restore_generation: None,
            },
            DesiredSource::Restore(generation) => Self {
                state: None,
                digest: None,
                restore_generation: Some(generation),
            },
        }
    }
}

fn precheck_desired(params: &Value) -> Result<(), ProtocolError> {
    match params.pointer("/desired/state") {
        Some(state) => DesiredState::precheck(state).map_err(|e| e.within("/desired/state")),
        None => Ok(()),
    }
}

fn validate_desired(expected: &Revision, desired: &DesiredSource) -> Result<(), ProtocolError> {
    expected.validate().map_err(|e| e.within("/expected"))?;
    match desired {
        DesiredSource::Document { state, .. } => {
            state.validate().map_err(|e| e.within("/desired/state"))
        }
        DesiredSource::Restore(_) => Ok(()),
    }
}

/// Parameters of `config.plan`. Validates and compares, allocates nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigPlan {
    pub expected: Revision,
    pub desired: DesiredSource,
}

impl Wire for ConfigPlan {
    fn precheck(value: &Value) -> Result<(), ProtocolError> {
        precheck_desired(value)
    }
    fn validate(&self) -> Result<(), ProtocolError> {
        validate_desired(&self.expected, &self.desired)
    }
}

/// Parameters of `tx.stage`. Persists a candidate and validates it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigStage {
    /// Created and stored by Core before it sends the request.
    pub transaction_id: Uuid,
    pub expected: Revision,
    pub desired: DesiredSource,
    /// The drift the operator saw and accepts to overwrite.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub drift_digest: Option<Sha256>,
    pub actor: Actor,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub comment: Option<Label>,
}

impl Wire for ConfigStage {
    fn precheck(value: &Value) -> Result<(), ProtocolError> {
        precheck_desired(value)
    }
    fn validate(&self) -> Result<(), ProtocolError> {
        validate_desired(&self.expected, &self.desired)
    }
}

bounded_int!(
    /// Time the device waits for a confirm. A device may allow less.
    ConfirmWindowSeconds, u32, 10, 1800
);

/// Parameters of `tx.apply`. The revert is armed before the first change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigApply {
    pub transaction_id: Uuid,
    pub generation: Generation,
    pub plan_digest: Sha256,
    pub confirm_window_seconds: ConfirmWindowSeconds,
    pub actor: Actor,
    /// Signed over an `apply` statement. It never counts as a confirm.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub approval: Option<Approval>,
}

impl Wire for ConfigApply {
    fn validate(&self) -> Result<(), ProtocolError> {
        match &self.approval {
            Some(approval) => approval.validate().map_err(|e| e.within("/approval")),
            None => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalScheme {
    Ed25519,
    Webauthn,
}

string_type!(
    /// Signature in a printable encoding. The verifier decodes it.
    Signature,
    |s| (1..=1024).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_graphic()),
    "1 to 1024 printable ASCII characters"
);

/// Signature by an approver key enrolled on the device, which Core does not hold.
///
/// Decoding proves the shape only. routerd builds the [`ApprovalStatement`] from its
/// own state and verifies the signature against that.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub key_id: Sha256,
    pub scheme: ApprovalScheme,
    pub signature: Signature,
    /// WebAuthn only.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub authenticator_data: Option<Text<1024>>,
    /// WebAuthn only.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub client_data: Option<Text<2048>>,
}

impl Wire for Approval {
    fn validate(&self) -> Result<(), ProtocolError> {
        let extra = [
            self.authenticator_data.is_some(),
            self.client_data.is_some(),
        ];
        let fits = match self.scheme {
            ApprovalScheme::Ed25519 => extra == [false, false],
            ApprovalScheme::Webauthn => extra == [true, true],
        };
        if fits {
            return Ok(());
        }
        Err(ProtocolError::at(
            ErrorCode::ApprovalInvalid,
            "/scheme",
            "authenticator_data and client_data belong to webauthn, which needs both",
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalPurpose {
    #[serde(rename = "panoptikon-routerd/confirm/v1")]
    Confirm,
    #[serde(rename = "panoptikon-routerd/apply/v1")]
    Apply,
}

/// What an approver signs, as canonical JSON (RFC 8785).
///
/// The device, boot, transaction and challenge inside make a signature useless
/// anywhere else. No request carries a statement, because routerd must not believe
/// one that Core sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalStatement {
    pub purpose: ApprovalPurpose,
    pub device_id: Uuid,
    pub store_epoch: Uuid,
    pub boot_id: Uuid,
    pub transaction_id: Uuid,
    pub generation: Generation,
    pub base_generation: Generation,
    pub document_digest: Sha256,
    pub plan_digest: Sha256,
    pub challenge: Challenge,
}

impl Wire for ApprovalStatement {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceType {
    /// The call came from UID 0 on the device.
    Local,
    /// An approver key signed the change.
    OperatorSigned,
    /// Core says that an operator confirmed. A compromised Core can say so too.
    Operator,
    /// routerd's own measurements.
    HealthPolicy,
}

/// The socket that carried the operator's confirm on a co-located Gateway, as Core
/// reports it. routerd looks the socket up and does not take this on trust.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathEvidence {
    pub local_address: Ip,
    pub local_port: Port,
    pub peer_address: Ip,
    /// Boot-relative time the connection was accepted.
    pub accepted_boot_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmEvidence {
    #[serde(rename = "type")]
    pub kind: EvidenceType,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub policy_id: Option<CapabilityId>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub approval: Option<Approval>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub path: Option<PathEvidence>,
}

impl Wire for ConfirmEvidence {
    fn validate(&self) -> Result<(), ProtocolError> {
        match (&self.approval, self.kind) {
            (Some(approval), EvidenceType::OperatorSigned) => {
                approval.validate().map_err(|e| e.within("/approval"))?;
            }
            (None, EvidenceType::OperatorSigned) => {
                return Err(ProtocolError::at(
                    ErrorCode::EvidenceInsufficient,
                    "/approval",
                    "operator_signed needs an approval",
                ));
            }
            (Some(_), _) => {
                return Err(invalid("/approval", "only operator_signed has an approval"));
            }
            (None, _) => {}
        }
        if self.policy_id.is_some() && self.kind != EvidenceType::HealthPolicy {
            return Err(invalid("/policy_id", "only health_policy has a policy_id"));
        }
        Ok(())
    }
}

/// Parameters of `tx.confirm`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigConfirm {
    pub transaction_id: Uuid,
    pub generation: Generation,
    /// Shown only in a session opened after the apply finished.
    pub confirm_challenge: Challenge,
    pub evidence: Vec<ConfirmEvidence>,
    pub actor: Actor,
}

impl Wire for ConfigConfirm {
    fn validate(&self) -> Result<(), ProtocolError> {
        if self.evidence.is_empty() {
            return Err(ProtocolError::at(
                ErrorCode::EvidenceInsufficient,
                "/evidence",
                "a confirm needs evidence",
            ));
        }
        for (i, evidence) in self.evidence.iter().enumerate() {
            evidence
                .validate()
                .map_err(|e| e.within(&format!("/evidence/{i}")))?;
        }
        Ok(())
    }
}

impl ConfigConfirm {
    /// Refuse a confirm that cannot succeed, before any cryptography or path lookup.
    ///
    /// `Ok` is **not** permission to confirm. routerd must still verify the approval
    /// signature, the path evidence, the boot, its own deadline and the drift, all
    /// under the lock it shares with the guard. `challenge` is the one routerd
    /// issued for the transaction.
    pub fn check_preconditions(
        &self,
        transaction: &TransactionStatus,
        challenge: &Challenge,
        principal: &Principal,
    ) -> Result<(), ProtocolError> {
        let refuse = |code, message: &str| Err(ProtocolError::new(code, message));

        self.validate()?;
        if self.transaction_id != transaction.transaction_id {
            return refuse(ErrorCode::TransactionUnknown, "not the open transaction");
        }
        if self.generation != transaction.generation {
            return refuse(
                ErrorCode::StaleGeneration,
                "the transaction has another generation",
            );
        }
        transaction
            .state
            .transition_to(TransactionState::Confirmed)?;
        if transaction.phase != Some(Phase::Applied) || !transaction.applied {
            return refuse(ErrorCode::ConfirmNotReady, "the apply has not finished");
        }
        if transaction.remaining_ms.unwrap_or(0) == 0 {
            return refuse(ErrorCode::TransactionExpired, "the confirm window is over");
        }
        if self.confirm_challenge != *challenge {
            return refuse(
                ErrorCode::ConfirmChallengeInvalid,
                "not the challenge of this apply",
            );
        }
        if self
            .evidence
            .iter()
            .any(|e| transaction.accepts(e.kind, principal))
        {
            return Ok(());
        }
        refuse(
            ErrorCode::EvidenceInsufficient,
            "none of the evidence is accepted for this transaction",
        )
    }
}

/// Parameters of `tx.revert`. Going back needs no approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigRevert {
    pub transaction_id: Uuid,
    pub generation: Generation,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub comment: Option<Label>,
    pub actor: Actor,
}

impl Wire for ConfigRevert {}

/// Parameters of `tx.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransactionRef {
    pub transaction_id: Uuid,
}

impl Wire for TransactionRef {}

/// Effect outside the device that a revert does not undo, such as a DHCP lease.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalEffect {
    pub resource: CapabilityId,
    pub summary: String,
}

/// Result of one health check, for the operator and the health policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthCheck {
    pub name: CapabilityId,
    pub passed: bool,
    /// Result just before the apply. A check that failed already is no regression.
    pub passed_before: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AffectedResource {
    pub resource: CapabilityId,
    pub disruption: Disruption,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub summary: Option<String>,
}

/// Signature by the device's own key, checked by a standalone signer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSignature {
    pub key_id: Sha256,
    pub signature: Signature,
}

/// The `Plan` object, result of `config.plan`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanReport {
    /// Over base revision, document digest, capability digest and what this plan says about the
    /// change: `affected`, `risk`, `management_touched`, `external_effects` and `state_diff`.
    pub plan_digest: Sha256,
    pub capability_digest: Sha256,
    pub base: Revision,
    pub valid: bool,
    pub no_change: bool,
    pub affected: Vec<AffectedResource>,
    pub diagnostics: Vec<ProtocolError>,
    /// Every value that the change adds, removes and replaces, as text for people. It never has a
    /// secret. Empty if there is no difference. Absent if the document is not valid, or if the
    /// device cannot tell all of it. Escape it before it is shown.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub state_diff: Option<Text<262_144>>,
    pub risk: RiskClass,
    pub management_touched: bool,
    pub external_effects: Vec<ExternalEffect>,
    pub device_signature: DeviceSignature,
}

impl Wire for PlanReport {
    fn validate(&self) -> Result<(), ProtocolError> {
        self.base.validate().map_err(|e| e.within("/base"))
    }
}

/// Why a transaction was reverted or failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndReason {
    Requested,
    Deadline,
    StageExpired,
    ApplyError,
    Reboot,
    Validation,
    ArmFailed,
    RestoreFailed,
}

/// The `Transaction` object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionStatus {
    pub transaction_id: Uuid,
    pub generation: Generation,
    pub base_generation: Generation,
    pub state: TransactionState,
    /// Set only while `applied_pending`.
    #[serde(deserialize_with = "nullable")]
    pub phase: Option<Phase>,
    /// All apply steps finished. Confirm is refused before that.
    pub applied: bool,
    /// `core:<uuid>` or `local:admin`.
    pub principal: String,
    pub actor: Actor,
    pub document_digest: Sha256,
    #[serde(deserialize_with = "nullable")]
    pub plan_digest: Option<Sha256>,
    pub affected: Vec<CapabilityId>,
    /// Known after validation.
    #[serde(deserialize_with = "nullable")]
    pub risk: Option<RiskClass>,
    pub management_touched: bool,
    pub external_effects: Vec<ExternalEffect>,
    pub checks: Vec<HealthCheck>,
    /// Set only while `applied_pending`. The device never sends a deadline.
    #[serde(deserialize_with = "nullable")]
    pub remaining_ms: Option<u64>,
    /// Set only for a validated transaction.
    #[serde(deserialize_with = "nullable")]
    pub apply_challenge: Option<Challenge>,
    /// Set only in a session opened after the apply finished.
    #[serde(deserialize_with = "nullable")]
    pub confirm_challenge: Option<Challenge>,
    /// One of these types is enough.
    pub required_evidence: Vec<EvidenceType>,
    #[serde(deserialize_with = "nullable")]
    pub reason: Option<EndReason>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub error: Option<ProtocolError>,
}

impl TransactionStatus {
    fn accepts(&self, kind: EvidenceType, principal: &Principal) -> bool {
        let provable = match kind {
            // Core cannot claim to be the console.
            EvidenceType::Local => *principal == Principal::LocalAdmin,
            EvidenceType::OperatorSigned => true,
            // Never enough for a high-risk change, and an unknown risk counts as high.
            EvidenceType::Operator | EvidenceType::HealthPolicy => {
                self.risk == Some(RiskClass::Low)
            }
        };
        provable && self.required_evidence.contains(&kind)
    }
}

impl Wire for TransactionStatus {
    fn validate(&self) -> Result<(), ProtocolError> {
        let pending = self.state == TransactionState::AppliedPending;
        if self.generation <= self.base_generation {
            return Err(invalid(
                "/generation",
                "must be higher than base_generation",
            ));
        }
        if self.phase.is_some() != pending {
            return Err(invalid("/phase", "set exactly while applied_pending"));
        }
        if self.remaining_ms.is_some() != pending {
            return Err(invalid(
                "/remaining_ms",
                "set exactly while applied_pending",
            ));
        }
        let applied_fits = match self.phase {
            Some(Phase::Applying) => !self.applied,
            Some(Phase::Applied) => self.applied,
            Some(Phase::Reverting) | None => true,
        };
        if !applied_fits {
            return Err(invalid("/applied", "does not match the phase"));
        }
        if self.confirm_challenge.is_some() && self.phase != Some(Phase::Applied) {
            return Err(invalid(
                "/confirm_challenge",
                "exists only after the apply finished",
            ));
        }
        if self.apply_challenge.is_some() && self.state != TransactionState::Validated {
            return Err(invalid(
                "/apply_challenge",
                "exists only for a validated transaction",
            ));
        }
        let ended_badly = matches!(
            self.state,
            TransactionState::Reverted | TransactionState::Failed
        );
        if self.reason.is_some() != ended_badly {
            return Err(invalid("/reason", "set exactly when reverted or failed"));
        }
        Ok(())
    }
}

/// Result of `tx.stage`. There is no transaction if the document changes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageResult {
    pub no_change: bool,
    #[serde(deserialize_with = "nullable")]
    pub transaction: Option<TransactionStatus>,
}

impl Wire for StageResult {
    fn validate(&self) -> Result<(), ProtocolError> {
        match &self.transaction {
            Some(transaction) if !self.no_change => {
                transaction.validate().map_err(|e| e.within("/transaction"))
            }
            None if self.no_change => Ok(()),
            _ => Err(invalid(
                "/transaction",
                "must be null exactly when no_change is true",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TransactionState as S;

    #[test]
    fn the_state_machine_has_exactly_the_documented_steps() {
        let allowed = [
            (S::Staged, S::Validated),
            (S::Staged, S::Failed),
            (S::Validated, S::AppliedPending),
            (S::Validated, S::Reverted),
            (S::Validated, S::Failed),
            (S::AppliedPending, S::Confirmed),
            (S::AppliedPending, S::Reverted),
            (S::AppliedPending, S::Failed),
        ];
        for from in S::ALL {
            for to in S::ALL {
                assert_eq!(
                    from.transition_to(to).is_ok(),
                    allowed.contains(&(from, to)),
                    "{from:?} -> {to:?}"
                );
            }
        }
    }

    #[test]
    fn decided_transactions_stay_decided() {
        for from in S::ALL.into_iter().filter(|s| s.is_decided()) {
            for to in S::ALL {
                let e = ProtocolError::from(from.transition_to(to).unwrap_err());
                assert_eq!(e.code, ErrorCode::TransactionDecided);
            }
        }
    }

    #[test]
    fn applying_during_validation_is_retryable() {
        let e = S::Staged.transition_to(S::AppliedPending).unwrap_err();
        assert!(ProtocolError::from(e).may_retry());
    }
}
