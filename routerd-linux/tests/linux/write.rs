//! P-18, P-19 and P-32 for DNS and DHCP, on a host in a temporary directory.
//!
//! No test here touches the host that runs it. The last ones ask its checkers about files, if
//! they are installed. With `PANOPTIKON_REQUIRE_CHECKERS=1`, as in CI, they have to be.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use routerd_engine::engine::commit::Progress;
use routerd_engine::store::Image;
use routerd_engine::{Adapter as _, Context, LocalPolicy, WriteAdapter};
use routerd_linux::write::{Artifact, Daemon, TargetRoot, WritePoint};
use routerd_linux::{HostProbe, LinuxServiceAdapter, SystemProbe, Tool};
use routerd_protocol::capabilities::{Access, RevertSurvives};
use routerd_protocol::common::ResourceKind;
use routerd_protocol::desired_state::{Resources, Section};
use routerd_protocol::transaction::TransactionState;
use routerd_protocol::ErrorCode;
use serde_json::{json, Value};

use crate::machine::*;

type Edit = fn(&mut Value);

const SECOND: Duration = Duration::from_secs(1);

fn image(doc: &Value) -> Image {
    Image::managed(&document(doc).resources)
}

fn push(list: &mut Value, item: Value) {
    list.as_array_mut().unwrap().push(item);
}

fn edited(edit: Edit) -> Value {
    let mut doc = base_doc();
    edit(&mut doc["resources"]);
    doc
}

/// Findings of the adapter alone: code and path below `/resources/`.
fn findings(adapter: &Adapter, doc: &Value) -> Vec<(ErrorCode, String, String)> {
    let engine = routerd_engine::RouterdEngine::new(
        LinuxServiceAdapter::new(
            TargetRoot::new("/nonexistent").unwrap(),
            adapter.reader().system().clone(),
            adapter.reader().system().clone(),
        ),
        crate::support::config(),
    )
    .unwrap();
    let context = Context {
        capabilities: &engine.capabilities().unwrap(),
        policy: &LocalPolicy::default(),
    };
    let found = adapter.validate(context, &document(doc));
    let found = found.into_iter().map(|finding| {
        let path = finding.path().unwrap_or_default().to_owned();
        let path = path.trim_start_matches("/resources/").to_owned();
        (finding.code, path, finding.message)
    });
    found.collect()
}

fn assert_runs_base(world: &World) {
    let live = world.live.lock();
    assert!(live.verify(&image(&base_doc())));
    for daemon in Daemon::ALL {
        let artifact = Artifact::compile(daemon, &document(&base_doc()).resources);
        let artifact = artifact.unwrap().unwrap();
        assert_eq!(
            world.machine.runs(daemon).as_deref(),
            Some(artifact.config())
        );
    }
}

// ---------------------------------------------------------------- rendering

/// A document with every feature. The files next to this test were read by a person.
fn full_doc() -> Value {
    edited(|r| {
        r["dns.resolver"] = json!({
            "managed": true, "listen": ["eth1", "eth2"], "dnssec": true,
            "upstreams": [
                {"address": "2001:0DB8::53", "tls_name": "dns.example.test"},
                {"address": "203.0.113.53", "port": 8853, "tls_name": "dns.example.test"},
            ],
            "host_overrides": [
                {"name": "web.home.example.test", "addresses": ["192.0.2.20", "2001:db8::20"]},
                {"name": "_x.example.test", "addresses": ["192.0.2.21"]},
            ],
            "domain_overrides": [
                {"domain": "corp.example.test", "server": "192.0.2.53", "port": 5353},
                {"domain": "home.arpa", "server": "127.0.0.1", "port": 5300},
            ],
        });
        let scopes = r["dhcp.v4"]["scopes"].as_array_mut().unwrap();
        push(
            &mut scopes[0]["reservations"],
            json!({"mac": "02:00:00:00:00:02", "ip": "192.0.2.21"}),
        );
        scopes[0]["dns_servers"] = json!(["192.0.2.1", "203.0.113.53"]);
        scopes.push(json!({"interface": "eth2", "range_start": "198.51.100.10",
            "range_end": "198.51.100.20", "lease_seconds": 600, "reservations": []}));
    })
}

#[test]
fn the_files_are_exactly_these() {
    for (daemon, golden) in [
        (Daemon::Dns, include_str!("../fixtures/unbound.conf")),
        (Daemon::Dhcp, include_str!("../fixtures/dnsmasq.conf")),
    ] {
        let resources = document(&full_doc()).resources;
        let artifact = Artifact::compile(daemon, &resources).unwrap().unwrap();
        assert_eq!(artifact.config(), golden);
        assert_eq!(
            Artifact::compile(daemon, &resources),
            Ok(Some(artifact.clone()))
        );
        // The other section is not a part of it.
        let mut other = document(&base_doc()).resources;
        match daemon {
            Daemon::Dns => other.dns_resolver = resources.dns_resolver,
            Daemon::Dhcp => other.dhcp_v4 = resources.dhcp_v4,
        }
        assert_eq!(Artifact::compile(daemon, &other), Ok(Some(artifact)));
        let unmanaged = Resources {
            dns_resolver: Some(Section::Unmanaged),
            ..Resources::default()
        };
        assert_eq!(Artifact::compile(daemon, &unmanaged), Ok(None));
    }
}

// ---------------------------------------------------------------- P-18

/// Refused by the contract, the engine or the adapter: no value becomes a line of its own.
#[test]
fn p18_text_with_a_control_character_never_becomes_a_document() {
    use routerd_protocol::Wire;
    let paths = [
        "/dns.resolver/listen/0",
        "/dns.resolver/upstreams/0/address",
        "/dns.resolver/host_overrides/0/name",
        "/dns.resolver/host_overrides/0/addresses/0",
        "/dhcp.v4/scopes/0/interface",
        "/dhcp.v4/scopes/0/gateway",
        "/dhcp.v4/scopes/0/domain",
        "/dhcp.v4/scopes/0/reservations/0/mac",
        "/dhcp.v4/scopes/0/reservations/0/hostname",
    ];
    for path in paths {
        for extra in [
            "\nserver:",
            "\r",
            "\0",
            "\"",
            " #",
            ",ignore",
            "$(id)",
            "\u{2028}",
        ] {
            let mut doc = base_doc();
            let value = doc["resources"].pointer_mut(path).unwrap();
            *value = json!(format!("{}{extra}", value.as_str().unwrap()));
            let read = routerd_protocol::desired_state::DesiredState::from_value(doc);
            assert!(read.is_err(), "{path} {extra:?}");
        }
    }
}

