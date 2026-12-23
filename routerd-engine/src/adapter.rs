//! The interface between the engine and a platform.

use routerd_protocol::capabilities::{
    Backend, CapabilityReport, Limits, Recovery, ResourceCapability,
};
use routerd_protocol::desired_state::{DesiredState, Resources};
use routerd_protocol::ProtocolError;

use crate::diff::ResourcePlan;
use crate::policy::LocalPolicy;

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

/// Facts an adapter needs next to a document.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    pub capabilities: &'a CapabilityReport,
    pub policy: &'a LocalPolicy,
}

/// A platform, as far as reading and planning go.
///
/// There is deliberately no function that changes the device. Those come with the
/// commit-confirm engine, which arms a revert before it calls one.
pub trait Adapter {
    /// Capabilities of the device right now. They may differ between two calls.
    fn probe(&self) -> Probe;

    /// Configuration the device is running, managed or not. A section is `Managed` if
    /// the platform has a configuration for it and `None` if it has none.
    fn observe(&self) -> Result<Resources, ProtocolError>;

    /// Platform checks of a document that fits the capabilities. Every finding makes
    /// the document invalid. A checker that could not run is a finding too.
    ///
    /// The engine has checked the management policy and the cross-resource rules.
    /// An adapter repeats the policy check on whatever it compiles.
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
