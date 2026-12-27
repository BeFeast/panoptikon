//! Core: the session manager of `routerd-core-client` on a real connection.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use routerd_core_client::manager::{
    Answer, ApplyRequest, ConfirmRequest, Outcome, RevertRequest, StageRequest,
};
use routerd_core_client::snapshot::{ConfirmState, WriteAccess};
use routerd_core_client::{
    CoreEvent, CoreSessionManager, DeviceRecord, GatewaySessionSnapshot, ManagerConfig,
    TelemetryConfig,
};
use routerd_engine::canonical::digest;
use routerd_protocol::common::{Actor, Challenge, FrameLimit, RequestId, Uuid};
use routerd_protocol::frame::{RequestEnvelope, Response};
use routerd_protocol::handshake::SUPPORTED_PROTOCOLS;
use routerd_protocol::telemetry::Status;
use routerd_protocol::transaction::{
    Approval, ApprovalPurpose, ApprovalStatement, ConfirmEvidence, ConfirmWindowSeconds,
    EvidenceType, PlanReport, TransactionState, TransactionStatus,
};
use routerd_protocol::{CoreFrame, RouterdFrame};
use routerd_transport::unix::ConnectError;
use routerd_transport::{connect, Connection, CoreLink, Progress};
use serde_json::{json, Value};
use tokio::time::{sleep, timeout, Instant};

use crate::base::{approver, document, linux_json, source, uuid};
use crate::setup::{accepted, core_config, own, Remote};

const PATIENCE: Duration = Duration::from_secs(30);

fn actor() -> Actor {
    Actor::new("operator@example.test").unwrap()
}

/// What an approver has to sign. It has all of this from the device.
fn statement(
    purpose: ApprovalPurpose,
    [device_id, boot_id, store_epoch]: [Uuid; 3],
    transaction: &TransactionStatus,
    challenge: &Option<Challenge>,
) -> ApprovalStatement {
    ApprovalStatement {
        purpose,
        device_id,
        store_epoch,
        boot_id,
        transaction_id: transaction.transaction_id.clone(),
        generation: transaction.generation,
        base_generation: transaction.base_generation,
        document_digest: transaction.document_digest.clone(),
        plan_digest: transaction.plan_digest.clone().unwrap(),
        challenge: challenge.clone().unwrap(),
    }
}

/// The statement that confirms the change in a snapshot.
pub fn confirm_statement(seen: &GatewaySessionSnapshot) -> ApprovalStatement {
    let transaction = &seen.pending.as_ref().unwrap().transaction;
    let ids = [
        seen.device_id.clone().unwrap(),
        seen.boot_id.clone().unwrap(),
        seen.device.as_ref().unwrap().store_epoch.clone(),
    ];
    statement(
        ApprovalPurpose::Confirm,
        ids,
        transaction,
        &transaction.confirm_challenge,
    )
}

/// How this Core and the daemon find each other.
enum Way {
    /// Core connects to the socket.
    Socket(PathBuf),
    /// Core waits until the daemon dials.
    Remote(Arc<Remote>),
}

pub struct Core {
    manager: CoreSessionManager,
    connection: Option<Connection>,
    way: Way,
    start: Instant,
    pub events: Vec<CoreEvent>,
}

impl Core {
    pub fn new(socket: PathBuf) -> Self {
        Self::over(Way::Socket(socket))
    }

    pub fn remote(remote: impl Into<Arc<Remote>>) -> Self {
        Self::over(Way::Remote(remote.into()))
    }

    fn over(way: Way) -> Self {
        let config = ManagerConfig {
            core_id: uuid(1),
            core_instance_id: uuid(0xc),
            protocols: SUPPORTED_PROTOCOLS.to_vec(),
            max_frame_bytes: FrameLimit::MAX,
            telemetry: TelemetryConfig::default(),
            random: Box::new(|| 0),
        };
        Self {
            manager: CoreSessionManager::new(config, DeviceRecord::default(), Duration::ZERO),
            connection: None,
            way,
            start: Instant::now(),
            events: Vec::new(),
        }
    }

    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    pub fn snapshot(&mut self) -> GatewaySessionSnapshot {
        let now = self.now();
        self.manager.snapshot(now)
    }

