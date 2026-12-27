//! A device in memory: the reference for adapters and the platform for tests.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use routerd_protocol::capabilities::{
    Access, Backend, BackendKind, ConfirmWindow, Disruption, Limits, OutOfBand, Recovery,
    ResourceCapability, RevertSurvives,
};
use routerd_protocol::common::{CapabilityId, IfName, MacAddr, ResourceKind, Sha256, SlotName};
use routerd_protocol::desired_state::{DesiredState, Resources, SchemaVersion};
use routerd_protocol::transaction::{DeviceSignature, EvidenceType, Signature};
use routerd_protocol::{ErrorCode, ProtocolError};

use crate::adapter::{Adapter, Context, Link, Probe, WriteAdapter};
use crate::diff::{ResourcePlan, APPLY_ORDER};
use crate::engine::{DevicePurpose, DeviceSigner};
use crate::sections::{capability, copy, is_managed, managed};
use crate::store::Image;

/// Which kind of device to imitate. The capabilities are examples from the design and
/// say nothing about a real adapter. None exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// Every v1 resource with every feature.
    Linux,
    /// Zone firewall and dnsmasq, small limits, no PPPoE package.
    OpenWrt,
    /// The same device without revert guarantees, which makes it read-only.
    OpenWrtReadOnly,
}

struct Offer {
    kind: ResourceKind,
    features: &'static [&'static str],
    constraints: &'static [(&'static str, i64)],
    disruption: Disruption,
}

const fn offer(
    kind: ResourceKind,
    features: &'static [&'static str],
    constraints: &'static [(&'static str, i64)],
    disruption: Disruption,
) -> Offer {
    Offer {
        kind,
        features,
        constraints,
        disruption,
    }
}

const LINUX: [Offer; 7] = [
    offer(
        ResourceKind::Interfaces,
        &["vlan"],
        &[("max_vlans", 64)],
        Disruption::Link,
    ),
    offer(ResourceKind::Routes, &[], &[], Disruption::Sessions),
    offer(ResourceKind::WanPppoe, &[], &[], Disruption::Link),
    offer(
        ResourceKind::FirewallFilter,
        &["zones"],
        &[("max_rules", 1000)],
        Disruption::None,
    ),
    offer(ResourceKind::FirewallNat, &[], &[], Disruption::None),
    offer(ResourceKind::DhcpV4, &[], &[], Disruption::None),
    offer(
        ResourceKind::DnsResolver,
        &[
            "host_overrides",
            "domain_overrides",
            "dnssec",
            "dns_over_tls",
        ],
        &[],
        Disruption::None,
    ),
];

const OPENWRT: [Offer; 6] = [
    offer(
        ResourceKind::Interfaces,
        &["vlan"],
        &[("max_vlans", 16)],
        Disruption::Link,
    ),
    offer(ResourceKind::Routes, &[], &[], Disruption::Sessions),
    offer(
        ResourceKind::FirewallFilter,
        &["zones"],
        &[("max_rules", 200)],
        Disruption::None,
    ),
    offer(ResourceKind::FirewallNat, &[], &[], Disruption::None),
    offer(ResourceKind::DhcpV4, &[], &[], Disruption::None),
    offer(
        ResourceKind::DnsResolver,
        &["host_overrides", "domain_overrides"],
        &[],
        Disruption::None,
    ),
];

fn id(name: &str) -> CapabilityId {
    CapabilityId::new(name).expect("feature names are capability IDs")
}