#[test]
fn p18_a_document_that_does_not_fit_the_host_writes_nothing() {
    let cases: &[(Edit, &str)] = &[
        (
            |r| r["dns.resolver"]["listen"] = json!([]),
            "dns.resolver/listen",
        ),
        (
            |r| r["dns.resolver"]["listen"] = json!(["typo0"]),
            "dns.resolver/listen/0",
        ),
        (
            |r| r["dns.resolver"]["listen"] = json!(["eth3"]),
            "dns.resolver/listen/0",
        ),
        (
            |r| r["dns.resolver"]["listen"] = json!(["eth1", "eth1"]),
            "dns.resolver/listen/1",
        ),
        (
            |r| {
                let mixed = json!({"address": "203.0.113.54", "tls_name": "dns.example.test"});
                push(&mut r["dns.resolver"]["upstreams"], mixed);
            },
            "dns.resolver/upstreams",
        ),
        (
            |r| r["dns.resolver"]["upstreams"][0]["address"] = json!("192.0.2.1"),
            "dns.resolver/upstreams/0/address",
        ),
        (
            |r| r["dns.resolver"]["upstreams"][0]["address"] = json!("0.0.0.0"),
            "dns.resolver/upstreams/0/address",
        ),
        (
            |r| {
                let own = json!([{"domain": "a.test", "server": "127.0.0.1"}]);
                r["dns.resolver"]["domain_overrides"] = own;
            },
            "dns.resolver/domain_overrides/0/server",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["interface"] = json!("typo0"),
            "dhcp.v4/scopes/0/interface",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["interface"] = json!("eth0"),
            "dhcp.v4/scopes/0/range_start",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["range_end"] = json!("192.0.3.10"),
            "dhcp.v4/scopes/0/range_start",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["range_end"] = json!("192.0.2.255"),
            "dhcp.v4/scopes/0/range_start",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["range_start"] = json!("192.0.2.0"),
            "dhcp.v4/scopes/0/range_start",
        ),
        // An address that somebody has. dnsmasq does not look.
        (
            |r| r["dhcp.v4"]["scopes"][0]["gateway"] = json!("192.0.2.150"),
            "dhcp.v4/scopes/0/gateway",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["range_start"] = json!("192.0.2.1"),
            "dhcp.v4/scopes/0/range_start",
        ),
        // IPv4 in the form of IPv6, which neither daemon would understand.
        (
            |r| r["dhcp.v4"]["scopes"][0]["gateway"] = json!("::ffff:192.0.2.1"),
            "dhcp.v4/scopes/0/gateway",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["reservations"][0]["ip"] = json!("::ffff:192.0.2.20"),
            "dhcp.v4/scopes/0/reservations/0/ip",
        ),
        (
            |r| r["dns.resolver"]["upstreams"][0]["address"] = json!("::ffff:203.0.113.53"),
            "dns.resolver/upstreams/0/address",
        ),
        (
            |r| {
                let mapped = json!([{"domain": "a.test", "server": "::ffff:203.0.113.53"}]);
                r["dns.resolver"]["domain_overrides"] = mapped;
            },
            "dns.resolver/domain_overrides/0/server",
        ),
        (
            |r| r["dns.resolver"]["host_overrides"][0]["addresses"][0] = json!("::ffff:192.0.2.20"),
            "dns.resolver/host_overrides/0/addresses/0",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["gateway"] = json!("198.51.100.1"),
            "dhcp.v4/scopes/0/gateway",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["reservations"][0]["ip"] = json!("198.51.100.9"),
            "dhcp.v4/scopes/0/reservations/0/ip",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["reservations"][0]["ip"] = json!("192.0.2.1"),
            "dhcp.v4/scopes/0/reservations/0/ip",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["reservations"][0]["hostname"] = json!("ignore"),
            "dhcp.v4/scopes/0/reservations/0/hostname",
        ),
        // An address of this device on which its resolver does not listen.
        (
            |r| r["dhcp.v4"]["scopes"][0]["dns_servers"] = json!(["198.51.100.1"]),
            "dhcp.v4/scopes/0/dns_servers/0",
        ),
        (
            |r| r["dhcp.v4"]["scopes"][0]["dns_servers"] = json!(["0.0.0.0"]),
            "dhcp.v4/scopes/0/dns_servers/0",
        ),
        (
            |r| {
                let mut second = r["dhcp.v4"]["scopes"][0].clone();
                second["interface"] = json!("eth2");
                second["reservations"] = json!([]);
                push(&mut r["dhcp.v4"]["scopes"], second);
            },
            "dhcp.v4/scopes/1/range_start",
        ),
    ];
    let mut world = World::running(&base_doc());
    let before = tree(world.root());
    for ((edit, path), id) in cases.iter().zip(100..) {
        let doc = edited(*edit);
        let found = findings(&world.live.lock(), &doc);
        let codes: BTreeSet<_> = found.iter().map(|(code, ..)| code.to_string()).collect();
        assert_eq!(codes.len(), 1, "{path}: {found:?}");
        assert_eq!(found[0].0, ErrorCode::AdapterCheckFailed);
        assert!(
            found.iter().any(|(_, at, _)| at == path),
            "{path}: {found:?}"
        );

        let transaction = world.stage(id, &doc);
        assert_eq!(transaction.state, TransactionState::Failed, "{path}");
        assert!(!world.is_open());
    }
    let log = std::mem::take(&mut world.machine.state().log);
    assert!(log.iter().all(|line| line.starts_with("check ")), "{log:?}");
    assert_eq!(tree(world.root()), before);
    assert_runs_base(&world);
}

