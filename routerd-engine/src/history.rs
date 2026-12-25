//! The generations of one device.

use std::collections::BTreeMap;

use routerd_protocol::common::{Generation, Sha256};
use routerd_protocol::desired_state::DesiredState;
use routerd_protocol::transaction::TransactionState;
use routerd_protocol::{ErrorCode, ProtocolError, Wire};

use crate::canonical::digest;

/// A generation and what became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredGeneration {
    pub generation: Generation,
    pub base_generation: Generation,
    pub state: TransactionState,
    pub document: DesiredState,
}

/// What survives a restart of routerd. [`Store::history`](crate::store::Store::history)
/// reads it from the commit-confirm store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct History {
    /// Whether generation 0, the configuration before routerd, was captured. Without
    /// it a first change would have nothing to go back to.
    pub adopted: bool,
    /// The highest number ever allocated.
    pub head: Generation,
    /// The last-known-good generation, 0 until the first confirm.
    pub confirmed: Generation,
    pub generations: Vec<StoredGeneration>,
}

impl History {
    /// A device whose platform configuration was captured, before any transaction.
    pub fn adopted() -> Self {
        Self {
            adopted: true,
            head: Generation::MIN,
            confirmed: Generation::MIN,
            generations: Vec::new(),
        }
    }
}

pub(crate) struct Entry {
    pub stored: StoredGeneration,
    pub digest: Sha256,
}

/// Generations in memory, with the rules that keep the numbers unique.
///
/// Only [`confirm`](Self::confirm) moves `confirmed`, after the commit point of the store.
pub(crate) struct Ledger {
    adopted: bool,
    head: Generation,
    confirmed: Generation,
    entries: BTreeMap<Generation, Entry>,
}

impl Ledger {
    pub fn load(history: History) -> Result<Self, ProtocolError> {
        let corrupt = |message: &str| Err(ProtocolError::new(ErrorCode::StoreUnavailable, message));
        let mut entries = BTreeMap::new();
        for stored in history.generations {
            let number = stored.generation;
            if number == Generation::MIN
                || number > history.head
                || stored.base_generation >= number
            {
                return corrupt("a stored generation has an impossible number");
            }
            if !stored.state.is_decided() {
                return corrupt("a stored generation is still open");
            }
            stored.document.validate()?;
            let digest = digest(&stored.document)?;
            if entries.insert(number, Entry { stored, digest }).is_some() {
                return corrupt("a generation is stored twice");
            }
        }
        let confirmed = history.confirmed;
        if confirmed > history.head {
            return corrupt("the last-known-good generation was never allocated");
        }
        if confirmed > Generation::MIN {
            let usable = entries
                .get(&confirmed)
                .is_some_and(|e| e.stored.state == TransactionState::Confirmed);
            if !usable {
                return corrupt("the last-known-good generation is not stored");
            }
            if !history.adopted {
                return corrupt("a device that was not adopted has a confirmed generation");
            }
        }
        Ok(Self {
            adopted: history.adopted,
            head: history.head,
            confirmed,
            entries,
        })
    }

    /// An open candidate is stored as reverted: a restart loses its transaction, and
    /// nothing uncertain may read as confirmed.
    pub fn export(&self) -> History {
        let generations = self.entries.values().map(|entry| {
            let mut stored = entry.stored.clone();
            if !stored.state.is_decided() {
                stored.state = TransactionState::Reverted;
            }
            stored
        });
        History {
            adopted: self.adopted,
            head: self.head,
            confirmed: self.confirmed,
            generations: generations.collect(),
        }
    }

    pub fn is_adopted(&self) -> bool {
        self.adopted
    }

    pub fn head(&self) -> Generation {
        self.head
    }

    pub fn confirmed(&self) -> Generation {
        self.confirmed
    }

    pub fn lkg(&self) -> Option<&Entry> {
        self.entries.get(&self.confirmed)
    }

    pub fn get(&self, generation: Generation) -> Option<&Entry> {
        self.entries.get(&generation)
    }

    /// Newest first.
    pub fn newest(&self) -> impl Iterator<Item = &Entry> {
        self.entries.values().rev()
    }

    /// Take the next number and store the candidate under it. Keeps the
    /// last-known-good generation, the candidate and `kept` more.
    pub fn allocate(
        &mut self,
        document: DesiredState,
        digest: Sha256,
        kept: usize,
    ) -> Result<Generation, ProtocolError> {
        let generation = self.head.successor().ok_or_else(|| {
            ProtocolError::new(ErrorCode::Internal, "the generation numbers are used up")
        })?;
        self.head = generation;
        self.entries.insert(
            generation,
            Entry {
                stored: StoredGeneration {
                    generation,
                    base_generation: self.confirmed,
                    state: TransactionState::Staged,
                    document,
                },
                digest,
            },
        );
        let others: Vec<Generation> = self
            .entries
            .keys()
            .rev()
            .copied()
            .filter(|g| *g != generation && *g != self.confirmed)
            .skip(kept)
            .collect();
        for old in others {
            self.entries.remove(&old);
        }
        Ok(generation)
    }

    /// Forget a candidate that could not be stored. Its number stays used.
    pub fn forget(&mut self, generation: Generation) {
        if generation != self.confirmed {
            self.entries.remove(&generation);
        }
    }

    /// Continue with a candidate that was applied before routerd restarted.
    pub fn resume(&mut self, generation: Generation) -> Result<(), ProtocolError> {
        let confirmed = self.confirmed;
        let entry = self
            .entries
            .get_mut(&generation)
            .filter(|_| generation > confirmed)
            .ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::StoreUnavailable,
                    "the open candidate is not stored",
                )
            })?;
        entry.stored.state = TransactionState::AppliedPending;
        Ok(())
    }

    /// Take over the commit point. The store has made the candidate the LKG already.
    pub fn confirm(&mut self, generation: Generation) -> Result<(), ProtocolError> {
        let entry = self.entries.get_mut(&generation).ok_or_else(|| {
            ProtocolError::new(ErrorCode::Internal, "the confirmed candidate is unknown")
        })?;
        entry.stored.state = entry
            .stored
            .state
            .transition_to(TransactionState::Confirmed)?;
        self.confirmed = generation;
        Ok(())
    }

    /// Record how far a candidate got. It can never become the last-known-good one
    /// here, so `Confirmed` is refused.
    pub fn advance(
        &mut self,
        generation: Generation,
        to: TransactionState,
    ) -> Result<(), ProtocolError> {
        let entry = self
            .entries
            .get_mut(&generation)
            .filter(|_| to != TransactionState::Confirmed)
            .ok_or_else(|| {
                ProtocolError::new(ErrorCode::Internal, "the candidate cannot take this step")
            })?;
        entry.stored.state = entry.stored.state.transition_to(to)?;
        Ok(())
    }
}
