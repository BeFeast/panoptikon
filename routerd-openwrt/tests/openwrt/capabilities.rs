//! One capability report per target.

use routerd_openwrt::{ProbeError, ReadCommand, ResourceProfile, SystemFile, Tool};
use routerd_protocol::capabilities::{Access, BackendKind, CapabilityReport};
use routerd_protocol::common::{CapabilityId, ResourceKind};
use routerd_protocol::desired_state::DesiredState;
use routerd_protocol::results::ObservedState;
use routerd_protocol::{ErrorCode, ProtocolError, Wire};
use serde_json::{json, Value};

use crate::support::*;

const MIB: u64 = 1024 * 1024;

fn report(host: Recorded) -> CapabilityReport {
    engine(host.adapter()).capabilities().unwrap()
}

fn missing(error: &ProtocolError) -> Vec<&str> {
    let ids = error.details.iter().filter_map(|d| d.capability.as_ref());
    ids.map(CapabilityId::as_str).collect()
}

fn assert_read_only(report: &CapabilityReport) {
    assert_eq!(report.backend.family, BackendKind::OpenWrtUci);
    assert!(report.resources.iter().all(|r| r.access != Access::Write));
    assert!(report.resources.iter().all(|r| r.reason.is_some()));
    assert!(report.recovery.revert_survives.is_empty());
    assert!(report.recovery.confirm_evidence.is_empty());
    assert!(!report.operations.iter().any(|op| op.starts_with("tx.")));
    for kind in ResourceKind::ALL {
        assert_eq!(report.resource(kind.as_str()).unwrap().access, Access::Read);
    }
}

#[test]
fn the_constrained_target() {
    let target = Recorded::er605_v1().adapter().snapshot().target;
    let board = target.board.as_ref().unwrap();
    assert_eq!(board.model.as_deref(), Some("TP-Link ER605 v1"));
    assert_eq!(board.name.as_deref(), Some("tplink,er605-v1"));
    assert_eq!(target.release.as_ref().unwrap().version, "25.12.7");
    assert_eq!(target.release.as_ref().unwrap().target, "ramips/mt7621");
    assert_eq!(target.memory.as_ref().unwrap().total_bytes, 120_256 * 1024);
    let overlay = target.overlay.as_ref().unwrap();
    assert_eq!(overlay.filesystem, "jffs2");
    assert_eq!(overlay.free_bytes, 7104 * 1024);
    assert_eq!(target.uptime_seconds, Ok(86400));
    assert_eq!(target.profile(), ResourceProfile::Minimum);

    let report = report(Recorded::er605_v1());
    assert_read_only(&report);
    assert_eq!(report.backend.arch, "mipsel_24kc");
    assert_eq!(report.backend.os, "OpenWrt 25.12.7 ramips/mt7621");
    assert!(report.backend.kernel.starts_with("6.12."));
    let limit = |id, name| report.resource(id).unwrap().constraints.get(name).copied();
    assert_eq!(limit("interfaces", "max_vlans"), Some(16));
    assert_eq!(limit("firewall.filter", "max_rules"), Some(200));
    assert_eq!(report.limits.max_frame_bytes, 256 * 1024);
    let wireguard = report.resource("vpn.wireguard").unwrap();
    assert_eq!(wireguard.access, Access::None);
    assert!(wireguard.reason.as_ref().unwrap().contains("not loaded"));
}

#[test]
fn the_target_with_headroom() {
    let target = Recorded::arm64().adapter().snapshot().target;
    assert_eq!(target.release.as_ref().unwrap().target, "mediatek/filogic");
    assert!(target.memory.as_ref().unwrap().total_bytes > 900 * MIB);
    assert_eq!(target.overlay.as_ref().unwrap().filesystem, "ubifs");
    assert_eq!(target.profile(), ResourceProfile::Recommended);

    let report = report(Recorded::arm64());
    assert_read_only(&report);
    assert_eq!(report.backend.arch, "aarch64_cortex-a53");
    assert!(report.resources.iter().all(|r| r.constraints.is_empty()));
    let wireguard = report.resource("vpn.wireguard").unwrap();
    assert_eq!(wireguard.access, Access::None);
    assert!(wireguard.reason.as_ref().unwrap().contains("schema"));
}

#[test]
fn the_profile_follows_the_size() {
    let with_ram = |host: Recorded, mib: u64| {
        let mut host = host;
        let kib = mib * 1024;
        let text = format!("MemTotal: {kib} kB\nMemAvailable: 1 kB\n");
        host.files.insert(SystemFile::MemInfo, text);
        host
    };
    let profile = |host: Recorded| host.adapter().snapshot().target.profile();
    assert_eq!(
        profile(with_ram(Recorded::arm64(), 490)),
        ResourceProfile::Recommended
    );
    assert_eq!(
        profile(with_ram(Recorded::arm64(), 250)),
        ResourceProfile::Minimum
    );
    // Much RAM does not help if the flash is small.
    assert_eq!(
        profile(with_ram(Recorded::er605_v1(), 1000)),
        ResourceProfile::Minimum
    );

    let small = with_ram(Recorded::er605_v1(), 58);
    assert_eq!(profile(small.clone()), ResourceProfile::BelowMinimum);
    let report = report(small);
    assert!(report.resources.iter().all(|r| r.access == Access::None));
}

