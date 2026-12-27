//! Linux write path for firewall, NAT, DNS and DHCP.
//!
//! [`LinuxServiceAdapter`] compiles an atomic nftables batch, an Unbound configuration and
//! a dnsmasq configuration. Nothing in this repository uses the adapter at run time yet.
//!
//! # When it changes something
//!
//! Only after [`with_revert_guard`](LinuxServiceAdapter::with_revert_guard). Without it no
//! resource has write access, so the engine lists no `tx.*` operation, and
//! [`apply_step`](WriteAdapter::apply_step), [`restore`](WriteAdapter::restore) and
//! [`enter_recovery`](WriteAdapter::enter_recovery) refuse. With it the engine still calls them
//! only for an armed transaction that the guard has acknowledged.
//!
//! # One step
//!
//! 1. Compile the section, see [`Artifact`].
//! 2. Store the artifact. Nothing uses it yet.
//! 3. Ask the checker of the daemon about the stored file.
//! 4. Switch the daemon to it, in one rename on tmpfs, see [`TargetRoot`].
//! 5. Restart the daemon and look whether it runs.
//!
//! A step that fails stays as it is. The guard restores the whole last-known-good image, without
//! the checkers: a checker that has disappeared must not stop a revert.
//!
//! With a managed filter, it restricts resolver ingress to `dns.listen` before applying
//! service changes. DNS and DHCP health here means that the process runs. Recovery relies on
//! forwarding already being disabled because this adapter does not configure WAN or sysctls.

mod command;
mod firewall;
mod render;
mod rules;
mod target;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use routerd_engine::adapter::STEP_LIMIT;
use routerd_engine::diff::ResourcePlan;
use routerd_engine::store::Image;
use routerd_engine::{Adapter, Context, Link, LocalPolicy, Probe, WriteAdapter};
use routerd_protocol::capabilities::{Access, RevertSurvives};
use routerd_protocol::common::{IfName, ResourceKind, Sha256, Uuid, ZoneName};
use routerd_protocol::desired_state::{DesiredState, Resources, Section};
use routerd_protocol::transaction::{AffectedResource, EvidenceType, ExternalEffect, RiskClass};
use routerd_protocol::{ErrorCode, ProtocolError};

pub use command::{
    check_on_host, CommandError, CommandRunner, ConfigPath, ConntrackFamily, Daemon, HostRunner,
    WriteCommand, WritePoint,
};
pub use firewall::NftArtifact;
pub use target::{Artifact, TargetRoot};

use crate::adapter::{id, managed_kinds, LinuxReadOnlyAdapter};
use crate::host::HostProbe;
use crate::parse;
use crate::state::ServiceHealth;
use crate::system::{ReadCommand, SystemFile, SystemProbe, Tool};
use target::{managed_section, Loaded, Switch};

/// Longest time for one checker.
const CHECK_LIMIT: Duration = Duration::from_secs(10);

/// What a daemon runs.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Running {
    /// An artifact of this adapter, made from this section.
    Ours(Box<Resources>),
    /// The configuration of the platform.
    Platform,
    Nothing,
    /// Something else: a change that was interrupted, an artifact that was edited, or a daemon
    /// that should run and does not.
    Unsettled {
        health: ServiceHealth,
        configured: bool,
    },
}

/// Changes the firewall, NAT, DNS and DHCP of a Linux host.
#[derive(Debug)]
pub struct LinuxServiceAdapter<P, R> {
    reader: LinuxReadOnlyAdapter<P>,
    runner: R,
    target: TargetRoot,
    firewall: Option<firewall::Firewall>,
    revert_survives: Vec<RevertSurvives>,
}

impl LinuxServiceAdapter<HostProbe, HostRunner> {
    /// The host this process runs on.
    pub fn host() -> Result<Self, ProtocolError> {
        Ok(Self::new(
            TargetRoot::new("/")?,
            HostProbe::default(),
            HostRunner(()),
        ))
    }
}