impl Profile {
    fn probe(self) -> Probe {
        let (offers, os, arch) = match self {
            Self::Linux => (&LINUX[..], "simulated Linux", "x86_64"),
            Self::OpenWrt | Self::OpenWrtReadOnly => {
                (&OPENWRT[..], "simulated OpenWrt", "mipsel_24kc")
            }
        };
        let writable = self != Self::OpenWrtReadOnly;
        let small = self != Self::Linux;
        let mut resources: Vec<ResourceCapability> = offers
            .iter()
            .map(|offer| ResourceCapability {
                id: capability(offer.kind),
                access: if writable {
                    Access::Write
                } else {
                    Access::Read
                },
                features: offer.features.iter().map(|f| id(f)).collect(),
                constraints: offer
                    .constraints
                    .iter()
                    .map(|(name, max)| ((*name).to_owned(), *max))
                    .collect(),
                disruption: offer.disruption,
                reason: (!writable).then(|| "no revert guarantee on this device".to_owned()),
            })
            .collect();
        if small {
            resources.push(ResourceCapability {
                id: capability(ResourceKind::WanPppoe),
                access: Access::None,
                features: Vec::new(),
                constraints: Default::default(),
                disruption: Disruption::Link,
                reason: Some("the PPPoE package is not installed".to_owned()),
            });
        }
        Probe {
            backend: Backend {
                family: BackendKind::Simulator,
                adapter_version: env!("CARGO_PKG_VERSION").to_owned(),
                arch: arch.to_owned(),
                os: os.to_owned(),
                kernel: "none".to_owned(),
            },
            desired_state_schemas: vec![SchemaVersion::V1.as_str().to_owned()],
            resources,
            recovery: Recovery {
                // The guarantee of the device this imitates, so that plans can be made.
                // The engine still serves no write operation.
                revert_survives: if writable {
                    RevertSurvives::ALL.to_vec()
                } else {
                    Vec::new()
                },
                out_of_band: vec![if small {
                    OutOfBand::Failsafe
                } else {
                    OutOfBand::LocalConsole
                }],
                confirm_evidence: if writable {
                    vec![EvidenceType::Local, EvidenceType::OperatorSigned]
                } else {
                    Vec::new()
                },
                watchdog: false,
            },
            limits: Limits {
                max_frame_bytes: if small { 256 * 1024 } else { 8 * 1024 * 1024 },
                confirm_window_seconds: ConfirmWindow {
                    min: 10,
                    default: 300,
                    max: 1800,
                },
                event_buffer_bytes: if small { 1 << 20 } else { 64 << 20 },
                sample_buffer_bytes: if small { 256 << 10 } else { 16 << 20 },
                generations_kept: if small { 5 } else { 10 },
                max_open_transactions: 1,
            },
        }
    }
}

/// Failures to inject. Each one stays until it is cleared.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Faults {
    /// Reading the platform fails.
    pub observe: bool,
    /// The platform checker refuses every document that manages this resource.
    pub validate: Option<ResourceKind>,
    /// The platform checker of this resource is not there.
    pub checker_missing: Option<ResourceKind>,
    /// The interfaces of the device cannot be listed.
    pub links: bool,
    /// [`SimulatorAdapter::apply`] and [`WriteAdapter::apply_step`] fail at this resource.
    pub apply: Option<ResourceKind>,
    /// `apply` clears itself after so many failures. `None` keeps it.
    pub apply_failures: Option<u32>,
    /// A step for this resource reports success and changes nothing.
    pub ignore: Option<ResourceKind>,
}

/// A device that exists only in memory. It is deterministic.
#[derive(Debug, Clone)]
pub struct SimulatorAdapter {
    probe: Probe,
    running: Resources,
    ports: BTreeMap<IfName, MacAddr>,
    secrets: BTreeSet<SlotName>,
    faults: Faults,
    recovery: bool,
}

impl SimulatorAdapter {
    /// A device with these network ports and nothing configured. The first port has the
    /// hardware address `02:00:00:00:00:01`, the second one `02:00:00:00:00:02` and so on.
    pub fn new(profile: Profile, ports: impl IntoIterator<Item = IfName>) -> Self {
        Self {
            probe: profile.probe(),
            running: Resources::default(),
            ports: ports
                .into_iter()
                .zip(1u16..)
                .map(|(name, n)| {
                    let [high, low] = n.to_be_bytes();
                    let address = format!("02:00:00:00:{high:02x}:{low:02x}");
                    let address = MacAddr::new(address).expect("two digits per byte");
                    (name, address)
                })
                .collect(),
            secrets: BTreeSet::new(),
            faults: Faults::default(),
            recovery: false,
        }
    }

    /// What a reboot leaves: nothing but the ports. `platform` is what the platform
    /// configures by itself.
    pub fn reboot(&mut self, platform: Resources) {
        self.running = platform;
        self.recovery = false;
    }

    /// Whether the recovery profile is active, in which nothing is forwarded.
    pub fn in_recovery(&self) -> bool {
        self.recovery
    }

