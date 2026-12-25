//! Runs every JSON file under `tests/fixtures`.
//!
//! `valid/core` and `valid/routerd` hold plain frames. A file under `invalid` names
//! the expected error next to the input, because a refusal for the wrong reason is a
//! bug too. The other directories check a value against device state.

use std::collections::BTreeSet;
use std::path::Path;

use routerd_protocol::capabilities::CapabilityReport;
use routerd_protocol::common::{Challenge, FrameLimit, Uuid};
use routerd_protocol::desired_state::DesiredState;
use routerd_protocol::handshake::Principal;
use routerd_protocol::transaction::{
    ApprovalStatement, ConfigConfirm, PlanReport, StageResult, TransactionState, TransactionStatus,
};
use routerd_protocol::{
    CoreFrame, ErrorCode, Operation, ProtocolError, Revision, RouterdFrame, Wire,
};
use serde::Serialize;
use serde_json::{json, Value};

const LIMIT: FrameLimit = FrameLimit::MAX;

/// Name and content of each fixture in a directory. The minimum catches a moved or
/// emptied directory, which would otherwise pass.
fn load(dir: &str, at_least: usize) -> Vec<(String, Value)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(dir);
    let mut fixtures: Vec<_> = std::fs::read_dir(&path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_stem().unwrap().to_string_lossy().into_owned();
            let value = serde_json::from_slice(&std::fs::read(&path).unwrap())
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            (name, value)
        })
        .collect();
    fixtures.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(fixtures.len() >= at_least, "{dir}: {}", fixtures.len());
    fixtures
}

fn bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap()
}

fn decode<T: Wire>(name: &str, value: &Value) -> T {
    T::decode(&bytes(value)).unwrap_or_else(|e| panic!("{name}: {e} {:?}", e.details))
}

fn round_trip<T: Wire + Serialize + PartialEq + std::fmt::Debug>(name: &str, value: &Value) -> T {
    let first: T = decode(name, value);
    let encoded = serde_json::to_value(&first).unwrap();
    assert_eq!(&encoded, value, "{name}: encoding changed the value");
    assert_eq!(decode::<T>(name, &encoded), first, "{name}");
    first
}

/// Describe how a result differs from the error a fixture expects.
fn mismatch<T: std::fmt::Debug>(
    name: &str,
    fixture: &Value,
    result: Result<T, ProtocolError>,
) -> Option<String> {
    let error = match result {
        Ok(value) => return Some(format!("{name}: accepted as {value:?}")),
        Err(error) => error,
    };
    let actual = json!({"code": error.code, "path": error.path()});
    let expected = json!({"code": fixture["expect"]["code"], "path": fixture["expect"]["path"]});
    (actual != expected).then(|| format!("{name}: got {actual}, expected {expected}"))
}

fn assert_error<T: std::fmt::Debug>(name: &str, fixture: &Value, result: Result<T, ProtocolError>) {
    assert_eq!(mismatch(name, fixture, result), None);
}

/// Decode a frame from Core completely, including the parameters of a request.
fn decode_core(bytes: &[u8]) -> Result<CoreFrame, ProtocolError> {
    let frame = CoreFrame::decode(bytes, LIMIT)?;
    if let CoreFrame::Request(envelope) = &frame {
        envelope.clone().into_request()?;
    }
    Ok(frame)
}

#[test]
fn valid_core_frames_round_trip() {
    let mut operations = BTreeSet::new();
    for (name, value) in load("valid/core", 30) {
        let frame = decode_core(&bytes(&value)).unwrap_or_else(|e| panic!("{name}: {e} {e:?}"));
        let encoded = frame.encode(LIMIT).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&encoded).unwrap(),
            value,
            "{name}"
        );
        assert_eq!(decode_core(&encoded).unwrap(), frame, "{name}");

        if let CoreFrame::Request(envelope) = frame {
            let request = envelope.clone().into_request().unwrap();
            assert_eq!(request.to_envelope().unwrap(), envelope, "{name}");
            operations.insert(request.operation.name());
        }
    }
    let all: BTreeSet<_> = Operation::NAMES.iter().copied().collect();
    assert_eq!(operations, all, "every operation needs a valid fixture");
}

#[test]
fn valid_routerd_frames_round_trip() {
    for (name, value) in load("valid/routerd", 20) {
        let frame = RouterdFrame::decode(&bytes(&value), LIMIT)
            .unwrap_or_else(|e| panic!("{name}: {e} {:?}", e.details));
        let encoded = frame.encode(LIMIT).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&encoded).unwrap(),
            value,
            "{name}"
        );
        assert_eq!(
            RouterdFrame::decode(&encoded, LIMIT).unwrap(),
            frame,
            "{name}"
        );

        if name.starts_with("response-stage-") {
            round_trip::<StageResult>(&name, &value["result"]);
        } else if name == "response-plan" {
            round_trip::<PlanReport>(&name, &value["result"]);
        }
    }
}

