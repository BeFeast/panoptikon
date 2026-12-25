use routerd_engine::Profile;
use routerd_protocol::capabilities::{Access, BackendKind, CapabilityReport};
use routerd_protocol::common::ResourceKind;
use routerd_protocol::{ErrorCode, Wire};
use serde_json::{json, Value};

use crate::support::*;

fn report(profile: Profile) -> CapabilityReport {
    let engine = running(profile, &openwrt_or_linux(profile));
    let report = engine.capabilities().unwrap();
    let decoded = CapabilityReport::from_value(serde_json::to_value(&report).unwrap());
    assert_eq!(decoded.unwrap(), report);
    report
}

fn openwrt_or_linux(profile: Profile) -> Value {
    match profile {
        Profile::Linux => linux_json(),
        Profile::OpenWrt | Profile::OpenWrtReadOnly => openwrt_json(),
    }
}

#[test]
fn profiles_advertise_what_they_are() {
    let linux = report(Profile::Linux);
    let openwrt = report(Profile::OpenWrt);
    let read_only = report(Profile::OpenWrtReadOnly);
    for report in [&linux, &openwrt, &read_only] {
        assert_eq!(report.backend.family, BackendKind::Simulator);
        // No write operation in any build without commit-confirm.
        assert!(!report.operations.iter().any(|op| op.starts_with("tx.")));
    }
    assert!(ResourceKind::ALL
        .iter()
        .all(|k| linux.resource(k.as_str()).unwrap().access == Access::Write));
    let pppoe = openwrt.resource("wan.pppoe").unwrap();
    assert_eq!(pppoe.access, Access::None);
    assert!(pppoe.reason.is_some());
    assert!(read_only
        .resources
        .iter()
        .all(|r| r.access != Access::Write));
    assert!(read_only.recovery.revert_survives.is_empty());
    let digests =
        std::collections::BTreeSet::from([linux.digest, openwrt.digest, read_only.digest]);
    assert_eq!(digests.len(), 3);
}

#[test]
fn a_document_for_linux_does_not_fit_openwrt() {
    let mut engine = running(Profile::OpenWrt, &openwrt_json());
    let ok = plan(&mut engine, &openwrt_json());
    assert!(ok.valid && ok.no_change, "{:?}", codes(&ok));

    let refused = plan(&mut engine, &linux_json());
    assert!(!refused.valid);
    let missing: Vec<_> = refused.diagnostics[0]
        .details
        .iter()
        .filter_map(|d| d.capability.as_ref())
        .map(|c| c.as_str())
        .collect();
    assert_eq!(
        missing,
        [
            "dns.resolver.dns_over_tls",
            "dns.resolver.dnssec",
            "wan.pppoe"
        ]
    );
    let e = stage(&mut engine, 100, &linux_json()).unwrap_err();
    assert_eq!(e.code, ErrorCode::CapabilityMissing);
    assert_eq!(engine.revision().head_generation, generation(1));
}

#[test]
fn a_left_out_section_is_refused_and_an_unmanaged_one_is_not() {
    for profile in [Profile::Linux, Profile::OpenWrt] {
        let base = openwrt_or_linux(profile);
        let mut engine = running(profile, &base);
        for name in ["firewall.filter", "dhcp.v4"] {
            let mut doc = base.clone();
            doc["resources"].as_object_mut().unwrap().remove(name);
            let refused = plan(&mut engine, &doc);
            let expected = (ErrorCode::SchemaInvalid, format!("/resources/{name}"));
            assert_eq!(codes(&refused), [expected]);
            assert!(!refused.valid);

            doc["resources"][name] = json!({"managed": false});
            let accepted = plan(&mut engine, &doc);
            assert!(accepted.valid, "{:?}", codes(&accepted));
        }
    }
}