/// Two reservations that are not IPv4 have nothing in common.
#[test]
fn p18_addresses_that_are_not_ipv4_are_not_the_same_one() {
    let (root, machine) = bare();
    let adapter = armed(&machine, root.path());
    let doc = edited(|r| {
        let list = &mut r["dhcp.v4"]["scopes"][0]["reservations"];
        list[0]["ip"] = json!("2001:db8::20");
        push(
            list,
            json!({"mac": "02:00:00:00:00:02", "ip": "::ffff:192.0.2.21"}),
        );
    });
    let found = findings(&adapter, &doc);
    let paths: Vec<_> = found.iter().map(|(_, path, _)| path.as_str()).collect();
    let expected = [
        "dhcp.v4/scopes/0/reservations/0/ip",
        "dhcp.v4/scopes/0/reservations/1/ip",
    ];
    assert_eq!(paths, expected, "{found:?}");
    assert!(found
        .iter()
        .all(|(.., text)| text.contains("needs an IPv4 address")));
}

/// The renderer does not rely on the rules.
#[test]
fn p18_no_file_has_an_address_that_its_daemon_does_not_take() {
    let cases: [(Daemon, Edit); 7] = [
        (Daemon::Dhcp, |r| {
            r["dhcp.v4"]["scopes"][0]["gateway"] = json!("::ffff:192.0.2.1");
        }),
        (Daemon::Dhcp, |r| {
            r["dhcp.v4"]["scopes"][0]["range_end"] = json!("::ffff:192.0.2.199");
        }),
        (Daemon::Dhcp, |r| {
            r["dhcp.v4"]["scopes"][0]["dns_servers"] = json!(["::ffff:192.0.2.1"]);
        }),
        (Daemon::Dhcp, |r| {
            r["dhcp.v4"]["scopes"][0]["reservations"][0]["ip"] = json!("::ffff:192.0.2.20");
        }),
        (Daemon::Dns, |r| {
            r["dns.resolver"]["upstreams"][0]["address"] = json!("::ffff:203.0.113.53");
        }),
        (Daemon::Dns, |r| {
            let mapped = json!([{"domain": "a.test", "server": "::ffff:203.0.113.53"}]);
            r["dns.resolver"]["domain_overrides"] = mapped;
        }),
        (Daemon::Dns, |r| {
            r["dns.resolver"]["host_overrides"][0]["addresses"][0] = json!("::ffff:192.0.2.20");
        }),
    ];
    for (daemon, edit) in cases {
        let resources = document(&edited(edit)).resources;
        assert!(
            Artifact::compile(daemon, &resources).is_err(),
            "{resources:?}"
        );
    }
}

/// Without the root key Unbound would not start, so the device does not offer DNSSEC.
#[test]
fn p18_dnssec_needs_the_root_key() {
    let mut world = World::running(&base_doc());
    let mut doc = both_changed();
    doc["resources"]["dns.resolver"]["dnssec"] = json!(true);
    let offers = |world: &World| {
        let report = world.engine.capabilities().unwrap();
        let dns = report.resource("dns.resolver").unwrap();
        dns.features
            .iter()
            .any(|feature| feature.as_str() == "dnssec")
    };
    let key = world.root().join(&TRUST_ANCHOR[1..]);
    fs::create_dir_all(key.parent().unwrap()).unwrap();
    for empty in [None, Some(""), Some("\n")] {
        if let Some(text) = empty {
            fs::write(&key, text).unwrap();
        }
        assert!(!offers(&world));
        let error = world.try_stage(100, &doc).unwrap_err();
        assert_eq!(error.code, ErrorCode::CapabilityMissing);
    }
    add_trust_anchor(world.root());
    assert!(offers(&world));
    assert_eq!(world.apply(101, &doc), Progress::CloseSessions);
    world.confirm(101).unwrap();
}

/// The rules of the engine still hold with this adapter.
#[test]
fn p18_rules_between_sections_are_checked_before_the_adapter() {
    let mut world = World::running(&base_doc());
    let before = tree(world.root());
    let cases: [Edit; 4] = [
        |r| {
            let twice = r["dns.resolver"]["host_overrides"][0].clone();
            push(&mut r["dns.resolver"]["host_overrides"], twice);
        },
        |r| {
            let twice = r["dhcp.v4"]["scopes"][0]["reservations"][0].clone();
            push(&mut r["dhcp.v4"]["scopes"][0]["reservations"], twice);
        },
        |r| r["dhcp.v4"]["scopes"][0]["range_end"] = json!("192.0.2.9"),
        |r| r["dhcp.v4"]["scopes"][0]["dns_servers"] = json!(["2001:db8::1"]),
    ];
    for (edit, id) in cases.into_iter().zip(100..) {
        let transaction = world.stage(id, &edited(edit));
        assert_eq!(transaction.state, TransactionState::Failed);
        assert_eq!(transaction.error.unwrap().code, ErrorCode::SchemaInvalid);
    }
    assert_eq!(tree(world.root()), before);
}

#[test]
fn p18_a_checker_that_refuses_or_is_missing_writes_nothing() {
    for (daemon, checker) in [
        (Daemon::Dns, Tool::UnboundCheckconf),
        (Daemon::Dhcp, Tool::Dnsmasq),
    ] {
        let mut world = World::running(&base_doc());
        let before = tree(world.root());
        let at = daemon.kind().as_str();

        world.machine.state().check_refuses = Some((daemon, "192.0.2.66"));
        let transaction = world.stage(100, &both_changed());
        assert_eq!(transaction.state, TransactionState::Failed);
        let error = transaction.error.unwrap();
        assert_eq!(error.code, ErrorCode::AdapterCheckFailed);
        assert!(error.path().unwrap().ends_with(at), "{error:?}");
        assert!(error.message.contains("<config>:1: error"), "{error}");
        assert!(!error.message.contains(world.root().to_str().unwrap()));
        world.machine.state().check_refuses = None;

        world.machine.state().tools.remove(&checker);
        let found = findings(&world.live.lock(), &both_changed());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(
            (&found[0].0, found[0].1.as_str()),
            (&ErrorCode::AdapterCheckFailed, at)
        );
        assert!(found[0].2.contains("is not on this host"), "{found:?}");
        assert!(!world.live.lock().checkers().contains(&daemon.kind()));
        match world.try_stage(101, &both_changed()) {
            // The daemon is there, and only its checker is not.
            Ok(transaction) => {
                assert_eq!(daemon, Daemon::Dns);
                assert_eq!(transaction.state, TransactionState::Failed);
                assert_eq!(
                    transaction.error.unwrap().code,
                    ErrorCode::AdapterCheckFailed
                );
            }
            // dnsmasq is its own checker.
            Err(error) => {
                assert_eq!(daemon, Daemon::Dhcp);
                assert_eq!(error.code, ErrorCode::CapabilityMissing);
            }
        }

        assert!(!world.is_open());
        assert_eq!(tree(world.root()), before);
        assert_runs_base(&world);
    }
}

