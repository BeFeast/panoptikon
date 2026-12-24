//! Results of read operations whose shape the contract does not define yet.
//!
//! `state.observe`, `generation.get` and `generation.list` have parameters in
//! `routerd-protocol` and no result type. These are the proposed ones. They move
//! there when Core starts to read them.

use routerd_protocol::common::{Generation, Sha256};
use routerd_protocol::desired_state::{DesiredState, Resources};
use routerd_protocol::telemetry::Drift;
use routerd_protocol::transaction::TransactionState;
use routerd_protocol::Wire;
use serde::{Deserialize, Serialize};

/// Result of `state.observe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedState {
    /// What the platform runs. A readable resource without configuration is absent.
    pub resources: Resources,
    pub drift: Drift,
}

impl Wire for ObservedState {}

/// One entry of `generation.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerationSummary {
    pub generation: Generation,
    pub base_generation: Generation,
    pub state: TransactionState,
    pub document_digest: Sha256,
}

/// Result of `generation.list`, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerationList {
    pub items: Vec<GenerationSummary>,
}

impl Wire for GenerationList {}

/// Result of `generation.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerationRecord {
    pub summary: GenerationSummary,
    pub document: DesiredState,
}

impl Wire for GenerationRecord {}