impl<P: SystemProbe, R: CommandRunner> LinuxServiceAdapter<P, R> {
    /// An adapter that can only read and check.
    pub fn new(target: TargetRoot, system: P, runner: R) -> Self {
        Self {
            reader: LinuxReadOnlyAdapter::new(system),
            runner,
            target,
            firewall: None,
            revert_survives: Vec::new(),
        }
    }

    /// Let it write. The caller promises that a guard of its own runs on this device and that
    /// an unconfirmed change goes back after each of these events. Less than every event of the
    /// contract is not enough, and the adapter stays read-only.
    #[must_use]
    pub fn with_revert_guard(mut self, survives: Vec<RevertSurvives>) -> Self {
        self.revert_survives = survives;
        self
    }

    /// Enable management of an owned nftables table. The engine and independent guard
    /// must use the same local policy and zone bindings. Zone bindings describe existing
    /// interfaces until this adapter can manage links.
    #[must_use]
    pub fn with_firewall(
        mut self,
        policy: LocalPolicy,
        zones: BTreeMap<ZoneName, Vec<IfName>>,
    ) -> Self {
        self.firewall = Some(firewall::Firewall { policy, zones });
        self
    }

    fn firewall(&self) -> Option<firewall::Device<'_, P, R>> {
        Some(firewall::Device {
            firewall: self.firewall.as_ref()?,
            system: self.reader.system(),
            runner: &self.runner,
            target: &self.target,
        })
    }

    /// The part that reads the host.
    pub fn reader(&self) -> &LinuxReadOnlyAdapter<P> {
        &self.reader
    }

    fn can_write(&self) -> bool {
        let mut events = RevertSurvives::ALL.iter();
        events.all(|event| self.revert_survives.contains(event))
    }

    fn check_armed(&self) -> Result<(), ProtocolError> {
        if self.can_write() {
            return Ok(());
        }
        Err(ProtocolError::new(
            ErrorCode::WriteBlocked,
            "no guard was promised that would revert a change of this device",
        ))
    }

    fn health(
        &self,
        daemon: Daemon,
        deadline: Option<Instant>,
    ) -> Result<ServiceHealth, ProtocolError> {
        let system = self.reader.system();
        let output = match deadline {
            Some(deadline) => system.run_until(ReadCommand::Services, deadline),
            None => system.run(ReadCommand::Services),
        }?;
        let services = parse::services(&output)?;
        let mut found = services.into_iter();
        let found = found.find(|(service, _)| *service == daemon.service());
        Ok(found.map_or(ServiceHealth::Unknown, |(_, health)| health))
    }

    fn running(&self, daemon: Daemon, deadline: Option<Instant>) -> Result<Running, ProtocolError> {
        let health = self.health(daemon, deadline)?;
        let switch = self.target.switch(daemon)?;
        let loaded = self.target.loaded(daemon)?;
        let configured = switch != Switch::Off || loaded != Loaded::Never;
        let unsettled = Running::Unsettled { health, configured };
        Ok(match (switch, loaded) {
            (Switch::Off, Loaded::Never) => match health {
                ServiceHealth::Active => Running::Platform,
                ServiceHealth::Inactive | ServiceHealth::Failed => Running::Nothing,
                ServiceHealth::Changing | ServiceHealth::Unknown => unsettled,
            },
            (Switch::Artifact(switch), Loaded::Artifact(loaded))
                if switch == loaded && health == ServiceHealth::Active =>
            {
                let section = self.target.section(daemon, &switch);
                section.map_or(unsettled, |section| Running::Ours(Box::new(section)))
            }
            _ => unsettled,
        })
    }

    /// Whether a daemon runs that is not settled.
    fn is_up(
        &self,
        daemon: Daemon,
        health: ServiceHealth,
        configured: bool,
    ) -> Result<bool, ProtocolError> {
        match health {
            ServiceHealth::Active => Ok(true),
            ServiceHealth::Inactive | ServiceHealth::Failed => Ok(false),
            ServiceHealth::Changing | ServiceHealth::Unknown => {
                if configured {
                    return Ok(true);
                }
                if !self.reader.system().installed(daemon.tool()) {
                    return Ok(false);
                }
                Err(ProtocolError::at(
                    ErrorCode::Busy,
                    path(daemon.kind()),
                    format!("nobody can tell yet whether {} runs", daemon.unit()),
                ))
            }
        }
    }

    /// What a daemon should run for these sections.
    fn wanted(resources: &Resources, daemon: Daemon) -> Running {
        if let Some(section) = managed_section(resources, daemon) {
            return Running::Ours(Box::new(section));
        }
        let is_unmanaged = match daemon {
            Daemon::Dns => matches!(resources.dns_resolver, Some(Section::Unmanaged)),
            Daemon::Dhcp => matches!(resources.dhcp_v4, Some(Section::Unmanaged)),
        };
        if is_unmanaged {
            Running::Platform
        } else {
            Running::Nothing
        }
    }

    /// Run one command of a step, in the time that the step has left.
    fn run(
        &self,
        daemon: Daemon,
        command: WriteCommand<'_>,
        deadline: Instant,
    ) -> Result<(), ProtocolError> {
        let left = deadline.saturating_duration_since(Instant::now());
        let done = self.runner.run(command, left);
        done.map_err(|error| step_failed(daemon, &error))
    }

    fn reached(&self, daemon: Daemon, point: WritePoint) -> Result<(), ProtocolError> {
        let reached = self.runner.reached(daemon, point);
        reached.map_err(|error| step_failed(daemon, &error))
    }

    fn check(
        &self,
        daemon: Daemon,
        config: &ConfigPath,
        limit: Duration,
    ) -> Result<(), ProtocolError> {
        let checked = self.runner.run(WriteCommand::Check(daemon, config), limit);
        checked.map_err(|error| {
            let message = error.describe(Some(config));
            ProtocolError::at(ErrorCode::AdapterCheckFailed, path(daemon.kind()), message)
        })
    }

    /// Bring one daemon to what an image says about it.
    fn put(
        &self,
        image: &Image,
        daemon: Daemon,
        limit: Duration,
        checks: bool,
    ) -> Result<(), ProtocolError> {
        self.check_armed()?;
        let deadline = Instant::now() + limit.min(STEP_LIMIT);
        let wanted = Self::wanted(&image.resources, daemon);
        // Not only for speed: a restore covers daemons that the change has not touched.
        if self
            .running(daemon, Some(deadline))
            .is_ok_and(|running| running == wanted)
        {
            return Ok(());
        }
        let Some(artifact) = Artifact::compile(daemon, &image.resources)? else {
            return self.hand_back(daemon, wanted == Running::Platform, deadline);
        };
        let digest = artifact.digest();
        self.reached(daemon, WritePoint::Rendered)?;
        let in_use: Vec<Sha256> = match self.target.switch(daemon)? {
            Switch::Artifact(in_use) => vec![in_use],
            Switch::Off | Switch::Unknown => Vec::new(),
        };
        let keep: Vec<&Sha256> = in_use.iter().chain([digest]).collect();
        self.target.clean(daemon, &keep);
        self.target.store(&artifact)?;
        self.reached(daemon, WritePoint::Written)?;
        if checks {
            let left = deadline.saturating_duration_since(Instant::now());
            let config = self.target.config_path(daemon, digest);
            self.check(daemon, &config, left.min(CHECK_LIMIT))?;
            self.reached(daemon, WritePoint::Checked)?;
        }

        // From here on it is not known what the daemon runs, until the last line.
        self.target.set_loaded(daemon, &Loaded::Unsettled)?;
        // Without the program the restart fails, and that error says more.
        let program = self.reader.system().location(daemon.tool());
        let program = program.unwrap_or(daemon.tool().paths()[0]);
        self.target.set_switch(daemon, Some((digest, program)))?;
        self.reached(daemon, WritePoint::Swapped)?;
        self.start(daemon, deadline)?;
        self.target
            .set_loaded(daemon, &Loaded::Artifact(digest.clone()))
    }

    /// Load the units and start the daemon again. An error if it does not run afterwards.
    fn start(&self, daemon: Daemon, deadline: Instant) -> Result<(), ProtocolError> {
        self.run(daemon, WriteCommand::ReloadUnits, deadline)?;
        self.reached(daemon, WritePoint::UnitsReloaded)?;
        // There may be nothing to forget. The restart tells whether it works.
        let _ = self.run(daemon, WriteCommand::ForgetFailures(daemon), deadline);
        self.run(daemon, WriteCommand::Restart(daemon), deadline)?;
        self.reached(daemon, WritePoint::Restarted)?;
        if self.health(daemon, Some(deadline))? == ServiceHealth::Active {
            return Ok(());
        }
        Err(ProtocolError::at(
            ErrorCode::ApplyFailed,
            path(daemon.kind()),
            format!("{} does not run after its start", daemon.unit()),
        ))
    }

    /// Give a daemon back to the platform, which had it running or not.
    fn hand_back(
        &self,
        daemon: Daemon,
        runs: bool,
        deadline: Instant,
    ) -> Result<(), ProtocolError> {
        self.target.set_loaded(daemon, &Loaded::Unsettled)?;
        self.target.set_switch(daemon, None)?;
        self.reached(daemon, WritePoint::Swapped)?;
        if runs {
            self.start(daemon, deadline)?;
        } else {
            self.run(daemon, WriteCommand::ReloadUnits, deadline)?;
            self.stop(daemon, deadline)?;
        }
        self.target.set_loaded(daemon, &Loaded::Never)
    }

    fn stop(&self, daemon: Daemon, deadline: Instant) -> Result<(), ProtocolError> {
        // An error also for a unit that does not exist, and then there is nothing to stop.
        let stopped = self.run(daemon, WriteCommand::Stop(daemon), deadline);
        match self.health(daemon, Some(deadline))? {
            ServiceHealth::Inactive | ServiceHealth::Failed => Ok(()),
            ServiceHealth::Active | ServiceHealth::Changing | ServiceHealth::Unknown => {
                stopped?;
                Err(ProtocolError::at(
                    ErrorCode::ApplyFailed,
                    path(daemon.kind()),
                    format!("{} does not stop", daemon.unit()),
                ))
            }
        }
    }

    /// An error unless the kernel forwards nothing. This adapter cannot turn it off.
    fn check_forwards_nothing(&self) -> Result<(), ProtocolError> {
        let off = |file| {
            self.reader
                .system()
                .read(file)
                .map(|text| text.trim() == "0")
        };
        let v4 = off(SystemFile::Ipv4Forwarding)?;
        let v6 = match off(SystemFile::Ipv6Forwarding) {
            // A kernel without IPv6.
            Err(crate::system::ProbeError::Missing(_)) => true,
            off => off?,
        };
        if v4 && v6 {
            return Ok(());
        }
        Err(ProtocolError::new(
            ErrorCode::OperationUnsupported,
            "DNS and DHCP are off, but IP forwarding remains enabled",
        ))
    }

    fn check_resolver_handoff(&self, resources: &Resources) -> Result<(), ProtocolError> {
        if firewall::managed(resources)
            && !firewall::manages_dns(resources)
            && (self.target.switch(Daemon::Dns)? != Switch::Off
                || self.target.loaded(Daemon::Dns)? != Loaded::Never)
        {
            return Err(ProtocolError::at(
                ErrorCode::OperationUnsupported,
                path(ResourceKind::DnsResolver),
                "the managed resolver needs its ingress protection until it is handed back to the platform",
            ));
        }
        Ok(())
    }
}

