//! One simulated device and the way between it and Core, over either transport. A test that
//! takes a [`Site`] makes the same assertions over the Unix socket and over mutual TLS.

use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use routerd_protocol::common::SpkiPin;
use routerd_protocol::transaction::PathEvidence;
use serde_json::{json, Value};
use tokio::time::{sleep, timeout};

use crate::base::{approver, uuid};
use crate::core::{admit, Core, RawCore};
use crate::daemon::{GuardProcess, Place};
use crate::remote;
use crate::setup::{Authority, Issued, Leaf, Remote};
use crate::simulator::APPROVER;

const PATIENCE: Duration = Duration::from_secs(30);

struct Tls {
    remote: Arc<Remote>,
    device: Issued,
    pin: SpkiPin,
}

/// A simulated device with an approver.
pub struct Site {
    pub place: Place,
    /// `None` is the Unix socket.
    tls: Option<Tls>,
    /// `None` if the guard is in the daemon.
    guard: Option<GuardProcess>,
}

impl Site {
    pub fn local() -> Self {
        let place = Place::new();
        place.enroll(APPROVER);
        Self {
            place,
            tls: None,
            guard: None,
        }
    }

    pub async fn remote() -> Self {
        let authority = Authority::new();
        let (core, device) = (
            authority.issue(Leaf::core()),
            authority.issue(Leaf::routerd()),
        );
        let remote = Arc::new(Remote::with(&core, &device).await);
        let pin = core.pin;
        Self {
            tls: Some(Tls {
                remote,
                device,
                pin,
            }),
            ..Self::local()
        }
    }

    /// Boot the device with a guard that is another process, as on a real one.
    pub async fn guarded(mut self) -> Self {
        self.guard = Some(self.place.boot().await);
        self
    }

    /// Nobody can sign anything for this device.
    pub fn without_approver(self) -> Self {
        let key = approver(APPROVER).public().key_id().clone();
        let mut remove = self
            .place
            .ctl(&["approver", "remove", "--key-id", key.as_str()]);
        assert!(remove.status().unwrap().success());
        self
    }

    pub fn guard(&self) -> &GuardProcess {
        self.guard.as_ref().unwrap()
    }

    pub fn command(&self) -> Command {
        let mut command = match &self.tls {
            None => self.place.simulator(),
            Some(tls) => {
                let mut command = remote::command(&self.place, &tls.remote, &tls.device, &tls.pin);
                command.args(["--grants", "observe,plan,change,decide,action,identity"]);
                command
            }
        };
        if self.guard.is_some() {
            command.arg("--runtime-dir").arg(self.place.path("runtime"));
        }
        command
    }

    pub fn core(&self) -> Core {
        match &self.tls {
            None => Core::new(self.place.socket()),
            Some(tls) => Core::remote(Arc::clone(&tls.remote)),
        }
    }

    /// The listener of Core, if the device dials.
    pub fn listener(&self) -> &Remote {
        &self.tls.as_ref().unwrap().remote
    }

    /// A new session. The one before it has to be gone, because a device dials once.
    pub async fn raw(&self) -> RawCore {
        let Some(tls) = &self.tls else {
            return RawCore::connect(&self.place.socket()).await;
        };
        let connection = timeout(PATIENCE, admit(&tls.remote)).await;
        RawCore::on(connection.expect("the device does not dial")).await
    }

    /// What the store and the device say, without routerd and without Core.
    pub fn disk(&self) -> Value {
        let runtime = self.place.path("runtime");
        let runtime = runtime.to_str().unwrap();
        let output = self
            .place
            .ctl(&["--runtime-dir", runtime, "status", "--json"])
            .output()
            .unwrap();
        // While a change goes on, a look can be incomplete.
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"))
    }

    /// Look at the disk until there is what the caller looks for.
    pub async fn wait_on_disk<T>(&self, what: &str, find: impl Fn(&Value) -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            let disk = self.disk();
            if let Some(found) = find(&disk) {
                return found;
            }
            assert!(start.elapsed() < PATIENCE, "no {what} on disk: {disk}");
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// Wait for the decision about a change, as the journal has it.
    pub async fn decision(&self, id: u64) -> Value {
        let id = json!(uuid(id));
        self.wait_on_disk("decision", |disk| {
            let outcomes = disk["outcomes"].as_array()?;
            // Somebody may still be at work on what follows the decision.
            let is_over = disk["open_transaction"].is_null() && disk["unknown"] == json!([]);
            let decided = outcomes
                .iter()
                .map(|outcome| &outcome["event"])
                .find(|event| event["type"] == "decided" && event["transaction_id"] == id);
            decided.filter(|_| is_over).cloned()
        })
        .await
    }

    /// Wait until the change is applied, also if no Core sees it.
    pub async fn applied(&self, id: u64) {
        let id = json!(uuid(id));
        self.wait_on_disk("applied change", |disk| {
            let open = &disk["open_transaction"];
            (open["transaction_id"] == id && open["phase"] == "applied").then_some(())
        })
        .await;
    }

    /// Make these the connections of the device.
    pub fn connections(&self, listed: &[PathEvidence]) {
        // In one step, because the daemon can read it at any time.
        let new = self
            .place
            .secret("connections.new", &json!(listed).to_string());
        std::fs::rename(new, self.place.path("connections")).unwrap();
    }
}
