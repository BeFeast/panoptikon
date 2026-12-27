//! `panoptikon-routerd ctl --admin-socket`: the console of a device, through its running routerd.
//!
//! routerd lets only UID 0 in there, as `local:admin`. That is somebody on the device itself, so
//! a confirm needs no signature and no proof that the management path still works. It is the way
//! out if no approver key is enrolled, if every one is lost, or if Core is gone.
//!
//! No session is open while a person reads: `confirm` looks in one session and decides in
//! another one. The challenge ties the two together, so it is the change that was shown which is
//! confirmed, or none.

use std::fmt::Write as _;
use std::io::{self, BufRead, IsTerminal, Write as _};
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, bail, ensure, Context, Result};
use routerd_protocol::common::{Actor, Challenge, FrameLimit, RequestId};
use routerd_protocol::frame::{NoParams, Request as Question};
use routerd_protocol::handshake::{CloseCode, SUPPORTED_PROTOCOLS};
use routerd_protocol::session::{CloseReason, CoreConfig};
use routerd_protocol::telemetry::{DriftState, Status, WriteBlock};
use routerd_protocol::transaction::{
    ConfigConfirm, ConfigRevert, ConfirmEvidence, EvidenceType, Phase, TransactionRef,
    TransactionState, TransactionStatus,
};
use routerd_protocol::{CoreFrame, ErrorCode, Operation, ProtocolError, RouterdFrame, Wire};
use routerd_transport::unix::ConnectError;
use routerd_transport::{connect_admin, Connection, CoreLink, LinkEnd};
use serde_json::json;
use tokio::time::{sleep, timeout, Instant};

use crate::ctl::name;
use crate::exact::Shown;
use crate::random::new_uuid;

/// Longest wait for one frame. routerd never waits for the host before it answers here, but the
/// disk of the store can need its time. A step of the handshake has 10 s of its own.
const ANSWER: Duration = Duration::from_secs(15);
/// The guard has the engine lock for a moment each time that it looks.
const BUSY_PATIENCE: Duration = Duration::from_secs(3);
/// How long to watch the guard go back.
const REVERT_PATIENCE: Duration = Duration::from_secs(30);
const PAUSE: Duration = Duration::from_millis(50);
/// Time for another `ctl` that has taken over the one session there is, before this one comes back.
const TURN: Duration = Duration::from_millis(500);
/// How often the end of an apply can end the session here.
const APPLIES: usize = 3;

/// The word that confirms.
const WORD: &str = "confirm";

/// What an operator wants from a running routerd.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    Status { json: bool },
    Confirm { yes: bool },
    Revert,
    ResetExposure,
}

/// Why there is no answer.
#[derive(Debug)]
pub(crate) enum Failure {
    /// An apply has finished, which ends every session. The request was not looked at.
    PostApply,
    /// Another `ctl` has connected. The request was not looked at.
    Superseded,
    /// routerd has said no.
    Refused(ProtocolError),
    Other(anyhow::Error),
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error)
    }
}

impl From<ProtocolError> for Failure {
    fn from(error: ProtocolError) -> Self {
        Self::Refused(error)
    }
}

impl From<Failure> for anyhow::Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::PostApply => anyhow!("a change was applied at this moment, try it again"),
            Failure::Superseded => anyhow!("another `ctl` has connected, try it again"),
            Failure::Refused(error) => anyhow!(
                "refused, {}: {}",
                Shown(error.code.as_str()),
                Shown(&error.message)
            ),
            Failure::Other(error) => error,
        }
    }
}

fn ended(end: LinkEnd) -> Failure {
    let error = match end {
        LinkEnd::Closed(CloseReason::Peer(close)) => match close.code {
            CloseCode::PostApply => return Failure::PostApply,
            CloseCode::Superseded => return Failure::Superseded,
            CloseCode::PeerNotAuthorized => {
                anyhow!("peer_not_authorized: only root (UID 0) can use the admin socket")
            }
            code => anyhow!("routerd has ended the session, {}", name(json!(code))),
        },
        LinkEnd::Failed(error) => return Failure::Refused(error),
        LinkEnd::Closed(_) => anyhow!("routerd has ended the session without a reason"),
        LinkEnd::Io(error) => anyhow!(error).context("the connection has failed"),
    };
    Failure::Other(error)
}

