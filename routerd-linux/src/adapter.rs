//! The adapter: capabilities, state, and a refusal of every change.

use std::collections::{BTreeMap, BTreeSet};
use std::env::consts::ARCH;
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

use crate::host::HostProbe;
use crate::parse::{self, Family};
use crate::state::{self, Conntrack, Firewall, LinuxState, RouteEntry};
use crate::system::{ProbeError, ReadCommand, SystemFile, SystemProbe, Tool};

const DESCRIBED: &str = "this adapter is read-only";
const PRESENCE: &str =
    "this adapter is read-only and reports only whether there is a configuration";

/// Reads a Linux host and refuses to change it.
///
/// It asks its [`SystemProbe`] again on every call and remembers nothing. With a
/// [`HostProbe`] a call can therefore take several seconds. Use a [`Reading`](crate::Reading)
/// where nothing may wait that long.
#[derive(Debug, Clone, Copy, Default)]
pub struct LinuxReadOnlyAdapter<P = HostProbe> {
    system: P,
}

impl LinuxReadOnlyAdapter {
    /// The host this process runs on.
    pub fn host() -> Self {
        Self::new(HostProbe::default())
    }
}

impl<P: SystemProbe> LinuxReadOnlyAdapter<P> {
    pub fn new(system: P) -> Self {
        Self { system }
    }

    pub fn system(&self) -> &P {
        &self.system
    }

    /// Everything the adapter can read, with what the contract has no field for.
    pub fn snapshot(&self) -> LinuxState {
        LinuxState {
            tools: self.tools(),
            links: self
                .system
                .run(ReadCommand::Addresses)
                .and_then(|text| parse::links(&text)),
            routes: self.routes(),
            firewall: self.firewall(),
            conntrack: self.conntrack(),
            services: self
                .system
                .run(ReadCommand::Services)
                .and_then(|text| parse::services(&text)),
        }
    }

    /// What the host offers. No resource has write access, and no revert is promised, so
    /// the engine lists no `tx.*` operation.
    ///
    /// It contains nothing that changes by itself, such as the state of a service,
    /// because a plan is valid only for one capability report.
    pub fn probe_capabilities(&self) -> Probe {
        let tools = self.tools();
        let with = |tool: Tool, reason: &str| {
            if tools.contains(&tool) {
                (Access::Read, reason.to_owned())
            } else {
                (Access::None, format!("{} is not installed", tool.name()))
            }
        };
        let firewall = match self.firewall() {
            Ok(_) => (Access::Read, PRESENCE.to_owned()),
            Err(error @ ProbeError::Failed(..)) => (
                Access::None,
                format!("{error}, and reading the ruleset needs CAP_NET_ADMIN"),
            ),
            Err(error) => (Access::None, error.to_string()),
        };
        let resources = ResourceKind::ALL
            .into_iter()
            .map(|kind| {
                let (access, reason) = match kind {
                    ResourceKind::Interfaces | ResourceKind::Routes => with(Tool::Ip, DESCRIBED),
                    ResourceKind::WanPppoe => with(Tool::Pppd, PRESENCE),
                    ResourceKind::FirewallFilter | ResourceKind::FirewallNat => firewall.clone(),
                    ResourceKind::DhcpV4 => with(Tool::Dnsmasq, PRESENCE),
                    ResourceKind::DnsResolver => with(Tool::UnboundControl, PRESENCE),
                };
                let vlan = kind == ResourceKind::Interfaces && access == Access::Read;
                ResourceCapability {
                    id: id(kind.as_str()),
                    access,
                    features: vlan.then(|| id("vlan")).into_iter().collect(),
                    constraints: BTreeMap::new(),
                    disruption: disruption(kind),
                    reason: Some(reason),
                }
            })
            .collect();
        Probe {
            backend: self.backend(),
            desired_state_schemas: vec![SchemaVersion::V1.as_str().to_owned()],
            resources,
            recovery: Recovery {
                revert_survives: Vec::new(),
                // Nothing on the host tells whether it has a console.
                out_of_band: Vec::new(),
                confirm_evidence: Vec::new(),
                watchdog: false,
            },
            limits: Limits {
                max_frame_bytes: 8 * 1024 * 1024,
                confirm_window_seconds: ConfirmWindow {
                    min: 10,
                    default: 300,
                    max: 1800,
                },
                event_buffer_bytes: 64 << 20,
                sample_buffer_bytes: 16 << 20,
                generations_kept: 10,
                max_open_transactions: 1,
            },
        }
    }

