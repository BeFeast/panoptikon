//! Core connected to the engine on the adapter, in memory.

use std::time::Duration;

use routerd_core_client::snapshot::{BlockReason, Connection, WriteAccess};
use routerd_core_client::{CoreSessionManager, DeviceRecord, ManagerConfig, TelemetryConfig};
use routerd_engine::Session;
use routerd_protocol::common::{FrameLimit, Text};
use routerd_protocol::handshake::{ClockState, Hello, ProtocolVersion, SUPPORTED_PROTOCOLS};
use routerd_protocol::session::RouterdConfig;
use routerd_protocol::telemetry::CreditBytes;
use routerd_protocol::{CoreFrame, RouterdFrame, RouterdSession};

use crate::support::{config, core, engine, uuid, Recorded, NOW};

#[test]
fn core_shows_the_router_as_online_and_read_only() {
    let mut engine = engine(Recorded::er605_v1().adapter());
    let manager = ManagerConfig {
        core_id: uuid(1),
        core_instance_id: uuid(0xc0),
        protocols: SUPPORTED_PROTOCOLS.to_vec(),
        max_frame_bytes: FrameLimit::MAX,
        telemetry: TelemetryConfig {
            topics: Vec::new(),
            window: CreditBytes::MIN,
        },
        random: Box::new(|| 0),
    };
    let mut manager = CoreSessionManager::new(manager, DeviceRecord::default(), Duration::ZERO);
    let auth = core();
    let device = RouterdConfig {
        hello: Hello {
            device_id: uuid(0xd),
            boot_id: config().boot_id,
            protocols: SUPPORTED_PROTOCOLS.to_vec(),
            max_frame_bytes: FrameLimit::MAX,
            clock_state: ClockState::Synced,
            software: Text::new("routerd test").unwrap(),
            revision: engine.revision(),
        },
        minimum: ProtocolVersion { major: 1, minor: 0 },
        auth: auth.clone(),
    };
    let mut device = RouterdSession::new(device, NOW).unwrap();
    manager.connected(NOW).unwrap();

    loop {
        let to_core: Vec<u8> = std::iter::from_fn(|| device.poll_transmit())
            .flatten()
            .collect();
        manager.receive(&to_core, NOW);
        let to_device: Vec<u8> = std::iter::from_fn(|| manager.poll_transmit())
            .flatten()
            .collect();
        if to_core.is_empty() && to_device.is_empty() {
            break;
        }
        let mut bytes = &to_device[..];
        while let Some(frame) = device.receive(&mut bytes, NOW).unwrap() {
            match frame {
                CoreFrame::HelloAck(_) => {
                    let capabilities = engine.capabilities().unwrap();
                    let status = engine.status(NOW).unwrap();
                    device
                        .send_ready(uuid(0x5e), capabilities, status, NOW)
                        .unwrap();
                }
                CoreFrame::Request(envelope) => {
                    let session = Session {
                        auth: &auth,
                        opened: NOW,
                    };
                    let request = envelope.into_request().unwrap();
                    let response = engine.handle_session(session, &request, NOW);
                    device.send(&RouterdFrame::Response(response)).unwrap();
                }
                other => panic!("{other:?}"),
            }
        }
    }

    let shown = manager.snapshot(NOW);
    assert_eq!(shown.connection, Connection::Online);
    assert_eq!(shown.writes, WriteAccess::Blocked(BlockReason::ReadOnly));
}
