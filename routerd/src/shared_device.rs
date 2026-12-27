//! The simulated device for several processes.
//!
//! Its live state is one file in the runtime directory, as the state of a real device is in
//! the kernel: routerd changes it, the guard restores it, and a reboot forgets it. It has
//! nothing to do with the network of this host.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use routerd_engine::adapter::{Adapter, Context, Link, Probe, WriteAdapter};
use routerd_engine::diff::ResourcePlan;
use routerd_engine::store::Image;
use routerd_engine::SimulatorAdapter;
use routerd_protocol::common::ResourceKind;
use routerd_protocol::desired_state::{DesiredState, Resources};
use routerd_protocol::{ErrorCode, ProtocolError};
use serde_json::{json, Value};

use crate::files::Directory;
use crate::process_host::open_runtime;

/// Name of the file.
pub const LIVE: &str = "simulated-device";

pub struct SharedDevice {
    /// Everything but the live state.
    device: SimulatorAdapter,
    runtime: Directory,
}

fn unreadable<E>(_: E) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::AdapterCheckFailed,
        "the state of the simulated device cannot be read",
    )
}

impl SharedDevice {
    pub fn open(device: SimulatorAdapter, runtime: &Path) -> Result<Self> {
        Ok(Self {
            device,
            runtime: open_runtime(runtime)?,
        })
    }

    /// The device as it is now.
    fn load(&self) -> Result<SimulatorAdapter, ProtocolError> {
        let mut device = self.device.clone();
        // Nothing is configured after a reboot.
        if let Some(text) = self.runtime.read(LIVE).map_err(unreadable)? {
            let live: Value = serde_json::from_str(&text).map_err(unreadable)?;
            if live["recovery"] == true {
                device.enter_recovery()?;
            }
            *device.running_mut() =
                serde_json::from_value(live["running"].clone()).map_err(unreadable)?;
        }
        Ok(device)
    }

    fn save(&self, device: &SimulatorAdapter) -> Result<(), ProtocolError> {
        let live = json!({"running": device.running(), "recovery": device.in_recovery()});
        self.runtime
            .replace(LIVE, live.to_string().as_bytes())
            .map_err(|_| {
                ProtocolError::new(
                    ErrorCode::ApplyFailed,
                    "the state of the simulated device cannot be written",
                )
            })
    }
}

impl Adapter for SharedDevice {
    fn probe(&self) -> Probe {
        self.device.probe()
    }

    fn observe(&self) -> Result<Resources, ProtocolError> {
        self.load()?.observe()
    }

    fn links(&self) -> Result<Vec<Link>, ProtocolError> {
        self.load()?.links()
    }

    fn checkers(&self) -> BTreeSet<ResourceKind> {
        self.device.checkers()
    }

    fn validate(&self, context: Context<'_>, desired: &DesiredState) -> Vec<ProtocolError> {
        match self.load() {
            Ok(device) => device.validate(context, desired),
            Err(error) => vec![error],
        }
    }

    fn plan(
        &self,
        context: Context<'_>,
        current: &Resources,
        desired: &Resources,
    ) -> Result<ResourcePlan, ProtocolError> {
        self.device.plan(context, current, desired)
    }
}

impl WriteAdapter for SharedDevice {
    fn apply_step(
        &mut self,
        image: &Image,
        kind: ResourceKind,
        limit: Duration,
    ) -> Result<(), ProtocolError> {
        let mut device = self.load()?;
        device.apply_step(image, kind, limit)?;
        self.save(&device)
    }

    fn enter_recovery(&mut self) -> Result<(), ProtocolError> {
        let mut device = self.device.clone();
        let entered = device.enter_recovery().and_then(|()| self.save(&device));
        if let Err(error) = &entered {
            // The guard and the boot have nobody to return it to.
            tracing::error!("cannot start the recovery profile: {}", error.message);
        }
        entered
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::{device, document, linux_json};
    use routerd_engine::Profile;

    #[test]
    fn two_handles_see_one_device() {
        let place = tempfile::tempdir().unwrap();
        let open = || SharedDevice::open(device(Profile::Linux), place.path()).unwrap();
        let (mut routerd, mut guard) = (open(), open());
        assert_eq!(guard.observe().unwrap(), Resources::default());
        let resources = document(&linux_json()).resources;
        let image = Image::managed(&resources);
        assert!(routerd.restore(&image));
        assert!(guard.verify(&image));
        assert_eq!(guard.observe().unwrap(), resources);
        guard.enter_recovery().unwrap();
        assert!(!routerd.verify(&image));
        assert!(routerd.load().unwrap().in_recovery());

        std::fs::write(place.path().join(LIVE), "damaged").unwrap();
        assert!(routerd.observe().is_err());
        assert!(!routerd.verify(&image));

        // The file cannot be replaced, so the device is not in the recovery profile.
        std::fs::remove_file(place.path().join(LIVE)).unwrap();
        std::fs::create_dir(place.path().join(LIVE)).unwrap();
        assert!(guard.enter_recovery().is_err());
    }
}