    /// Give the names of two ports to each other's hardware, as another probe order of the
    /// kernel does. Nothing happens if one of them does not exist.
    pub fn swap_ports(&mut self, a: &IfName, b: &IfName) {
        let both = self.ports.get(a).cloned().zip(self.ports.get(b).cloned());
        if let Some((of_a, of_b)) = both {
            self.ports.insert(a.clone(), of_b);
            self.ports.insert(b.clone(), of_a);
        }
    }

    /// Fill a secret slot. The simulator needs no value.
    pub fn provision_secret(&mut self, slot: SlotName) {
        self.secrets.insert(slot);
    }

    /// Change the advertised capabilities, as a removed package would.
    pub fn probe_mut(&mut self) -> &mut Probe {
        &mut self.probe
    }

    pub fn faults_mut(&mut self) -> &mut Faults {
        &mut self.faults
    }

    pub fn running(&self) -> &Resources {
        &self.running
    }

    /// Edit the platform behind the back of routerd.
    pub fn running_mut(&mut self) -> &mut Resources {
        &mut self.running
    }

    /// Take over the managed sections one by one, in [`APPLY_ORDER`]. An injected fault
    /// stops in the middle and leaves the earlier sections changed, as on a real device.
    ///
    /// This is not part of [`Adapter`], so the engine cannot reach it. It is here to set
    /// up a device. A transaction uses [`WriteAdapter::apply_step`].
    pub fn apply(&mut self, desired: &Resources) -> Result<(), ProtocolError> {
        for kind in APPLY_ORDER {
            if !is_managed(desired, kind) {
                continue;
            }
            if self.faults.apply == Some(kind) {
                return Err(ProtocolError::at(
                    ErrorCode::ApplyFailed,
                    format!("/resources/{}", kind.as_str()),
                    "injected fault",
                ));
            }
            copy(desired, &mut self.running, kind);
        }
        Ok(())
    }

    /// Whether the device has this interface once the document is applied.
    fn exists(&self, desired: &Resources, name: &IfName) -> bool {
        let named = |resources: &Resources| {
            managed(&resources.interfaces)
                .is_some_and(|s| s.items.iter().any(|item| item.name == *name))
        };
        let session = |resources: &Resources| {
            managed(&resources.wan_pppoe).is_some_and(|pppoe| pppoe.interface == *name)
        };
        self.ports.contains_key(name)
            || named(desired)
            || session(desired)
            || (!is_managed(desired, ResourceKind::Interfaces) && named(&self.running))
            || (!is_managed(desired, ResourceKind::WanPppoe) && session(&self.running))
    }

    fn check_names(&self, desired: &Resources) -> Vec<ProtocolError> {
        let refuse =
            |path: String, message| ProtocolError::at(ErrorCode::AdapterCheckFailed, path, message);
        let mut findings = Vec::new();
        let mut used: Vec<(&IfName, String)> = Vec::new();

        if let Some(section) = managed(&desired.interfaces) {
            for (i, item) in section.items.iter().enumerate() {
                // A document creates VLANs. Everything else has to be there already.
                if item.parent.is_none() && !self.ports.contains_key(&item.name) {
                    let path = format!("/resources/interfaces/items/{i}/name");
                    findings.push(refuse(path, "the device has no such port"));
                }
            }
        }
        if let Some(section) = managed(&desired.routes) {
            for (i, route) in section.items.iter().enumerate() {
                let path = format!("/resources/routes/items/{i}/interface");
                used.extend(route.interface.as_ref().map(|name| (name, path)));
            }
        }
        if let Some(pppoe) = managed(&desired.wan_pppoe) {
            used.push((&pppoe.parent, "/resources/wan.pppoe/parent".to_owned()));
        }
        if let Some(section) = managed(&desired.dhcp_v4) {
            for (i, scope) in section.scopes.iter().enumerate() {
                let path = format!("/resources/dhcp.v4/scopes/{i}/interface");
                used.push((&scope.interface, path));
            }
        }
        if let Some(section) = managed(&desired.dns_resolver) {
            for (i, name) in section.listen.iter().enumerate() {
                used.push((name, format!("/resources/dns.resolver/listen/{i}")));
            }
        }
        findings.extend(
            used.into_iter()
                .filter(|(name, _)| !self.exists(desired, name))
                .map(|(_, path)| refuse(path, "the device has no such interface")),
        );
        findings
    }
}

