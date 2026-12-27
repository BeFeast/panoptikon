//! The adapter: capabilities, state, and a refusal of every change.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use routerd_engine::diff::ResourcePlan;
use routerd_engine::store::Image;
use routerd_engine::{Adapter, Context, Link, Probe, WriteAdapter};
use routerd_protocol::capabilities::{
    Access, Backend, BackendKind, ConfirmWindow, Disruption, Limits, Recovery, ResourceCapability,
};
use routerd_protocol::common::{CapabilityId, ResourceKind};
use routerd_protocol::desired_state::{DesiredState, Resources, SchemaVersion, Section};
use routerd_protocol::{ErrorCode, ProtocolError};

use crate::host::LocalHost;
use crate::parse;
use crate::state::{OpenWrtState, ResourceProfile, Target};
use crate::system::{OpenWrtHost, ProbeError, ReadCommand, SystemFile, Tool};
use crate::uci::{self, UciPackage};

const READ_ONLY: &str = "this adapter is read-only";
const WIREGUARD: &str = "vpn.wireguard";

/// Reads an OpenWrt router and refuses to change it.
///
/// It reads the router again on every call and remembers nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenWrtReadOnlyAdapter<H = LocalHost> {
    host: H,
}

impl OpenWrtReadOnlyAdapter {
    /// The router this process runs on.
    pub fn local() -> Self {
        Self::new(LocalHost)
    }
}

impl<H: OpenWrtHost> OpenWrtReadOnlyAdapter<H> {
    pub fn new(host: H) -> Self {
        Self { host }
    }

    /// Everything the adapter can read, with what the contract has no field for.
    pub fn snapshot(&self) -> OpenWrtState {
        OpenWrtState {
            installed: Tool::ALL
                .into_iter()
                .filter(|tool| self.host.installed(*tool))
                .collect(),
            target: self.target(),
            interfaces: self
                .host
                .run(ReadCommand::Interfaces)
                .and_then(|text| parse::interfaces(&text)),
            devices: self
                .host
                .run(ReadCommand::Devices)
                .and_then(|text| parse::devices(&text)),
            services: self
                .host
                .run(ReadCommand::Services)
                .and_then(|text| parse::services(&text)),
            network: self.package(ReadCommand::UciNetwork, "network"),
            firewall: self.package(ReadCommand::UciFirewall, "firewall"),
            dhcp: self.package(ReadCommand::UciDhcp, "dhcp"),
            resolvers: self
                .host
                .read(SystemFile::Resolvers)
                .map(|text| parse::resolvers(&text)),
        }
    }

    /// What this target offers. No resource has write access, and no revert is promised,
    /// so the engine lists no `tx.*` operation.
    ///
    /// It contains nothing that changes by itself, such as free flash, because a plan is
    /// valid only for one capability report. That is in [`Target`].
    pub fn probe_capabilities(&self) -> Probe {
        let state = self.snapshot();
        let profile = state.target.profile();
        let mut resources: Vec<ResourceCapability> = ResourceKind::ALL
            .into_iter()
            .map(|kind| {
                let refused = if profile == ResourceProfile::BelowMinimum {
                    Some("the device has less than 128 MiB of RAM".to_owned())
                } else {
                    state.unreadable(kind).map(|error| error.to_string())
                };
                match refused {
                    Some(reason) => capability(kind.as_str(), Access::None, reason),
                    None => ResourceCapability {
                        features: features(kind).iter().map(|name| id(name)).collect(),
                        constraints: constraints(kind, profile),
                        disruption: disruption(kind),
                        ..capability(kind.as_str(), Access::Read, reason(kind).to_owned())
                    },
                }
            })
            .collect();
        resources.push(capability(
            WIREGUARD,
            Access::None,
            match self.host.read(SystemFile::Modules) {
                Ok(modules) if parse::has_module(&modules, "wireguard") => {
                    "the v1 schema has no section for it"
                }
                Ok(_) => "the kernel module is not loaded",
                Err(_) => "the kernel modules cannot be read",
            }
            .to_owned(),
        ));
        Probe {
            backend: backend(&state.target),
            desired_state_schemas: vec![SchemaVersion::V1.as_str().to_owned()],
            resources,
            recovery: Recovery {
                // The promises come from a hardware test of the target, and there is none.
                revert_survives: Vec::new(),
                out_of_band: Vec::new(),
                confirm_evidence: Vec::new(),
                watchdog: false,
            },
            // The values that the ADRs propose for Edge.
            limits: Limits {
                max_frame_bytes: 256 * 1024,
                confirm_window_seconds: ConfirmWindow {
                    min: 10,
                    default: 300,
                    max: 1800,
                },
                event_buffer_bytes: 1024 * 1024,
                sample_buffer_bytes: 256 * 1024,
                generations_kept: 5,
                max_open_transactions: 1,
            },
        }
    }