/// A checker that disappears after the stage stops the apply before the switch.
#[test]
fn p18_the_stored_file_is_checked_again_in_the_step() {
    let (root, machine) = bare();
    let mut adapter = armed(&machine, root.path());
    machine.state().tools.remove(&Tool::UnboundCheckconf);
    let base = image(&base_doc());
    let error = adapter.apply_step(&base, ResourceKind::DnsResolver, SECOND);
    assert_eq!(error.unwrap_err().code, ErrorCode::AdapterCheckFailed);
    let target = TargetRoot::new(root.path()).unwrap();
    assert!(!target.switch_path(Daemon::Dns).exists());
    assert_eq!(machine.runs(Daemon::Dns).as_deref(), Some(PLATFORM));
    // A revert does not need it.
    assert!(adapter.restore(&base));
}

// ---------------------------------------------------------------- write access

#[test]
fn without_a_promised_guard_nothing_can_be_written() {
    let (root, machine) = bare();
    let one_missing = RevertSurvives::ALL[1..].to_vec();
    for mut adapter in [
        adapter(&machine, root.path()),
        adapter(&machine, root.path()).with_revert_guard(one_missing),
    ] {
        let probe = adapter.probe();
        assert!(probe.resources.iter().all(|r| r.access != Access::Write));
        let base = image(&base_doc());
        for kind in ResourceKind::ALL {
            let error = adapter.apply_step(&base, kind, SECOND).unwrap_err();
            assert_eq!(error.code, ErrorCode::WriteBlocked);
        }
        assert!(!adapter.restore(&base));
        assert!(!adapter.restore(&Image::default()));
        let error = adapter.enter_recovery().unwrap_err();
        assert_eq!(error.code, ErrorCode::WriteBlocked);
    }
    assert!(tree(root.path()).is_empty());
    assert!(machine.state().log.is_empty());
}

#[test]
fn only_dns_and_dhcp_can_be_written() {
    let mut world = World::running(&base_doc());
    let report = world.engine.capabilities().unwrap();
    for resource in &report.resources {
        let ours = matches!(resource.id.as_str(), "dns.resolver" | "dhcp.v4");
        assert_eq!(resource.access == Access::Write, ours, "{:?}", resource.id);
    }
    assert!(report.operations.iter().any(|op| op == "tx.apply"));

    let before = tree(world.root());
    let foreign = [
        ("interfaces", json!({"managed": true, "items": []})),
        ("routes", json!({"managed": true, "items": []})),
        (
            "wan.pppoe",
            json!({"managed": true, "parent": "eth0", "interface": "ppp0", "mtu": 1492,
                "username": {"secret_ref": "u"}, "password": {"secret_ref": "p"}}),
        ),
        (
            "firewall.filter",
            json!({"managed": true, "default_forward": "drop", "default_input": "drop",
                "rules": []}),
        ),
        (
            "firewall.nat",
            json!({"managed": true, "masquerade_zones": [], "port_forwards": []}),
        ),
    ];
    for ((name, section), id) in foreign.into_iter().zip(100..) {
        let mut doc = both_changed();
        doc["resources"][name] = section;
        let found = findings(&world.live.lock(), &doc);
        let unsupported = |(code, at, _): &(ErrorCode, String, String)| {
            *code == ErrorCode::OperationUnsupported && at == name
        };
        assert!(found.iter().any(unsupported), "{name}: {found:?}");
        let error = world.try_stage(id, &doc).unwrap_err();
        assert_eq!(error.code, ErrorCode::CapabilityMissing, "{name}");
        let kind = ResourceKind::ALL.into_iter().find(|k| k.as_str() == name);
        let step = world
            .live
            .lock()
            .apply_step(&image(&doc), kind.unwrap(), SECOND);
        assert_eq!(step.unwrap_err().code, ErrorCode::OperationUnsupported);
    }
    assert_eq!(tree(world.root()), before);
}

// ---------------------------------------------------------------- apply and confirm

#[test]
fn a_change_of_both_services_is_applied_and_confirmed() {
    let mut world = World::running(&base_doc());
    assert_runs_base(&world);
    assert_eq!(world.apply(100, &both_changed()), Progress::CloseSessions);
    // The checks of the plan, the stage and the apply come first.
    let log = world.machine.state().log.clone();
    let first = log.iter().position(|line| line == "daemon-reload").unwrap();
    assert_eq!(
        log[first - 1..],
        [
            "check unbound.service",
            "daemon-reload",
            "restart unbound.service",
            "check dnsmasq.service",
            "daemon-reload",
            "restart dnsmasq.service",
        ]
    );
    for daemon in Daemon::ALL {
        assert!(world.machine.runs(daemon).unwrap().contains("192.0.2.66"));
    }
    world.confirm(100).unwrap();
    world.wait();
    assert_eq!(world.outcome(100), Some(TransactionState::Confirmed));
    assert!(world.live.lock().verify(&image(&both_changed())));
    assert!(world.drift().is_empty());
}

#[test]
fn a_change_that_nobody_confirms_goes_back() {
    let mut world = World::running(&base_doc());
    assert_eq!(world.apply(100, &both_changed()), Progress::CloseSessions);
    world.wait();
    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    assert_runs_base(&world);
    assert!(world.drift().is_empty());
}

/// Before the first change Unbound runs with the configuration of the platform and dnsmasq
/// does not run. A revert leaves exactly that.
#[test]
fn a_revert_gives_the_services_back_to_the_platform() {
    let mut world = World::adopted();
    let config = |world: &World| -> Vec<_> {
        let tree = tree(&world.root().join("run")).into_iter();
        tree.filter(|(_, text)| text.is_some()).collect()
    };
    assert_eq!(world.apply(100, &base_doc()), Progress::CloseSessions);
    assert_runs_base(&world);
    assert!(!config(&world).is_empty());
    world.wait();
    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    assert_eq!(world.machine.runs(Daemon::Dns).as_deref(), Some(PLATFORM));
    assert_eq!(world.machine.runs(Daemon::Dhcp), None);
    assert_eq!(config(&world), []);
    let running = world.live.lock().observe().unwrap();
    assert_eq!(running.dns_resolver, Some(Section::Unmanaged));
    assert_eq!(running.dhcp_v4, None);
}

