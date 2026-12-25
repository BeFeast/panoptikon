use routerd_protocol::handshake::{
    select_version, verify_selection, CloseCode, ProtocolRange, ProtocolVersion,
};
use routerd_protocol::session::{CloseReason, Phase};
use routerd_protocol::{CoreSession, ErrorCode, RouterdSession};
use serde_json::json;

use crate::support::*;

#[test]
fn version_matrix() {
    let supported = |major, minor| Some(version(major, minor));
    for (case, core, device, expected) in [
        (
            "equal",
            vec![range(1, 0, 0)],
            vec![range(1, 0, 0)],
            supported(1, 0),
        ),
        (
            "newer Core",
            vec![range(1, 0, 4)],
            vec![range(1, 0, 2)],
            supported(1, 2),
        ),
        (
            "newer device",
            vec![range(1, 0, 2)],
            vec![range(1, 0, 4)],
            supported(1, 2),
        ),
        (
            "partial overlap",
            vec![range(1, 2, 5)],
            vec![range(1, 4, 9)],
            supported(1, 5),
        ),
        (
            "one common minor",
            vec![range(1, 0, 3)],
            vec![range(1, 3, 6)],
            supported(1, 3),
        ),
        (
            "two common majors",
            vec![range(1, 0, 9), range(2, 0, 1)],
            vec![range(2, 0, 3), range(1, 0, 9)],
            supported(2, 1),
        ),
        (
            "previous major",
            vec![range(2, 0, 1), range(1, 0, 4)],
            vec![range(1, 0, 2)],
            supported(1, 2),
        ),
        (
            "minors apart",
            vec![range(1, 0, 1)],
            vec![range(1, 2, 3)],
            None,
        ),
        (
            "majors apart",
            vec![range(1, 0, 9)],
            vec![range(2, 0, 9)],
            None,
        ),
        (
            "no fallback to a lower major",
            vec![range(1, 0, 4), range(2, 0, 1)],
            vec![range(1, 0, 4), range(2, 2, 3)],
            None,
        ),
        ("empty Core", vec![], vec![range(1, 0, 0)], None),
        ("empty device", vec![range(1, 0, 0)], vec![], None),
        (
            "reversed Core",
            vec![range(1, 5, 2)],
            vec![range(1, 0, 9)],
            None,
        ),
        (
            "reversed device",
            vec![range(1, 0, 9)],
            vec![range(1, 5, 2)],
            None,
        ),
        (
            "largest",
            vec![range(1, 0, u32::MAX)],
            vec![range(1, 0, u32::MAX)],
            supported(1, u32::MAX),
        ),
    ] {
        match (select_version(&core, &device), expected) {
            (Ok(selected), Some(expected)) => assert_eq!(selected, expected, "{case}"),
            (Err(error), None) => assert_eq!(error.code, ErrorCode::ProtocolUnsupported, "{case}"),
            (result, _) => panic!("{case}: {result:?}"),
        }
    }
}

/// Compare with a search over single versions, for every pair of small offers.
#[test]
fn selection_equals_an_exhaustive_search() {
    let mut per_major = vec![None];
    for min in 0..3 {
        per_major.extend((min..3).map(|max| Some((min, max))));
    }
    let mut offers: Vec<Vec<ProtocolRange>> = Vec::new();
    for one in &per_major {
        for two in &per_major {
            let ranges = [(1, one), (2, two)];
            offers.push(
                ranges
                    .iter()
                    .filter_map(|(major, r)| r.map(|(min, max)| range(*major, min, max)))
                    .collect(),
            );
        }
    }
    let has = |offer: &[ProtocolRange], v: ProtocolVersion| offer.iter().any(|r| r.contains(v));
    let search = |core: &[ProtocolRange], device: &[ProtocolRange]| {
        let offers_major = |offer: &[ProtocolRange], major| offer.iter().any(|r| r.major == major);
        let major = [2, 1]
            .into_iter()
            .find(|m| offers_major(core, *m) && offers_major(device, *m))?;
        (0..3)
            .rev()
            .map(|minor| version(major, minor))
            .find(|v| has(core, *v) && has(device, *v))
    };
    for core in &offers {
        for device in &offers {
            let selected = select_version(core, device).ok();
            assert_eq!(selected, search(core, device), "{core:?} {device:?}");
            assert_eq!(selected, select_version(device, core).ok(), "not symmetric");
            if let Some(selected) = selected {
                assert!(verify_selection(selected, device, version(1, 0)).is_ok());
            }
        }
    }
    assert_eq!(offers.len(), 49);
}

