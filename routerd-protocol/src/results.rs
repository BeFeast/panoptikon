//! Results of operations whose shape the ADR does not define.
//!
//! `state.observe`, `generation.get`, `generation.list` and `telemetry.subscribe` have
//! parameters in the accepted schema and no result type. These are the proposed ones.

use serde::{Deserialize, Serialize};

use crate::common::{Generation, Sha256};
use crate::decode::Wire;
use crate::desired_state::{DesiredState, Resources};
use crate::telemetry::Drift;
use crate::transaction::TransactionState;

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

/// Result of `telemetry.subscribe`. The streams follow as soon as there is credit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subscribed {}

impl Wire for Subscribed {}