/// dnsmasq of the platform does not run, and somebody has left files of an earlier attempt. A
/// revert must not start it.
#[test]
fn a_service_that_did_not_run_is_not_started_by_a_revert() {
    for (health, left_over) in [
        (Health::Inactive, true),
        (Health::Failed, true),
        (Health::Failed, false),
    ] {
        let mut world = World::adopted();
        world
            .machine
            .state()
            .units
            .get_mut(&Daemon::Dhcp)
            .unwrap()
            .health = health;
        if left_over {
            let target = TargetRoot::new(world.root()).unwrap();
            let path = target.switch_path(Daemon::Dhcp);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "[Service]\nUser=root\n").unwrap();
        }
        assert_eq!(world.live.lock().observe().unwrap().dhcp_v4, None);
        assert_eq!(world.apply(100, &base_doc()), Progress::CloseSessions);
        world.wait();
        assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
        assert_eq!(world.machine.runs(Daemon::Dhcp), None);
        assert_eq!(world.machine.runs(Daemon::Dns).as_deref(), Some(PLATFORM));
    }
}

/// While it starts or stops nobody knows what a revert would have to bring back.
#[test]
fn a_service_of_the_platform_that_changes_is_not_taken_over() {
    let mut world = World::adopted();
    let set = |world: &World, health| {
        world
            .machine
            .state()
            .units
            .get_mut(&Daemon::Dhcp)
            .unwrap()
            .health = health;
    };
    set(&world, Health::Changing);
    let error = world.try_stage(100, &base_doc()).unwrap_err();
    assert_eq!(error.code, ErrorCode::Busy);
    assert!(error.may_retry());
    set(&world, Health::Inactive);
    assert_eq!(world.apply(101, &base_doc()), Progress::CloseSessions);
    // It is ours now, so the same state is a difference and no error.
    set(&world, Health::Changing);
    assert!(world.drift().contains(&"dhcp.v4".to_owned()) || world.is_open());
    world.machine.state().service_reads = 0;
    assert!(world.live.lock().observe().is_ok());
    // One for the read-only snapshot and one per daemon, including the unsettled DHCP.
    assert_eq!(world.machine.state().service_reads, 3);
    assert!(!world.live.lock().verify(&image(&base_doc())));
}

/// The switch is on tmpfs, so a power cut takes an unconfirmed change with it. What the disk
/// keeps does nothing.
#[test]
fn a_reboot_forgets_an_unconfirmed_change() {
    let mut world = World::running(&base_doc());
    assert_eq!(world.apply(100, &both_changed()), Progress::CloseSessions);
    fs::remove_dir_all(world.root().join("run")).unwrap();
    let (_, fresh) = bare();
    let units = fresh.state().units.clone();
    world.machine.state().units = units;
    let mut live = world.live.lock();
    let running = live.observe().unwrap();
    assert_eq!(running.dns_resolver, Some(Section::Unmanaged));
    assert_eq!(running.dhcp_v4, None);
    // What the network step of a boot does with the LKG.
    assert!(live.restore(&image(&base_doc())));
    drop(live);
    assert_runs_base(&world);
}

// ---------------------------------------------------------------- P-19

#[test]
fn p19_a_configuration_that_only_the_daemon_refuses_goes_back() {
    for daemon in Daemon::ALL {
        let mut world = World::running(&base_doc());
        world.machine.state().load_refuses = Some((daemon, "192.0.2.66"));
        assert_eq!(world.apply(100, &both_changed()), Progress::Pending);
        // The checker had nothing against it, and now the service is down.
        let failed = world.machine.state().units[&daemon].health;
        assert_eq!(failed, Health::Failed, "{daemon:?}");
        let running = world.live.lock().observe().unwrap();
        let is_there = match daemon {
            Daemon::Dns => running.dns_resolver.is_some(),
            Daemon::Dhcp => running.dhcp_v4.is_some(),
        };
        assert!(!is_there, "{daemon:?} counts as running");
        let snapshot = world.live.lock().reader().snapshot();
        let readings = snapshot.service_readings();
        let service = daemon.service().name();
        let reading = readings.iter().find(|r| r.labels["service"] == service);
        assert_eq!(reading.unwrap().values["failed"], 1.into());

        world.wait();
        assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
        assert!(!world.is_open());
        assert_runs_base(&world);
        assert!(world.drift().is_empty());
    }
}

/// It starts, and ends later. That is visible, it cannot be confirmed, and it goes back.
#[test]
fn p19_a_daemon_that_ends_while_pending_cannot_be_confirmed() {
    for daemon in Daemon::ALL {
        let mut world = World::running(&base_doc());
        assert_eq!(world.apply(100, &both_changed()), Progress::CloseSessions);
        world.machine.state().units.get_mut(&daemon).unwrap().health = Health::Failed;
        assert!(!world.live.lock().verify(&image(&both_changed())));
        assert!(world.drift().contains(&daemon.kind().as_str().to_owned()));
        let error = world.confirm(100).unwrap_err();
        assert_eq!(error.code, ErrorCode::DriftDetected);
        world.wait();
        assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
        assert_runs_base(&world);
    }
}

/// systemd says that the start worked, and the daemon is gone right after it.
#[test]
fn p19_a_daemon_that_ends_at_once_is_not_applied() {
    for daemon in Daemon::ALL {
        let mut world = World::running(&base_doc());
        world.machine.state().ends_at_once = Some(daemon);
        assert_eq!(world.apply(100, &both_changed()), Progress::Pending);
        world.machine.state().ends_at_once = None;
        world.wait();
        assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
        assert_runs_base(&world);
    }
}

// ---------------------------------------------------------------- P-32