#[test]
fn sessions_agree_on_the_selected_version() {
    let mut core = core_config();
    core.protocols = vec![range(1, 0, 3), range(2, 0, 4)];
    let mut routerd = routerd_config();
    routerd.hello.protocols = vec![range(2, 1, 2), range(1, 0, 9)];
    let mut core = CoreSession::new(core, T0).unwrap();
    let mut routerd = RouterdSession::new(routerd, T0).unwrap();
    deliver(&mut core, &output(&mut routerd), T0).unwrap();
    deliver(&mut routerd, &output(&mut core), T0).unwrap();
    for phase in [core.phase(), routerd.phase()] {
        let Phase::AwaitingReady(agreement) = phase else {
            panic!("{phase:?}");
        };
        assert_eq!(agreement.protocol, version(2, 2));
    }
}

#[test]
fn incompatible_peers_learn_both_ranges() {
    let mut config = routerd_config();
    config.hello.protocols = vec![range(2, 0, 3)];
    let mut routerd = RouterdSession::new(config, T0).unwrap();
    let mut core = CoreSession::new(core_config(), T0).unwrap();

    let error = deliver(&mut core, &output(&mut routerd), T0).unwrap_err();
    assert_eq!(error.code, ErrorCode::ProtocolUnsupported);
    assert_eq!(core.phase(), &Phase::Failed(error));

    deliver(&mut routerd, &output(&mut core), T0).unwrap();
    let Phase::Closed(CloseReason::Peer(close)) = routerd.phase() else {
        panic!("{:?}", routerd.phase());
    };
    assert_eq!(close.code, CloseCode::ProtocolUnsupported);
    assert_eq!(close.protocols, [range(1, 0, 0)]);
    assert!(output(&mut routerd).is_empty(), "a close is not answered");
}

#[test]
fn routerd_refuses_a_downgraded_or_foreign_selection() {
    let mut config = routerd_config();
    config.hello.protocols = vec![range(1, 0, 3), range(2, 0, 1)];
    config.minimum = version(1, 2);
    for (selected, accepted) in [
        ((1, 2), true),
        ((1, 3), true),
        ((2, 0), true),
        // Supported, but below the local minimum.
        ((1, 1), false),
        ((1, 0), false),
        // Never offered.
        ((1, 4), false),
        ((2, 2), false),
        ((3, 0), false),
        ((0, 0), false),
    ] {
        let mut routerd = RouterdSession::new(config.clone(), T0).unwrap();
        output(&mut routerd);
        let mut welcome = fixture("valid/core", "welcome");
        welcome["protocol"] = json!({"major": selected.0, "minor": selected.1});
        let result = deliver(&mut routerd, &wire(welcome), T0);
        assert_eq!(result.is_ok(), accepted, "{selected:?}");
        if let Err(error) = result {
            assert_eq!(error.code, ErrorCode::ProtocolUnsupported);
            let close = only_frame(&output(&mut routerd));
            assert_eq!(close["code"], "protocol_unsupported");
            assert_eq!(close["protocols"], json!(config.hello.protocols));
        }
    }
}

#[test]
fn unusable_local_versions_are_refused_before_the_session_starts() {
    let too_many: Vec<_> = (1..=9).map(|major| range(major, 0, 0)).collect();
    for ranges in [
        vec![],
        vec![range(1, 2, 1)],
        vec![range(0, 0, 0)],
        vec![range(1, 0, 0), range(1, 1, 1)],
        too_many,
    ] {
        let mut core = core_config();
        core.protocols = ranges.clone();
        let error = CoreSession::new(core, T0).unwrap_err();
        assert_eq!(error.code, ErrorCode::SchemaInvalid, "{ranges:?}");
        assert!(error.path().unwrap().starts_with("/protocols"));

        let mut routerd = routerd_config();
        routerd.hello.protocols = ranges.clone();
        let error = RouterdSession::new(routerd, T0).unwrap_err();
        assert_eq!(error.code, ErrorCode::SchemaInvalid, "{ranges:?}");
    }
    let mut routerd = routerd_config();
    routerd.minimum = version(1, 1);
    let error = RouterdSession::new(routerd, T0).unwrap_err();
    assert_eq!(error.code, ErrorCode::ProtocolUnsupported);
}

/// The desired-state schema has its own version. A device without a schema that Core
/// knows stays readable, and only the document is refused.
#[test]
fn an_unknown_document_schema_does_not_end_the_session() {
    let mut core = CoreSession::new(core_config(), T0).unwrap();
    deliver(&mut core, &wire(fixture("valid/routerd", "hello")), T0).unwrap();
    let mut ready = ready();
    ready.capabilities.desired_state_schemas = vec!["panoptikon.routerd/v2".to_owned()];
    let mut value = serde_json::to_value(&ready).unwrap();
    value["kind"] = json!("ready");
    deliver(&mut core, &wire(value), T0).unwrap();
    assert!(core.negotiated().is_some());

    let document = fixture_state();
    let error = ready
        .capabilities
        .check_desired_state(&document)
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::SchemaUnsupported);
}

fn fixture_state() -> routerd_protocol::desired_state::DesiredState {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/valid/desired_state/linux-full.json"
    );
    let fixture: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    serde_json::from_value(fixture["state"].clone()).unwrap()
}