#[test]
fn invalid_core_frames_are_refused() {
    let wrong: Vec<_> = load("invalid/core", 60)
        .iter()
        .filter_map(|(name, f)| mismatch(name, f, decode_core(&bytes(&f["frame"]))))
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn invalid_routerd_frames_are_refused() {
    for (name, fixture) in load("invalid/routerd", 15) {
        let result = RouterdFrame::decode(&bytes(&fixture["frame"]), LIMIT);
        assert_error(&name, &fixture, result);
    }
}

#[test]
fn a_refused_operation_still_names_its_request() {
    for (name, fixture) in load("invalid/core", 60) {
        if name.starts_with("operation-") {
            let Ok(CoreFrame::Request(envelope)) =
                CoreFrame::decode(&bytes(&fixture["frame"]), LIMIT)
            else {
                panic!("{name}: the envelope must decode");
            };
            assert_eq!(envelope.id.get(), 7);
        }
    }
}

/// Core's objects are closed at every level. A field is added to each object of each
/// valid frame in turn, and none of these frames may pass.
#[test]
fn an_unknown_field_anywhere_in_a_core_frame_is_refused() {
    fn objects(value: &Value, path: String, found: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                found.push(path.clone());
                for (key, child) in map {
                    objects(child, format!("{path}/{key}"), found);
                }
            }
            Value::Array(items) => {
                for (i, child) in items.iter().enumerate() {
                    objects(child, format!("{path}/{i}"), found);
                }
            }
            _ => {}
        }
    }

    let mut checked = 0;
    for (name, value) in load("valid/core", 30) {
        // The layout of `close` is frozen and open, see `Close`.
        if name.starts_with("close") {
            continue;
        }
        let mut paths = Vec::new();
        objects(&value, String::new(), &mut paths);
        for path in paths {
            let mut frame = value.clone();
            frame.pointer_mut(&path).unwrap()["x_unknown"] = json!(1);
            let error = decode_core(&bytes(&frame))
                .expect_err(&format!("{name}: unknown field accepted at {path:?}"));
            assert_eq!(error.code, ErrorCode::UnknownField, "{name} {path}");
            assert_eq!(
                error.path(),
                Some(format!("{path}/x_unknown").as_str()),
                "{name}"
            );
            checked += 1;
        }
    }
    assert!(checked > 80, "{checked}");
}

#[test]
fn an_unknown_field_from_routerd_is_ignored() {
    for name in ["hello", "ready-linux", "event-link", "samples"] {
        let (_, mut value) = load("valid/routerd", 20)
            .into_iter()
            .find(|(n, _)| n == name)
            .unwrap();
        let before = RouterdFrame::decode(&bytes(&value), LIMIT).unwrap();
        value["from_a_newer_minor"] = json!({"a": 1});
        let after = RouterdFrame::decode(&bytes(&value), LIMIT).unwrap();
        assert_eq!(before, after, "{name}");
    }
}

#[test]
fn errors_never_repeat_a_secret() {
    let (_, fixture) = load("invalid/core", 60)
        .into_iter()
        .find(|(name, _)| name == "pppoe-plaintext-password")
        .unwrap();
    assert!(fixture["frame"].to_string().contains("hunter2"));
    let error = decode_core(&bytes(&fixture["frame"])).unwrap_err();
    assert!(!format!("{error:?}").contains("hunter2"), "{error:?}");
}

#[test]
fn documents_are_checked_against_capabilities() {
    for (name, fixture) in load("valid/desired_state", 2) {
        let capabilities: CapabilityReport = round_trip(&name, &fixture["capabilities"]);
        let state: DesiredState = round_trip(&name, &fixture["state"]);
        capabilities
            .check_desired_state(&state)
            .unwrap_or_else(|e| panic!("{name}: {e} {:?}", e.details));
    }
    for (name, fixture) in load("invalid/desired_state", 7) {
        let capabilities: CapabilityReport = decode(&name, &fixture["capabilities"]);
        let state: DesiredState = decode(&name, &fixture["state"]);
        let result = capabilities.check_desired_state(&state);
        if let Some(expected) = fixture["expect"].get("capabilities") {
            let details = &result.as_ref().unwrap_err().details;
            let missing: Vec<_> = details.iter().map(|d| &d.capability).collect();
            assert_eq!(&json!(missing), expected, "{name}");
        }
        assert_error(&name, &fixture, result);
    }
}

#[test]
fn stale_revisions_are_refused_with_the_current_one() {
    for (name, fixture) in load("invalid/revision", 4) {
        let current: Revision = round_trip(&name, &fixture["current"]);
        let expected: Revision = round_trip(&name, &fixture["expected"]);
        let result = current.check_expected(&expected);
        assert_eq!(
            result.as_ref().unwrap_err().revision.as_deref(),
            Some(&current),
            "{name}"
        );
        assert_error(&name, &fixture, result);
    }
}

#[test]
fn invalid_transitions_are_refused() {
    for (name, fixture) in load("invalid/transition", 7) {
        let state = |key: &str| -> TransactionState {
            serde_json::from_value(fixture[key].clone()).unwrap()
        };
        let result = state("from")
            .transition_to(state("to"))
            .map_err(ProtocolError::from);
        assert_error(&name, &fixture, result);
    }
}

fn check_confirm(name: &str, fixture: &Value) -> Result<(), ProtocolError> {
    let transaction: TransactionStatus = decode(name, &fixture["transaction"]);
    let confirm: ConfigConfirm = decode(name, &fixture["confirm"]);
    let challenge = Challenge::new(fixture["challenge"].as_str().unwrap()).unwrap();
    let principal = match fixture["principal"].as_str().unwrap() {
        "core" => Principal::Core(Uuid::new("00000000-0000-4000-8000-000000000020").unwrap()),
        "local" => Principal::LocalAdmin,
        other => panic!("{name}: principal {other}"),
    };
    confirm.check_preconditions(&transaction, &challenge, &principal)
}

#[test]
fn confirms_need_the_right_proof() {
    for (name, fixture) in load("valid/confirm", 3) {
        check_confirm(&name, &fixture).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    for (name, fixture) in load("invalid/confirm", 13) {
        assert_error(&name, &fixture, check_confirm(&name, &fixture));
    }
}

#[test]
fn approval_statement_round_trips() {
    for (name, value) in load("valid/statement", 1) {
        round_trip::<ApprovalStatement>(&name, &value);
    }
}
