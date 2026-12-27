//! Artifact and lifecycle of the owned nftables table.

mod compiler;
mod conntrack;

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use routerd_engine::canonical::{sha256, to_canonical};
use routerd_engine::store::Image;
use routerd_engine::LocalPolicy;
use routerd_protocol::common::{IfName, ResourceKind, Sha256, Uuid, ZoneName};
use routerd_protocol::desired_state::{Resources, Section};
use routerd_protocol::{ErrorCode, ProtocolError};
use serde_json::{json, Value};

use crate::system::{ReadCommand, SystemProbe, Tool};

use super::command::{CommandRunner, ConfigPath, WriteCommand};
use super::target::{self, Manifest, TargetRoot, SECTION};
use super::{CHECK_LIMIT, STEP_LIMIT};
use compiler::{FAMILY, TABLE};

pub(super) const KINDS: [ResourceKind; 2] =
    [ResourceKind::FirewallFilter, ResourceKind::FirewallNat];
const KIND: ResourceKind = ResourceKind::FirewallFilter;
const PATH: &str = "/resources/firewall.filter";
const OWNER: &str = "panoptikon-routerd";
const ARTIFACTS: &str = "/etc/panoptikon-routerd/nftables";
const RESTORE_ARTIFACTS: &str = "/run/panoptikon-routerd/firewall/artifacts";
const ACTIVE: &str = "/run/panoptikon-routerd/firewall/active";
const BATCH: &str = "apply.json";
const RULESET: &str = "ruleset.json";

fn error(code: ErrorCode, message: impl Into<String>) -> ProtocolError {
    ProtocolError::at(code, PATH, message)
}

/// Compiled firewall and NAT, including the DNS listener filter. The batch and the
/// listing used by the policy checker come from the same nftables JSON objects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NftArtifact {
    digest: Sha256,
    manifest: String,
    files: BTreeMap<String, String>,
}

fn entries(ruleset: &Value) -> Result<&Vec<Value>, ProtocolError> {
    ruleset
        .get("nftables")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            error(
                ErrorCode::LocalPolicyViolation,
                "cannot inspect the complete nftables ruleset",
            )
        })
}

/// The reserved name is not sufficient to identify a table we are allowed to replace.
fn table_present(ruleset: &Value) -> Result<bool, ProtocolError> {
    let mut present = false;
    for item in entries(ruleset)? {
        let table = &item["table"];
        if table["family"] != FAMILY || table["name"] != TABLE {
            continue;
        }
        if present || table["comment"] != OWNER {
            return Err(error(
                ErrorCode::LocalPolicyViolation,
                "the reserved nftables table is not owned by routerd",
            ));
        }
        present = true;
    }
    Ok(present)
}

fn in_owned_table(entry: &Value) -> bool {
    entry.as_object().is_some_and(|entry| {
        entry.iter().any(|(kind, object)| {
            object["family"] == FAMILY
                && object[if kind == "table" { "name" } else { "table" }] == TABLE
        })
    })
}

fn parse_ruleset(text: &str) -> Result<Value, ProtocolError> {
    serde_json::from_str(text).map_err(|_| {
        error(
            ErrorCode::LocalPolicyViolation,
            "nft did not return a ruleset in JSON",
        )
    })
}

/// The first add makes deletion idempotent. All commands are in one kernel batch.
fn replacement(objects: &[Value]) -> Result<String, ProtocolError> {
    let selector = json!({"table": {"family": FAMILY, "name": TABLE}});
    let mut commands = vec![json!({"add": selector}), json!({"delete": selector})];
    commands.extend(objects.iter().map(|object| json!({"add": object})));
    to_canonical(&json!({"nftables": commands}))
}

type OwnedRules = BTreeMap<(String, String), Vec<Value>>;

