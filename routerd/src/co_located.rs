//! What a device needs when Core runs on it: the management paths of local policy, and a
//! look at its TCP connections.
//!
//! The socket between the two works whatever the firewall does, so a confirm needs the
//! connection of the operator too. The engine decides about it, see
//! [`check_path`](routerd_engine::confirm). Here is only where its two inputs come from.
//!
//! The policy is a JSON object:
//!
//! ```json
//! {"management": [{"interface": "eth1", "hardware": "02:00:00:00:00:02",
//!   "address": "192.0.2.1/24", "ports": [443], "peers": ["192.0.2.0/24"]}]}
//! ```
//!
//! **Planned:** a policy that `ctl` keeps on the device. A file on the command line is enough
//! for the simulator, the only device that can be co-located so far.

use std::fs;
use std::path::PathBuf;

use anyhow::{ensure, Context, Result};
use routerd_engine::confirm::SocketTable;
use routerd_engine::object::Object;
use routerd_engine::{LocalPolicy, ManagementPath};
use routerd_linux::HostSockets;
use routerd_protocol::common::{IfName, MacAddr, NonEmpty, Port, Prefix};
use routerd_protocol::transaction::PathEvidence;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyFile {
    management: NonEmpty<Object<PathEntry>>,
}

/// In contrast to a [`ManagementPath`] it has to have an address and ports. Without them no
/// connection can show that it used the path.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PathEntry {
    interface: IfName,
    hardware: MacAddr,
    address: Prefix,
    ports: NonEmpty<Port>,
    peers: NonEmpty<Prefix>,
}

fn parse(text: &[u8]) -> Result<LocalPolicy> {
    let Object(file) = serde_json::from_slice::<Object<PolicyFile>>(text)
        .ok()
        // The reason could quote the file.
        .context("the management policy is not a JSON object with `management` paths")?;
    let management = file.management.iter().map(|Object(path)| ManagementPath {
        interface: path.interface.clone(),
        hardware: path.hardware.clone(),
        address: Some(path.address.clone()),
        ports: path.ports.to_vec(),
        peers: path.peers.clone(),
    });
    Ok(LocalPolicy {
        management: management.collect(),
    })
}

/// Connections that a test has written down: a JSON list of [`PathEvidence`], which is read
/// again at every question. Nobody can connect to the addresses of a simulated device.
struct ListedSockets(PathBuf);

impl SocketTable for ListedSockets {
    fn is_established(&self, path: &PathEvidence) -> bool {
        let listed = fs::read(&self.0).ok();
        listed
            .and_then(|text| serde_json::from_slice::<Vec<PathEvidence>>(&text).ok())
            .is_some_and(|listed| listed.contains(path))
    }
}

/// Core runs on this device.
pub struct CoLocated {
    pub policy: LocalPolicy,
    pub sockets: Box<dyn SocketTable + Send + Sync>,
}

impl CoLocated {
    /// `policy` is the content of the file. The connections are those of this host, unless
    /// there is a list of simulated ones.
    pub fn new(policy: &[u8], simulated: Option<PathBuf>) -> Result<Self> {
        if let Some(path) = &simulated {
            ensure!(
                path.is_file(),
                "the list of simulated connections is not a file"
            );
        }
        Ok(Self {
            policy: parse(policy)?,
            sockets: match simulated {
                Some(path) => Box::new(ListedSockets(path)),
                None => Box::new(HostSockets),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::base::lan_policy;

    #[test]
    fn a_policy_is_an_object_with_complete_paths() {
        let path = json!({"interface": "eth1", "hardware": "02:00:00:00:00:02",
            "address": "192.0.2.1/24", "ports": [22, 443], "peers": ["192.0.2.0/24"]});
        let read = |value: serde_json::Value| parse(value.to_string().as_bytes());
        let good = read(json!({"management": [path]})).unwrap();
        assert_eq!(good, lan_policy());

        for missing in ["interface", "hardware", "address", "ports", "peers"] {
            let mut path = path.clone();
            path.as_object_mut().unwrap().remove(missing);
            assert!(read(json!({"management": [path]})).is_err(), "{missing}");
        }
        for empty in ["ports", "peers"] {
            let mut path = path.clone();
            path[empty] = json!([]);
            assert!(read(json!({"management": [path]})).is_err(), "{empty}");
        }
        for bad in [
            json!({}),
            json!({"management": []}),
            json!([[path]]),
            // The fields in their order, which is a struct for serde.
            json!({"management": [["eth1", "02:00:00:00:00:02", "192.0.2.1/24", [22, 443],
                ["192.0.2.0/24"]]]}),
            json!({"management": [path], "co_located": false}),
        ] {
            assert!(read(bad.clone()).is_err(), "{bad}");
        }
    }
}