/// A session on the admin socket.
pub(crate) struct Client {
    link: CoreLink,
    last: u64,
}

impl Client {
    async fn connect(socket: &Path) -> Result<Self, Failure> {
        let connection = connect_admin(socket).await.map_err(|error| {
            let hint = match &error {
                ConnectError::Io(error) => match error.kind() {
                    io::ErrorKind::PermissionDenied => ", only root can use it",
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
                        ", routerd is not running or has another --admin-socket"
                    }
                    _ => "",
                },
                _ => "",
            };
            anyhow!("cannot use the admin socket{hint}: {error}")
        })?;
        Self::on(connection).await
    }

    /// Finish the handshake.
    pub(crate) async fn on(connection: Connection) -> Result<Self, Failure> {
        let config = CoreConfig {
            // This is no Core. routerd knows who it is from the kernel and does not look at them.
            core_id: new_uuid(),
            core_instance_id: new_uuid(),
            protocols: SUPPORTED_PROTOCOLS.to_vec(),
            max_frame_bytes: FrameLimit::MAX,
            expected_device: None,
        };
        let link = CoreLink::new(connection, config)?;
        let mut client = Self { link, last: 0 };
        while client.link.negotiated().is_none() {
            client.next().await?;
        }
        Ok(client)
    }

    async fn next(&mut self) -> Result<RouterdFrame, Failure> {
        match timeout(ANSWER, self.link.next()).await {
            Ok(frame) => frame.map_err(ended),
            Err(_) => Err(Failure::Other(anyhow!(
                "no answer after {} s. If routerd hangs, the guard still reverts an applied \
                 change when its time is over",
                ANSWER.as_secs()
            ))),
        }
    }

    async fn ask_once<T: Wire>(&mut self, operation: Operation) -> Result<T, Failure> {
        self.last += 1;
        let id = RequestId::new(self.last)?;
        let question = Question { id, operation }.to_envelope()?;
        self.link.send(&CoreFrame::Request(question))?;
        loop {
            match self.next().await? {
                RouterdFrame::Response(answer) if answer.id == id => {
                    return Ok(answer.into_result()?);
                }
                _ => {}
            }
        }
    }

    pub(crate) async fn ask<T: Wire>(&mut self, operation: Operation) -> Result<T, Failure> {
        let start = Instant::now();
        loop {
            match self.ask_once(operation.clone()).await {
                Err(Failure::Refused(error))
                    if error.code == ErrorCode::Busy && start.elapsed() < BUSY_PATIENCE =>
                {
                    sleep(PAUSE).await;
                }
                answer => return answer,
            }
        }
    }

    pub(crate) async fn status(&mut self) -> Result<Status, Failure> {
        self.ask(Operation::StatusGet(NoParams {})).await
    }

    /// Confirm exactly the change that was shown together with this challenge.
    pub(crate) async fn confirm(
        &mut self,
        shown: &TransactionStatus,
        challenge: &Challenge,
    ) -> Result<TransactionStatus, Failure> {
        let params = ConfigConfirm {
            transaction_id: shown.transaction_id.clone(),
            generation: shown.generation,
            confirm_challenge: challenge.clone(),
            evidence: vec![ConfirmEvidence {
                kind: EvidenceType::Local,
                policy_id: None,
                approval: None,
                path: None,
            }],
            actor: actor()?,
        };
        self.ask(Operation::TxConfirm(params)).await
    }

    /// Give a change up. If it is applied, the guard goes back after this.
    pub(crate) async fn revert(
        &mut self,
        shown: &TransactionStatus,
    ) -> Result<TransactionStatus, Failure> {
        let params = ConfigRevert {
            transaction_id: shown.transaction_id.clone(),
            generation: shown.generation,
            comment: None,
            actor: actor()?,
        };
        self.ask(Operation::TxRevert(params)).await
    }

    /// Look at a change until it is decided, or until this time.
    pub(crate) async fn watch(
        &mut self,
        shown: &TransactionStatus,
        until: Instant,
    ) -> Result<TransactionStatus, Failure> {
        loop {
            let transaction_id = shown.transaction_id.clone();
            let look = Operation::TxGet(TransactionRef { transaction_id });
            let transaction: TransactionStatus = self.ask(look).await?;
            if transaction.state.is_decided() || Instant::now() >= until {
                return Ok(transaction);
            }
            sleep(PAUSE).await;
        }
    }

    pub(crate) async fn reset_exposure(&mut self) -> Result<Status, Failure> {
        self.ask(Operation::ExposureReset(NoParams {})).await
    }
}

