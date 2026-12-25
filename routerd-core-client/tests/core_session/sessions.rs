//! Reconnect, timeouts and a device that does not keep the contract.

use routerd_core_client::snapshot::{BlockReason, Connection, Disconnect};
use routerd_core_client::DeviceRecord;
use routerd_engine::host::Target;
use routerd_protocol::handshake::ProtocolRange;
use routerd_protocol::session::DEAD_INTERVAL;
use routerd_protocol::ErrorCode;

use crate::link::*;
use crate::support::*;

fn retry_in(link: &mut Link) -> u64 {
    match link.snapshot().connection {
        Connection::Offline { retry_in_ms, .. } => retry_in_ms,
        other => panic!("{other:?}"),
    }
}

#[test]
fn reconnects_are_spread_and_start_small_after_a_stable_session() {
    let mut link = Link::in_sync();
    link.run(secs(60));
    link.up = false;
    link.cut();
    let mut waits = Vec::new();
    for _ in 0..8 {
        let wait = retry_in(&mut link);
        waits.push(wait);
        assert!(!link.core.wants_connection(link.time + ms(wait - 1)));
        link.time += ms(wait);
        assert!(link.core.wants_connection(link.time));
        link.core.connect_failed(link.time);
    }
    let seconds: Vec<u64> = waits.iter().map(|wait| wait / 1000).collect();
    assert_eq!(seconds, [1, 2, 4, 8, 16, 32, 60, 60]);

    // A session that ends soon does not start again from one second.
    link.up = true;
    link.run(secs(61));
    link.cut();
    assert_eq!(retry_in(&mut link), 60_000);
    link.core.reconnect(link.time);
    assert_eq!(retry_in(&mut link), 0);
    link.run(secs(70));
    link.cut();
    assert_eq!(retry_in(&mut link), 1000);
}

#[test]
fn an_incompatible_or_wrong_device_is_asked_every_15_minutes() {
    let mut link = Link::new(World::new(Target::Linux), DeviceRecord::default());
    link.protocols = vec![ProtocolRange {
        major: 2,
        min_minor: 0,
        max_minor: 3,
    }];
    link.step(ms(50));
    let failed = |link: &mut Link| match link.snapshot().connection {
        Connection::Offline {
            reason: Disconnect::Failed { error },
            retry_in_ms: 900_000,
        } => error,
        other => panic!("{other:?}"),
    };
    assert_eq!(failed(&mut link), ErrorCode::ProtocolUnsupported);
    link.assert_blocked(BlockReason::Offline);

    let world = World::new(Target::Linux);
    let mut record = record_of(&world);
    record.device_id = Some(uuid(0xdd));
    let mut link = Link::new(world, record.clone());
    link.step(ms(50));
    assert_eq!(failed(&mut link), ErrorCode::IdentityMismatch);
    assert_eq!(link.saved, record);
}

/// The connection stays open and nothing comes back.
#[test]
fn a_silent_device_is_given_up_and_the_state_is_stale() {
    let mut link = Link::in_sync();
    let start = link.time;
    while link.core.next_deadline().unwrap() <= start + DEAD_INTERVAL {
        let next = link.core.next_deadline().unwrap();
        link.core.handle_timeout(next);
        while link.core.poll_transmit().is_some() {}
        link.time = next;
        if matches!(link.snapshot().connection, Connection::Offline { .. }) {
            break;
        }
    }
    let snapshot = link.snapshot();
    assert!(
        matches!(
            snapshot.connection,
            Connection::Offline {
                reason: Disconnect::Failed {
                    error: ErrorCode::Timeout
                },
                ..
            }
        ),
        "{:?}",
        snapshot.connection
    );
    assert!(snapshot.stale && snapshot.device.is_some());
    assert!(snapshot.status_age_ms.unwrap() > 0);
    link.assert_blocked(BlockReason::Offline);
}

#[test]
fn an_answer_to_nothing_ends_the_session() {
    let mut link = Link::in_sync();
    link.inject(r#"{"kind":"response","id":4711,"result":{}}"#);
    assert!(matches!(
        link.snapshot().connection,
        Connection::Offline {
            reason: Disconnect::Failed {
                error: ErrorCode::SchemaInvalid
            },
            ..
        }
    ));
}

/// Events are hints to read. They carry no authority.
#[test]
fn an_event_makes_core_read_the_status() {
    let mut link = Link::in_sync();
    link.inject(
        r#"{"kind":"event","stream_id":"00000000-0000-4000-8000-000000000001","seq":1,
        "type":"state.drift","at":{"boot_id":"00000000-0000-4000-8000-000000000002",
        "boot_ms":1},"data":{}}"#,
    );
    link.pump();
    assert_eq!(link.asked_for("status.get"), 1);
    link.assert_in_sync();
}

#[test]
fn an_identity_renewal_is_answered_and_does_not_end_the_session() {
    let mut link = Link::in_sync();
    let before = session_id(&mut link);
    link.inject(r#"{"kind":"request","id":1,"op":"identity.renew","params":{"csr_pem":"x"}}"#);
    let sent = link.core.poll_transmit().expect("an answer");
    let text = String::from_utf8_lossy(&sent).into_owned();
    assert!(text.contains("operation_unsupported"), "{text}");
    assert_eq!(session_id(&mut link), before);
}