/// A fault at every step of both services, and as many times as there are places for it.
#[test]
fn p32_a_fault_at_any_step_restores_both_services() {
    for daemon in Daemon::ALL {
        for point in WritePoint::ALL {
            let mut world = World::running(&base_doc());
            world.machine.state().fails_after = Some((daemon, point));
            let what = format!("{daemon:?} {point:?}");
            assert_eq!(
                world.apply(100, &both_changed()),
                Progress::Pending,
                "{what}"
            );
            assert_eq!(world.machine.state().fails_after, None, "{what}");
            world.wait();
            assert_eq!(
                world.outcome(100),
                Some(TransactionState::Reverted),
                "{what}"
            );
            assert!(!world.is_open(), "{what}");
            assert_runs_base(&world);
            assert!(world.drift().is_empty(), "{what}");
            // The device takes the next change.
            assert_eq!(world.apply(101, &both_changed()), Progress::CloseSessions);
            world.confirm(101).unwrap();
        }
    }
}

/// The same for the first change, where the base is what the platform had.
#[test]
fn p32_a_fault_at_any_step_of_the_takeover_gives_everything_back() {
    for daemon in Daemon::ALL {
        for point in WritePoint::ALL {
            let mut world = World::adopted();
            world.machine.state().fails_after = Some((daemon, point));
            assert_eq!(world.apply(100, &base_doc()), Progress::Pending);
            world.wait();
            let what = format!("{daemon:?} {point:?}");
            assert_eq!(
                world.outcome(100),
                Some(TransactionState::Reverted),
                "{what}"
            );
            assert_eq!(
                world.machine.runs(Daemon::Dns).as_deref(),
                Some(PLATFORM),
                "{what}"
            );
            assert_eq!(world.machine.runs(Daemon::Dhcp), None, "{what}");
        }
    }
}

/// The first attempt of the revert fails too. The guard goes on until the base runs.
#[test]
fn p32_a_revert_that_fails_is_repeated() {
    let mut world = World::running(&base_doc());
    world.machine.state().load_refuses = Some((Daemon::Dhcp, "192.0.2."));
    assert_eq!(world.apply(100, &both_changed()), Progress::Pending);
    for _ in 0..5 {
        world.step();
    }
    assert!(world.is_open());
    assert!(!world.live.lock().verify(&image(&base_doc())));
    // DNS does not wait for DHCP.
    assert!(!world
        .machine
        .runs(Daemon::Dns)
        .unwrap()
        .contains("192.0.2.66"));
    world.machine.state().load_refuses = None;
    world.wait();
    assert!(!world.is_open());
    assert_eq!(world.outcome(100), Some(TransactionState::Failed));
    assert_runs_base(&world);
}

/// One service that does not come back is no reason to leave the other one changed.
#[test]
fn p32_a_restore_goes_on_after_a_service_that_fails() {
    for (bad, other) in [(Daemon::Dns, Daemon::Dhcp), (Daemon::Dhcp, Daemon::Dns)] {
        let world = World::running(&base_doc());
        let mut live = world.live.lock();
        for kind in [ResourceKind::DnsResolver, ResourceKind::DhcpV4] {
            live.apply_step(&image(&both_changed()), kind, SECOND * 9)
                .unwrap();
        }
        world.machine.state().load_refuses = Some((bad, "192.0.2."));
        assert!(!live.restore(&image(&base_doc())));
        assert_eq!(world.machine.runs(bad), None);
        assert!(!world.machine.runs(other).unwrap().contains("192.0.2.66"));
        world.machine.state().load_refuses = None;
        assert!(live.restore(&image(&base_doc())));
        drop(live);
        assert_runs_base(&world);
    }
}

/// routerd dies between the two services. The guard needs nothing from it.
#[test]
fn p32_a_killed_routerd_leaves_the_revert_to_the_guard() {
    let mut world = World::running(&base_doc());
    let dns_changed = |machine: &Machine| {
        let runs = machine.runs(Daemon::Dns);
        runs.is_some_and(|text| text.contains("192.0.2.66"))
    };
    let progress = world.apply_until(100, &both_changed(), dns_changed);
    assert_eq!(progress, Progress::Applying);
    assert!(!world
        .machine
        .runs(Daemon::Dhcp)
        .unwrap()
        .contains("192.0.2.66"));
    world.routerd.kill();
    world.wait();
    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    assert_runs_base(&world);
}

/// Both checkers disappear while a change is pending. They judge a change and not a revert.
#[test]
fn a_revert_does_not_need_the_checkers() {
    let mut world = World::running(&base_doc());
    assert_eq!(world.apply(100, &both_changed()), Progress::CloseSessions);
    for tool in [Tool::UnboundCheckconf, Tool::Dnsmasq] {
        world.machine.state().tools.remove(&tool);
    }
    world.machine.state().log.clear();
    world.wait();
    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    assert_runs_base(&world);
    let log = world.machine.state().log.clone();
    assert!(!log.iter().any(|line| line.starts_with("check")), "{log:?}");
}

/// The artifact of the base is still on the disk, so a revert leaves the disk as it is.
#[test]
fn a_revert_needs_no_space_on_the_disk() {
    let mut world = World::running(&base_doc());
    assert_eq!(world.apply(100, &both_changed()), Progress::CloseSessions);
    let before = tree(&world.root().join("etc"));
    world.wait();
    assert_eq!(world.outcome(100), Some(TransactionState::Reverted));
    assert_eq!(tree(&world.root().join("etc")), before);
}

// ---------------------------------------------------------------- verify and recovery

#[test]
fn verify_looks_at_the_files_the_switch_and_the_service() {
    let doc = base_doc();
    type Break = fn(&World);
    let breaks: [(&str, Break); 5] = [
        ("an edited file", |world| {
            let files = tree(&world.root().join("etc")).into_keys();
            let file = files.into_iter().find(|p| p.ends_with("unbound.conf"));
            fs::write(file.unwrap(), "server:\n").unwrap();
        }),
        ("an edited section", |world| {
            let files = tree(&world.root().join("etc")).into_keys();
            for file in files.filter(|p| p.ends_with("section.json")) {
                fs::write(file, "{}").unwrap();
            }
        }),
        ("an edited switch", |world| {
            let target = TargetRoot::new(world.root()).unwrap();
            let path = target.switch_path(Daemon::Dns);
            let text = fs::read_to_string(&path).unwrap() + "User=root\n";
            fs::write(path, text).unwrap();
        }),
        ("no switch", |world| {
            let target = TargetRoot::new(world.root()).unwrap();
            fs::remove_file(target.switch_path(Daemon::Dhcp)).unwrap();
        }),
        ("a stopped service", |world| {
            let mut state = world.machine.state();
            state.units.get_mut(&Daemon::Dhcp).unwrap().health = Health::Inactive;
        }),
    ];
    for (what, break_it) in breaks {
        let mut world = World::running(&doc);
        assert!(world.live.lock().verify(&image(&doc)));
        break_it(&world);
        assert!(!world.live.lock().verify(&image(&doc)), "{what}");
        assert!(!world.drift().is_empty(), "{what}");
        assert!(world.live.lock().restore(&image(&doc)), "{what}");
        assert_runs_base(&world);
    }
    // A section that this adapter does not know is never verified.
    let world = World::running(&doc);
    let mut foreign = image(&doc);
    foreign.kinds.push(ResourceKind::Routes);
    assert!(!world.live.lock().verify(&foreign));
}

