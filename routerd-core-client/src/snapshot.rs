//! What the UI shows about a device.

use routerd_protocol::common::{ErrorCode, Generation, Uuid};
use routerd_protocol::handshake::CloseCode;
use routerd_protocol::telemetry::{Drift, WriteBlock};
use routerd_protocol::transaction::TransactionStatus;
use routerd_protocol::Revision;
use serde::Serialize;

use crate::reconcile::{Finding, Owner};
use crate::record::{EventPosition, KnownConfig};

/// Why there is no session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Disconnect {
    /// There was none since the start of Core.
    NotConnectedYet,
    /// The transport could not connect.
    Unreachable,
    /// The connection ended without a reason.
    Lost,
    /// The device closed the session. `post_apply` is part of every change.
    ClosedByDevice {
        code: CloseCode,
    },
    ClosedByCore {
        code: CloseCode,
    },
    /// The device broke the contract, was silent, or is not compatible.
    Failed {
        error: ErrorCode,
    },
}

impl Disconnect {
    /// Whether only a person can fix it, so that fast retries make no sense.
    pub fn is_refusal(&self) -> bool {
        match self {
            Self::ClosedByDevice { code } | Self::ClosedByCore { code } => matches!(
                code,
                CloseCode::IdentityMismatch
                    | CloseCode::PeerNotAuthorized
                    | CloseCode::ProtocolUnsupported
            ),
            Self::Failed { error } => matches!(
                error,
                ErrorCode::IdentityMismatch
                    | ErrorCode::PeerNotAuthorized
                    | ErrorCode::ProtocolUnsupported
            ),
            Self::NotConnectedYet | Self::Unreachable | Self::Lost => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Connection {
    Offline {
        reason: Disconnect,
        retry_in_ms: u64,
    },
    /// The handshake is not complete.
    Connecting,
    /// Core reads the state of the device before it allows anything.
    Reconciling,
    Online,
}

/// Why no change can be staged now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockReason {
    Offline,
    /// The state of the device is being read, or a missed generation fetched.
    Reconciling,
    /// The device was reset or replaced. An operator has to adopt its state.
    StoreReplaced,
    /// The device itself refuses, see [`recovery_step`].
    Device(WriteBlock),
    TransactionOpen,
    /// The outcome of an earlier transaction of this Core is not known yet.
    UnresolvedTransaction,
    /// An operator has to accept the history of the device.
    Diverged,
    GrantMissing,
    /// The device has no write support.
    ReadOnly,
    /// The device was changed outside of routerd. An operator has to look at the
    /// difference and accept that a change overwrites it.
    Drift,
    /// The device could not compare its state.
    DriftUnknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "access", content = "reason", rename_all = "snake_case")]
pub enum WriteAccess {
    Allowed,
    /// The exposure limit is used up. A change can be staged, and its apply needs a
    /// signed approval.
    ApprovalRequired,
    Blocked(BlockReason),
}

/// What an operator can do about a block that the device reports.
pub fn recovery_step(block: WriteBlock) -> &'static str {
    match block {
        WriteBlock::NotAdopted => {
            "Capture the running configuration with `ctl adopt` on the device."
        }
        WriteBlock::RestoreFailed => {
            "The last-known-good configuration is not verified. The device keeps trying. \
             Check it with `ctl status` on the device."
        }
        WriteBlock::LkgSchemaUnsupported => {
            "The routerd version cannot read the stored configuration. Stage a supported \
             document on the device."
        }
        WriteBlock::CoreInstanceConflict => {
            "Two copies of Core connect to the device. Stop one and wait 10 minutes."
        }
        WriteBlock::StoreUnavailable => {
            "The store of the device failed or does not match the live state. Check the \
             disk and `ctl status` on the device."
        }
        WriteBlock::UnconfirmedBudget => {
            "Too many changes were not confirmed. Sign the next apply, or confirm a change \
             on the device."
        }
        WriteBlock::RecoveryProfile => {
            "The device runs the recovery profile without forwarding. Repair it on the \
             console, then use `ctl recovery leave`."
        }
    }
}

/// Whether the operator can confirm now, and if not, why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmState {
    /// The evidence in `required_evidence` is still needed.
    Ready,
    Offline,
    /// The transaction does not belong to this Core.
    NotOwn,
    NotApplied,
    /// The session is not newer than the apply. Core has to connect again.
    ReconnectRequired,
    Reverting,
    /// The countdown is over. The device has not reported the outcome yet.
    WaitingForDevice,
    GrantMissing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PendingTransaction {
    /// As the device reported it, with `remaining_ms` counted down to now. It names the
    /// affected resources, the external effects and the challenge.
    pub transaction: TransactionStatus,
    /// `None` for a transaction of this Core.
    pub other_owner: Option<Owner>,
    pub confirm: ConfirmState,
    /// Whether a revert can be requested. A transaction of someone else is left alone.
    pub can_revert: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Subscription {
    /// There is no session, the device has no telemetry, or Core does not want any.
    Off,
    Requested,
    Active,
    Refused {
        error: ErrorCode,
    },
}

/// Events and samples of a device. Show what is lost as missing, never interpolate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TelemetryState {
    pub subscription: Subscription,
    /// How far Core has read, with what is lost. `None` before the first event.
    pub events: Option<EventPosition>,
    /// Samples that the device had to drop, since the start of Core.
    pub samples_dropped: u64,
}

/// State of a device at one moment.
///
/// Without a session the rest is the last known state. The device forwards on without
/// Core, and it reverts a pending transaction by itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GatewaySessionSnapshot {
    pub device_id: Option<Uuid>,
    pub connection: Connection,
    pub session_id: Option<Uuid>,
    /// The state below is from an earlier session.
    pub stale: bool,
    /// Time since the device reported its status.
    pub status_age_ms: Option<u64>,
    pub boot_id: Option<Uuid>,
    /// What the device runs. Differs from the last-known-good while a change is pending.
    pub active_generation: Option<Generation>,
    /// Revision of the device with its last-known-good generation.
    pub device: Option<Revision>,
    /// The generation Core has on record.
    pub core: Option<KnownConfig>,
    /// Row of the reconciliation table.
    pub finding: Option<Finding>,
    pub writes: WriteAccess,
    /// Set when the device reports a write block.
    pub recovery_step: Option<&'static str>,
    pub drift: Option<Drift>,
    pub pending: Option<PendingTransaction>,
    pub telemetry: TelemetryState,
}