fn path(kind: ResourceKind) -> String {
    format!("/resources/{}", kind.as_str())
}

fn step_failed(daemon: Daemon, error: &CommandError) -> ProtocolError {
    let message = error.describe(None);
    ProtocolError::at(ErrorCode::ApplyFailed, path(daemon.kind()), message)
}

fn unsupported(kind: ResourceKind) -> ProtocolError {
    ProtocolError::at(
        ErrorCode::OperationUnsupported,
        path(kind),
        "this resource has no write path in this adapter configuration",
    )
}

impl<P: SystemProbe, R: CommandRunner> Adapter for LinuxServiceAdapter<P, R> {
    /// The report of the read-only adapter, with write access for DNS and DHCP if their daemon
    /// is installed. A checker that is missing changes nothing here, because its error says more.
    /// DNSSEC needs the root key, which the package of Unbound puts in its place.
    fn probe(&self) -> Probe {
        let mut probe = self.reader.probe_capabilities();
        if !self.can_write() {
            return probe;
        }
        let system = self.reader.system();
        for daemon in Daemon::ALL {
            let mut resources = probe.resources.iter_mut();
            let resource = resources.find(|r| r.id.as_str() == daemon.kind().as_str());
            let Some(resource) = resource else {
                continue;
            };
            let needed = [daemon.tool(), Tool::Systemctl];
            if let Some(missing) = needed.into_iter().find(|tool| !system.installed(*tool)) {
                resource.access = Access::None;
                resource.reason = Some(format!("{} is not installed", missing.name()));
                continue;
            }
            resource.access = Access::Write;
            resource.reason = None;
            resource.features = match daemon {
                Daemon::Dns => {
                    let dnssec = self.target.has_trust_anchor().then_some("dnssec");
                    let others = ["host_overrides", "domain_overrides", "dns_over_tls"];
                    others.into_iter().chain(dnssec).map(id).collect()
                }
                Daemon::Dhcp => Vec::new(),
            };
            resource.constraints = BTreeMap::new();
        }
        if self
            .firewall()
            .is_some_and(|firewall| firewall.tools_present())
        {
            for resource in &mut probe.resources {
                if resource.access != Access::Read
                    || !firewall::KINDS
                        .iter()
                        .any(|kind| resource.id.as_str() == kind.as_str())
                {
                    continue;
                }
                resource.access = Access::Write;
                resource.reason = None;
                if resource.id.as_str() == ResourceKind::FirewallFilter.as_str() {
                    resource.features = vec![id("zones")];
                }
            }
        }
        probe.recovery.revert_survives = self.revert_survives.clone();
        probe.recovery.confirm_evidence = vec![EvidenceType::Local, EvidenceType::OperatorSigned];
        probe
    }

