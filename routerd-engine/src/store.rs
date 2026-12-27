//! Records of the commit-confirm store and the rules for reading them.
//!
//! The store names the last-known-good generation (LKG) as the boot configuration until
//! one write, `Store::commit`, replaces a slot. Everything else can be derived from
//! the slots, `tx.json` and the journal after a crash at any point.

use std::time::Duration;

use routerd_protocol::common::{Generation, ResourceKind, Sha256, Uuid};
use routerd_protocol::desired_state::{DesiredState, Resources, SchemaVersion};
use routerd_protocol::telemetry::WriteBlock;
use routerd_protocol::transaction::{
    EndReason, EvidenceType, Phase, TransactionState, TransactionStatus,
};
use routerd_protocol::ProtocolError;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::canonical::{digest, to_canonical};
use crate::confirm::ConfirmRules;
use crate::diff::APPLY_ORDER;
use crate::history::{History, StoredGeneration};
use crate::host::{File, Host, Slot, StoreFault, Target};
use crate::provenance::SignedProvenance;
use crate::sections::{copy, is_managed, to_map};
use crate::taint::Keep;

/// Version of the stored artifact form.
const ARTIFACT_FORMAT: u32 = 1;

const RESERVE: &str = "reserved";

/// Sections to put on a device. This is the compiled form of a document, as far as the
/// simulator has one: restoring it needs nothing else.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    /// Sections the image decides about, in [`APPLY_ORDER`]. Others stay as they are.
    pub kinds: Vec<ResourceKind>,
    /// A kind without a section here means that the device has no configuration for it.
    pub resources: Resources,
}

impl Image {
    pub fn of(from: &Resources, wanted: impl Fn(ResourceKind) -> bool) -> Self {
        let mut image = Self::default();
        for kind in APPLY_ORDER.into_iter().filter(|kind| wanted(*kind)) {
            image.kinds.push(kind);
            copy(from, &mut image.resources, kind);
        }
        image
    }

    /// What a document manages.
    pub fn managed(document: &Resources) -> Self {
        Self::of(document, |kind| is_managed(document, kind))
    }

    /// Add the sections of `other` that this image does not decide about.
    pub fn or(&self, other: &Self) -> Self {
        let mut merged = other.resources.clone();
        for kind in &self.kinds {
            copy(&self.resources, &mut merged, *kind);
        }
        Self::of(&merged, |kind| {
            self.kinds.contains(&kind) || other.kinds.contains(&kind)
        })
    }

    /// Sections in which a device differs from the image.
    pub fn differences(&self, running: &Resources) -> Result<Vec<ResourceKind>, ProtocolError> {
        let (wanted, found) = (to_map(&self.resources)?, to_map(running)?);
        Ok(self
            .kinds
            .iter()
            .copied()
            .filter(|kind| wanted.get(kind.as_str()) != found.get(kind.as_str()))
            .collect())
    }
}

/// `tx.json`. While it exists the transaction is not decided.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxRecord {
    pub transaction_id: Uuid,
    pub generation: Generation,
    pub base_generation: Generation,
    /// The deadline means something only in this boot.
    pub boot_id: Uuid,
    pub armed_ms: u64,
    pub deadline_ms: u64,
    /// Sections the candidate writes. Those that the LKG does not manage come from the
    /// platform, and a revert has to find them in `lkg-copy/`.
    pub touched: Vec<ResourceKind>,
    pub phase: Phase,
    pub applied_ms: Option<u64>,
    /// Digest of the confirm challenge.
    pub challenge: Option<Sha256>,
    /// An operator approved the apply, so it does not use up the exposure limit.
    pub approved: bool,
    /// Why it is being reverted.
    pub reason: Option<EndReason>,
    /// A restore did not verify. The outcome is `failed` and the guard keeps trying.
    pub failed: bool,
}

/// One last-known-good slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LkgRecord {
    pub seq: u64,
    pub store_epoch: Uuid,
    pub generation: Generation,
    pub artifact_digest: Sha256,
    /// What confirmed it. Kept here because the journal entry comes later.
    pub evidence: Option<EvidenceType>,
    /// The signed record of the confirm. There is none if the generation was not confirmed by
    /// a transaction, or by a version from before there were such records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<Box<SignedProvenance>>,
}

/// The slot that counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lkg {
    pub slot: Slot,
    pub record: LkgRecord,
    /// The other slot is damaged. It may have been the newer one.
    pub other_damaged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Head {
    store_epoch: Uuid,
    generation: Generation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Manifest {
    format: u32,
    generation: Generation,
    base_generation: Generation,
    document_digest: Sha256,
    artifact_digest: Sha256,
}

/// `lkg-copy/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct LkgCopy {
    generation: Generation,
    artifact: Image,
    /// Sections the platform owns under the LKG, as they were before the open candidate
    /// took them over. Only a revert of that candidate uses them.
    prior: Image,
}

/// Final outcome of a transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub transaction_id: Uuid,
    pub generation: Generation,
    pub state: TransactionState,
    pub reason: Option<EndReason>,
    pub evidence: Option<EvidenceType>,
    /// Time the candidate may have been active without the approval of an operator.
    /// `None` if it was approved or never applied.
    pub exposure_ms: Option<u64>,
}

/// A document of a backup that an operator has accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportRecord {
    /// The transaction that stores it. Its `staged` entry follows and has the generation.
    pub transaction_id: Uuid,
    pub document_digest: Sha256,
    /// The key that has signed the backup. `None` if the operator has accepted a file without
    /// a valid signature.
    pub signed_by: Option<Sha256>,
}

