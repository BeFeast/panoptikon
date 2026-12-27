//! Who may confirm a change, and with what proof.
//!
//! Core can claim that an operator agreed. It cannot sign with a key that only the
//! operator has, and it cannot be the console. For a high-risk change only those two
//! count.

use std::net::IpAddr;
use std::time::Duration;

use routerd_protocol::common::{Challenge, Ip, Prefix, Uuid};
use routerd_protocol::desired_state::Resources;
use routerd_protocol::handshake::AuthContext;
use routerd_protocol::transaction::{Approval, ApprovalPurpose, ApprovalStatement, PathEvidence};
use routerd_protocol::{ErrorCode, ProtocolError};

use crate::canonical::{digest, to_canonical};
use crate::keys::message;
use crate::net::Net;
use crate::policy::{LocalPolicy, ManagementPath};
use crate::sections::managed;
use crate::store::{millis, Exposure, Store};

/// Checks a signature against the approver keys enrolled on the device.
pub trait ApprovalVerifier {
    /// `message` is what the approver has to have signed. routerd built it from its own
    /// state. An unknown key is an error like a wrong signature.
    fn verify(&self, message: &[u8], approval: &Approval) -> Result<(), ProtocolError>;
}

/// Looks up connections and addresses on a co-located Gateway.
pub trait SocketTable {
    /// Whether this connection exists and is established. If the table can tell when it was
    /// accepted, that has to fit too. The one of Linux cannot, so there the age of a
    /// connection is the word of Core. An error is a `false`.
    fn is_established(&self, path: &PathEvidence) -> bool;

    /// Every address that this device has right now, whoever configured it: DHCP, PPPoE,
    /// WireGuard or a container runtime. A single address has the full prefix length. A shorter
    /// prefix means that all of its addresses are on this device, and not only one in it. An IPv4
    /// address has to be one, and not an IPv6 address such as `::ffff:192.0.2.1`.
    ///
    /// It has no default, because a table without this would accept a reverse proxy on the
    /// device. An error refuses the evidence.
    fn own_addresses(&self) -> Result<Vec<Prefix>, ProtocolError>;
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
    Ok(message(domain, &to_canonical(statement)?))
}

/// An address of a connection. A socket for both families shows IPv4 as `::ffff:192.0.2.1`,
/// which is the same address.
fn address(ip: &Ip) -> Option<IpAddr> {
    let ip: IpAddr = ip.as_str().parse().ok()?;
    Some(ip.to_canonical())
}

/// Whether both ends of a connection are on this device. It is not only loopback: a reverse
/// proxy here can also connect to an address of the LAN, and the kernel then takes one of its
/// own addresses for the other end.
///
/// The own addresses are those that the device has (`observed`), those of the interfaces in the
/// documents and those of the management paths. The last two count also while the device does not
/// have them.
fn is_from_here(
    peer: IpAddr,
    local: IpAddr,
    policy: &LocalPolicy,
    resources: [&Resources; 2],
    observed: &[Prefix],
) -> bool {
    let is_local_only = |ip: IpAddr| ip.is_loopback() || ip.is_unspecified();
    let peer_net = Net::new(peer, None);
    let declared = policy
        .management
        .iter()
        .filter_map(|path| path.address.as_ref());
    let mut own = resources
        .into_iter()
        .filter_map(|resources| managed(&resources.interfaces))
        .flat_map(|section| &section.items)
        .flat_map(|item| &item.addresses)
        .chain(declared)
        .filter_map(Net::parse);
    let mut observed = observed.iter().filter_map(Net::parse);
    is_local_only(peer)
        || is_local_only(local)
        || peer == local
        || own.any(|own| peer_net == Some(own.to_host()))
        || observed.any(|own| peer_net.is_some_and(|peer| own.contains(&peer)))
}

fn carries(path: &ManagementPath, peer: IpAddr, local: IpAddr, evidence: &PathEvidence) -> bool {
    let (peer, local) = (Net::new(peer, None), Net::new(local, None));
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
        .is_some_and(|own| local == Some(own.to_host()));
    from_peer && to_address && path.ports.contains(&evidence.local_port)
}