    async fn step(&mut self) {
        let now = self.now();
        self.manager.handle_timeout(now);
        if self.connection.is_none() && self.manager.wants_connection(now) {
            let connection = match &self.way {
                Way::Socket(socket) => connect(socket, own().uid).await.ok(),
                Way::Remote(remote) => Some(accepted(remote.admit().await).connection),
            };
            match connection {
                Some(connection) => {
                    self.connection = Some(connection);
                    self.manager.connected(self.now()).unwrap();
                }
                None => self.manager.connect_failed(now),
            }
        }
        while let Some(event) = self.manager.poll_event() {
            self.events.push(event);
        }
        let saved = self.manager.record().clone();
        self.manager.events_saved(&saved, now);
        let Some(connection) = &mut self.connection else {
            return sleep(Duration::from_millis(1)).await;
        };
        if !connection.is_writing() {
            if let Some(frame) = self.manager.poll_transmit() {
                connection.start_frame(frame);
            }
        }
        let until = Instant::now() + Duration::from_millis(5);
        let progress = connection.exchange(true, Some(until)).await.unwrap();
        let now = self.now();
        match progress {
            Progress::Received(bytes) => self.manager.receive(&bytes, now),
            Progress::Written | Progress::Idle => {}
            Progress::EndOfStream | Progress::Stalled => {
                self.connection = None;
                self.manager.disconnected(now);
            }
        }
    }

    /// Work until there is what the caller looks for.
    pub async fn wait<T>(&mut self, what: &str, mut find: impl FnMut(&mut Self) -> Option<T>) -> T {
        let search = async {
            loop {
                self.step().await;
                if let Some(found) = find(self) {
                    return found;
                }
            }
        };
        match timeout(PATIENCE, search).await {
            Ok(found) => found,
            Err(_) => panic!("no {what}: {:?}", self.snapshot()),
        }
    }

    pub async fn writable(&mut self) -> GatewaySessionSnapshot {
        self.wait("writable session", |core| {
            Some(core.snapshot()).filter(|s| s.writes == WriteAccess::Allowed)
        })
        .await
    }

    async fn answer(&mut self, id: RequestId) -> Answer {
        self.wait("answer", |core| {
            core.events.iter().find_map(|event| match event {
                CoreEvent::Answered { request, answer } if *request == id => Some(answer.clone()),
                _ => None,
            })
        })
        .await
    }

    /// Plan, stage and apply a document. Returns when a second session shows the change
    /// waiting for a confirm.
    pub async fn change(&mut self, id: u64, doc: &Value, window: u32) -> GatewaySessionSnapshot {
        let first = self.writable().await;
        let now = self.now();
        let request = self.manager.plan(source(&document(doc)), now).unwrap();
        let Answer::Plan(plan) = self.answer(request).await else {
            panic!("no plan");
        };
        assert!(plan.valid, "{:?}", plan.diagnostics);
        let stage = StageRequest {
            transaction_id: uuid(id),
            plan_digest: plan.plan_digest,
            drift_digest: None,
            actor: actor(),
            comment: None,
        };
        let now = self.now();
        let prepared = self.manager.prepare_stage(stage, now).unwrap();
        let request = self.manager.commit_stage(prepared, now).unwrap();
        let Answer::Stage(staged) = self.answer(request).await else {
            panic!("not staged");
        };
        let transaction = staged.transaction.unwrap();
        assert_eq!(transaction.state, TransactionState::Validated);
        let apply = ApplyRequest {
            transaction_id: uuid(id),
            plan_digest: transaction.plan_digest.unwrap(),
            confirm_window_seconds: ConfirmWindowSeconds::new(window).unwrap(),
            actor: actor(),
            approval: None,
        };
        let now = self.now();
        self.manager.apply(apply, now).unwrap();
        let second = self.wait_for_confirm().await;
        assert_ne!(second.session_id, first.session_id);
        second
    }

    /// Wait until a session shows a change that can be confirmed.
    pub async fn wait_for_confirm(&mut self) -> GatewaySessionSnapshot {
        self.wait("pending change", |core| {
            let snapshot = core.snapshot();
            let ready = snapshot.pending.as_ref()?.confirm == ConfirmState::Ready;
            ready.then_some(snapshot)
        })
        .await
    }

    /// Confirm the change that a snapshot shows, signed by an approver.
    pub async fn confirm(&mut self, seen: &GatewaySessionSnapshot, name: &str) -> Answer {
        let approval = approver(name).approve(&confirm_statement(seen)).unwrap();
        self.confirm_with(seen, approval).await
    }

    pub async fn confirm_with(
        &mut self,
        seen: &GatewaySessionSnapshot,
        approval: Approval,
    ) -> Answer {
        let transaction = &seen.pending.as_ref().unwrap().transaction;
        let request = ConfirmRequest {
            transaction_id: transaction.transaction_id.clone(),
            evidence: vec![ConfirmEvidence {
                kind: EvidenceType::OperatorSigned,
                policy_id: None,
                approval: Some(approval),
                path: None,
            }],
            actor: actor(),
        };
        let now = self.now();
        let request = self.manager.confirm(request, now).unwrap();
        self.answer(request).await
    }

