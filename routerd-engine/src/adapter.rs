//! The interface between the engine and a platform.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use routerd_protocol::capabilities::{
    Backend, CapabilityReport, Limits, Recovery, ResourceCapability,
};
use routerd_protocol::common::{IfName, MacAddr, ResourceKind, Uuid};
use routerd_protocol::desired_state::{DesiredState, Resources};
use routerd_protocol::ProtocolError;

use crate::diff::ResourcePlan;
use crate::policy::LocalPolicy;
use crate::store::Image;

/// What an adapter found out about its device.
///
/// It has no list of operations: the engine adds the ones it serves, so an adapter
/// cannot register any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub backend: Backend,
    pub desired_state_schemas: Vec<String>,
    pub resources: Vec<ResourceCapability>,
    pub recovery: Recovery,
    pub limits: Limits,
}

/// A network interface of the device, as far as it tells which port is which.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub name: IfName,
    /// Permanent address of a physical port. `None` for a VLAN, a bridge and everything
    /// else that is made by software, also if it has an address.
    pub hardware: Option<MacAddr>,
    /// The interface below, for a VLAN.
    pub parent: Option<IfName>,
    /// The bridge or bond it belongs to.
    pub master: Option<IfName>,
}

/// Facts an adapter needs next to a document.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    pub capabilities: &'a CapabilityReport,
    pub policy: &'a LocalPolicy,
}

/// A platform, as far as reading and planning go.
///
/// There is deliberately no function that changes the device. Those are in
/// [`WriteAdapter`], which only the commit-confirm code uses.
pub trait Adapter {
    /// Capabilities of the device right now. They may differ between two calls.
    fn probe(&self) -> Probe;

    /// Configuration the device is running, managed or not. A section is `Managed` if
    /// the platform has a configuration for it and `None` if it has none.
    fn observe(&self) -> Result<Resources, ProtocolError>;

    /// Every interface of the device right now. The engine compares it with the hardware
    /// that local policy names, because a name alone can move to another port.
    fn links(&self) -> Result<Vec<Link>, ProtocolError>;

    /// Resources that [`validate`](Self::validate) can check completely right now. The
    /// engine refuses a change of any other one. Leave a resource out if its checker is
    /// not installed or lacks a privilege.
    fn checkers(&self) -> BTreeSet<ResourceKind>;

    /// Platform checks of a document that fits the capabilities. Every finding makes
    /// the document invalid. A checker that could not run is a finding too.
    ///
    /// The engine has checked the management policy and the cross-resource rules.
    /// An adapter repeats the policy check on whatever it compiles, for nftables with
    /// [`LocalPolicy::check_ruleset`].
    fn validate(&self, context: Context<'_>, desired: &DesiredState) -> Vec<ProtocolError>;

    /// Differences between two configurations. [`ResourcePlan::between`] is the
    /// platform-neutral answer. The engine never lets a result fall below it.
    fn plan(
        &self,
        context: Context<'_>,
        current: &Resources,
        desired: &Resources,
    ) -> Result<ResourcePlan, ProtocolError>;
}

/// A platform that can be changed.
///
/// The engine calls it only with a durable `tx.json`, a matching acknowledgement of the
/// guard and the engine lock. The guard and the boot use it to restore.
pub trait WriteAdapter: Adapter {
    /// Put one section of an image on the device. An image without a section for this
    /// kind removes the configuration. It can be repeated after an interruption.
    ///
    /// It gives up after `limit`.
    fn apply_step(
        &mut self,
        image: &Image,
        kind: ResourceKind,
        limit: Duration,
    ) -> Result<(), ProtocolError>;

    /// Apply a step that may compile several related sections atomically. The full candidate
    /// and transaction identity are available to adapters that need them.
    fn apply_transaction_step(
        &mut self,
        image: &Image,
        kind: ResourceKind,
        limit: Duration,
        _transaction: &Uuid,
    ) -> Result<(), ProtocolError> {
        let section = Image::of(&image.resources, |wanted| wanted == kind);
        self.apply_step(&section, kind, limit)
    }