    fn tools(&self) -> BTreeSet<Tool> {
        Tool::ALL
            .into_iter()
            .filter(|tool| self.system.installed(*tool))
            .collect()
    }

    fn backend(&self) -> Backend {
        let read = |file| self.system.read(file).ok();
        let unknown = || "unknown".to_owned();
        Backend {
            family: BackendKind::NativeLinux,
            adapter_version: env!("CARGO_PKG_VERSION").to_owned(),
            arch: ARCH.to_owned(),
            os: read(SystemFile::OsRelease)
                .and_then(|text| parse::os_name(&text))
                .unwrap_or_else(unknown),
            kernel: read(SystemFile::KernelRelease)
                .map(|text| text.trim().to_owned())
                .filter(|release| !release.is_empty())
                .unwrap_or_else(unknown),
        }
    }

    fn routes(&self) -> Result<Vec<RouteEntry>, ProbeError> {
        let mut routes = parse::routes(&self.system.run(ReadCommand::RoutesV4)?, Family::V4)?;
        // `ip -6` fails on a kernel without IPv6.
        match self.system.read(SystemFile::Ipv6Addresses) {
            Err(ProbeError::Missing(_)) => {}
            Err(error) => return Err(error),
            Ok(_) => {
                let text = self.system.run(ReadCommand::RoutesV6)?;
                routes.extend(parse::routes(&text, Family::V6)?);
            }
        }
        Ok(routes)
    }

    fn firewall(&self) -> Result<Firewall, ProbeError> {
        parse::ruleset(&self.system.run(ReadCommand::Ruleset)?)
    }

    fn conntrack(&self) -> Result<Conntrack, ProbeError> {
        let count = self.system.read(SystemFile::ConntrackCount)?;
        parse::conntrack(&count, &self.system.read(SystemFile::ConntrackMax)?)
    }
}

pub(crate) fn id(name: &str) -> CapabilityId {
    CapabilityId::new(name).expect("resource and feature names are capability IDs")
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
        DESCRIBED,
    )
}

pub(crate) fn managed_kinds(resources: &Resources) -> impl Iterator<Item = ResourceKind> {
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

impl<P: SystemProbe> Adapter for LinuxReadOnlyAdapter<P> {
    fn probe(&self) -> Probe {
        self.probe_capabilities()
    }

    fn observe(&self) -> Result<Resources, ProtocolError> {
        self.snapshot().resources()
    }

    fn links(&self) -> Result<Vec<Link>, ProtocolError> {
        let links = parse::links(&self.system.run(ReadCommand::Addresses)?)?;
        Ok(links.iter().filter_map(state::identity).collect())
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
impl<P: SystemProbe> WriteAdapter for LinuxReadOnlyAdapter<P> {
    fn apply_step(
        &mut self,
        _image: &Image,
        kind: ResourceKind,
        _limit: Duration,
    ) -> Result<(), ProtocolError> {
        Err(read_only(kind))
    }

    /// Always an error. **The host keeps forwarding**, so a guard must not count on this
    /// adapter.
    fn enter_recovery(&mut self) -> Result<(), ProtocolError> {
        Err(ProtocolError::new(
            ErrorCode::WriteBlocked,
            "this adapter only reads, the host runs what it ran before",
        ))
    }

    /// Never a success, also if the host already runs the image.
    fn restore(&mut self, _image: &Image) -> bool {
        false
    }
}
