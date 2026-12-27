//! Resource-level differences and what they mean for the operator.

use routerd_protocol::capabilities::Disruption;
use routerd_protocol::common::ResourceKind;
use routerd_protocol::desired_state::{DhcpV4, DnsResolver, Resources};
use routerd_protocol::transaction::{AffectedResource, ExternalEffect, RiskClass};
use routerd_protocol::ProtocolError;
use serde_json::Value;

use crate::adapter::Context;
use crate::sections::{capability, is_managed, managed, to_map};

/// Order in which an apply works through the resources: the filter before what it
/// protects, DHCP after what its leases point to, and the WAN last.
pub const APPLY_ORDER: [ResourceKind; 7] = [
    ResourceKind::FirewallFilter,
    ResourceKind::FirewallNat,
    ResourceKind::Interfaces,
    ResourceKind::Routes,
    ResourceKind::DnsResolver,
    ResourceKind::DhcpV4,
    ResourceKind::WanPppoe,
];

/// What a change does to a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourcePlan {
    /// Changed resources in apply order.
    pub affected: Vec<AffectedResource>,
    pub risk: RiskClass,
    pub management_touched: bool,
    /// Effects a revert does not undo.
    pub external_effects: Vec<ExternalEffect>,
}

impl ResourcePlan {
    /// Compare two configurations. In `current`, a section that the platform owns is
    /// `Unmanaged`, whatever is configured there.
    pub fn between(
        context: Context<'_>,
        current: &Resources,
        desired: &Resources,
    ) -> Result<Self, ProtocolError> {
        let (before, after) = (to_map(current)?, to_map(desired)?);
        let mut plan = Self {
            affected: Vec::new(),
            risk: RiskClass::Low,
            management_touched: context.policy.touched(current, desired),
            external_effects: Vec::new(),
        };
        for kind in APPLY_ORDER {
            let id = kind.as_str();
            let summary = match (is_managed(current, kind), is_managed(desired, kind)) {
                (false, false) => continue,
                (false, true) => "taken over from the platform".to_owned(),
                (true, false) => "handed back to the platform".to_owned(),
                (true, true) if before.get(id) == after.get(id) => continue,
                (true, true) => changed_fields(before.get(id), after.get(id)),
            };
            let disruption = context
                .capabilities
                .resource(id)
                .map_or(Disruption::Link, |r| r.disruption);
            if !is_low_risk(kind, current, desired) {
                plan.risk = RiskClass::High;
            }
            plan.external_effects
                .extend(
                    effect(kind, disruption, current, desired).map(|summary| ExternalEffect {
                        resource: capability(kind),
                        summary,
                    }),
                );
            plan.affected.push(AffectedResource {
                resource: capability(kind),
                disruption,
                summary: Some(summary),
            });
        }
        if plan.management_touched {
            plan.risk = RiskClass::High;
        }
        Ok(plan)
    }

    /// Combine with the platform-neutral plan. Only additions of the adapter count.
    pub(crate) fn at_least(mut self, floor: Self) -> Self {
        for needed in floor.affected {
            match self
                .affected
                .iter_mut()
                .find(|a| a.resource == needed.resource)
            {
                Some(own) => own.disruption = own.disruption.max(needed.disruption),
                None => self.affected.push(needed),
            }
        }
        let order = |a: &AffectedResource| {
            APPLY_ORDER
                .iter()
                .position(|kind| kind.as_str() == a.resource.as_str())
                .unwrap_or(APPLY_ORDER.len())
        };
        self.affected.sort_by_key(order);
        for effect in floor.external_effects {
            if !self.external_effects.contains(&effect) {
                self.external_effects.push(effect);
            }
        }
        self.management_touched |= floor.management_touched;
        self.risk = self.risk.max(floor.risk);
        if self.management_touched {
            self.risk = RiskClass::High;
        }
        self
    }
}

/// Names the changed fields. Values stay out of the text, which may end up in a log. They are in
/// the [`state_diff`](crate::state_diff).
fn changed_fields(before: Option<&Value>, after: Option<&Value>) -> String {
    let (Some(Value::Object(before)), Some(Value::Object(after))) = (before, after) else {
        return "changed".to_owned();
    };
    let mut names: Vec<&str> = before
        .keys()
        .chain(after.keys())
        .filter(|key| before.get(*key) != after.get(*key))
        .map(String::as_str)
        .collect();
    names.sort_unstable();
    names.dedup();
    format!("changed: {}", names.join(", "))
}

/// Only DNS host overrides and DHCP reservations are low risk. Everything else is
/// high, including fields that a later schema adds.
fn is_low_risk(kind: ResourceKind, current: &Resources, desired: &Resources) -> bool {
    fn without_overrides(dns: &DnsResolver) -> DnsResolver {
        DnsResolver {
            host_overrides: Vec::new(),
            ..dns.clone()
        }
    }
    fn without_reservations(dhcp: &DhcpV4) -> DhcpV4 {
        let mut dhcp = dhcp.clone();
        for scope in &mut dhcp.scopes {
            scope.reservations.clear();
        }
        dhcp
    }
    match kind {
        ResourceKind::DnsResolver => managed(&current.dns_resolver)
            .zip(managed(&desired.dns_resolver))
            .is_some_and(|(a, b)| without_overrides(a) == without_overrides(b)),
        ResourceKind::DhcpV4 => managed(&current.dhcp_v4)
            .zip(managed(&desired.dhcp_v4))
            .is_some_and(|(a, b)| without_reservations(a) == without_reservations(b)),
        _ => false,
    }
}

fn effect(
    kind: ResourceKind,
    disruption: Disruption,
    current: &Resources,
    desired: &Resources,
) -> Option<String> {
    match kind {
        ResourceKind::DhcpV4 => {
            let scopes = [current, desired]
                .into_iter()
                .filter_map(|r| managed(&r.dhcp_v4))
                .flat_map(|dhcp| &dhcp.scopes);
            let longest = scopes.map(|scope| scope.lease_seconds).max()?;
            Some(format!(
                "clients keep their leases for up to {longest} s after a revert"
            ))
        }
        ResourceKind::FirewallFilter | ResourceKind::FirewallNat => {
            Some("connections opened under the new rules are cut by a revert".to_owned())
        }
        _ if disruption > Disruption::None => {
            Some("sessions that end with the change do not come back".to_owned())
        }
        _ => None,
    }
}