    /// Forwarding and WAN off, only management access left.
    ///
    /// `Ok` only if the device is known to be in that state. After an error it may run any part
    /// of what it ran before, so nobody may delete the way back to that.
    fn enter_recovery(&mut self) -> Result<(), ProtocolError>;

    /// Whether the live state matches an image. A state that cannot be read does not.
    fn verify(&self, image: &Image) -> bool {
        self.observe()
            .and_then(|running| image.differences(&running))
            .is_ok_and(|different| different.is_empty())
    }

    /// Put a whole image on the device. A failed step does not stop the others, because
    /// one broken service is no reason to leave a wrong firewall in place.
    ///
    /// Returns whether the live state matches afterwards, whatever the steps reported.
    fn restore(&mut self, image: &Image) -> bool {
        for kind in &image.kinds {
            // The comparison below decides, so an error here needs no handling.
            let _ = self.apply_step(image, *kind, STEP_LIMIT);
        }
        self.verify(image)
    }

    /// Restore a pending change, with its identity if the store still has it. An adapter can
    /// use the identity to clean up effects specific to this apply.
    fn restore_transaction(&mut self, image: &Image, _transaction: Option<&Uuid>) -> bool {
        self.restore(image)
    }

    /// Discard live revert bookkeeping after the LKG slot has committed the transaction.
    fn transaction_committed(&mut self, _transaction: &Uuid) {}
}

/// Longest time for one step.
pub const STEP_LIMIT: Duration = Duration::from_secs(30);

/// One device used by several processes, as the kernel is by routerd and the guard.
#[derive(Debug, Default)]
pub struct Shared<A>(Arc<Mutex<A>>);

impl<A> Clone for Shared<A> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<A> Shared<A> {
    pub fn new(adapter: A) -> Self {
        Self(Arc::new(Mutex::new(adapter)))
    }

    /// Do not hold the result while the engine or the guard runs.
    pub fn lock(&self) -> MutexGuard<'_, A> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<A: Adapter> Adapter for Shared<A> {
    fn probe(&self) -> Probe {
        self.lock().probe()
    }

    fn observe(&self) -> Result<Resources, ProtocolError> {
        self.lock().observe()
    }

    fn links(&self) -> Result<Vec<Link>, ProtocolError> {
        self.lock().links()
    }

    fn checkers(&self) -> BTreeSet<ResourceKind> {
        self.lock().checkers()
    }

    fn validate(&self, context: Context<'_>, desired: &DesiredState) -> Vec<ProtocolError> {
        self.lock().validate(context, desired)
    }

    fn plan(
        &self,
        context: Context<'_>,
        current: &Resources,
        desired: &Resources,
    ) -> Result<ResourcePlan, ProtocolError> {
        self.lock().plan(context, current, desired)
    }
}

impl<A: WriteAdapter> WriteAdapter for Shared<A> {
    fn apply_step(
        &mut self,
        image: &Image,
        kind: ResourceKind,
        limit: Duration,
    ) -> Result<(), ProtocolError> {
        self.lock().apply_step(image, kind, limit)
    }

    fn enter_recovery(&mut self) -> Result<(), ProtocolError> {
        self.lock().enter_recovery()
    }

    fn apply_transaction_step(
        &mut self,
        image: &Image,
        kind: ResourceKind,
        limit: Duration,
        transaction: &Uuid,
    ) -> Result<(), ProtocolError> {
        self.lock()
            .apply_transaction_step(image, kind, limit, transaction)
    }

    // The two below have a default, and an adapter with its own must not lose it here.
    fn verify(&self, image: &Image) -> bool {
        self.lock().verify(image)
    }

    fn restore(&mut self, image: &Image) -> bool {
        self.lock().restore(image)
    }

    fn restore_transaction(&mut self, image: &Image, transaction: Option<&Uuid>) -> bool {
        self.lock().restore_transaction(image, transaction)
    }

    fn transaction_committed(&mut self, transaction: &Uuid) {
        self.lock().transaction_committed(transaction);
    }
}