#[test]
fn limits_differ_between_the_profiles() {
    for (profile, fits) in [(Profile::Linux, true), (Profile::OpenWrt, false)] {
        let base = openwrt_or_linux(profile);
        let mut engine = running(profile, &base);
        let mut doc = base;
        let rules = doc["resources"]["firewall.filter"]["rules"]
            .as_array_mut()
            .unwrap();
        for n in 0..200 {
            rules.push(json!({"id": uuid(0x1000 + n), "match": {}, "action": "drop"}));
        }
        assert_eq!(plan(&mut engine, &doc).valid, fits, "{profile:?}");
    }
}

#[test]
fn a_device_without_revert_guarantees_is_read_only() {
    let mut engine = running(Profile::OpenWrtReadOnly, &openwrt_json());
    let refused = plan(&mut engine, &openwrt_json());
    assert!(!refused.valid);
    assert_eq!(refused.diagnostics[0].code, ErrorCode::CapabilityMissing);

    let mut nothing_managed = openwrt_json();
    nothing_managed["requires"] = json!([]);
    nothing_managed["resources"] = json!({"routes": {"managed": false}});
    let e = stage(&mut engine, 100, &nothing_managed).unwrap_err();
    assert_eq!(e.code, ErrorCode::WriteBlocked);
    assert_eq!(engine.revision().head_generation, generation(1));
}

#[test]
fn capabilities_can_disappear_between_two_calls() {
    let mut engine = running(Profile::Linux, &linux_json());
    assert!(plan(&mut engine, &variant(1)).valid);
    for resource in &mut engine.adapter_mut().probe_mut().resources {
        resource.features.retain(|f| f.as_str() != "dnssec");
    }
    let refused = plan(&mut engine, &variant(1));
    assert_eq!(refused.diagnostics[0].code, ErrorCode::CapabilityMissing);

    // Write access without the guarantees behind it breaks the contract.
    engine
        .adapter_mut()
        .probe_mut()
        .recovery
        .revert_survives
        .pop();
    assert!(engine.capabilities().is_err());
    assert!(stage(&mut engine, 100, &variant(1)).is_err());
    assert_eq!(engine.revision().head_generation, generation(1));
}

#[test]
fn the_simulator_checks_what_exists_on_the_device() {
    let mut engine = linux();
    let mut doc = linux_json();
    doc["resources"]["interfaces"]["items"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name": "eth7", "zone": "lab", "addresses": [], "enabled": true}));
    doc["resources"]["wan.pppoe"]["password"]["secret_ref"] = json!("empty-slot");
    assert_eq!(
        codes(&plan(&mut engine, &doc)),
        [
            (
                ErrorCode::AdapterCheckFailed,
                "/resources/interfaces/items/3/name".to_owned()
            ),
            (
                ErrorCode::SecretMissing,
                "/resources/wan.pppoe/password/secret_ref".to_owned()
            ),
        ]
    );
    // Names are still checked if the platform owns the interfaces.
    let mut doc = linux_json();
    doc["resources"]["interfaces"] = json!({"managed": false});
    doc["resources"]["firewall.nat"] = json!({"managed": false});
    doc["resources"]["dns.resolver"]["listen"] = json!(["eth1.20", "typo0"]);
    assert_eq!(
        codes(&plan(&mut engine, &doc)),
        [(
            ErrorCode::AdapterCheckFailed,
            "/resources/dns.resolver/listen/1".to_owned()
        )]
    );
}

#[test]
fn an_injected_apply_fault_stops_in_the_middle() {
    let resources = document(&linux_json()).resources;
    let mut device = device(Profile::Linux);
    device.faults_mut().apply = Some(ResourceKind::Routes);
    let e = device.apply(&resources).unwrap_err();
    assert_eq!(e.code, ErrorCode::ApplyFailed);
    assert_eq!(device.running().interfaces, resources.interfaces);
    assert_eq!(device.running().routes, None);
    assert_eq!(device.running().wan_pppoe, None);

    device.faults_mut().apply = None;
    device.apply(&resources).unwrap();
    assert_eq!(*device.running(), resources);
}