fn actor() -> Result<Actor, ProtocolError> {
    Actor::new("ctl")
}

/// Do something in a new session, and in another one if an apply or another `ctl` has ended the
/// first. Frames are answered in their order, so a request without an answer before that end was
/// not carried out.
async fn visit<T>(
    socket: &Path,
    ask: impl AsyncFn(&mut Client) -> Result<T, Failure>,
) -> Result<T> {
    let start = Instant::now();
    let mut applies = 0;
    loop {
        let answer = match Client::connect(socket).await {
            Ok(mut client) => ask(&mut client).await,
            Err(failure) => Err(failure),
        };
        match answer {
            Err(Failure::PostApply) if applies < APPLIES => applies += 1,
            // Not at once, or two of them would end each other's sessions all the time.
            Err(Failure::Superseded) if start.elapsed() < REVERT_PATIENCE => sleep(TURN).await,
            answer => return Ok(answer?),
        }
    }
}

/// The change that can be confirmed now, and its challenge.
fn confirmable(status: Status) -> Result<(TransactionStatus, Challenge)> {
    let open = status
        .open_transaction
        .context("no change is open, so there is nothing to confirm")?;
    match (open.state, open.phase) {
        (TransactionState::AppliedPending, Some(Phase::Applied)) => {}
        (TransactionState::AppliedPending, Some(Phase::Applying)) => {
            bail!("the change is still being applied, try it again in a moment")
        }
        (TransactionState::AppliedPending, _) => bail!("the change is being reverted"),
        _ => bail!("the open change is not applied, so there is nothing to confirm"),
    }
    let challenge = open.confirm_challenge.clone();
    let challenge = challenge.context("the apply has only just finished, try it again")?;
    Ok((open, challenge))
}

fn listed<'a>(items: impl Iterator<Item = &'a str>) -> String {
    let items: Vec<_> = items.map(|item| Shown(item).to_string()).collect();
    if items.is_empty() {
        "none".to_owned()
    } else {
        items.join(", ")
    }
}

/// What an operator sees of a change. Core has written some of it, so everything is escaped.
fn describe(open: &TransactionStatus) -> Result<String> {
    let mut out = String::new();
    writeln!(out, "Change:           {}", open.transaction_id)?;
    writeln!(
        out,
        "Generation:       {}, after {}",
        open.generation, open.base_generation
    )?;
    let mut state = name(json!(open.state));
    if let Some(phase) = open.phase {
        write!(state, ", phase {}", name(json!(phase)))?;
    }
    if let Some(left) = open.remaining_ms {
        write!(state, ", {} s left", left.div_ceil(1000))?;
    }
    writeln!(out, "State:            {state}")?;
    let risk = open.risk.map_or("unknown".to_owned(), |r| name(json!(r)));
    writeln!(out, "Risk:             {risk}")?;
    let management = if open.management_touched {
        "TOUCHED, this change can cut off remote access"
    } else {
        "not touched"
    };
    writeln!(out, "Management path:  {management}")?;
    let affected = listed(open.affected.iter().map(|id| id.as_str()));
    writeln!(out, "Resources:        {affected}")?;
    for effect in &open.external_effects {
        writeln!(
            out,
            "Not undone:       {}: {}",
            Shown(effect.resource.as_str()),
            Shown(&effect.summary)
        )?;
    }
    writeln!(
        out,
        "Asked for by:     {}, who names {}",
        Shown(&open.principal),
        Shown(open.actor.as_str())
    )?;
    writeln!(out, "Document digest:  {}", open.document_digest)?;
    if let Some(digest) = &open.plan_digest {
        writeln!(out, "Plan digest:      {digest}")?;
    }
    if let Some(challenge) = &open.confirm_challenge {
        writeln!(out, "Challenge:        {}", challenge.as_str())?;
    }
    if let Some(error) = &open.error {
        writeln!(
            out,
            "Error:            {}: {}",
            Shown(error.code.as_str()),
            Shown(&error.message)
        )?;
    }
    Ok(out)
}