/// The files say that all is well before the daemon was started with them. Whoever stopped
/// there must not leave that impression.
#[test]
fn a_switch_without_a_restart_is_not_verified() {
    let world = World::running(&base_doc());
    let mut live = world.live.lock();
    let base = image(&base_doc());
    let kind = ResourceKind::DnsResolver;
    // The daemon runs the candidate, and the step has failed after that.
    world.machine.state().fails_after = Some((Daemon::Dns, WritePoint::Restarted));
    live.apply_step(&image(&both_changed()), kind, SECOND * 9)
        .unwrap_err();
    world.machine.state().fails_after = Some((Daemon::Dns, WritePoint::Swapped));
    assert!(!live.restore(&base));
    assert!(world
        .machine
        .runs(Daemon::Dns)
        .unwrap()
        .contains("192.0.2.66"));
    assert!(live.restore(&base));

    // The same on the way to the platform, after somebody else has made a switch.
    let (root, machine) = bare();
    let mut adapter = armed(&machine, root.path());
    let path = TargetRoot::new(root.path())
        .unwrap()
        .switch_path(Daemon::Dns);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "[Service]\nUser=root\n").unwrap();
    let resources = Resources {
        dns_resolver: Some(Section::Unmanaged),
        ..Resources::default()
    };
    let platform = Image::of(&resources, |k| k == kind);
    assert!(!adapter.verify(&platform));
    machine.state().fails_after = Some((Daemon::Dns, WritePoint::Swapped));
    assert!(!adapter.restore(&platform));
    assert!(adapter.restore(&platform));
}

/// The step itself reports a daemon that is gone, and does not leave it to the comparison.
#[test]
fn a_step_fails_if_the_daemon_does_not_stay() {
    let (root, machine) = bare();
    let mut adapter = armed(&machine, root.path());
    for daemon in Daemon::ALL {
        machine.state().ends_at_once = Some(daemon);
        let step = adapter.apply_step(&image(&base_doc()), daemon.kind(), SECOND * 9);
        let error = step.unwrap_err();
        assert_eq!(error.code, ErrorCode::ApplyFailed);
        assert!(
            error.message.contains("does not run after its start"),
            "{error}"
        );
    }
}

/// A restore leaves a daemon alone that runs the right configuration already.
#[test]
fn a_restore_restarts_only_what_differs() {
    let world = World::running(&base_doc());
    let mut live = world.live.lock();
    assert!(live.restore(&image(&base_doc())));
    assert!(world.machine.state().log.is_empty());
    let changed = image(&both_changed());
    live.apply_step(&changed, ResourceKind::DnsResolver, SECOND * 9)
        .unwrap();
    world.machine.state().log.clear();
    assert!(live.restore(&image(&base_doc())));
    let log = world.machine.state().log.clone();
    assert_eq!(log, ["daemon-reload", "restart unbound.service"]);
}

#[test]
fn old_artifacts_are_removed_and_the_one_in_use_is_not() {
    let world = World::running(&base_doc());
    let mut live = world.live.lock();
    let count = || {
        let files = tree(&world.root().join("etc/unbound")).into_keys();
        files.filter(|path| path.ends_with("unbound.conf")).count()
    };
    let mut doc = base_doc();
    for n in 30..36 {
        let ip = json!([format!("192.0.2.{n}")]);
        doc["resources"]["dns.resolver"]["host_overrides"][0]["addresses"] = ip;
        live.apply_step(&image(&doc), ResourceKind::DnsResolver, SECOND * 9)
            .unwrap();
        assert_eq!(count(), 2);
    }
}

#[test]
fn recovery_stops_both_services_and_forgets_their_configuration() {
    let doc = base_doc();
    let switches = |world: &World| {
        let target = TargetRoot::new(world.root()).unwrap();
        Daemon::ALL.map(|daemon| target.switch_path(daemon).exists())
    };
    let world = World::running(&doc);
    assert_eq!(world.live.lock().enter_recovery(), Ok(()));
    assert_eq!(Daemon::ALL.map(|d| world.machine.runs(d)), [None, None]);
    assert_eq!(switches(&world), [false, false]);
    // It can be left again.
    assert!(world.live.lock().restore(&image(&doc)));

    // This adapter cannot stop the forwarding, so it does not say that all is off.
    world.machine.state().forwards = true;
    let error = world.live.lock().enter_recovery().unwrap_err();
    assert_eq!(error.code, ErrorCode::OperationUnsupported);
    assert_eq!(Daemon::ALL.map(|d| world.machine.runs(d)), [None, None]);

    // A fault in the middle is reported, and both are off all the same.
    let world = World::running(&doc);
    world.machine.state().fails_after = Some((Daemon::Dns, WritePoint::Swapped));
    assert!(world.live.lock().enter_recovery().is_err());
    assert_eq!(Daemon::ALL.map(|d| world.machine.runs(d)), [None, None]);
    assert_eq!(world.live.lock().enter_recovery(), Ok(()));
    assert_eq!(switches(&world), [false, false]);
}