/// Check that an operator reached the device over a management path which the change
/// leaves alone, with a connection made after the apply.
///
/// `applied_ms` and `now_ms` are of the boot-scoped clock, as the time in the evidence.
pub(crate) fn check_path(
    evidence: Option<&PathEvidence>,
    sockets: &dyn SocketTable,
    policy: &LocalPolicy,
    applied_ms: u64,
    now_ms: u64,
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
    let ends = address(&evidence.peer_address).zip(address(&evidence.local_address));
    let Some((peer, local)) = ends else {
        return refuse("the connection has no addresses");
    };
    let Ok(observed) = sockets.own_addresses() else {
        return refuse("the device cannot tell which addresses are its own");
    };
    if is_from_here(peer, local, policy, [base, candidate], &observed) {
        return refuse(
            "the connection comes from this device, as through a reverse proxy, and shows no path",
        );
    }
    if evidence.accepted_boot_ms <= applied_ms {
        return refuse("the connection is older than the apply");
    }
    if evidence.accepted_boot_ms > now_ms {
        return refuse("the connection is from the future");
    }
    if !sockets.is_established(evidence) {
        return refuse("the device has no such connection");
    }
    let mut used = policy
        .management
        .iter()
        .filter(|path| carries(path, peer, local, evidence))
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

/// Connections of a simulated device.
#[derive(Debug, Clone, Default)]
pub struct SimulatedSockets(pub Vec<PathEvidence>);

impl SocketTable for SimulatedSockets {
    fn is_established(&self, path: &PathEvidence) -> bool {
        self.0.contains(path)
    }

    /// A simulated device has only the addresses in its documents and its policy.
    fn own_addresses(&self) -> Result<Vec<Prefix>, ProtocolError> {
        Ok(Vec::new())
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

#[cfg(test)]
mod tests {
    use routerd_protocol::common::{IfName, MacAddr, NonEmpty, Port};
    use routerd_protocol::desired_state::Section;

    use super::*;

    fn path(interface: &str, address: &str, peers: &[&str]) -> ManagementPath {
        let peers = peers.iter().map(|peer| Prefix::new(*peer).unwrap());
        ManagementPath {
            interface: IfName::new(interface).unwrap(),
            hardware: MacAddr::new("02:00:00:00:00:02").unwrap(),
            address: Some(Prefix::new(address).unwrap()),
            ports: vec![Port::new(443).unwrap()],
            peers: NonEmpty::new(peers.collect()).unwrap(),
        }
    }

    /// No document has the interfaces, so only local policy can tell an own address.
    #[test]
    fn a_declared_management_address_is_an_own_address_without_managed_interfaces() {
        let policy = LocalPolicy {
            management: vec![
                path("eth1", "192.0.2.1/24", &["192.0.2.0/24", "198.51.100.0/24"]),
                path("eth2", "198.51.100.1/24", &["198.51.100.0/24"]),
            ],
        };
        let resources = Resources {
            interfaces: Some(Section::Unmanaged),
            ..Resources::default()
        };
        let check = |peer: &str| {
            let evidence = PathEvidence {
                local_address: Ip::new("192.0.2.1").unwrap(),
                local_port: Port::new(443).unwrap(),
                peer_address: Ip::new(peer).unwrap(),
                accepted_boot_ms: 2,
            };
            let sockets = SimulatedSockets(vec![evidence.clone()]);
            check_path(
                Some(&evidence),
                &sockets,
                &policy,
                1,
                3,
                &resources,
                &resources,
            )
        };
        // The operator in the same network as the other path.
        check("198.51.100.50").unwrap();
        for own in ["198.51.100.1", "::ffff:198.51.100.1", "192.0.2.1"] {
            let error = check(own).expect_err(own);
            assert_eq!(error.code, ErrorCode::PathEvidenceInsufficient);
            assert!(error.message.contains("from this device"), "{error}");
        }
    }
}