impl Adapter for SimulatorAdapter {
    fn probe(&self) -> Probe {
        self.probe.clone()
    }

    fn observe(&self) -> Result<Resources, ProtocolError> {
        if self.faults.observe {
            return Err(ProtocolError::new(
                ErrorCode::AdapterCheckFailed,
                "the platform state cannot be read",
            ));
        }
        Ok(self.running.clone())
    }

    fn links(&self) -> Result<Vec<Link>, ProtocolError> {
        if self.faults.links {
            return Err(ProtocolError::new(
                ErrorCode::AdapterCheckFailed,
                "the interfaces cannot be listed",
            ));
        }
        let ports = self.ports.iter().map(|(name, address)| Link {
            name: name.clone(),
            hardware: Some(address.clone()),
            parent: None,
            master: None,
        });
        let vlans = managed(&self.running.interfaces)
            .into_iter()
            .flat_map(|section| &section.items)
            .filter(|item| item.parent.is_some())
            .map(|item| Link {
                name: item.name.clone(),
                hardware: None,
                parent: item.parent.clone(),
                master: None,
            });
        Ok(ports.chain(vlans).collect())
    }

    fn checkers(&self) -> BTreeSet<ResourceKind> {
        ResourceKind::ALL
            .into_iter()
            .filter(|kind| self.faults.checker_missing != Some(*kind))
            .collect()
    }

    fn validate(&self, context: Context<'_>, desired: &DesiredState) -> Vec<ProtocolError> {
        let resources = &desired.resources;
        // There is no compiled form here, so the document stands in for it.
        let mut findings = context.policy.check(resources);
        findings.extend(self.check_names(resources));
        if let Some(pppoe) = managed(&resources.wan_pppoe) {
            for (field, secret) in [("username", &pppoe.username), ("password", &pppoe.password)] {
                if !self.secrets.contains(&secret.secret_ref) {
                    findings.push(ProtocolError::at(
                        ErrorCode::SecretMissing,
                        format!("/resources/wan.pppoe/{field}/secret_ref"),
                        "the secret slot is empty",
                    ));
                }
            }
        }
        if let Some(kind) = self.faults.validate.filter(|k| is_managed(resources, *k)) {
            findings.push(ProtocolError::at(
                ErrorCode::AdapterCheckFailed,
                format!("/resources/{}", kind.as_str()),
                "injected fault",
            ));
        }
        findings
    }

    fn plan(
        &self,
        context: Context<'_>,
        current: &Resources,
        desired: &Resources,
    ) -> Result<ResourcePlan, ProtocolError> {
        ResourcePlan::between(context, current, desired)
    }
}

impl WriteAdapter for SimulatorAdapter {
    fn apply_step(
        &mut self,
        image: &Image,
        kind: ResourceKind,
        _limit: Duration,
    ) -> Result<(), ProtocolError> {
        if self.faults.apply == Some(kind) {
            if let Some(left) = &mut self.faults.apply_failures {
                *left = left.saturating_sub(1);
                if *left == 0 {
                    self.faults.apply = None;
                    self.faults.apply_failures = None;
                }
            }
            return Err(ProtocolError::at(
                ErrorCode::ApplyFailed,
                format!("/resources/{}", kind.as_str()),
                "injected fault",
            ));
        }
        if self.faults.ignore != Some(kind) {
            copy(&image.resources, &mut self.running, kind);
        }
        Ok(())
    }

    fn enter_recovery(&mut self) -> Result<(), ProtocolError> {
        self.running = Resources::default();
        self.recovery = true;
        Ok(())
    }
}

/// Stands in for the device key. Its output is a readable label and proves nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct SimulatorSigner;

impl DeviceSigner for SimulatorSigner {
    fn sign(&self, purpose: DevicePurpose, text: &str) -> Result<DeviceSignature, ProtocolError> {
        let digest = crate::canonical::digest(&(purpose.domain(), text))?;
        Ok(DeviceSignature {
            key_id: Sha256::new("0".repeat(64))?,
            signature: Signature::new(format!("simulated-not-a-signature:{digest}"))?,
        })
    }
}