/// Which side is right after the store and the live state came apart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaintDecision {
    /// `None` if the marker was damaged.
    pub transaction_id: Option<Uuid>,
    pub keep: Keep,
    /// The LKG that the decision leads to.
    pub generation: Generation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// The store was created.
    Created,
    /// A generation from before this store.
    Imported {
        generation: Generation,
        state: TransactionState,
    },
    /// A candidate was validated, or failed to.
    Staged {
        transaction: Box<TransactionStatus>,
        fingerprint: Sha256,
        staged_ms: u64,
    },
    Decided(Decision),
    /// A restore that had failed has verified. The transaction stays `failed`.
    Restored {
        transaction_id: Uuid,
    },
    /// An operator reset the exposure limit on the device.
    ExposureReset,
    /// An operator took note that the store and the live state disagree.
    TaintCleared,
    /// An operator decided which of the two is right. It is recorded before anything
    /// changes, and `TaintResolved` ends it.
    TaintDecided(TaintDecision),
    /// The two agree again on this generation, and this side took effect. It is the LKG of
    /// before if the machine was reset before the slot was written.
    TaintResolved(TaintDecision),
    /// An operator imports a backup. It is recorded before the document is stored.
    BackupImported(ImportRecord),
}

impl Event {
    /// Whether it tells how something ended, or what an operator did.
    pub(crate) fn is_outcome(&self) -> bool {
        match self {
            Self::Created | Self::Imported { .. } | Self::Staged { .. } => false,
            Self::Decided(_)
            | Self::Restored { .. }
            | Self::ExposureReset
            | Self::TaintCleared
            | Self::TaintDecided(_)
            | Self::TaintResolved(_)
            | Self::BackupImported(_) => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub seq: u64,
    /// Digest of the entry before.
    pub previous: Option<Sha256>,
    pub boot_id: Uuid,
    pub boot_ms: Option<u64>,
    /// For people. No decision reads it.
    pub wall_unix_ms: Option<i64>,
    pub event: Event,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Journal {
    pub entries: Vec<JournalEntry>,
    /// The hash chain has no gap. An incomplete last line is not a gap.
    pub intact: bool,
    /// A complete line after the last entry is damaged. The next entry will not show that.
    pub end_damaged: bool,
    last: Option<Sha256>,
    ends_in_newline: bool,
}

/// How much an unapproved Core has used the packet path.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Exposure {
    /// Transactions in a row that ended without a confirm.
    pub reverted: u32,
    pub pending: Duration,
}

impl Journal {
    /// Whether no entry can be missing. An interrupted append does not count as one.
    pub(crate) fn is_complete(&self) -> bool {
        self.intact && !self.end_damaged
    }

    pub fn decision(&self, id: &Uuid) -> Option<&Decision> {
        self.entries
            .iter()
            .rev()
            .find_map(|entry| match &entry.event {
                Event::Decided(decision) if decision.transaction_id == *id => Some(decision),
                _ => None,
            })
    }

    /// The validated transaction that has no outcome yet.
    pub fn undecided(&self) -> Option<&TransactionStatus> {
        let last = self
            .entries
            .iter()
            .rev()
            .find_map(|entry| match &entry.event {
                Event::Staged { transaction, .. } => Some(transaction),
                _ => None,
            })?;
        let open = !last.state.is_decided() && self.decision(&last.transaction_id).is_none();
        open.then_some(last.as_ref())
    }

    /// A decision about the store and the live state that is not carried out yet.
    pub(crate) fn unfinished_decision(&self) -> Option<&TaintDecision> {
        let mut last = self.entries.iter().rev();
        last.find_map(|entry| match &entry.event {
            Event::TaintDecided(decision) => Some(Some(decision)),
            // After a new change it has no meaning any more.
            Event::TaintResolved(_) | Event::TaintCleared | Event::Staged { .. } => Some(None),
            _ => None,
        })?
    }

    /// `None` if entries are missing, because then nobody knows.
    pub fn exposure(&self) -> Option<Exposure> {
        let mut used = Exposure::default();
        for entry in &self.entries {
            match &entry.event {
                Event::Decided(Decision {
                    state: TransactionState::Confirmed,
                    evidence: Some(EvidenceType::OperatorSigned | EvidenceType::Local),
                    ..
                })
                | Event::ExposureReset => used = Exposure::default(),
                Event::Decided(Decision {
                    state,
                    exposure_ms: Some(ms),
                    ..
                }) => {
                    used.pending = used.pending.saturating_add(Duration::from_millis(*ms));
                    if *state != TransactionState::Confirmed {
                        used.reverted = used.reverted.saturating_add(1);
                    }
                }
                _ => {}
            }
        }
        self.intact.then_some(used)
    }

    fn state_of(&self, number: Generation) -> Option<TransactionState> {
        self.entries
            .iter()
            .rev()
            .find_map(|entry| match &entry.event {
                Event::Decided(d) if d.generation == number => Some(d.state),
                Event::Imported { generation, state } if *generation == number => Some(*state),
                Event::TaintResolved(d) if d.generation == number => {
                    Some(TransactionState::Confirmed)
                }
                Event::Staged { transaction, .. }
                    if transaction.generation == number && transaction.state.is_decided() =>
                {
                    Some(transaction.state)
                }
                _ => None,
            })
    }
}

/// `active` on tmpfs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Active {
    Generation(Generation),
    Recovery,
}

/// `boot-ok` on tmpfs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootOk {
    /// The guard still has to compare the live state with the LKG.
    pub verify: bool,
    /// Sections that the transaction closed by the settle step had taken over from the
    /// platform. They go back too.
    pub taken: Vec<ResourceKind>,
    /// A same-boot restart can leave transaction-specific effects in the kernel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<BootTransition>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BootTransition {
    Revert(Option<Uuid>),
    Confirm(Uuid),
}