    /// DNS and DHCP are `Managed` only while the daemon runs an intact artifact of this adapter
    /// that it has loaded. Everything else that runs is `Unmanaged`, and what does not run is not
    /// there. A revert of the first change goes by this, so it is an error while a service of the
    /// platform is on its way up or down.
    fn observe(&self) -> Result<Resources, ProtocolError> {
        let mut resources = self.reader.observe()?;
        for daemon in Daemon::ALL {
            let unmanaged = || (Some(Section::Unmanaged), Some(Section::Unmanaged));
            let (dns, dhcp) = match self.running(daemon, None)? {
                Running::Ours(section) => (section.dns_resolver, section.dhcp_v4),
                Running::Platform => unmanaged(),
                Running::Unsettled { health, configured }
                    if self.is_up(daemon, health, configured)? =>
                {
                    unmanaged()
                }
                Running::Unsettled { .. } | Running::Nothing => (None, None),
            };
            match daemon {
                Daemon::Dns => resources.dns_resolver = dns,
                Daemon::Dhcp => resources.dhcp_v4 = dhcp,
            }
        }
        if let Some(firewall) = self.firewall() {
            firewall.observe(&mut resources)?;
        }
        Ok(resources)
    }

    fn links(&self) -> Result<Vec<Link>, ProtocolError> {
        self.reader.links()
    }

