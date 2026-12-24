//! Who may confirm a change, and with what proof.
//!
//! Core can claim that an operator agreed. It cannot sign with a key that only the
//! operator has, and it cannot be the console. For a high-risk change only those two
//! count.

use std::collections::BTreeMap;
use std::time::Duration;

use routerd_protocol::common::{Challenge, Sha256, Uuid};
use routerd_protocol::desired_state::Resources;
use routerd_protocol::handshake::AuthContext;
use routerd_protocol::transaction::{
    Approval, ApprovalPurpose, ApprovalScheme, ApprovalStatement, PathEvidence, Signature,
};
use routerd_protocol::{ErrorCode, ProtocolError};

use crate::canonical::{digest, to_canonical};
use crate::net::Net;
use crate::policy::{LocalPolicy, ManagementPath};
use crate::store::{millis, Exposure, Store};

/// Checks a signature against the approver keys enrolled on the device.
pub trait ApprovalVerifier {
    /// `message` is what the approver has to have signed. routerd built it from its own
    /// state. An unknown key is an error like a wrong signature.
    fn verify(&self, message: &[u8], approval: &Approval) -> Result<(), ProtocolError>;
}

/// Looks up connections on a co-located Gateway.
pub trait SocketTable {
    /// Whether this established connection exists and was accepted at that time.
    fn is_established(&self, path: &PathEvidence) -> bool;
}

/// Source of 128 unpredictable bits.
pub trait ChallengeSource {
    fn next(&mut self) -> Result<Challenge, ProtocolError>;
}

/// Rules of the device about confirming. Core can neither read nor change them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfirmRules {
    /// Core runs on this device. Its socket works whatever the firewall does, so a
    /// confirm needs the connection of the operator as well.
    pub co_located: bool,
    /// Accept the word of Core that an operator confirmed a `low` risk change.
    pub trust_core_for_low_risk: bool,
    /// Every apply of Core needs a signed approval.
    pub approve_every_apply: bool,
    /// Unconfirmed transactions in a row before an apply needs an approval.
    pub max_reverted: u32,
    /// Total time of unapproved changes before an apply needs an approval.
    pub max_pending: Duration,
}

impl Default for ConfirmRules {
    fn default() -> Self {
        Self {
            co_located: true,
            trust_core_for_low_risk: false,
            approve_every_apply: false,
            max_reverted: 3,
            max_pending: Duration::from_secs(3600),
        }
    }
}

impl ConfirmRules {
    /// Whether an apply of Core needs an approval by now. An unknown past counts as
    /// used up.
    pub(crate) fn is_used_up(&self, exposure: Option<Exposure>) -> bool {
        exposure.is_none_or(|used| {
            used.reverted >= self.max_reverted || used.pending >= self.max_pending
        })
    }
}

/// What turns an engine into one that can write.
pub struct CommitConfirm {
    pub store: Store,
    pub device_id: Uuid,
    pub rules: ConfirmRules,
    pub approvals: Box<dyn ApprovalVerifier + Send + Sync>,
    pub sockets: Box<dyn SocketTable + Send + Sync>,
    pub challenges: Box<dyn ChallengeSource + Send>,
}

/// A control session as the transport knows it.
#[derive(Debug, Clone, Copy)]
pub struct Session<'a> {
    pub auth: &'a AuthContext,
    /// Boot-scoped time at which the handshake finished.
    pub opened: Duration,
}

/// Bytes an approver signs: the purpose, a zero byte and the canonical statement.
pub fn signed_message(statement: &ApprovalStatement) -> Result<Vec<u8>, ProtocolError> {
    let domain = match statement.purpose {
        ApprovalPurpose::Confirm => "panoptikon-routerd/confirm/v1",
        ApprovalPurpose::Apply => "panoptikon-routerd/apply/v1",
    };
    let mut message = domain.as_bytes().to_vec();
    message.push(0);
    message.extend(to_canonical(statement)?.into_bytes());
    Ok(message)
}

fn carries(path: &ManagementPath, evidence: &PathEvidence) -> bool {
    let peer = Net::host(&evidence.peer_address);
    let from_peer = path
        .peers
        .iter()
        .filter_map(Net::parse)
        .any(|net| peer.is_some_and(|peer| net.contains(&peer)));
    // Without a fixed address nobody can tell which path the connection used.
    let to_address = path
        .address
        .as_ref()
        .and_then(Net::parse)
        .is_some_and(|own| Net::host(&evidence.local_address) == Some(own.to_host()));
    from_peer && to_address && path.ports.contains(&evidence.local_port)
}