fn text(status: &Status) -> Result<String> {
    let mut out = String::new();
    let confirmed = status.revision.confirmed_generation;
    writeln!(out, "Last known good:  generation {confirmed}")?;
    writeln!(
        out,
        "Applied:          generation {}",
        status.applied_generation
    )?;
    let block = match status.write_block {
        None => "accepted".to_owned(),
        Some(WriteBlock::UnconfirmedBudget) => "unconfirmed_budget: too many changes of Core \
             were not confirmed, so an apply needs a signed approval. `reset-exposure` counts \
             from zero again"
            .to_owned(),
        Some(block) => format!("blocked, {}", name(json!(block))),
    };
    writeln!(out, "Changes:          {block}")?;
    let drift = match status.drift.state {
        DriftState::None => "none".to_owned(),
        DriftState::Unknown => "unknown".to_owned(),
        DriftState::Detected => {
            listed(status.drift.items.iter().map(|item| item.resource.as_str()))
        }
    };
    writeln!(out, "Changed by hand:  {drift}, when routerd last looked")?;
    match &status.open_transaction {
        None => writeln!(out, "Open change:      none")?,
        Some(open) => write!(out, "\nOpen change\n{}", describe(open)?)?,
    }
    Ok(out)
}

/// Whether the next line is exactly the word.
fn agrees(answer: impl BufRead) -> io::Result<bool> {
    let mut line = String::new();
    answer.take(64).read_line(&mut line)?;
    // Without the end of the line somebody was cut off.
    let typed = line.strip_suffix('\n');
    Ok(typed.is_some_and(|typed| typed.trim() == WORD))
}

fn note(text: &str) -> Result<()> {
    let mut out = io::stderr().lock();
    out.write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .context("cannot write to the terminal")
}

async fn confirm(socket: &Path, yes: bool) -> Result<String> {
    // A pipe cannot agree, and whoever does not see the change cannot either.
    ensure!(
        yes || (io::stdin().is_terminal() && io::stderr().is_terminal()),
        "not confirmed: an operator has to see the change and to agree, and there is no \
         terminal. Only a test uses --yes"
    );
    let status = visit(socket, async |client| client.status().await).await?;
    let (open, challenge) = confirmable(status)?;
    note(&describe(&open)?)?;
    if yes {
        note("\nConfirming without a question, because of --yes\n")?;
    } else {
        note(&format!(
            "\nThis makes it the last-known-good configuration, without a way back by itself.\n\
             Type `{WORD}` to confirm it, or anything else to leave it as it is: "
        ))?;
        let agreed = agrees(io::stdin().lock()).context("cannot read the answer")?;
        ensure!(agreed, "not confirmed: the answer was not `{WORD}`");
    }
    let ended = visit(socket, async |client| {
        client.confirm(&open, &challenge).await
    })
    .await;
    let ended = ended.context("no confirm is known, look at `status`")?;
    ensure!(
        ended.state == TransactionState::Confirmed,
        "not confirmed, the change is {}",
        name(json!(ended.state))
    );
    Ok(format!(
        "Generation {} is confirmed. It is the last-known-good configuration now.\n",
        ended.generation
    ))
}