/// `guard.ack` on tmpfs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardAck {
    pub transaction_id: Uuid,
    pub deadline_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevertRequest {
    pub transaction_id: Uuid,
    pub reason: EndReason,
}

/// Marker for a live restore that the store did not take part in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Taint {
    pub transaction_id: Uuid,
    /// The live LKG was verified after the restore. The marker is written before it.
    #[serde(default)]
    pub restored: bool,
}

/// `reset-request` on tmpfs: the live state cannot go back to the LKG without a boot.
/// Writing it is the request. It is there once, whoever looks at it and how often.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetRequest {
    pub transaction_id: Uuid,
}

#[derive(Serialize, Deserialize)]
struct Sealed {
    record: Value,
    sha256: Sha256,
}

fn corrupt<E>(_: E) -> StoreFault {
    StoreFault::Corrupt
}

fn seal(record: &impl Serialize) -> Result<(String, Sha256), StoreFault> {
    let record = serde_json::to_value(record).map_err(corrupt)?;
    let sha256 = digest(&record).map_err(corrupt)?;
    let sealed = Sealed {
        record,
        sha256: sha256.clone(),
    };
    Ok((to_canonical(&sealed).map_err(corrupt)?, sha256))
}

fn unseal<T: DeserializeOwned>(text: &str) -> Result<(T, Sha256), StoreFault> {
    let sealed: Sealed = serde_json::from_str(text).map_err(corrupt)?;
    if digest(&sealed.record).map_err(corrupt)? != sealed.sha256 {
        return Err(StoreFault::Corrupt);
    }
    let record = serde_json::from_value(sealed.record).map_err(corrupt)?;
    Ok((record, sealed.sha256))
}

pub(crate) fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

/// Typed access to the files of a [`Host`].
pub struct Store {
    host: Box<dyn Host + Send>,
    /// Give up the reserve when the disk is full. Only for the guard and the settle
    /// step: routerd must not use it up for a new change.
    use_reserve: bool,
}

impl Store {
    /// The store as routerd uses it.
    pub fn new(host: Box<dyn Host + Send>) -> Self {
        Self {
            host,
            use_reserve: false,
        }
    }

    /// The store as the guard and the settle step use it.
    pub(crate) fn for_recovery(host: Box<dyn Host + Send>) -> Self {
        Self {
            host,
            use_reserve: true,
        }
    }

    /// Set up an empty store on an adopted device.
    pub fn create(&mut self, epoch: &Uuid, history: &History) -> Result<(), ProtocolError> {
        if !history.adopted {
            return Err(StoreFault::Corrupt.into());
        }
        self.append(Event::Created)?;
        let adopted = Image::default();
        let mut confirmed = digest(&adopted)?;
        if history.confirmed == Generation::MIN {
            self.replace(File::Artifact(Generation::MIN), &adopted)?;
        }
        for stored in &history.generations {
            let artifact =
                self.write_generation(stored.generation, stored.base_generation, &stored.document)?;
            if stored.generation == history.confirmed {
                confirmed = artifact;
            }
            self.append(Event::Imported {
                generation: stored.generation,
                state: stored.state,
            })?;
        }
        self.replace(File::Reserve, &RESERVE)?;
        self.replace(
            File::Head,
            &Head {
                store_epoch: epoch.clone(),
                generation: history.head,
            },
        )?;
        let record = LkgRecord {
            seq: 1,
            store_epoch: epoch.clone(),
            generation: history.confirmed,
            artifact_digest: confirmed,
            evidence: None,
            provenance: None,
        };
        self.replace(File::Lkg(Slot::A), &record)?;
        let lkg = self.lkg()?.ok_or(StoreFault::Corrupt)?;
        self.write_copy(&lkg, Image::default())?;
        Ok(())
    }

    pub(crate) fn into_host(self) -> Box<dyn Host + Send> {
        self.host
    }

    pub(crate) fn host(&self) -> &dyn Host {
        self.host.as_ref()
    }

    pub(crate) fn host_mut(&mut self) -> &mut (dyn Host + Send) {
        self.host.as_mut()
    }

    pub fn epoch(&self) -> Result<Uuid, StoreFault> {
        self.read::<Head>(File::Head)?
            .map(|head| head.store_epoch)
            .ok_or(StoreFault::Corrupt)
    }

    /// What [`EngineConfig`](crate::EngineConfig) needs after a restart. A generation
    /// without an outcome is reverted.
    pub fn history(&self) -> Result<History, StoreFault> {
        let head: Head = self.read(File::Head)?.ok_or(StoreFault::Corrupt)?;
        let lkg = self.lkg()?.ok_or(StoreFault::Corrupt)?;
        let journal = self.journal()?;
        let mut generations = Vec::new();
        for file in self.host.list()? {
            let File::Manifest(number) = file else {
                continue;
            };
            let Ok((manifest, document)) = self.generation(number) else {
                continue;
            };
            let state = if number == lkg.record.generation {
                TransactionState::Confirmed
            } else {
                journal
                    .state_of(number)
                    .unwrap_or(TransactionState::Reverted)
            };
            generations.push(StoredGeneration {
                generation: number,
                base_generation: manifest.base_generation,
                state,
                document,
            });
        }
        Ok(History {
            adopted: true,
            head: head.generation,
            confirmed: lkg.record.generation,
            generations,
        })
    }