#[test]
fn an_unknown_size_counts_as_small() {
    let mut host = Recorded::arm64().answering(ReadCommand::Info, Ok("{}"));
    // The first boot has its overlay in RAM.
    let mounts = host.files[&SystemFile::Mounts].replace("ubifs", "tmpfs");
    host.files.insert(SystemFile::Mounts, mounts);
    let target = host.clone().adapter().snapshot().target;
    assert!(target.memory.is_ok());
    assert!(target.uptime_seconds.is_err());
    assert!(target.overlay.is_err());
    assert_eq!(target.profile(), ResourceProfile::Minimum);

    host.files.remove(&SystemFile::MemInfo);
    let target = host.clone().adapter().snapshot().target;
    assert!(target.memory.is_err());
    assert_eq!(target.profile(), ResourceProfile::Minimum);

    // `ubus` has the size too.
    host.commands.insert(
        ReadCommand::Info,
        Recorded::arm64().commands[&ReadCommand::Info].clone(),
    );
    assert!(host.adapter().snapshot().target.memory.is_ok());
}

#[test]
fn the_report_does_not_change_by_itself() {
    let before = report(Recorded::er605_v1());
    let later = Recorded::er605_v1()
        .edited(ReadCommand::Info, "86400", "90000")
        .edited(ReadCommand::Overlay, "7104", "6000")
        .edited(ReadCommand::Interfaces, "3600", "7200");
    assert_eq!(before.digest, report(later).digest);
    assert_ne!(before.digest, report(Recorded::arm64()).digest);
}

#[test]
fn a_missing_program_takes_its_resources_away() {
    let all = ResourceKind::ALL.map(ResourceKind::as_str);
    for (tool, ids) in [
        (Tool::Netifd, &["interfaces", "routes", "wan.pppoe"][..]),
        (Tool::Pppd, &["wan.pppoe"]),
        (Tool::Fw4, &["firewall.filter", "firewall.nat"]),
        (Tool::Dnsmasq, &["dhcp.v4", "dns.resolver"]),
        (Tool::Rpcd, &[]),
        (Tool::Df, &[]),
    ] {
        let report = report(Recorded::er605_v1().without(tool));
        let none = all
            .into_iter()
            .filter(|id| report.resource(id).unwrap().access == Access::None);
        assert_eq!(none.collect::<Vec<_>>(), ids, "{tool:?}");
    }
}

#[test]
fn what_cannot_be_read_has_no_access_and_a_reason() {
    // As `ubus` ends when its ACL does not allow the call, and `uci` without its file.
    let denied = || Err(ProbeError::Failed("ubus", Some(6)));
    let no_file = || Err(ProbeError::Failed("uci", Some(1)));
    for (command, answer, id) in [
        (ReadCommand::Interfaces, denied(), "interfaces"),
        (ReadCommand::Interfaces, Ok("{\"interface\":"), "routes"),
        (ReadCommand::Devices, denied(), "interfaces"),
        (ReadCommand::UciNetwork, no_file(), "wan.pppoe"),
        (ReadCommand::UciFirewall, no_file(), "firewall.nat"),
        (ReadCommand::UciFirewall, Ok("firewall.x"), "interfaces"),
        (ReadCommand::UciDhcp, Ok(""), "dhcp.v4"),
        (
            ReadCommand::UciDhcp,
            Err(ProbeError::Timeout("uci")),
            "dns.resolver",
        ),
    ] {
        let host = Recorded::arm64().answering(command, answer);
        let mut engine = engine(host.adapter());
        let report = engine.capabilities().unwrap();
        let resource = report.resource(id).unwrap();
        assert_eq!(resource.access, Access::None, "{command:?} {id}");
        let tool = command.tool().name();
        assert!(resource.reason.as_ref().unwrap().starts_with(tool));

        let one = ask(&mut engine, "state.observe", json!({"resources": [id]}));
        assert_eq!(one.error.unwrap().code, ErrorCode::CapabilityMissing);
        let all: ObservedState = ask(&mut engine, "state.observe", json!({}))
            .into_result()
            .unwrap();
        let all = serde_json::to_value(all.resources).unwrap();
        assert_eq!(all.get(id), None);
    }
}

#[test]
fn x86_only_features_are_refused_by_name() {
    let document = |requires: Value| {
        DesiredState::from_value(json!({
            "schema": "panoptikon.routerd/v1", "requires": requires, "resources": {}
        }))
        .unwrap()
    };
    for host in [Recorded::er605_v1(), Recorded::arm64()] {
        let report = report(host);
        let offered = document(json!([
            "interfaces.vlan",
            "firewall.filter.zones",
            "dns.resolver.host_overrides"
        ]));
        report.check_desired_state(&offered).unwrap();

        let ids = [
            "dns.resolver.dns_over_tls",
            "dns.resolver.dnssec",
            "vpn.wireguard",
        ];
        let error = report
            .check_desired_state(&document(json!(ids)))
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::CapabilityMissing);
        assert_eq!(missing(&error), ids);
    }
}

/// The document of a full x86-64 Gateway: no part of it is accepted.
#[test]
fn every_managed_section_is_refused() {
    let text = include_str!(
        "../../../routerd-protocol/tests/fixtures/valid/desired_state/linux-full.json"
    );
    let full: Value = serde_json::from_str(text).unwrap();
    let full = DesiredState::from_value(full["state"].clone()).unwrap();
    for host in [Recorded::er605_v1(), Recorded::arm64()] {
        let error = report(host).check_desired_state(&full).unwrap_err();
        assert_eq!(error.code, ErrorCode::CapabilityMissing);
        for kind in ResourceKind::ALL {
            assert!(missing(&error).contains(&kind.as_str()), "{kind:?}");
        }
    }
}