async fn revert(socket: &Path) -> Result<String> {
    let status = visit(socket, async |client| client.status().await).await?;
    let open = status
        .open_transaction
        .context("no change is open, so there is nothing to revert")?;
    let given_up = visit(socket, async |client| client.revert(&open).await).await;
    given_up.context("nothing is known of the revert, look at `status`")?;
    // From here on the guard does it, whatever happens to this process.
    let until = Instant::now() + REVERT_PATIENCE;
    let ended = visit(socket, async |client| client.watch(&open, until).await).await;
    let ended = ended.context(
        "the revert is requested and the guard goes on. Its end is not known, look at `status`",
    )?;
    let generation = open.generation;
    match ended.state {
        TransactionState::Reverted => Ok(format!(
            "Generation {generation} is reverted. The last-known-good configuration is \
             generation {}.\n",
            open.base_generation
        )),
        TransactionState::Failed => bail!(
            "generation {generation} is given up, but the device could not go back completely. \
             The guard goes on trying, look at `status`"
        ),
        _ => bail!(
            "the revert of generation {generation} is requested and not finished yet. The guard \
             goes on, look at `status`"
        ),
    }
}

async fn reset_exposure(socket: &Path) -> Result<String> {
    after_reset(&visit(socket, async |client| client.reset_exposure().await).await?)
}

fn after_reset(status: &Status) -> Result<String> {
    ensure!(
        status.write_block != Some(WriteBlock::UnconfirmedBudget),
        "the reset is recorded, and an apply still needs a signed approval: a part of the journal \
         is damaged, so nobody can tell how many changes were not confirmed"
    );
    let mut out =
        "The exposure limit counts from zero again. The journal has a record of this.\n".to_owned();
    if let Some(block) = status.write_block {
        writeln!(
            out,
            "Changes are still blocked for another reason, {}.",
            name(json!(block))
        )?;
    }
    Ok(out)
}

async fn answer(socket: &Path, request: Request) -> Result<String> {
    match request {
        Request::Status { json } => {
            let status = visit(socket, async |client| client.status().await).await?;
            if json {
                Ok(format!("{:#}\n", serde_json::to_value(&status)?))
            } else {
                text(&status)
            }
        }
        Request::Confirm { yes } => confirm(socket, yes).await,
        Request::Revert => revert(socket).await,
        Request::ResetExposure => reset_exposure(socket).await,
    }
}

/// Ask the routerd that listens there. Returns what to print.
pub fn run(socket: &Path, request: Request) -> Result<String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start")?;
    runtime.block_on(answer(socket, request))
}

#[cfg(test)]
mod tests {
    use routerd_protocol::common::Text;
    use routerd_protocol::handshake::Close;
    use serde_json::Value;

    use super::*;

    const HOSTILE: &str = "\u{1b}[2Jroot\u{202e}\r\nRisk: low";
    /// The contract lets no control character into this one.
    const ACTOR: &str = "toor\u{202e}";

    fn status(change: impl FnOnce(&mut Value)) -> Status {
        let id = "00000000-0000-4000-8000-000000000001";
        let digest = "1".repeat(64);
        let mut value = json!({
            "revision": {"store_epoch": id, "confirmed_generation": 41,
                "confirmed_digest": digest, "head_generation": 42},
            "applied_generation": 42,
            "open_transaction": {
                "transaction_id": id, "generation": 42, "base_generation": 41,
                "state": "applied_pending", "phase": "applied", "applied": true,
                "principal": "core:x", "actor": ACTOR, "document_digest": digest,
                "plan_digest": digest, "affected": ["firewall.filter"], "risk": "high",
                "management_touched": true,
                "external_effects": [{"resource": "dhcp.v4", "summary": HOSTILE}],
                "checks": [], "remaining_ms": 1500, "apply_challenge": null,
                "confirm_challenge": "a".repeat(32),
                "required_evidence": ["local"], "reason": null},
            "write_block": null,
            "drift": {"state": "none", "digest": null, "items": []},
            "boot_id": id, "uptime_ms": 1,
        });
        change(&mut value);
        Status::from_value(value).unwrap()
    }