    fn generation(&self, number: Generation) -> Result<(Manifest, DesiredState), StoreFault> {
        let missing = StoreFault::Corrupt;
        let manifest: Manifest = self.read(File::Manifest(number))?.ok_or(missing)?;
        let document: DesiredState = self.read(File::Document(number))?.ok_or(missing)?;
        let fits = manifest.generation == number
            && digest(&document).map_err(corrupt)? == manifest.document_digest;
        if fits {
            Ok((manifest, document))
        } else {
            Err(StoreFault::Corrupt)
        }
    }

    pub(crate) fn document(&self, number: Generation) -> Result<DesiredState, StoreFault> {
        self.generation(number).map(|(_, document)| document)
    }

    /// The document of the last-known-good generation. The configuration of the platform,
    /// which is generation 0, has none.
    pub fn lkg_document(&self, lkg: &Lkg) -> Result<Option<DesiredState>, StoreFault> {
        let number = lkg.record.generation;
        if number == Generation::MIN {
            return Ok(None);
        }
        self.document(number).map(Some)
    }

    /// What the record of a confirm says about the store: the digest of the manifest, and the
    /// hash of the last journal entry. `Corrupt` if the generation has another document.
    pub(crate) fn provenance_facts(
        &self,
        generation: Generation,
        document_digest: &Sha256,
    ) -> Result<(Sha256, Option<Sha256>), StoreFault> {
        let manifest: Manifest = self
            .read(File::Manifest(generation))?
            .ok_or(StoreFault::Corrupt)?;
        if manifest.generation != generation || manifest.document_digest != *document_digest {
            return Err(StoreFault::Corrupt);
        }
        Ok((digest(&manifest).map_err(corrupt)?, self.journal()?.last))
    }

    /// The base of a generation and its document. The configuration of the platform has no
    /// document, so generation 0 manages nothing.
    pub(crate) fn before(
        &self,
        number: Generation,
    ) -> Result<(Generation, DesiredState), StoreFault> {
        let manifest: Manifest = self
            .read(File::Manifest(number))?
            .ok_or(StoreFault::Corrupt)?;
        let base = manifest.base_generation;
        let document = if base == Generation::MIN {
            DesiredState {
                schema: SchemaVersion::V1,
                requires: Vec::new(),
                resources: Resources::default(),
            }
        } else {
            self.document(base)?
        };
        Ok((base, document))
    }

    /// Why no change can start now. `skip_tx` if the caller knows the open transaction.
    pub(crate) fn write_block(&self, skip_tx: bool, rules: &ConfirmRules) -> Option<WriteBlock> {
        match self.read::<BootOk>(File::BootOk) {
            Ok(Some(boot)) if !boot.verify => {}
            // The guard has not seen the LKG running yet.
            Ok(Some(_)) => return Some(WriteBlock::RestoreFailed),
            _ => return Some(WriteBlock::RecoveryProfile),
        }
        if self.exists(File::Taint) {
            return Some(WriteBlock::StoreUnavailable);
        }
        if !skip_tx {
            match self.tx() {
                Ok(None) => {}
                Ok(Some(tx)) if tx.failed => return Some(WriteBlock::RestoreFailed),
                _ => return Some(WriteBlock::StoreUnavailable),
            }
        }
        let exposure = self.journal().ok().and_then(|journal| journal.exposure());
        rules
            .is_used_up(exposure)
            .then_some(WriteBlock::UnconfirmedBudget)
    }

    pub(crate) fn read<T: DeserializeOwned>(&self, file: File) -> Result<Option<T>, StoreFault> {
        self.host
            .read(file)?
            .map(|text| unseal(&text).map(|(record, _)| record))
            .transpose()
    }

    /// Read a file on tmpfs. A damaged one counts as absent only where that is safe, so
    /// the caller decides.
    pub(crate) fn exists(&self, file: File) -> bool {
        !matches!(self.host.read(file), Ok(None))
    }

    pub(crate) fn replace(
        &mut self,
        file: File,
        record: &impl Serialize,
    ) -> Result<(), StoreFault> {
        let (text, _) = seal(record)?;
        self.with_reserve(|host| host.replace(file, &text))
    }

    pub(crate) fn remove(&mut self, file: File) -> Result<(), StoreFault> {
        self.host.remove(file)
    }

    fn with_reserve(
        &mut self,
        mut write: impl FnMut(&mut dyn Host) -> Result<(), StoreFault>,
    ) -> Result<(), StoreFault> {
        match write(self.host.as_mut()) {
            Err(StoreFault::Full) if self.use_reserve => {
                self.host.remove(File::Reserve)?;
                write(self.host.as_mut())
            }
            result => result,
        }
    }

    /// Make sure that there is room for a transaction and for its revert.
    pub(crate) fn ensure_reserve(&mut self) -> Result<(), StoreFault> {
        // Written every time: a disk that takes the reserve takes the records too.
        self.replace(File::Reserve, &RESERVE)
    }

    pub(crate) fn next_generation(&self) -> Result<Generation, StoreFault> {
        let head: Head = self.read(File::Head)?.ok_or(StoreFault::Corrupt)?;
        head.generation.successor().ok_or(StoreFault::Full)
    }

