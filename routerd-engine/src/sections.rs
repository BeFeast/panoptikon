//! Access to the sections of a document by resource kind.

use routerd_protocol::common::{CapabilityId, ErrorCode, ProtocolError, ResourceKind};
use routerd_protocol::desired_state::{Resources, Section};
use serde_json::{Map, Value};

pub(crate) fn managed<T>(section: &Option<Section<T>>) -> Option<&T> {
    match section {
        Some(Section::Managed(section)) => Some(section),
        Some(Section::Unmanaged) | None => None,
    }
}

macro_rules! by_kind {
    ($($kind:ident => $field:ident,)*) => {
        pub(crate) fn is_managed(resources: &Resources, kind: ResourceKind) -> bool {
            match kind {
                $(ResourceKind::$kind => managed(&resources.$field).is_some(),)*
            }
        }

        pub(crate) fn copy(from: &Resources, to: &mut Resources, kind: ResourceKind) {
            match kind {
                $(ResourceKind::$kind => to.$field = from.$field.clone(),)*
            }
        }

        pub(crate) fn hand_back(resources: &mut Resources, kind: ResourceKind) {
            match kind {
                $(ResourceKind::$kind => resources.$field = Some(Section::Unmanaged),)*
            }
        }
    };
}

by_kind! {
    Interfaces => interfaces,
    Routes => routes,
    WanPppoe => wan_pppoe,
    FirewallFilter => firewall_filter,
    FirewallNat => firewall_nat,
    DhcpV4 => dhcp_v4,
    DnsResolver => dns_resolver,
}

/// Sections in wire form, keyed by resource name.
pub(crate) fn to_map(resources: &Resources) -> Result<Map<String, Value>, ProtocolError> {
    match serde_json::to_value(resources) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(ProtocolError::new(
            ErrorCode::Internal,
            "the resources do not encode",
        )),
    }
}

pub(crate) fn capability(kind: ResourceKind) -> CapabilityId {
    CapabilityId::new(kind.as_str()).expect("resource names are capability IDs")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_reaches_its_own_section() {
        for kind in ResourceKind::ALL {
            assert_eq!(capability(kind).as_str(), kind.as_str());
            let mut from = Resources::default();
            hand_back(&mut from, kind);
            let mut to = Resources::default();
            for other in ResourceKind::ALL {
                copy(&from, &mut to, other);
            }
            let keys: Vec<String> = to_map(&to).unwrap().keys().cloned().collect();
            assert_eq!(keys, [kind.as_str()]);
            assert!(!is_managed(&to, kind));
        }
    }
}