/// The packages do things around the start that are for their own configuration.
#[test]
fn a_switch_replaces_every_command_of_the_package() {
    for in_usr_bin in [false, true] {
        let (root, machine) = bare();
        machine.state().in_usr_bin = in_usr_bin;
        let mut adapter = armed(&machine, root.path());
        let base = image(&base_doc());
        assert!(adapter.restore(&base) && adapter.verify(&base));
        let target = TargetRoot::new(root.path()).unwrap();
        let bin = if in_usr_bin { "/usr/bin" } else { "/usr/sbin" };
        let digest = |daemon| {
            let artifact = Artifact::compile(daemon, &base.resources).unwrap();
            artifact.unwrap().digest().clone()
        };
        let dns = format!(
            "# Written by panoptikon-routerd. A reboot removes it.\n\
             [Service]\n\
             ExecStartPre=\n\
             ExecStart=\n\
             ExecStart={bin}/unbound -d -p -c /etc/unbound/panoptikon-routerd/{}/unbound.conf\n\
             ExecStopPost=\n",
            digest(Daemon::Dns)
        );
        let dhcp = format!(
            "# Written by panoptikon-routerd. A reboot removes it.\n\
             [Service]\n\
             Type=forking\n\
             PIDFile=/run/panoptikon-dnsmasq/dnsmasq.pid\n\
             RuntimeDirectory=panoptikon-dnsmasq\n\
             ExecStartPre=\n\
             ExecStart=\n\
             ExecStart={bin}/dnsmasq \
             --conf-file=/etc/panoptikon-routerd/dnsmasq/{}/dnsmasq.conf \
             --pid-file=/run/panoptikon-dnsmasq/dnsmasq.pid\n\
             ExecStartPost=\n\
             ExecStop=\n",
            digest(Daemon::Dhcp)
        );
        for (daemon, text) in [(Daemon::Dns, dns), (Daemon::Dhcp, dhcp)] {
            let found = fs::read_to_string(target.switch_path(daemon)).unwrap();
            assert_eq!(found, text);
        }
    }
}

/// The umask belongs to the whole process, so this test starts itself again with another one.
#[test]
fn the_daemons_can_read_the_files_whatever_the_umask_is() {
    const INNER: &str = "PANOPTIKON_TEST_UMASK";
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    if std::env::var_os(INNER).is_none() {
        let name = "write::the_daemons_can_read_the_files_whatever_the_umask_is";
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", "umask 077; exec \"$0\" --exact \"$1\""])
            .arg(std::env::current_exe().unwrap())
            .arg(name)
            .env(INNER, "1")
            .status();
        assert!(status.unwrap().success());
        return;
    }
    let world = World::running(&base_doc());
    fs::create_dir(world.root().join("control")).unwrap();
    assert_eq!(
        mode(&world.root().join("control")),
        0o700,
        "the umask is not set"
    );
    let made = tree(world.root());
    assert!(made.len() > 10);
    for (path, content) in made {
        if !path.ends_with("control") {
            let expected = if content.is_some() { 0o644 } else { 0o755 };
            assert_eq!(mode(&path), expected, "{path:?}");
        }
    }
}

/// A process that was killed in a check could not clean up. The next check does it.
#[test]
fn files_to_check_do_not_pile_up() {
    let (root, machine) = bare();
    let adapter = armed(&machine, root.path());
    let run = root.path().join("run/panoptikon-routerd");
    // Linux has no process with this number, and always one with the number 1.
    let (dead, alive, other) = ("check-4194305-0", "check-1-0", "services");
    for name in [dead, alive, other] {
        fs::create_dir_all(run.join(name)).unwrap();
    }
    assert_eq!(findings(&adapter, &base_doc()), []);
    let left = tree(&run).into_keys();
    let left: Vec<_> = left
        .map(|path| path.file_name().unwrap().to_owned())
        .collect();
    assert_eq!(left, [alive, other]);
}

#[test]
fn a_root_directory_has_to_be_absolute() {
    assert!(TargetRoot::new("relative/path").is_err());
    assert!(TargetRoot::new("").is_err());
}

// ---------------------------------------------------------------- the real checkers

fn has_checker(tool: Tool) -> bool {
    let installed = HostProbe::default().installed(tool);
    let required = std::env::var_os("PANOPTIKON_REQUIRE_CHECKERS").is_some_and(|v| v == "1");
    assert!(installed || !required, "{} is not installed", tool.name());
    if !installed {
        eprintln!("{} is not installed, so it is not asked", tool.name());
    }
    installed
}

/// Unbound looks for the interfaces on the host that runs the test, so only `lo` will do.
#[test]
fn unbound_checkconf_accepts_what_is_rendered() {
    if !has_checker(Tool::UnboundCheckconf) {
        return;
    }
    let (root, machine) = bare();
    machine.state().real_checkers = true;
    machine.state().tools.remove(&Tool::Dnsmasq);
    let adapter = armed(&machine, root.path());
    let mut doc = full_doc();
    let resources = &mut doc["resources"];
    resources["dhcp.v4"] = json!({"managed": false});
    resources["dns.resolver"]["listen"] = json!(["lo"]);
    assert_eq!(resources["dns.resolver"]["dnssec"], true);
    // It does look at the key.
    let found = findings(&adapter, &doc);
    assert!(found[0].2.contains("auto-trust-anchor-file"), "{found:?}");
    add_trust_anchor(root.path());
    assert_eq!(findings(&adapter, &doc), []);
    doc["resources"]["dns.resolver"]["dnssec"] = json!(false);
    assert_eq!(findings(&adapter, &doc), []);

    // The real one says no too, and says why.
    resources_listen(&mut doc, "eth9");
    machine.state().addresses[2]["ifname"] = json!("eth9");
    let found = findings(&adapter, &doc);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, ErrorCode::AdapterCheckFailed);
    assert!(found[0].2.contains("eth9"), "{found:?}");
}

fn resources_listen(doc: &mut Value, name: &str) {
    doc["resources"]["dns.resolver"]["listen"] = json!([name]);
}

#[test]
fn dnsmasq_accepts_what_is_rendered() {
    if !has_checker(Tool::Dnsmasq) {
        return;
    }
    let (root, machine) = bare();
    machine.state().real_checkers = true;
    let adapter = armed(&machine, root.path());
    let mut doc = full_doc();
    doc["resources"]["dns.resolver"] = json!({"managed": false});
    assert_eq!(findings(&adapter, &doc), []);
    doc["resources"]["dhcp.v4"]["scopes"] = json!([]);
    assert_eq!(findings(&adapter, &doc), []);
}