    fn package(&self, command: ReadCommand, name: &'static str) -> Result<UciPackage, ProbeError> {
        uci::package(name, &self.host.run(command)?)
    }

    fn target(&self) -> Target {
        let info = self
            .host
            .run(ReadCommand::Info)
            .and_then(|text| parse::info(&text));
        Target {
            release: self
                .host
                .read(SystemFile::Release)
                .and_then(|text| parse::release(&text)),
            board: self
                .host
                .run(ReadCommand::Board)
                .and_then(|text| parse::board(&text)),
            uptime_seconds: info.clone().map(|info| info.uptime_seconds),
            // The size of a target must not depend on `ubus`.
            memory: self
                .host
                .read(SystemFile::MemInfo)
                .and_then(|text| parse::meminfo(&text))
                .or_else(|_| info.map(|info| info.memory)),
            overlay: self.host.run(ReadCommand::Overlay).and_then(|table| {
                let mounts = self.host.read(SystemFile::Mounts)?;
                parse::overlay(&table, &mounts)
            }),
        }
    }
}

fn backend(target: &Target) -> Backend {
    let unknown = || "unknown".to_owned();
    let release = target.release.as_ref().ok();
    Backend {
        family: BackendKind::OpenWrtUci,
        adapter_version: env!("CARGO_PKG_VERSION").to_owned(),
        arch: release.map_or_else(unknown, |release| release.arch.clone()),
        os: release.map_or_else(unknown, |release| {
            let (name, version) = (&release.distribution, &release.version);
            format!("{name} {version} {}", release.target)
        }),
        kernel: target
            .board
            .as_ref()
            .map_or_else(|_| unknown(), |board| board.kernel.clone()),
    }
}

fn id(name: &str) -> CapabilityId {
    CapabilityId::new(name).expect("resource and feature names are capability IDs")
}

fn capability(name: &str, access: Access, reason: String) -> ResourceCapability {
    ResourceCapability {
        id: id(name),
        access,
        features: Vec::new(),
        constraints: BTreeMap::new(),
        disruption: Disruption::None,
        reason: Some(reason),
    }
}

/// What OpenWrt can express. DNSSEC and DNS over TLS need packages that nobody has tested,
/// so they are missing.
fn features(kind: ResourceKind) -> &'static [&'static str] {
    match kind {
        ResourceKind::Interfaces => &["vlan"],
        ResourceKind::FirewallFilter => &["zones"],
        ResourceKind::DnsResolver => &["host_overrides", "domain_overrides"],
        ResourceKind::Routes
        | ResourceKind::WanPppoe
        | ResourceKind::FirewallNat
        | ResourceKind::DhcpV4 => &[],
    }
}

/// Smaller tables on a small target. The numbers are those of the example in the protocol
/// ADR, and nobody has measured them.
fn constraints(kind: ResourceKind, profile: ResourceProfile) -> BTreeMap<String, i64> {
    let limit = match kind {
        _ if profile == ResourceProfile::Recommended => None,
        ResourceKind::Interfaces => Some(("max_vlans", 16)),
        ResourceKind::FirewallFilter => Some(("max_rules", 200)),
        _ => None,
    };
    limit
        .map(|(name, value)| (name.to_owned(), value))
        .into_iter()
        .collect()
}