    pub fn revert(&mut self, id: u64) {
        let now = self.now();
        let request = RevertRequest {
            transaction_id: uuid(id),
            actor: actor(),
            comment: None,
        };
        self.manager.revert(request, now).unwrap();
    }

    pub async fn outcome(&mut self, id: u64) -> TransactionStatus {
        self.wait("outcome", |core| {
            core.events.iter().find_map(|event| match event {
                CoreEvent::TransactionEnded {
                    transaction_id,
                    outcome: Outcome::Decided(transaction),
                } if *transaction_id == uuid(id) => Some(transaction.as_ref().clone()),
                _ => None,
            })
        })
        .await
    }
}

/// Parameters of `tx.stage` with the complete document.
pub fn stage_params(id: Uuid, expected: &Value) -> Value {
    let state = document(&linux_json());
    json!({
        "transaction_id": id,
        "expected": expected,
        "desired": {"state": state, "digest": digest(&state).unwrap()},
        "actor": "operator",
    })
}

/// Connect to a daemon that may accept more slowly than this side connects.
pub async fn connect_when_accepted(socket: &Path) -> Connection {
    let connecting = async {
        loop {
            match connect(socket, own().uid).await {
                Ok(connection) => return connection,
                // The backlog of the socket is full.
                Err(ConnectError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {
                    sleep(Duration::from_millis(1)).await;
                }
                Err(other) => panic!("{other}"),
            }
        }
    };
    timeout(PATIENCE, connecting)
        .await
        .expect("the daemon accepts no connection")
}

/// Core without the session manager, which would not even send what is refused here.
pub struct RawCore {
    pub link: CoreLink,
    last: u64,
}

impl RawCore {
    pub async fn connect(socket: &Path) -> Self {
        Self::on(connect_when_accepted(socket).await).await
    }

    /// Finish the handshake: `hello`, `welcome` and `ready`.
    pub async fn on(connection: Connection) -> Self {
        let mut link = CoreLink::new(connection, core_config()).unwrap();
        while link.negotiated().is_none() {
            timeout(PATIENCE, link.next()).await.unwrap().unwrap();
        }
        Self { link, last: 0 }
    }

    /// Stage the complete document on a device that has nothing yet.
    pub async fn stage(&mut self, id: Uuid) {
        let status = self.ask("status.get", json!({})).await.result.unwrap();
        let params = stage_params(id, &status["revision"]);
        let staged = self.ask("tx.stage", params).await;
        assert!(staged.error.is_none(), "{:?}", staged.error);
    }

    /// Plan the complete document.
    pub async fn plan(&mut self) -> PlanReport {
        let status = self.ask("status.get", json!({})).await.result.unwrap();
        let mut params = stage_params(uuid(1), &status["revision"]);
        params = json!({"expected": params["expected"], "desired": params["desired"]});
        let planned = self.ask("config.plan", params).await;
        planned.into_result().unwrap()
    }

    pub async fn transaction(&mut self, id: Uuid) -> TransactionStatus {
        let found = self.ask("tx.get", json!({"transaction_id": id})).await;
        found.into_result().unwrap()
    }

    /// What an approver has to sign for the step that this transaction waits for.
    pub async fn statement(&mut self, transaction: &TransactionStatus) -> ApprovalStatement {
        let (purpose, challenge) = match &transaction.confirm_challenge {
            Some(_) => (ApprovalPurpose::Confirm, &transaction.confirm_challenge),
            None => (ApprovalPurpose::Apply, &transaction.apply_challenge),
        };
        let status = self.ask("status.get", json!({})).await;
        let status: Status = status.into_result().unwrap();
        let agreement = self.link.negotiated().unwrap().agreement.clone();
        statement(
            purpose,
            [
                agreement.device_id,
                agreement.boot_id,
                status.revision.store_epoch,
            ],
            transaction,
            challenge,
        )
    }

    pub async fn ask(&mut self, op: &str, params: Value) -> Response {
        self.last += 1;
        let request: RequestEnvelope =
            serde_json::from_value(json!({"id": self.last, "op": op, "params": params})).unwrap();
        let id = request.id;
        self.link.send(&CoreFrame::Request(request)).unwrap();
        loop {
            let frame = timeout(PATIENCE, self.link.next()).await.unwrap();
            if let RouterdFrame::Response(response) = frame.unwrap() {
                assert_eq!(response.id, id);
                return response;
            }
        }
    }
}