    fn checkers(&self) -> BTreeSet<ResourceKind> {
        let system = self.reader.system();
        let has_checker = |daemon: &Daemon| system.installed(daemon.checker());
        let daemons = Daemon::ALL.into_iter().filter(has_checker);
        let mut checkers: BTreeSet<_> = daemons.map(Daemon::kind).collect();
        if self
            .firewall()
            .is_some_and(|firewall| firewall.tools_present())
        {
            checkers.extend(firewall::KINDS);
        }
        checkers
    }

    /// The rules of the document against the interfaces of this host, and the checkers of the
    /// daemons on the compiled files. Those are in a directory of their own, and no daemon
    /// reads them.
    fn validate(&self, context: Context<'_>, desired: &DesiredState) -> Vec<ProtocolError> {
        let resources = &desired.resources;
        let mut findings = context.policy.check(resources);
        let firewall = self.firewall();
        let foreign = managed_kinds(resources).filter(|kind| {
            Daemon::of(*kind).is_none() && !(firewall.is_some() && firewall::KINDS.contains(kind))
        });
        findings.extend(foreign.map(unsupported));
        if let Some(firewall) = firewall {
            findings.extend(firewall.validate(context.policy, resources).err());
            findings.extend(self.check_resolver_handoff(resources).err());
        }
        let manages = |daemon: &Daemon| managed_section(resources, *daemon).is_some();
        let daemons: Vec<Daemon> = Daemon::ALL.into_iter().filter(manages).collect();
        if daemons.is_empty() {
            return findings;
        }
        let links = self.reader.system().run(ReadCommand::Addresses);
        match links.and_then(|text| parse::links(&text)) {
            Ok(links) => findings.extend(rules::check(resources, &links)),
            Err(error) => findings.push(error.into()),
        }
        for daemon in daemons {
            let at = path(daemon.kind());
            // The checker would only repeat it, in other words.
            let mut known = findings.iter().filter_map(ProtocolError::path);
            if known.any(|path| path.starts_with(&at)) {
                continue;
            }
            let checked = Artifact::compile(daemon, resources).and_then(|artifact| {
                let Some(artifact) = artifact else {
                    return Ok(());
                };
                let scratch = self.target.scratch(&artifact)?;
                self.check(daemon, &scratch.config, CHECK_LIMIT)
            });
            findings.extend(checked.err());
        }
        findings
    }