fn reason(kind: ResourceKind) -> &'static str {
    match kind {
        ResourceKind::Interfaces | ResourceKind::Routes => {
            "this adapter is read-only and leaves out entries that the contract cannot describe"
        }
        ResourceKind::WanPppoe | ResourceKind::FirewallFilter => {
            "this adapter is read-only and reports only whether there is a configuration"
        }
        ResourceKind::FirewallNat | ResourceKind::DhcpV4 => {
            "this adapter is read-only and describes only what the contract can express"
        }
        ResourceKind::DnsResolver => {
            "this adapter is read-only and describes only what the contract can express; \
             DNSSEC and DNS over TLS are not supported"
        }
    }
}

/// What a change would interrupt, once there is one.
fn disruption(kind: ResourceKind) -> Disruption {
    match kind {
        ResourceKind::Interfaces | ResourceKind::WanPppoe => Disruption::Link,
        ResourceKind::Routes => Disruption::Sessions,
        ResourceKind::FirewallFilter
        | ResourceKind::FirewallNat
        | ResourceKind::DhcpV4
        | ResourceKind::DnsResolver => Disruption::None,
    }
}

fn read_only(kind: ResourceKind) -> ProtocolError {
    ProtocolError::at(
        ErrorCode::WriteBlocked,
        format!("/resources/{}", kind.as_str()),
        READ_ONLY,
    )
}

fn managed_kinds(resources: &Resources) -> impl Iterator<Item = ResourceKind> {
    fn managed<T>(section: &Option<Section<T>>) -> bool {
        matches!(section, Some(Section::Managed(_)))
    }
    [
        (ResourceKind::Interfaces, managed(&resources.interfaces)),
        (ResourceKind::Routes, managed(&resources.routes)),
        (ResourceKind::WanPppoe, managed(&resources.wan_pppoe)),
        (
            ResourceKind::FirewallFilter,
            managed(&resources.firewall_filter),
        ),
        (ResourceKind::FirewallNat, managed(&resources.firewall_nat)),
        (ResourceKind::DhcpV4, managed(&resources.dhcp_v4)),
        (ResourceKind::DnsResolver, managed(&resources.dns_resolver)),
    ]
    .into_iter()
    .filter_map(|(kind, managed)| managed.then_some(kind))
}

impl<H: OpenWrtHost> Adapter for OpenWrtReadOnlyAdapter<H> {
    fn probe(&self) -> Probe {
        self.probe_capabilities()
    }

    /// It never fails. A section that cannot be read is `Unmanaged`, and the capability
    /// report has the reason.
    fn observe(&self) -> Result<Resources, ProtocolError> {
        Ok(self.snapshot().resources())
    }

    /// Not read yet, so a device with a management path accepts no document.
    fn links(&self) -> Result<Vec<Link>, ProtocolError> {
        Err(ProtocolError::new(
            ErrorCode::AdapterCheckFailed,
            "this adapter does not read the hardware addresses of the ports",
        ))
    }

    fn checkers(&self) -> BTreeSet<ResourceKind> {
        BTreeSet::new()
    }

    /// Every managed section is a finding. This adapter has no checker for it, and a
    /// document that nobody checked is not valid.
    fn validate(&self, context: Context<'_>, desired: &DesiredState) -> Vec<ProtocolError> {
        let mut findings = context.policy.check(&desired.resources);
        findings.extend(managed_kinds(&desired.resources).map(read_only));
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

/// Refuses everything. An engine with commit-confirm on this adapter is still read-only,
/// because the capabilities have no write access.
impl<H: OpenWrtHost> WriteAdapter for OpenWrtReadOnlyAdapter<H> {
    fn apply_step(
        &mut self,
        _image: &Image,
        kind: ResourceKind,
        _limit: Duration,
    ) -> Result<(), ProtocolError> {
        Err(read_only(kind))
    }

    /// Always an error. **The router keeps forwarding**, so a guard must not count on this
    /// adapter.
    fn enter_recovery(&mut self) -> Result<(), ProtocolError> {
        Err(ProtocolError::new(
            ErrorCode::WriteBlocked,
            "this adapter only reads, the router runs what it ran before",
        ))
    }

    /// Never a success, also if the router already runs the image.
    fn restore(&mut self, _image: &Image) -> bool {
        false
    }
}
