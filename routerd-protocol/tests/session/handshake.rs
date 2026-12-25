use std::time::Duration;

use routerd_protocol::common::{FrameLimit, Uuid};
use routerd_protocol::handshake::{CloseCode, Grant, Principal};
use routerd_protocol::session::{CloseReason, Phase};
use routerd_protocol::{CoreFrame, CoreSession, ErrorCode, RouterdFrame, RouterdSession};
use serde_json::json;

use crate::support::*;

fn core() -> CoreSession {
    CoreSession::new(core_config(), T0).unwrap()
}

fn routerd() -> RouterdSession {
    RouterdSession::new(routerd_config(), T0).unwrap()
}

/// The session failed with `code` and told the peer `close`.
fn assert_failed(session: &mut impl Side, code: ErrorCode, close: &str) {
    match session.state() {
        Phase::Failed(error) => assert_eq!(error.code, code, "{error:?}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(only_frame(&output(session))["code"], close);
}

#[test]
fn loopback_reaches_the_same_session_on_both_sides() {
    let (mut core, mut routerd) = (core(), routerd());
    assert_eq!(core.phase(), &Phase::AwaitingHello);
    assert_eq!(routerd.phase(), &Phase::AwaitingHelloAck);
    assert_eq!(core.poll_transmit(), None, "routerd speaks first");

    let frames = deliver(&mut core, &output(&mut routerd), T0).unwrap();
    assert_eq!(frames, [RouterdFrame::Hello(hello())]);
    let frames = deliver(&mut routerd, &output(&mut core), T0).unwrap();
    assert!(matches!(frames[..], [CoreFrame::HelloAck(_)]));
    assert!(core.negotiated().is_none() && routerd.negotiated().is_none());

    send_ready(&mut routerd, T0).unwrap();
    let frames = deliver(&mut core, &output(&mut routerd), T0).unwrap();
    let [RouterdFrame::Ready(ready)] = &frames[..] else {
        panic!("{frames:?}");
    };
    assert_eq!(ready.grants, [Grant::Observe, Grant::Plan], "local policy");

    let session = core.negotiated().unwrap();
    assert_eq!(Some(session), routerd.negotiated());
    assert_eq!(session.session_id, ready.session_id);
    assert_eq!(session.agreement.protocol, version(1, 0));
    assert_eq!(session.agreement.device_id, hello().device_id);
    assert_eq!(session.agreement.core_id, core_config().core_id);

    core.send(&core_frame("request-status-get")).unwrap();
    let frames = deliver(&mut routerd, &output(&mut core), T0).unwrap();
    assert_eq!(frames, [core_frame("request-status-get")]);
    routerd.send(&routerd_frame("response-drift")).unwrap();
    routerd.send(&routerd_frame("event-link")).unwrap();
    let frames = deliver(&mut core, &output(&mut routerd), T0).unwrap();
    assert_eq!(
        frames,
        [routerd_frame("response-drift"), routerd_frame("event-link")]
    );
}

#[test]
fn only_the_expected_frame_or_close_is_valid_during_the_handshake() {
    // Core before `hello`, and Core before `ready`.
    for (name, value) in fixtures("valid/routerd") {
        for after_hello in [false, true] {
            let mut core = core();
            if after_hello {
                deliver(&mut core, &wire(fixture("valid/routerd", "hello")), T0).unwrap();
                output(&mut core);
            }
            let expected = if after_hello { "ready" } else { "hello" };
            let result = deliver(&mut core, &wire(&value), T0);
            if name.starts_with(expected) || name.starts_with("close") {
                assert!(result.is_ok(), "{name}: {result:?}");
            } else {
                assert_eq!(result.unwrap_err().code, ErrorCode::BadFrame, "{name}");
                assert_failed(&mut core, ErrorCode::BadFrame, "bad_frame");
            }
        }
    }
    // routerd before `welcome`, and routerd before its own `ready`.
    for (name, value) in fixtures("valid/core") {
        for after_welcome in [false, true] {
            let mut routerd = routerd();
            output(&mut routerd);
            if after_welcome {
                deliver(&mut routerd, &wire(fixture("valid/core", "welcome")), T0).unwrap();
            }
            let result = deliver(&mut routerd, &wire(&value), T0);
            if (name == "welcome" && !after_welcome) || name.starts_with("close") {
                assert!(result.is_ok(), "{name}: {result:?}");
            } else {
                assert_eq!(result.unwrap_err().code, ErrorCode::BadFrame, "{name}");
                assert_failed(&mut routerd, ErrorCode::BadFrame, "bad_frame");
            }
        }
    }
}

#[test]
fn a_handshake_frame_is_refused_once_the_session_is_active() {
    for name in ["hello", "ready-linux"] {
        let (mut core, _) = active_pair();
        deliver(&mut core, &wire(fixture("valid/routerd", name)), T0).unwrap_err();
        assert_failed(&mut core, ErrorCode::BadFrame, "bad_frame");
    }
    let (_, mut routerd) = active_pair();
    deliver(&mut routerd, &wire(fixture("valid/core", "welcome")), T0).unwrap_err();
    assert_failed(&mut routerd, ErrorCode::BadFrame, "bad_frame");
}

/// Frames that only the other direction has. `response` and `request` exist in both,
/// with different contents.
#[test]
fn a_frame_of_the_wrong_direction_is_refused() {
    for name in ["ack", "credit", "welcome", "request-status-get"] {
        let (mut core, _) = active_pair();
        let result = deliver(&mut core, &wire(fixture("valid/core", name)), T0);
        assert!(result.is_err(), "{name}");
        assert!(matches!(core.phase(), Phase::Failed(_)), "{name}");
    }
    for name in ["hello", "ready-linux", "event-link", "samples"] {
        let (_, mut routerd) = active_pair();
        let result = deliver(&mut routerd, &wire(fixture("valid/routerd", name)), T0);
        assert_eq!(result.unwrap_err().code, ErrorCode::BadFrame, "{name}");
    }
}

#[test]
fn the_handshake_names_must_match_the_authenticated_peer() {
    let other = Uuid::new("00000000-0000-4000-8000-0000000000ff").unwrap();

    let mut config = core_config();
    config.expected_device = Some(other.clone());
    let mut core = CoreSession::new(config, T0).unwrap();
    let error = deliver(&mut core, &output(&mut routerd()), T0).unwrap_err();
    assert_eq!(error.path(), Some("/device_id"));
    assert_failed(&mut core, ErrorCode::IdentityMismatch, "identity_mismatch");

    for (principal, accepted) in [
        (Principal::Core(other), false),
        (Principal::LocalAdmin, true),
    ] {
        let mut config = routerd_config();
        config.auth.principal = principal;
        let mut routerd = RouterdSession::new(config, T0).unwrap();
        output(&mut routerd);
        let result = deliver(&mut routerd, &wire(fixture("valid/core", "welcome")), T0);
        assert_eq!(result.is_ok(), accepted);
        if !accepted {
            assert_failed(
                &mut routerd,
                ErrorCode::IdentityMismatch,
                "identity_mismatch",
            );
        }
    }
}

#[test]
fn close_ends_the_session_in_every_phase() {
    let awaiting_ready = || {
        let (mut core, mut routerd) = (core(), routerd());
        deliver(&mut core, &output(&mut routerd), T0).unwrap();
        deliver(&mut routerd, &output(&mut core), T0).unwrap();
        (core, routerd)
    };
    let fresh = || {
        let mut routerd = routerd();
        output(&mut routerd);
        (core(), routerd)
    };
    let pairs: [&dyn Fn() -> (CoreSession, RouterdSession); 3] =
        [&fresh, &awaiting_ready, &active_pair];
    for pair in pairs {
        let (mut core, mut routerd) = pair();
        core.close(shutdown()).unwrap();
        assert_eq!(core.phase(), &Phase::Closed(CloseReason::Local(shutdown())));
        let frames = deliver(&mut routerd, &output(&mut core), T0).unwrap();
        assert_eq!(frames, [CoreFrame::Close(shutdown())]);
        assert_eq!(
            routerd.phase(),
            &Phase::Closed(CloseReason::Peer(shutdown()))
        );

        let (mut core, mut routerd) = pair();
        routerd.close(shutdown()).unwrap();
        deliver(&mut core, &output(&mut routerd), T0).unwrap();
        assert_eq!(core.phase(), &Phase::Closed(CloseReason::Peer(shutdown())));

        // Nothing revives it, and nothing more is sent.
        let late = wire(fixture("valid/routerd", "hello"));
        assert_eq!(deliver(&mut core, &late, T0), Ok(vec![]));
        core.close(shutdown()).unwrap();
        core.end_of_stream();
        core.handle_timeout(secs(3600));
        assert_eq!(core.next_deadline(), None);
        assert_eq!(core.poll_transmit(), None);
        assert!(core.send(&core_frame("credit")).is_err());
        assert_eq!(core.phase(), &Phase::Closed(CloseReason::Peer(shutdown())));
    }
}

#[test]
fn frames_behind_a_close_are_discarded() {
    let (mut core, mut routerd) = active_pair();
    core.send(&core_frame("credit")).unwrap();
    core.close(shutdown()).unwrap();
    let mut bytes = output(&mut core);
    bytes.extend(wire(fixture("valid/core", "request-tx-apply")));
    let frames = deliver(&mut routerd, &bytes, T0).unwrap();
    assert_eq!(frames, [core_frame("credit"), CoreFrame::Close(shutdown())]);
}

#[test]
fn a_lost_connection_is_clean_only_between_two_frames() {
    let (mut core, mut routerd) = active_pair();
    core.end_of_stream();
    assert_eq!(core.phase(), &Phase::Closed(CloseReason::Disconnected));

    let ping = wire(fixture("valid/core", "ping"));
    deliver(&mut routerd, &ping[..ping.len() - 1], T0).unwrap();
    routerd.end_of_stream();
    assert_failed(&mut routerd, ErrorCode::BadFrame, "bad_frame");
}

#[test]
fn a_failure_is_permanent_and_explained_once() {
    let (mut core, _) = active_pair();
    let error = deliver(&mut core, &wire("[]"), T0).unwrap_err();
    let good = wire(fixture("valid/routerd", "event-link"));
    assert_eq!(deliver(&mut core, &good, T0), Err(error.clone()));
    core.end_of_stream();
    core.close(shutdown()).unwrap();
    core.handle_timeout(secs(3600));
    assert_eq!(core.phase(), &Phase::Failed(error));
    assert_failed(&mut core, ErrorCode::BadFrame, "bad_frame");
}

#[test]
fn an_unknown_field_from_core_never_reaches_the_caller() {
    for (name, mut value) in fixtures("valid/core") {
        // The layout of `close` is frozen and open. `welcome` has its own case below.
        if name.starts_with("close") || name == "welcome" {
            continue;
        }
        value["x_unknown"] = json!(1);
        let (_, mut routerd) = active_pair();
        let error = deliver(&mut routerd, &wire(value), T0).unwrap_err();
        assert_eq!(error.code, ErrorCode::UnknownField, "{name}");
        let close = only_frame(&output(&mut routerd));
        assert_eq!(close["code"], "bad_frame", "{name}");
        let message = close["message"].as_str().unwrap();
        assert!(message.ends_with("at /x_unknown"), "{message}");
    }

    let mut welcome = fixture("valid/core", "welcome");
    welcome["x_unknown"] = json!(1);
    let mut routerd = routerd();
    output(&mut routerd);
    deliver(&mut routerd, &wire(welcome), T0).unwrap_err();
    assert_failed(&mut routerd, ErrorCode::UnknownField, "bad_frame");
}

/// The answer to a refused request goes out under its `id`, so the session lives on.
#[test]
fn an_unknown_request_parameter_does_not_end_the_session() {
    let mut value = fixture("valid/core", "request-tx-apply");
    value["params"]["x_unknown"] = json!(1);
    let (_, mut routerd) = active_pair();
    let frames = deliver(&mut routerd, &wire(value), T0).unwrap();
    let [CoreFrame::Request(envelope)] = &frames[..] else {
        panic!("{frames:?}");
    };
    let error = envelope.clone().into_request().unwrap_err();
    assert_eq!(error.code, ErrorCode::UnknownField);
    assert_eq!(error.path(), Some("/params/x_unknown"));
    assert!(routerd.negotiated().is_some());
}

#[test]
fn an_additive_field_from_routerd_is_ignored() {
    let extended = |name: &str| {
        let mut value = fixture("valid/routerd", name);
        value["from_a_newer_minor"] = json!({"a": [1]});
        wire(value)
    };
    let mut core = core();
    for name in [
        "hello",
        "ready-linux",
        "event-link",
        "event-unknown-type",
        "samples",
    ] {
        let frames = deliver(&mut core, &extended(name), T0).unwrap();
        assert_eq!(frames, [routerd_frame(name)], "{name}");
    }
    assert!(core.negotiated().is_some());
}

#[test]
fn the_caller_cannot_send_out_of_turn() {
    let error = core().send(&core_frame("credit")).unwrap_err();
    assert_eq!(error.code, ErrorCode::Internal);
    send_ready(&mut routerd(), T0).unwrap_err();

    let (mut core, mut routerd) = active_pair();
    for name in ["welcome", "ping", "pong", "close-protocol-unsupported"] {
        core.send(&core_frame(name)).unwrap_err();
    }
    for name in ["hello", "ready-linux", "ping", "pong", "close-post-apply"] {
        routerd.send(&routerd_frame(name)).unwrap_err();
    }
    send_ready(&mut routerd, T0).unwrap_err();
    assert!(core.negotiated().is_some() && routerd.negotiated().is_some());
    assert!(output(&mut core).is_empty() && output(&mut routerd).is_empty());
}

#[test]
fn each_side_respects_the_limit_of_the_other() {
    let mut config = routerd_config();
    config.hello.max_frame_bytes = FrameLimit::MIN;
    let mut routerd = RouterdSession::new(config, T0).unwrap();
    let mut core = core();
    assert_eq!(core.send_limit(), FrameLimit::MIN, "before hello");
    deliver(&mut core, &output(&mut routerd), T0).unwrap();
    deliver(&mut routerd, &output(&mut core), T0).unwrap();
    send_ready(&mut routerd, T0).unwrap();
    deliver(&mut core, &output(&mut routerd), T0).unwrap();
    assert_eq!(core.send_limit(), FrameLimit::MIN);
    assert_eq!(routerd.send_limit(), FrameLimit::MAX);

    let CoreFrame::Request(mut request) = core_frame("request-status-get") else {
        panic!();
    };
    let filler = "a".repeat(FrameLimit::MIN.get() as usize);
    request.params.insert("filler".to_owned(), json!(filler));
    let request = CoreFrame::Request(request);
    let error = core.send(&request).unwrap_err();
    assert_eq!(error.code, ErrorCode::TooLarge);
    assert!(core.negotiated().is_some() && output(&mut core).is_empty());

    let too_long = routerd_protocol::framing::encode_frame(&request.encode(LIMIT).unwrap(), LIMIT);
    deliver(&mut routerd, &too_long.unwrap(), T0).unwrap_err();
    assert_failed(&mut routerd, ErrorCode::BadFrame, "bad_frame");
}

#[test]
fn an_invalid_ready_can_be_corrected() {
    let mut routerd = routerd();
    output(&mut routerd);
    deliver(&mut routerd, &wire(fixture("valid/core", "welcome")), T0).unwrap();
    let mut bad = ready();
    bad.capabilities
        .resources
        .push(bad.capabilities.resources[0].clone());
    let result = routerd.send_ready(bad.session_id, bad.capabilities, bad.status, T0);
    assert_eq!(result.unwrap_err().code, ErrorCode::SchemaInvalid);
    assert!(output(&mut routerd).is_empty());
    send_ready(&mut routerd, T0).unwrap();
    assert!(routerd.negotiated().is_some());
}

#[test]
fn every_handshake_step_has_ten_seconds() {
    let just_before = secs(10) - Duration::from_nanos(1);
    let hello = wire(fixture("valid/routerd", "hello"));
    let welcome = wire(fixture("valid/core", "welcome"));

    let mut core = core();
    assert_eq!(core.next_deadline(), Some(secs(10)));
    core.handle_timeout(just_before);
    deliver(&mut core, &hello, just_before).unwrap();
    output(&mut core);
    assert_eq!(
        core.next_deadline(),
        Some(just_before + Duration::from_secs(10))
    );
    core.handle_timeout(secs(20));
    assert_failed(&mut core, ErrorCode::Timeout, "timeout");

    let mut routerd = routerd();
    output(&mut routerd);
    deliver(&mut routerd, &welcome, secs(9)).unwrap();
    assert_eq!(routerd.next_deadline(), Some(secs(19)));
    let error = send_ready(&mut routerd, secs(19)).unwrap_err();
    assert_eq!(error.code, ErrorCode::Timeout);
    assert_failed(&mut routerd, ErrorCode::Timeout, "timeout");

    // The answer came, but too late. Part of a frame does not extend the time.
    let mut core = self::core();
    deliver(&mut core, &hello[..20], secs(9)).unwrap();
    let error = deliver(&mut core, &hello[20..], secs(10)).unwrap_err();
    assert_eq!(error.code, ErrorCode::Timeout);
}

#[test]
fn ping_keeps_an_idle_session_alive() {
    let (mut core, mut routerd) = active_pair();
    let mut now = T0;
    for nonce in 1..=5 {
        now += Duration::from_secs(15);
        assert_eq!(core.next_deadline(), Some(now));
        core.handle_timeout(now - Duration::from_nanos(1));
        assert_eq!(core.poll_transmit(), None);
        core.handle_timeout(now);
        core.handle_timeout(now);
        let ping = output(&mut core);
        assert_eq!(only_frame(&ping), json!({"kind": "ping", "nonce": nonce}));
        assert_eq!(deliver(&mut routerd, &ping, now), Ok(vec![]));
        let pong = output(&mut routerd);
        assert_eq!(only_frame(&pong), json!({"kind": "pong", "nonce": nonce}));
        assert_eq!(deliver(&mut core, &pong, now), Ok(vec![]));
    }
    assert!(core.negotiated().is_some() && routerd.negotiated().is_some());
}

/// Own output says nothing about the peer, so it must not delay `ping`.
#[test]
fn a_silent_peer_is_dead_after_45_seconds() {
    let (mut core, _) = active_pair();
    for (at, pings) in [(15, 1), (30, 2)] {
        core.send(&core_frame("credit")).unwrap();
        core.poll_transmit().unwrap();
        core.handle_timeout(secs(at));
        assert_eq!(only_frame(&output(&mut core))["nonce"], pings);
    }
    assert_eq!(core.next_deadline(), Some(secs(45)));
    core.handle_timeout(secs(45));
    assert_failed(&mut core, ErrorCode::Timeout, "timeout");
    assert_eq!(core.next_deadline(), None);
}

#[test]
fn any_complete_frame_counts_as_a_sign_of_life() {
    let (mut core, _) = active_pair();
    let event = wire(fixture("valid/routerd", "event-link"));
    deliver(&mut core, &event, secs(14)).unwrap();
    assert_eq!(core.next_deadline(), Some(secs(29)));
    deliver(&mut core, &event[..9], secs(20)).unwrap();
    assert_eq!(core.next_deadline(), Some(secs(29)));
    let error = deliver(&mut core, &event[9..], secs(59)).unwrap_err();
    assert_eq!(error.code, ErrorCode::Timeout);
}

#[test]
fn pong_must_answer_an_open_ping() {
    let pong = |nonce: u64| wire(json!({"kind": "pong", "nonce": nonce}));
    // Two pings are open. An answer to the second also covers the first.
    for (answers, accepted) in [
        (vec![1, 2], true),
        (vec![2], true),
        (vec![2, 1], false),
        (vec![1, 1], false),
        (vec![3], false),
        (vec![0], false),
    ] {
        let (mut core, _) = active_pair();
        core.handle_timeout(secs(15));
        core.handle_timeout(secs(30));
        output(&mut core);
        let bytes: Vec<u8> = answers.iter().flat_map(|nonce| pong(*nonce)).collect();
        let result = deliver(&mut core, &bytes, secs(31));
        assert_eq!(result.is_ok(), accepted, "{answers:?}");
        if !accepted {
            assert_failed(&mut core, ErrorCode::BadFrame, "bad_frame");
        }
    }
    let (_, mut routerd) = active_pair();
    deliver(&mut routerd, &pong(1), T0).unwrap_err();
    assert_failed(&mut routerd, ErrorCode::BadFrame, "bad_frame");
}

#[test]
fn a_ping_flood_queues_one_pong() {
    let (_, mut routerd) = active_pair();
    let flood: Vec<u8> = (1..=10_000)
        .flat_map(|nonce| wire(json!({"kind": "ping", "nonce": nonce})))
        .collect();
    deliver(&mut routerd, &flood, T0).unwrap();
    let pong = only_frame(&output(&mut routerd));
    assert_eq!(pong, json!({"kind": "pong", "nonce": 10_000}));
}

#[test]
fn a_clock_that_jumps_back_or_far_ahead_is_harmless() {
    let (mut core, _) = active_pair();
    let event = wire(fixture("valid/routerd", "event-link"));
    deliver(&mut core, &event, secs(10)).unwrap();
    deliver(&mut core, &event, Duration::ZERO).unwrap();
    assert_eq!(core.next_deadline(), Some(secs(25)));
    core.handle_timeout(Duration::MAX);
    assert_failed(&mut core, ErrorCode::Timeout, "timeout");
    assert!(CoreSession::new(core_config(), Duration::MAX)
        .unwrap()
        .next_deadline()
        .is_some());
}

#[test]
fn close_codes_of_the_caller_are_sent_unchanged() {
    let (mut core, mut routerd) = active_pair();
    let mut close = shutdown();
    close.code = CloseCode::Superseded;
    routerd.close(close.clone()).unwrap();
    let frames = deliver(&mut core, &output(&mut routerd), T0).unwrap();
    assert_eq!(frames, [RouterdFrame::Close(close)]);
}