    fn plan(
        &self,
        context: Context<'_>,
        current: &Resources,
        desired: &Resources,
    ) -> Result<ResourcePlan, ProtocolError> {
        let mut plan = ResourcePlan::between(context, current, desired)?;
        let filter = ResourceKind::FirewallFilter.as_str();
        let listener_change = firewall::listeners(current) != firewall::listeners(desired);
        let removes_nat = firewall::manages_nat(current) && !firewall::manages_nat(desired);
        if self.firewall.is_some()
            && firewall::managed(desired)
            && (listener_change || removes_nat)
            && !plan
                .affected
                .iter()
                .any(|resource| resource.resource.as_str() == filter)
        {
            if let Some(capability) = context.capabilities.resource(filter) {
                plan.affected.insert(
                    0,
                    AffectedResource {
                        resource: capability.id.clone(),
                        disruption: capability.disruption,
                        summary: Some(
                            "update resolver ingress or NAT in the firewall batch".to_owned(),
                        ),
                    },
                );
                if !removes_nat {
                    plan.external_effects.push(ExternalEffect {
                        resource: capability.id.clone(),
                        summary: "connections opened under the new rules are cut by a revert"
                            .to_owned(),
                    });
                }
                plan.risk = RiskClass::High;
            }
        }
        Ok(plan)
    }
}

impl<P: SystemProbe, R: CommandRunner> WriteAdapter for LinuxServiceAdapter<P, R> {
    fn apply_step(
        &mut self,
        image: &Image,
        kind: ResourceKind,
        limit: Duration,
    ) -> Result<(), ProtocolError> {
        self.check_armed()?;
        if firewall::KINDS.contains(&kind) {
            if self.firewall.is_none() {
                return Err(unsupported(kind));
            }
            return Err(ProtocolError::at(
                ErrorCode::WriteBlocked,
                path(kind),
                "a firewall apply needs a transaction identity for conntrack cleanup",
            ));
        }
        let daemon = Daemon::of(kind).ok_or_else(|| unsupported(kind))?;
        self.put(image, daemon, limit, true)
    }

