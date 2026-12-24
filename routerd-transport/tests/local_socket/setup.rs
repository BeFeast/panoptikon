//! Real sockets in a temporary directory.

use std::collections::BTreeSet;
use std::fs::{self, Permissions};
use std::os::unix::fs::{chown, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

use routerd_protocol::handshake::Grant;
use routerd_transport::policy::UnixPeer;
use routerd_transport::{
    Accepted, Admission, LocalSocketPolicy, RouterdListener, SocketConfig, SocketMode,
};
use tempfile::TempDir;
use tokio::net::UnixStream;

use crate::support::uuid;

pub const ALL_GRANTS: [Grant; 6] = [
    Grant::Observe,
    Grant::Plan,
    Grant::Change,
    Grant::Decide,
    Grant::Action,
    Grant::Identity,
];

/// This process as the kernel reports it.
pub fn own() -> UnixPeer {
    let (stream, _other) = UnixStream::pair().unwrap();
    let own = stream.peer_cred().unwrap();
    UnixPeer {
        uid: own.uid(),
        gid: own.gid(),
        pid: own.pid(),
    }
}

/// Whether the test can go on here. The socket never lets root in, and CI runs as root. In
/// that case the test runs again as an ordinary user, and the caller returns.
pub fn is_ordinary_user(test: &str) -> bool {
    const USER: u32 = 47_113;
    if own().uid != 0 {
        return true;
    }
    let home = tempfile::tempdir().unwrap();
    // The build directory may be closed for others.
    let program = home.path().join("tests");
    fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
    fs::set_permissions(&program, Permissions::from_mode(0o755)).unwrap();
    chown(home.path(), Some(USER), Some(USER)).unwrap();
    let output = Command::new(program)
        .args(["--exact", test])
        .env("TMPDIR", home.path())
        .current_dir(home.path())
        .uid(USER)
        .gid(USER)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("1 passed"), "no test has this name: {text}");
    false
}

/// A policy that lets this process in.
pub fn own_policy() -> LocalSocketPolicy {
    LocalSocketPolicy {
        core_id: uuid(1),
        allowed_uid: own().uid,
        allowed_gid: own().gid,
        grants: BTreeSet::from(ALL_GRANTS),
    }
}

pub struct Place {
    pub config: SocketConfig,
    pub directory: TempDir,
}

impl Place {
    pub fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        Self {
            config: SocketConfig {
                path: directory.path().join("run/routerd.sock"),
                mode: SocketMode::Group,
            },
            directory,
        }
    }

    pub fn path(&self) -> &PathBuf {
        &self.config.path
    }

    pub async fn listen(&self, policy: LocalSocketPolicy) -> RouterdListener {
        RouterdListener::bind(&self.config, policy).await.unwrap()
    }
}

pub fn accepted(admission: Admission) -> Accepted {
    match admission {
        Admission::Accepted(accepted) => accepted,
        Admission::Refused(audit) => panic!("{audit:?}"),
    }
}