    pub(crate) fn allocate(&mut self, generation: Generation) -> Result<(), StoreFault> {
        let store_epoch = self.epoch()?;
        self.replace(
            File::Head,
            &Head {
                store_epoch,
                generation,
            },
        )
    }

    /// Store a generation, manifest last. Returns the digest of its artifact.
    pub(crate) fn write_generation(
        &mut self,
        generation: Generation,
        base_generation: Generation,
        document: &DesiredState,
    ) -> Result<Sha256, StoreFault> {
        let artifact = Image::managed(&document.resources);
        let manifest = Manifest {
            format: ARTIFACT_FORMAT,
            generation,
            base_generation,
            document_digest: digest(document).map_err(corrupt)?,
            artifact_digest: digest(&artifact).map_err(corrupt)?,
        };
        self.replace(File::Document(generation), document)?;
        self.replace(File::Artifact(generation), &artifact)?;
        self.replace(File::Manifest(generation), &manifest)?;
        Ok(manifest.artifact_digest)
    }

    /// Remove generations that neither the caller nor a slot needs. Only while no
    /// transaction is open.
    pub(crate) fn prune(&mut self, keep: impl Fn(Generation) -> bool) -> Result<(), StoreFault> {
        let mut named = Vec::new();
        for slot in Slot::ALL {
            if let Ok(Some(record)) = self.read::<LkgRecord>(File::Lkg(slot)) {
                named.push(record.generation);
            }
        }
        let mut old: Vec<File> = self
            .host
            .list()?
            .into_iter()
            .filter(|file| match file {
                File::Document(n) | File::Artifact(n) | File::Manifest(n) | File::Provenance(n) => {
                    !keep(*n) && !named.contains(n)
                }
                _ => false,
            })
            .collect();
        // Manifests first, so that no complete-looking generation lacks a file.
        old.sort_by_key(|file| !matches!(file, File::Manifest(_)));
        old.into_iter().try_for_each(|file| self.host.remove(file))
    }

    /// The valid slot of this epoch with the highest `seq`.
    pub fn lkg(&self) -> Result<Option<Lkg>, StoreFault> {
        self.lkg_until(None)
    }

    /// The same. After a read that failed, no other one starts at `limit` or later.
    pub(crate) fn lkg_until(&self, limit: Option<Duration>) -> Result<Option<Lkg>, StoreFault> {
        let is_over =
            || limit.is_some_and(|end| self.host.boottime().is_some_and(|now| now >= end));
        // Without a readable epoch the checksums still decide. The device has to boot.
        let epoch = match self.epoch() {
            Err(fault) if fault.is_fatal() => return Err(fault),
            Err(fault) if fault != StoreFault::Corrupt && is_over() => return Err(fault),
            epoch => epoch.ok(),
        };
        let mut best: Option<(Slot, LkgRecord)> = None;
        let mut damaged = false;
        for slot in Slot::ALL {
            match self.read::<LkgRecord>(File::Lkg(slot)) {
                Ok(Some(record)) => {
                    let fits = epoch.as_ref().is_none_or(|e| *e == record.store_epoch);
                    let newer = best.as_ref().is_none_or(|(_, b)| record.seq > b.seq);
                    if fits && newer {
                        best = Some((slot, record));
                    }
                }
                Ok(None) => {}
                Err(StoreFault::Corrupt) => damaged = true,
                Err(fault) => return Err(fault),
            }
        }
        Ok(best.map(|(slot, record)| Lkg {
            slot,
            record,
            other_damaged: damaged,
        }))
    }

    /// Artifact of any stored generation and its digest, checked with the manifest.
    fn stored_artifact(&self, generation: Generation) -> Result<(Image, Sha256), StoreFault> {
        let manifest: Manifest = self
            .read(File::Manifest(generation))?
            .ok_or(StoreFault::Corrupt)?;
        let artifact: Image = self
            .read(File::Artifact(generation))?
            .ok_or(StoreFault::Corrupt)?;
        if digest(&artifact).map_err(corrupt)? != manifest.artifact_digest {
            return Err(StoreFault::Corrupt);
        }
        Ok((artifact, manifest.artifact_digest))
    }

    /// Whether a transaction can still be confirmed: the same boot, a readable clock and
    /// time left.
    pub(crate) fn in_window(&self, tx: &TxRecord) -> bool {
        self.host.boot_id() == tx.boot_id
            && self
                .host
                .boottime()
                .is_some_and(|now| millis(now) < tx.deadline_ms)
    }

    /// **The commit point.** Make the candidate the LKG with one durable write.
    ///
    /// It goes to the slot that does not count, so the current record is never at risk.
    ///
    /// Everything before the write can take long, so the window is checked right before
    /// it. `false` means that the window is over and nothing was written. Once the write
    /// has started, only the slot decides.
    ///
    /// The signed record of the confirm is in the same write, so neither exists without the
    /// other.
    pub(crate) fn commit(
        &mut self,
        tx: &TxRecord,
        evidence: EvidenceType,
        provenance: SignedProvenance,
    ) -> Result<bool, StoreFault> {
        let (slot, record) = self.next_lkg(tx.generation, evidence)?;
        let record = LkgRecord {
            provenance: Some(Box::new(provenance)),
            ..record
        };
        if !self.in_window(tx) {
            return Ok(false);
        }
        self.replace(File::Lkg(slot), &record)?;
        Ok(true)
    }