/// Check that an operator reached the device over a management path which the change
/// leaves alone, with a connection made after the apply.
pub(crate) fn check_path(
    evidence: Option<&PathEvidence>,
    sockets: &dyn SocketTable,
    policy: &LocalPolicy,
    applied_ms: u64,
    base: &Resources,
    candidate: &Resources,
) -> Result<(), ProtocolError> {
    let refuse = |message: &str| {
        Err(ProtocolError::new(
            ErrorCode::PathEvidenceInsufficient,
            message,
        ))
    };
    let Some(evidence) = evidence else {
        return refuse("a co-located Core has to name the operator's connection");
    };
    if evidence.accepted_boot_ms <= applied_ms {
        return refuse("the connection is older than the apply");
    }
    if !sockets.is_established(evidence) {
        return refuse("the device has no such connection");
    }
    let mut used = policy
        .management
        .iter()
        .filter(|path| carries(path, evidence))
        .peekable();
    if used.peek().is_none() {
        return refuse("the connection does not use a declared management path");
    }
    let untouched = used.any(|path| {
        let only = LocalPolicy {
            management: vec![path.clone()],
        };
        !only.touched(base, candidate)
    });
    if untouched {
        Ok(())
    } else {
        refuse("the change touches this management path, use another one or the console")
    }
}

/// Approver keys for tests. The signature is a keyed digest and proves nothing outside
/// of a simulation.
#[derive(Debug, Clone, Default)]
pub struct SimulatedApprovers {
    keys: BTreeMap<Sha256, String>,
}

impl SimulatedApprovers {
    /// Enroll a key and return its ID.
    pub fn enroll(&mut self, secret: &str) -> Result<Sha256, ProtocolError> {
        let key_id = digest(&secret)?;
        self.keys.insert(key_id.clone(), secret.to_owned());
        Ok(key_id)
    }

    fn signature(secret: &str, message: &[u8]) -> Result<Signature, ProtocolError> {
        Signature::new(digest(&(secret, message))?.as_str())
    }

    /// Sign as the owner of `secret`, enrolled or not.
    pub fn sign(secret: &str, statement: &ApprovalStatement) -> Result<Approval, ProtocolError> {
        Ok(Approval {
            key_id: digest(&secret)?,
            scheme: ApprovalScheme::Ed25519,
            signature: Self::signature(secret, &signed_message(statement)?)?,
            authenticator_data: None,
            client_data: None,
        })
    }
}

impl ApprovalVerifier for SimulatedApprovers {
    fn verify(&self, message: &[u8], approval: &Approval) -> Result<(), ProtocolError> {
        let refuse = |message: &str| Err(ProtocolError::new(ErrorCode::ApprovalInvalid, message));
        let Some(secret) = self.keys.get(&approval.key_id) else {
            return refuse("the approver key is not enrolled");
        };
        if approval.scheme != ApprovalScheme::Ed25519
            || Self::signature(secret, message)? != approval.signature
        {
            return refuse("the signature does not fit this change");
        }
        Ok(())
    }
}

/// Connections of a simulated device.
#[derive(Debug, Clone, Default)]
pub struct SimulatedSockets(pub Vec<PathEvidence>);

impl SocketTable for SimulatedSockets {
    fn is_established(&self, path: &PathEvidence) -> bool {
        self.0.contains(path)
    }
}

/// Predictable challenges, for tests only. Two sources with different seeds never
/// return the same one.
#[derive(Debug, Clone)]
pub struct SimulatedChallenges {
    seed: u64,
    count: u64,
}

impl SimulatedChallenges {
    pub fn new(seed: Duration) -> Self {
        Self {
            seed: millis(seed),
            count: 0,
        }
    }
}

impl ChallengeSource for SimulatedChallenges {
    fn next(&mut self) -> Result<Challenge, ProtocolError> {
        self.count += 1;
        let digest = digest(&(self.seed, self.count))?;
        Challenge::new(&digest.as_str()[..32])
    }
}