/// nft can merge adjoining CIDRs in an anonymous address set on readback.
fn address_intervals(value: &Value, ipv4: bool) -> Option<Value> {
    let number = |value: &Value| match value.as_str()?.parse::<IpAddr>().ok()? {
        IpAddr::V4(ip) if ipv4 => Some(u128::from(u32::from(ip))),
        IpAddr::V6(ip) if !ipv4 => Some(u128::from(ip)),
        _ => None,
    };
    let interval = |value: &Value| {
        if let Some(prefix) = value.get("prefix") {
            let address = number(&prefix["addr"])?;
            let length = u32::try_from(prefix["len"].as_u64()?).ok()?;
            let bits: u32 = if ipv4 { 32 } else { 128 };
            let host_bits = bits.checked_sub(length)?;
            let hosts = u128::MAX.checked_shr(128 - host_bits).unwrap_or(0);
            return Some((address & !hosts, address | hosts));
        }
        if let Some(range) = value.get("range").and_then(Value::as_array) {
            let [first, last] = range.as_slice() else {
                return None;
            };
            let (first, last) = (number(first)?, number(last)?);
            return (first <= last).then_some((first, last));
        }
        let address = number(value)?;
        Some((address, address))
    };
    let members = match value.get("set") {
        Some(set) => set.as_array()?.as_slice(),
        None => std::slice::from_ref(value),
    };
    let mut intervals: Vec<_> = members.iter().map(interval).collect::<Option<_>>()?;
    intervals.sort_unstable();
    let mut merged: Vec<(u128, u128)> = Vec::new();
    for (start, end) in intervals {
        if let Some(previous) = merged
            .last_mut()
            .filter(|last| start <= last.1.saturating_add(1))
        {
            previous.1 = previous.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    Some(json!(merged
        .into_iter()
        .map(|(start, end)| [start.to_string(), end.to_string()])
        .collect::<Vec<_>>()))
}

/// Ignore assigned handles and set element order. Preserve expression and rule order within
/// each chain. nft can group rules by chain in a different order than the compiler.
fn canonical_owned(ruleset: &Value) -> Option<OwnedRules> {
    fn normalize_protocol(value: &mut Value) {
        if let Some(set) = value.get_mut("set").and_then(Value::as_array_mut) {
            set.iter_mut().for_each(normalize_protocol);
            return;
        }
        let number = match value.as_str() {
            Some("icmp") => 1,
            Some("tcp") => 6,
            Some("udp") => 17,
            Some("ipv6-icmp" | "icmpv6") => 58,
            _ => return,
        };
        *value = json!(number);
    }

    fn normalize_match(fields: &mut serde_json::Map<String, Value>) {
        let Some(expression) = fields.get_mut("match").and_then(Value::as_object_mut) else {
            return;
        };
        if expression
            .get("left")
            .is_some_and(|left| left["meta"]["key"] == "l4proto")
        {
            if let Some(right) = expression.get_mut("right") {
                normalize_protocol(right);
            }
            return;
        }
        let Some(payload) = expression.get("left").and_then(|left| left.get("payload")) else {
            return;
        };
        let ipv4 = match (payload["protocol"].as_str(), payload["field"].as_str()) {
            (Some("ip"), Some("saddr" | "daddr")) => true,
            (Some("ip6"), Some("saddr" | "daddr")) => false,
            _ => return,
        };
        if let Some(right) = expression.get_mut("right") {
            if let Some(ranges) = address_intervals(right, ipv4) {
                *right = json!({"address_intervals": ranges});
            }
        }
    }

    fn normalize(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                normalize_match(fields);
                for (key, value) in fields {
                    normalize(value);
                    if key == "set" {
                        if let Some(set) = value.as_array_mut() {
                            set.sort_by_cached_key(Value::to_string);
                        }
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(normalize),
            _ => {}
        }
    }

    let mut grouped = OwnedRules::new();
    for entry in entries(ruleset)
        .ok()?
        .iter()
        .filter(|entry| in_owned_table(entry))
    {
        let mut fields = entry.as_object()?.iter();
        let (kind, object) = fields.next()?;
        if fields.next().is_some() {
            return None;
        }
        let name = match kind.as_str() {
            "table" => "",
            "rule" => object.get("chain")?.as_str()?,
            _ => object.get("name")?.as_str()?,
        };
        let mut object = object.clone();
        object.as_object_mut()?.remove("handle");
        normalize(&mut object);
        grouped
            .entry((kind.clone(), name.to_owned()))
            .or_default()
            .push(object);
    }
    Some(grouped)
}

impl NftArtifact {
    pub fn compile(
        resources: &Resources,
        policy: &LocalPolicy,
        host_links: &[IfName],
        zones: &BTreeMap<ZoneName, Vec<IfName>>,
    ) -> Result<Option<Self>, ProtocolError> {
        let mut listing = compiler::compile(resources, policy, host_links, zones)?;
        if entries(&listing)?.is_empty() {
            return Ok(None);
        }
        listing["nftables"][0]["table"]["comment"] = json!(OWNER);
        let section = Resources {
            firewall_filter: resources.firewall_filter.clone(),
            firewall_nat: resources.firewall_nat.clone(),
            ..Resources::default()
        };
        let files = BTreeMap::from([
            (SECTION.to_owned(), to_canonical(&section)?),
            (BATCH.to_owned(), replacement(entries(&listing)?)?),
            (RULESET.to_owned(), to_canonical(&listing)?),
        ]);
        let manifest = Manifest::text(KIND, &files)?;
        Ok(Some(Self {
            digest: sha256(manifest.as_bytes())?,
            manifest,
            files,
        }))
    }

    pub fn digest(&self) -> &Sha256 {
        &self.digest
    }

    pub fn batch(&self) -> &str {
        &self.files[BATCH]
    }

    pub fn ruleset(&self) -> &str {
        &self.files[RULESET]
    }

    /// The policy sees the whole readback, including objects outside the owned table.
    pub fn matches(&self, live: &str, policy: &LocalPolicy) -> bool {
        self.matches_owned(live) && policy.check_ruleset(live).is_empty()
    }

    fn matches_owned(&self, live: &str) -> bool {
        let Some(actual) = parse_ruleset(live)
            .ok()
            .and_then(|value| canonical_owned(&value))
        else {
            return false;
        };
        parse_ruleset(self.ruleset())
            .ok()
            .and_then(|value| canonical_owned(&value))
            .as_ref()
            == Some(&actual)
    }

    fn check_candidate(&self, live: &Value, policy: &LocalPolicy) -> Result<(), ProtocolError> {
        table_present(live)?;
        let mut candidate = entries(live)?.clone();
        candidate.retain(|object| !in_owned_table(object));
        candidate.extend(entries(&parse_ruleset(self.ruleset())?)?.iter().cloned());
        require_policy(policy, &to_canonical(&json!({"nftables": candidate}))?)
    }

    fn read(parent: &Path, digest: &Sha256) -> Option<Self> {
        let directory = parent.join(digest.as_str());
        let files = Manifest::read(&directory, digest, KIND, &[SECTION, BATCH, RULESET])?;
        let manifest = Manifest::text(KIND, &files).ok()?;
        Some(Self {
            digest: digest.clone(),
            manifest,
            files,
        })
    }

    fn store(&self, parent: &Path) -> Result<ConfigPath, ProtocolError> {
        if Self::read(parent, self.digest()).is_none() {
            TargetRoot::publish(parent, self.digest(), &self.files, &self.manifest)?;
        }
        Ok(ConfigPath(parent.join(self.digest().as_str()).join(BATCH)))
    }

    fn section(&self) -> Option<Resources> {
        serde_json::from_str(&self.files[SECTION]).ok()
    }
}

fn require_policy(policy: &LocalPolicy, text: &str) -> Result<(), ProtocolError> {
    match policy.check_ruleset(text).into_iter().next() {
        Some(finding) => Err(finding),
        None => Ok(()),
    }
}

pub(super) fn managed(resources: &Resources) -> bool {
    matches!(resources.firewall_filter, Some(Section::Managed(_)))
}

pub(super) fn manages_nat(resources: &Resources) -> bool {
    matches!(resources.firewall_nat, Some(Section::Managed(_)))
}

pub(super) fn manages_dns(resources: &Resources) -> bool {
    matches!(resources.dns_resolver, Some(Section::Managed(_)))
}

pub(super) fn listeners(resources: &Resources) -> BTreeSet<&IfName> {
    match &resources.dns_resolver {
        Some(Section::Managed(dns)) => dns.listen.iter().collect(),
        _ => BTreeSet::new(),
    }
}

pub(super) fn applies_to(image: &Image) -> bool {
    image.kinds.iter().any(|kind| KINDS.contains(kind))
}

/// Operator-owned configuration shared by routerd and the guard. Interface management itself
/// does not belong to this adapter.
#[derive(Debug)]
pub(super) struct Firewall {
    pub policy: LocalPolicy,
    pub zones: BTreeMap<ZoneName, Vec<IfName>>,
}

pub(super) struct Device<'a, P, R> {
    pub firewall: &'a Firewall,
    pub system: &'a P,
    pub runner: &'a R,
    pub target: &'a TargetRoot,
}

impl<P: SystemProbe, R: CommandRunner> Device<'_, P, R> {
    pub fn tools_present(&self) -> bool {
        self.system.installed(Tool::Nft) && self.system.installed(Tool::Conntrack)
    }

    fn compile(
        &self,
        resources: &Resources,
        deadline: Instant,
        check_listeners: bool,
    ) -> Result<Option<NftArtifact>, ProtocolError> {
        if !(managed(resources)
            || manages_nat(resources)
            || check_listeners && manages_dns(resources))
        {
            return Ok(None);
        }
        let addresses = self.system.run_until(ReadCommand::Addresses, deadline)?;
        let links = crate::parse::links(&addresses)?;
        let names: Vec<_> = links
            .into_iter()
            .filter_map(|link| IfName::new(link.name).ok())
            .collect();
        NftArtifact::compile(
            resources,
            &self.firewall.policy,
            &names,
            &self.firewall.zones,
        )
    }

    fn run(
        &self,
        command: WriteCommand<'_>,
        config: Option<&ConfigPath>,
        deadline: Instant,
        code: ErrorCode,
    ) -> Result<(), ProtocolError> {
        self.runner
            .run(command, deadline.saturating_duration_since(Instant::now()))
            .map_err(|fault| error(code, fault.describe(config)))
    }

    fn read_live(&self, deadline: Instant) -> Result<String, ProtocolError> {
        self.system
            .run_until(ReadCommand::FullRuleset, deadline)
            .map_err(Into::into)
    }

    fn active_digest(&self) -> Option<Sha256> {
        Sha256::new(target::read(&self.target.at(ACTIVE)).ok()??).ok()
    }

    fn active(&self) -> Option<NftArtifact> {
        let digest = self.active_digest()?;
        NftArtifact::read(&self.target.at(ARTIFACTS), &digest)
            .or_else(|| NftArtifact::read(&self.target.at(RESTORE_ARTIFACTS), &digest))
    }

    fn set_active(&self, artifact: Option<&NftArtifact>) -> Result<(), ProtocolError> {
        let path = self.target.at(ACTIVE);
        artifact
            .map_or_else(
                || target::remove(&path),
                |artifact| target::replace(&path, artifact.digest().as_str()),
            )
            .map_err(|_| {
                error(
                    ErrorCode::ApplyFailed,
                    "the loaded firewall artifact cannot be recorded",
                )
            })?;
        // Retain a tmpfs artifact while the active receipt may still refer to it.
        let parent = self.target.at(RESTORE_ARTIFACTS);
        match artifact {
            Some(artifact) => TargetRoot::prune(&parent, &[artifact.digest()]),
            None => TargetRoot::prune(&parent, &[]),
        }
        Ok(())
    }

    pub fn observe(&self, resources: &mut Resources) -> Result<(), ProtocolError> {
        let live = self.read_live(Instant::now() + CHECK_LIMIT)?;
        if let Some(active) = self
            .active()
            .filter(|active| active.matches(&live, &self.firewall.policy))
        {
            let section = active.section().ok_or_else(|| {
                error(
                    ErrorCode::AdapterCheckFailed,
                    "the firewall artifact cannot be read",
                )
            })?;
            resources.firewall_filter = section.firewall_filter;
            if section.firewall_nat.is_some() {
                resources.firewall_nat = section.firewall_nat;
            }
        }
        Ok(())
    }

    pub fn validate(
        &self,
        policy: &LocalPolicy,
        resources: &Resources,
    ) -> Result<(), ProtocolError> {
        if policy != &self.firewall.policy {
            return Err(error(
                ErrorCode::LocalPolicyViolation,
                "the firewall and the engine use different local management policies",
            ));
        }
        let deadline = Instant::now() + CHECK_LIMIT;
        let live = parse_ruleset(&self.read_live(deadline)?)?;
        let Some(artifact) = self.compile(resources, deadline, true)? else {
            if table_present(&live)? {
                return Err(error(
                    ErrorCode::OperationUnsupported,
                    "a managed firewall can only be removed by restoring the platform baseline",
                ));
            }
            return Ok(());
        };
        artifact.check_candidate(&live, policy)?;
        let scratch = self.target.scratch_text(BATCH, artifact.batch())?;
        self.run(
            WriteCommand::CheckFirewall(&scratch.config),
            Some(&scratch.config),
            deadline,
            ErrorCode::AdapterCheckFailed,
        )
    }

    pub fn put(
        &self,
        resources: &Resources,
        limit: Duration,
        apply: Option<&Uuid>,
        checks: bool,
    ) -> Result<(), ProtocolError> {
        let deadline = Instant::now() + limit.min(STEP_LIMIT);
        let live = self.read_live(deadline)?;
        let listing = parse_ruleset(&live)?;
        let had_table = table_present(&listing)?;
        if let Some(artifact) = self.compile(resources, deadline, checks)? {
            if checks {
                artifact.check_candidate(&listing, &self.firewall.policy)?;
            } else {
                // A foreign rule can prevent verification but must not stop us restoring our table.
                require_policy(&self.firewall.policy, artifact.ruleset())?;
            }
            if checks {
                let parent = self.target.at(ARTIFACTS);
                match self.active_digest() {
                    Some(previous) if &previous != artifact.digest() => {
                        TargetRoot::prune(&parent, &[&previous, artifact.digest()]);
                    }
                    None if !had_table => TargetRoot::prune(&parent, &[artifact.digest()]),
                    _ => {}
                }
            }
            let config = match artifact.store(&self.target.at(ARTIFACTS)) {
                // Keep the whole artifact available for verify and observe after rollback.
                Err(_) if !checks => artifact.store(&self.target.at(RESTORE_ARTIFACTS)),
                result => result,
            }?;
            if !artifact.matches_owned(&live) {
                if checks {
                    self.run(
                        WriteCommand::CheckFirewall(&config),
                        Some(&config),
                        deadline,
                        ErrorCode::AdapterCheckFailed,
                    )?;
                }
                if let Some(transaction) = apply {
                    conntrack::arm(self.target, self.system, transaction)?;
                }
                self.run(
                    WriteCommand::ApplyFirewall(&config),
                    Some(&config),
                    deadline,
                    ErrorCode::ApplyFailed,
                )?;
                let after = self.read_live(deadline)?;
                if !artifact.matches_owned(&after) {
                    return Err(error(
                        ErrorCode::ApplyFailed,
                        "the kernel did not load the firewall artifact",
                    ));
                }
                if checks {
                    require_policy(&self.firewall.policy, &after)?;
                }
            }
            self.set_active(Some(&artifact))
        } else {
            if had_table {
                let scratch = self.target.scratch_text(BATCH, &replacement(&[])?)?;
                let command = WriteCommand::ApplyFirewall(&scratch.config);
                self.run(
                    command,
                    Some(&scratch.config),
                    deadline,
                    ErrorCode::ApplyFailed,
                )?;
                if table_present(&parse_ruleset(&self.read_live(deadline)?)?)? {
                    return Err(error(
                        ErrorCode::ApplyFailed,
                        "the owned firewall table is still present",
                    ));
                }
            }
            self.set_active(None)
        }
    }

    pub fn verify(&self, resources: &Resources) -> bool {
        let deadline = Instant::now() + CHECK_LIMIT;
        let verify = || {
            let live = self.read_live(deadline)?;
            let target = self.compile(resources, deadline, false)?;
            Ok::<bool, ProtocolError>(match target {
                Some(artifact) => {
                    self.active().is_some_and(|active| active == artifact)
                        && artifact.matches(&live, &self.firewall.policy)
                }
                None => !table_present(&parse_ruleset(&live)?)? && self.active().is_none(),
            })
        };
        verify().unwrap_or(false)
    }

    pub fn cleanup(&self, transaction: Option<&Uuid>) -> Result<(), ProtocolError> {
        conntrack::cleanup(self.target, self.system, self.runner, transaction)
    }

    pub fn confirmed(&self, transaction: &Uuid) {
        conntrack::confirmed(self.target, transaction);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readback_accepts_merged_address_intervals_and_detects_a_changed_boundary() {
        let rules = |right| {
            json!({"nftables": [{"rule": {
                "family": FAMILY, "table": TABLE, "chain": "forward", "expr": [
                    {"match": {"left": {"payload": {"protocol": "ip", "field": "saddr"}}, "op": "==", "right": right}},
                    {"accept": null}
                ]
            }}]})
        };
        let original = rules(json!({"set": [
            {"prefix": {"addr": "192.0.2.0", "len": 25}},
            {"prefix": {"addr": "192.0.2.128", "len": 26}}
        ]}));
        let merged = |end| rules(json!({"set": [{"range": ["192.0.2.0", end]}]}));
        assert_eq!(
            canonical_owned(&original),
            canonical_owned(&merged("192.0.2.191"))
        );
        assert_ne!(
            canonical_owned(&original),
            canonical_owned(&merged("192.0.2.192"))
        );
    }
}