    /// The commit point of a decision that what the device runs is right. The generation
    /// describes the live state, so there is nothing to apply and no window.
    pub(crate) fn adopt(&mut self, generation: Generation) -> Result<(), StoreFault> {
        let (slot, record) = self.next_lkg(generation, EvidenceType::Local)?;
        self.replace(File::Lkg(slot), &record)
    }

    /// The record that makes a generation the LKG, and the slot that does not count now.
    fn next_lkg(
        &self,
        generation: Generation,
        evidence: EvidenceType,
    ) -> Result<(Slot, LkgRecord), StoreFault> {
        let current = self.lkg()?.ok_or(StoreFault::Corrupt)?;
        // What is damaged now could not be restored later.
        let (_, artifact_digest) = self.stored_artifact(generation)?;
        let slot = match current.slot {
            Slot::A => Slot::B,
            Slot::B => Slot::A,
        };
        let record = LkgRecord {
            seq: current.record.seq + 1,
            store_epoch: current.record.store_epoch,
            generation,
            artifact_digest,
            evidence: Some(evidence),
            provenance: None,
        };
        Ok((slot, record))
    }

    fn copy(&self, lkg: &Lkg) -> Result<Option<LkgCopy>, StoreFault> {
        match self.read::<LkgCopy>(File::LkgCopy) {
            Ok(copy) => Ok(copy.filter(|c| c.generation == lkg.record.generation)),
            Err(StoreFault::Corrupt) => Ok(None),
            Err(fault) => Err(fault),
        }
    }

    /// Artifact of the LKG, from its generation or from the copy. `Corrupt` if both are
    /// damaged. An older generation is never taken instead.
    pub fn artifact(&self, lkg: &Lkg) -> Result<Image, StoreFault> {
        let fits =
            |image: &Image| digest(image).is_ok_and(|actual| actual == lkg.record.artifact_digest);
        match self.read::<Image>(File::Artifact(lkg.record.generation)) {
            Ok(Some(image)) if fits(&image) => return Ok(image),
            Err(fault) if fault.is_fatal() => return Err(fault),
            _ => {}
        }
        self.copy(lkg)?
            .map(|copy| copy.artifact)
            .filter(fits)
            .ok_or(StoreFault::Corrupt)
    }

    /// Sections that the open candidate took over from the platform: it writes them and
    /// the LKG does not manage them. None if the candidate is the LKG by now.
    ///
    /// `tx` is `None` if `tx.json` cannot be read. No number is allocated while it
    /// exists, so the highest one is its candidate. `Corrupt` if nothing is left that
    /// tells the sections.
    pub(crate) fn taken(
        &self,
        tx: Option<&TxRecord>,
        lkg: &Lkg,
    ) -> Result<Vec<ResourceKind>, StoreFault> {
        let candidate = match tx {
            Some(tx) => Some(tx.generation),
            None => match self.read::<Head>(File::Head) {
                Err(fault) if fault.is_fatal() => return Err(fault),
                head => head.ok().flatten().map(|head| head.generation),
            },
        };
        if candidate == Some(lkg.record.generation) {
            return Ok(Vec::new());
        }
        let touched = match (tx, candidate) {
            (Some(tx), _) => Some(tx.touched.clone()),
            (None, Some(candidate)) => match self.stored_artifact(candidate) {
                Err(fault) if fault.is_fatal() => return Err(fault),
                stored => stored.ok().map(|(artifact, _)| artifact.kinds),
            },
            (None, None) => None,
        };
        let Some(mut taken) = touched else {
            let copy = self.copy(lkg)?.ok_or(StoreFault::Corrupt)?;
            return Ok(copy.prior.kinds);
        };
        let own = self.artifact(lkg)?.kinds;
        taken.retain(|kind| !own.contains(kind));
        Ok(taken)
    }

    /// The LKG and the platform's own configuration of the sections in `taken`.
    ///
    /// Only `lkg-copy/` has the latter. If one is missing there, this is `Corrupt`: the
    /// LKG alone would leave the section of the candidate in place.
    pub fn restore_image(&self, lkg: &Lkg, taken: &[ResourceKind]) -> Result<Image, StoreFault> {
        let artifact = self.artifact(lkg)?;
        if taken.is_empty() {
            return Ok(artifact);
        }
        let prior = self.copy(lkg)?.ok_or(StoreFault::Corrupt)?.prior;
        if taken.iter().any(|kind| !prior.kinds.contains(kind)) {
            return Err(StoreFault::Corrupt);
        }
        Ok(artifact.or(&Image::of(&prior.resources, |kind| taken.contains(&kind))))
    }

    /// What a revert of the open transaction puts back. `tx` as for [`taken`](Self::taken).
    pub(crate) fn revert_image(
        &self,
        tx: Option<&TxRecord>,
        lkg: &Lkg,
    ) -> Result<Image, StoreFault> {
        let taken = self.taken(tx, lkg)?;
        self.restore_image(lkg, &taken)
    }

    /// Bring the second copy up to date. Writes nothing if it is.
    pub(crate) fn write_copy(&mut self, lkg: &Lkg, prior: Image) -> Result<(), StoreFault> {
        let wanted = LkgCopy {
            generation: lkg.record.generation,
            artifact: self.artifact(lkg)?,
            prior,
        };
        if self.copy(lkg)?.as_ref() == Some(&wanted) {
            return Ok(());
        }
        self.replace(File::LkgCopy, &wanted)
    }

    /// The open transaction. `Corrupt` means that there is one and nobody knows which.
    pub fn tx(&self) -> Result<Option<TxRecord>, StoreFault> {
        self.read(File::Tx)
    }