    fn apply_transaction_step(
        &mut self,
        image: &Image,
        kind: ResourceKind,
        limit: Duration,
        transaction: &Uuid,
    ) -> Result<(), ProtocolError> {
        self.check_armed()?;
        if firewall::KINDS.contains(&kind) {
            let firewall = self.firewall().ok_or_else(|| unsupported(kind))?;
            return firewall.put(&image.resources, limit, Some(transaction), true);
        }
        self.apply_step(image, kind, limit)
    }

    /// Stop DNS and DHCP and forget their configuration. The one of the platform does not start
    /// either.
    ///
    /// `Ok` only if both are off **and** IP forwarding is disabled. The firewall stays in
    /// place for management. This adapter cannot isolate the WAN and disable forwarding.
    fn enter_recovery(&mut self) -> Result<(), ProtocolError> {
        self.check_armed()?;
        let deadline = Instant::now() + STEP_LIMIT;
        // A daemon that does not stop is no reason to let the other one run.
        let off = Daemon::ALL.map(|daemon| {
            let off = self.hand_back(daemon, false, deadline);
            if off.is_err() {
                // It can have failed before it came to this, and a daemon that is off is worth
                // more than a clean record of it.
                let _ = self.stop(daemon, deadline);
            }
            off
        });
        off.into_iter().collect::<Result<(), _>>()?;
        self.check_forwards_nothing()
    }

    /// Whether each daemon of the image runs, with files that have the digests of the artifact
    /// it has loaded, and with the section of the image.
    fn verify(&self, image: &Image) -> bool {
        if firewall::applies_to(image)
            && !self
                .firewall()
                .is_some_and(|firewall| firewall.verify(&image.resources))
        {
            return false;
        }
        image
            .kinds
            .iter()
            .filter(|kind| !firewall::KINDS.contains(kind))
            .all(|kind| {
                Daemon::of(*kind).is_some_and(|daemon| {
                    let wanted = Self::wanted(&image.resources, daemon);
                    self.running(daemon, None)
                        .is_ok_and(|running| running == wanted)
                })
            })
    }

    /// Without the checkers. The daemon has run this before, and whether it does so again is
    /// what [`verify`](WriteAdapter::verify) tells.
    fn restore(&mut self, image: &Image) -> bool {
        self.restore_image(image, Restore::Boot)
    }

    fn restore_transaction(&mut self, image: &Image, transaction: Option<&Uuid>) -> bool {
        self.restore_image(image, Restore::Revert(transaction))
    }

    fn transaction_committed(&mut self, transaction: &Uuid) {
        if let Some(firewall) = self.firewall() {
            firewall.confirmed(transaction);
        }
    }
}

enum Restore<'a> {
    Boot,
    Revert(Option<&'a Uuid>),
}

impl<P: SystemProbe, R: CommandRunner> LinuxServiceAdapter<P, R> {
    fn restore_image(&self, image: &Image, restore: Restore<'_>) -> bool {
        if !self.can_write() {
            return false;
        }
        let firewall = self.firewall().filter(|_| firewall::applies_to(image));
        let put_firewall = firewall
            .as_ref()
            .map(|firewall| firewall.put(&image.resources, STEP_LIMIT, None, false));
        let cleaned = match (&firewall, put_firewall, restore) {
            (Some(firewall), Some(Ok(())), Restore::Revert(transaction)) => {
                firewall.cleanup(transaction).is_ok()
            }
            (_, Some(Err(_)), _) => false,
            _ => true,
        };
        for daemon in Daemon::ALL
            .into_iter()
            .filter(|daemon| image.kinds.contains(&daemon.kind()))
        {
            // A failure in one resource must not prevent restoring the others.
            let _ = self.put(image, daemon, STEP_LIMIT, false);
        }
        cleaned && self.verify(image)
    }
}
