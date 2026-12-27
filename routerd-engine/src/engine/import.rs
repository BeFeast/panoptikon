//! Import of the document of a backup, by an operator at the device.
//!
//! A signature proves where a document comes from. It does not say that the document fits this
//! device, so an import has no shortcut: the document gets the checks of `config.plan` and of
//! `tx.stage`, and it is stored under a new number. It is **not applied**, and it is not the
//! last-known-good configuration. That takes `tx.stage` with `restore_generation` and then an
//! apply and a confirm like for every other change, with all their checks.
//!
//! No request of Core leads here.

use std::time::Duration;

use routerd_protocol::common::{Actor, Generation, Sha256, Uuid};
use routerd_protocol::desired_state::DesiredState;
use routerd_protocol::handshake::{AuthContext, Principal};
use routerd_protocol::transaction::{
    ConfigPlan, ConfigRevert, ConfigStage, DesiredSource, TransactionState,
};
use routerd_protocol::{ErrorCode, ProtocolError};

use super::{refuse, RouterdEngine};
use crate::adapter::Adapter;
use crate::canonical::digest;
use crate::store::{Event, ImportRecord};

/// A document that an operator wants to import. The caller has checked the signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Import {
    /// A new ID.
    pub transaction_id: Uuid,
    pub document: DesiredState,
    /// ID of the key that has signed the backup. `None` if the operator accepts it without a
    /// valid signature. The journal says which.
    pub signed_by: Option<Sha256>,
    pub actor: Actor,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Imported {
    /// The document has this number now, and can be staged with it.
    Stored(Generation),
    /// It is the last-known-good configuration already. Nothing was stored.
    NoChange,
    /// The document does not fit this device. Nothing was stored.
    Refused(Vec<ProtocolError>),
}

impl<A: Adapter> RouterdEngine<A> {
    /// Validate a document and store it as a generation that was never active.
    ///
    /// The engine lock is taken once for all of it, so the guard decides before it or after it.
    /// An error can come after the document was stored, if the disk refuses the entries after it.
    /// The next start then gives up what is left, and the import can be repeated under another ID.
    pub fn import(
        &mut self,
        auth: &AuthContext,
        import: Import,
        now: Duration,
    ) -> Result<Imported, ProtocolError> {
        if auth.principal != Principal::LocalAdmin {
            return refuse(
                ErrorCode::GrantMissing,
                "only possible on the device itself",
            );
        }
        if self.writes.is_none() {
            return refuse(ErrorCode::WriteBlocked, "commit-confirm is not armed");
        }
        self.advance(now);
        // Before the lock, which an apply has already and must not lose here.
        if let Some(open) = self.open() {
            return refuse(
                ErrorCode::TransactionOpen,
                format!("transaction {} is open", open.transaction_id),
            );
        }
        let before = self.writes()?.hold()?;
        let imported = self.import_locked(auth, import, now);
        self.writes()?.release(before);
        imported
    }

    fn import_locked(
        &mut self,
        auth: &AuthContext,
        import: Import,
        now: Duration,
    ) -> Result<Imported, ProtocolError> {
        // First, because what the checks say about a device in doubt means nothing.
        self.check_writable()?;
        // Then these, so that a document that cannot be used takes no number and leaves no entry.
        let document_digest = digest(&import.document)?;
        let desired = DesiredSource::Document {
            state: Box::new(import.document),
            digest: document_digest.clone(),
        };
        let expected = self.revision();
        let plan = ConfigPlan {
            expected: expected.clone(),
            desired: desired.clone(),
        };
        let report = self.plan(auth, &plan, now)?;
        if !report.valid {
            return Ok(Imported::Refused(report.diagnostics));
        }
        if report.no_change {
            return Ok(Imported::NoChange);
        }

        // Before the document has a number, so that no crash leaves one without its origin.
        let record = ImportRecord {
            transaction_id: import.transaction_id.clone(),
            document_digest,
            signed_by: import.signed_by,
        };
        self.local_decision(auth, Event::BackupImported(record))?;
        let stage = ConfigStage {
            transaction_id: import.transaction_id.clone(),
            expected,
            desired,
            // Nothing is overwritten here. Whoever stages the generation has to accept it.
            drift_digest: self.status(now)?.drift.digest,
            actor: import.actor.clone(),
            comment: None,
        };
        let Some(staged) = self.stage(auth, &stage, now)?.transaction else {
            return Ok(Imported::NoChange);
        };
        if staged.state != TransactionState::Validated {
            // The device has changed since the plan.
            return Ok(Imported::Refused(staged.error.into_iter().collect()));
        }
        let give_up = ConfigRevert {
            transaction_id: import.transaction_id,
            generation: staged.generation,
            comment: None,
            actor: import.actor,
        };
        self.abandon(auth, &give_up, now)?;
        Ok(Imported::Stored(staged.generation))
    }
}