    pub(crate) fn write_tx(&mut self, tx: &TxRecord) -> Result<(), StoreFault> {
        self.replace(File::Tx, tx)
    }

    pub fn journal(&self) -> Result<Journal, StoreFault> {
        let text = self.host.read(File::Journal)?;
        let mut journal = Journal {
            entries: Vec::new(),
            intact: text.is_some(),
            end_damaged: false,
            last: None,
            ends_in_newline: text.as_ref().is_none_or(|t| t.ends_with('\n')),
        };
        for line in text.iter().flat_map(|t| t.split_inclusive('\n')) {
            // An append that was cut short has no end of the line, until the next one adds
            // it. If more than that is missing, the next entry does not fit.
            let Ok((entry, sha256)) = unseal::<JournalEntry>(line) else {
                journal.end_damaged |= line.ends_with('\n');
                continue;
            };
            journal.end_damaged = false;
            journal.intact &= entry.previous == journal.last;
            journal.last = Some(sha256);
            journal.entries.push(entry);
        }
        journal.intact &= !journal.entries.is_empty();
        Ok(journal)
    }

    pub(crate) fn append(&mut self, event: Event) -> Result<(), StoreFault> {
        let journal = self.journal()?;
        let entry = JournalEntry {
            seq: journal.entries.last().map_or(1, |entry| entry.seq + 1),
            previous: journal.last,
            boot_id: self.host.boot_id(),
            boot_ms: self.host.boottime().map(millis),
            wall_unix_ms: self.host.wall_clock(),
            event,
        };
        let (line, _) = seal(&entry)?;
        let start = if journal.ends_in_newline { "" } else { "\n" };
        let text = format!("{start}{line}\n");
        self.with_reserve(|host| host.append(File::Journal, &text))
    }

    /// Record an outcome once. If there is one, it stays and is returned.
    pub(crate) fn decide(&mut self, decision: Decision) -> Result<Decision, StoreFault> {
        if let Some(earlier) = self.journal()?.decision(&decision.transaction_id) {
            return Ok(earlier.clone());
        }
        self.append(Event::Decided(decision.clone()))?;
        Ok(decision)
    }

    /// Write an image to `/etc/config` on a target that boots from there. Files that are
    /// right already are not written again.
    pub(crate) fn write_boot_config(&mut self, image: &Image) -> Result<(), StoreFault> {
        if self.host.target() != Target::OpenWrt {
            return Ok(());
        }
        let sections = to_map(&image.resources).map_err(corrupt)?;
        for kind in &image.kinds {
            let file = File::Uci(*kind);
            match sections.get(kind.as_str()) {
                Some(section) => {
                    let text = to_canonical(section).map_err(corrupt)?;
                    if self.host.read(file)?.as_ref() != Some(&text) {
                        self.with_reserve(|host| host.replace(file, &text))?;
                    }
                }
                None => self.host.remove(file)?,
            }
        }
        Ok(())
    }

    /// What `/etc/config` says, for every resource.
    pub fn boot_config(&self) -> Result<Image, StoreFault> {
        let mut sections = Map::new();
        for kind in ResourceKind::ALL {
            if let Some(text) = self.host.read(File::Uci(kind))? {
                let section = serde_json::from_str(&text).map_err(corrupt)?;
                sections.insert(kind.as_str().to_owned(), section);
            }
        }
        let resources = serde_json::from_value(Value::Object(sections)).map_err(corrupt)?;
        Ok(Image::of(&resources, |_| true))
    }

    /// Finish the open transaction: `confirmed` if the LKG slot names its candidate,
    /// otherwise `reverted`. Every process that finds an undecided `tx.json` uses this,
    /// so all of them come to the same outcome. It can be repeated after a crash at any
    /// point, because `tx.json` goes last.
    ///
    /// On OpenWrt `/etc/config` gets the matching configuration first.
    ///
    /// `tx` is `None` if `tx.json` cannot be read. The journal then knows the
    /// transaction, because it was validated before.
    pub(crate) fn close(
        &mut self,
        tx: Option<&TxRecord>,
        lkg: &Lkg,
        reason: EndReason,
    ) -> Result<Option<Decision>, StoreFault> {
        let open = match tx {
            Some(tx) => Some((tx.transaction_id.clone(), tx.generation)),
            None => self
                .journal()?
                .undecided()
                .map(|t| (t.transaction_id.clone(), t.generation)),
        };
        let confirmed = open
            .as_ref()
            .is_some_and(|(_, generation)| *generation == lkg.record.generation);
        if self.host.target() == Target::OpenWrt {
            match self.revert_image(tx, lkg) {
                Ok(image) => self.write_boot_config(&image)?,
                // The candidate is there since the apply.
                Err(StoreFault::Corrupt) if confirmed => {}
                Err(fault) => return Err(fault),
            }
        }
        if confirmed {
            match self.write_copy(lkg, Image::default()) {
                // Nothing is left to copy from. The outcome does not depend on it.
                Ok(()) | Err(StoreFault::Corrupt) => {}
                Err(fault) => return Err(fault),
            }
        }
        let mut decision = None;
        if let Some((transaction_id, generation)) = open {
            let made = self.decide(Decision {
                transaction_id: transaction_id.clone(),
                generation,
                state: if confirmed {
                    TransactionState::Confirmed
                } else {
                    TransactionState::Reverted
                },
                reason: (!confirmed).then_some(reason),
                evidence: lkg.record.evidence.filter(|_| confirmed),
                exposure_ms: tx.map_or(Some(0), |tx| self.exposure_of(tx)),
            })?;
            if made.state == TransactionState::Failed {
                self.append(Event::Restored { transaction_id })?;
            }
            decision = Some(made);
        }
        if confirmed {
            // After the outcome, which needs the space more. Before `tx.json` goes, so that a
            // crash repeats it.
            self.archive_provenance(lkg)?;
        }
        self.host.remove(File::Tx)?;
        self.host.remove(File::RevertRequest)?;
        self.host.remove(File::GuardAck)?;
        Ok(decision)
    }