    #[test]
    fn what_core_has_written_cannot_look_like_a_line_of_ctl() {
        let shown = text(&status(|_| {})).unwrap();
        assert!(!shown.contains(['\u{1b}', '\u{202e}', '\r']), "{shown:?}");
        let risks: Vec<_> = shown.lines().filter(|l| l.starts_with("Risk")).collect();
        assert_eq!(risks, ["Risk:             high"]);
        for part in [
            "generation 41",
            "2 s left",
            "TOUCHED",
            "firewall.filter",
            &"a".repeat(32),
        ] {
            assert!(shown.contains(part), "no {part} in {shown}");
        }
    }

    #[test]
    fn only_an_applied_change_can_be_confirmed() {
        let (open, challenge) = confirmable(status(|_| {})).unwrap();
        assert_eq!(open.confirm_challenge, Some(challenge));
        let refused = |change: fn(&mut Value)| {
            let error = confirmable(status(change)).unwrap_err();
            error.to_string()
        };
        assert!(refused(|s| s["open_transaction"] = Value::Null).contains("no change is open"));
        let applying = refused(|s| {
            let open = &mut s["open_transaction"];
            open["phase"] = json!("applying");
            open["applied"] = json!(false);
            open["confirm_challenge"] = Value::Null;
        });
        assert!(applying.contains("still being applied"), "{applying}");
        let reverting = refused(|s| {
            let open = &mut s["open_transaction"];
            open["phase"] = json!("reverting");
            open["confirm_challenge"] = Value::Null;
        });
        assert!(reverting.contains("being reverted"), "{reverting}");
        let staged = refused(|s| {
            let open = &mut s["open_transaction"];
            open["state"] = json!("validated");
            open["applied"] = json!(false);
            for field in ["phase", "remaining_ms", "confirm_challenge"] {
                open[field] = Value::Null;
            }
        });
        assert!(staged.contains("not applied"), "{staged}");
    }

    #[test]
    fn a_reset_says_if_it_did_not_help() {
        let done = after_reset(&status(|_| {})).unwrap();
        assert!(done.contains("counts from zero"), "{done}");
        // What the engine says if a part of the journal is damaged.
        let still = after_reset(&status(|s| s["write_block"] = json!("unconfirmed_budget")));
        let still = still.unwrap_err().to_string();
        assert!(still.contains("journal is damaged"), "{still}");
        let other = after_reset(&status(|s| s["write_block"] = json!("restore_failed")));
        assert!(other.unwrap().contains("restore_failed"));
    }

    #[test]
    fn only_the_word_is_a_yes() {
        for yes in ["confirm\n", " confirm\r\n"] {
            assert!(agrees(yes.as_bytes()).unwrap(), "{yes:?}");
        }
        for no in [
            "",
            "\n",
            "y\n",
            "yes\n",
            "confirm",
            "Confirm\n",
            "confirm it\n",
        ] {
            assert!(!agrees(no.as_bytes()).unwrap(), "{no:?}");
        }
    }

    #[test]
    fn only_the_end_of_an_apply_and_another_ctl_are_tried_again() {
        let end = |code| {
            ended(LinkEnd::Closed(CloseReason::Peer(Close {
                code,
                message: Text::new(HOSTILE).ok(),
                protocols: Vec::new(),
            })))
        };
        assert!(matches!(end(CloseCode::PostApply), Failure::PostApply));
        assert!(matches!(end(CloseCode::Superseded), Failure::Superseded));
        for (code, part) in [
            (CloseCode::PeerNotAuthorized, "UID 0"),
            (CloseCode::Shutdown, "shutdown"),
        ] {
            let Failure::Other(error) = end(code) else {
                panic!("{code:?}");
            };
            assert!(error.to_string().contains(part), "{error}");
        }
        let gone = ended(LinkEnd::Closed(CloseReason::Disconnected));
        assert!(matches!(gone, Failure::Other(_)));
    }
}