    /// Copy the signed records in the slots next to their generations, where they stay when the
    /// slot is used again.
    ///
    /// The slot has the record already, so a copy that the disk refuses is no reason to leave a
    /// confirmed change open or to boot without it. The cleanup of the next confirm tries it
    /// again, because this looks at both slots. The reserve is not for this. Only a fault that
    /// ends the process is an error.
    fn archive_provenance(&mut self, lkg: &Lkg) -> Result<(), StoreFault> {
        for slot in Slot::ALL {
            let record = match self.read::<LkgRecord>(File::Lkg(slot)) {
                Ok(Some(record)) if record.store_epoch == lkg.record.store_epoch => record,
                Err(fault) if fault.is_fatal() => return Err(fault),
                _ => continue,
            };
            let Some(provenance) = record.provenance else {
                continue;
            };
            let file = File::Provenance(record.generation);
            match self.read::<SignedProvenance>(file) {
                Ok(Some(copy)) if copy == *provenance => continue,
                Err(fault) if fault.is_fatal() => return Err(fault),
                _ => {}
            }
            let (text, _) = seal(&provenance)?;
            match self.host.replace(file, &text) {
                Err(fault) if fault.is_fatal() => return Err(fault),
                _ => {}
            }
        }
        Ok(())
    }

    /// Whether `lkg-copy/` names the LKG. It is written after `/etc/config`, by a confirm and
    /// by an operator's decision, so then that has the LKG too or a later edit.
    pub(crate) fn has_copy(&self, lkg: &Lkg) -> Result<bool, StoreFault> {
        Ok(self.copy(lkg)?.is_some())
    }

    /// Whether the slot was written for an operator's decision and nothing after it. This
    /// needs no journal: a confirm keeps `tx.json` until the copy names the new LKG. A copy
    /// that names a newer generation belongs to a slot that was damaged since.
    fn is_adoption_unfinished(&self, lkg: &Lkg) -> Result<bool, StoreFault> {
        let older = match self.read::<LkgCopy>(File::LkgCopy) {
            Ok(copy) => copy.is_some_and(|copy| copy.generation < lkg.record.generation),
            Err(StoreFault::Corrupt) => false,
            Err(fault) => return Err(fault),
        };
        Ok(older && self.tx()?.is_none())
    }

    /// Carry out what is left on the disk of a decision about the store and the live state.
    /// Like for a transaction, only the slot tells how it ended. It can be repeated after a
    /// crash at any point, because the journal goes last.
    ///
    /// An error means that something is left, or that nobody can tell.
    pub(crate) fn finish_decision(&mut self, lkg: &Lkg) -> Result<(), StoreFault> {
        let journal = self.journal();
        if let Err(fault) = &journal {
            if fault.is_fatal() {
                return Err(*fault);
            }
        }
        let recorded = journal.as_ref().ok().and_then(Journal::unfinished_decision);
        let generation = lkg.record.generation;
        let decision = match recorded.cloned() {
            Some(decision) if decision.generation == generation => decision,
            // The slot was never written, so the LKG of before has won.
            Some(decision) => TaintDecision {
                keep: Keep::Lkg,
                generation,
                ..decision
            },
            None if self.is_adoption_unfinished(lkg)? => TaintDecision {
                transaction_id: None,
                keep: Keep::Running,
                generation,
            },
            None => {
                let journal = journal?;
                // It can be the entry that is missing.
                return if journal.is_complete() || self.has_copy(lkg)? {
                    Ok(())
                } else {
                    Err(StoreFault::Corrupt)
                };
            }
        };
        if self.host.target() == Target::OpenWrt {
            let image = self.artifact(lkg)?;
            self.write_boot_config(&image)?;
        }
        match self.write_copy(lkg, Image::default()) {
            Ok(()) | Err(StoreFault::Corrupt) => {}
            Err(fault) => return Err(fault),
        }
        journal?;
        self.append(Event::TaintResolved(decision))
    }

    /// Record that a restore failed. The outcome stays `failed`, whatever happens later.
    pub(crate) fn fail(&mut self, tx: &TxRecord) -> Result<Decision, StoreFault> {
        self.decide(Decision {
            transaction_id: tx.transaction_id.clone(),
            generation: tx.generation,
            state: TransactionState::Failed,
            reason: Some(EndReason::RestoreFailed),
            evidence: None,
            exposure_ms: self.exposure_of(tx),
        })
    }

    /// Time a candidate was pending. The full window if that is not known.
    pub(crate) fn exposure_of(&self, tx: &TxRecord) -> Option<u64> {
        if tx.approved {
            return None;
        }
        let end = self
            .host
            .boottime()
            .filter(|_| self.host.boot_id() == tx.boot_id)
            .map_or(tx.deadline_ms, |now| millis(now).min(tx.deadline_ms));
        Some(end.saturating_sub(tx.armed_ms))
    }
}
