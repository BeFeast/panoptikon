//! The socket file, the listener of routerd and the connecting side of Core.

use std::fs::{self, DirBuilder, Metadata, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use routerd_protocol::common::{FrameLimit, Text};
use routerd_protocol::framing::encode_frame;
use routerd_protocol::handshake::{AuthContext, Close, CloseCode};
use routerd_protocol::{ProtocolError, RouterdFrame};
use tokio::net::{UnixListener, UnixSocket, UnixStream};

use crate::connection::Connection;
use crate::policy::{authorize_peer, LocalSocketPolicy, PeerAudit, PeerIdentity, UnixPeer};

/// Where the packaged service listens.
pub const DEFAULT_PATH: &str = "/run/panoptikon-routerd/routerd.sock";

/// The setgid bit gives a new socket the group of the directory.
const DIRECTORY_MODE: u32 = 0o2750;
const BACKLOG: u32 = 16;

/// Who can open the socket file. Others never can, and the peer check comes on top.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SocketMode {
    /// `0660`, for a Core that runs as another user.
    #[default]
    Group,
    /// `0600`
    Owner,
}

impl SocketMode {
    pub fn bits(self) -> u32 {
        match self {
            Self::Group => 0o660,
            Self::Owner => 0o600,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocketConfig {
    /// Absolute path. Its directory is created if it is missing, but not the ones above.
    /// For a Core that runs as another user the package has to create it with the group of
    /// Core.
    pub path: PathBuf,
    pub mode: SocketMode,
}

impl Default for SocketConfig {
    fn default() -> Self {
        Self {
            path: DEFAULT_PATH.into(),
            mode: SocketMode::default(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BindError {
    #[error("the socket path has to be absolute and name a file")]
    InvalidPath,
    #[error("{0} has to be a directory that only root and this user can write")]
    UnsafeDirectory(PathBuf),
    /// It is left alone.
    #[error("{0} exists and is not a socket")]
    NotASocket(PathBuf),
    #[error("another process listens on {0}")]
    InUse(PathBuf),
    #[error("cannot {action}: {source}")]
    Io {
        action: &'static str,
        source: io::Error,
    },
}

fn cannot(action: &'static str) -> impl FnOnce(io::Error) -> BindError {
    move |source| BindError::Io { action, source }
}

fn credentials(stream: &UnixStream) -> io::Result<UnixPeer> {
    let peer = stream.peer_cred()?;
    Ok(UnixPeer {
        uid: peer.uid(),
        gid: peer.gid(),
        pid: peer.pid(),
    })
}

/// Whoever can write the directory can replace the socket.
fn prepare_directory(directory: &Path) -> Result<(), BindError> {
    match DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => fs::set_permissions(directory, Permissions::from_mode(DIRECTORY_MODE))
            .map_err(cannot("set the mode of the socket directory"))?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(cannot("create the socket directory")(error)),
    }
    let found = fs::symlink_metadata(directory).map_err(cannot("read the socket directory"))?;
    // The kernel tells who this process is, without a dependency for `geteuid`.
    let own = UnixStream::pair()
        .and_then(|(stream, _peer)| credentials(&stream))
        .map_err(cannot("read the own credentials"))?;
    let trusted = found.uid() == 0 || found.uid() == own.uid;
    if !found.is_dir() || !trusted || found.mode() & 0o022 != 0 {
        return Err(BindError::UnsafeDirectory(directory.to_owned()));
    }
    Ok(())
}

/// Remove the socket of a process that has ended. Nothing else is ever removed.
async fn remove_stale(path: &Path) -> Result<(), BindError> {
    let found = match fs::symlink_metadata(path) {
        Ok(found) => found,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(cannot("read the old socket")(error)),
    };
    if !found.file_type().is_socket() {
        return Err(BindError::NotASocket(path.to_owned()));
    }
    match UnixStream::connect(path).await {
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
            fs::remove_file(path).map_err(cannot("remove the old socket"))
        }
        // Also when its backlog is full.
        Ok(_) => Err(BindError::InUse(path.to_owned())),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            Err(BindError::InUse(path.to_owned()))
        }
        Err(error) => Err(cannot("check the old socket")(error)),
    }
}

/// A peer that the policy lets in. Nothing was read from it yet.
#[derive(Debug)]
pub struct Accepted {
    pub connection: Connection,
    pub auth: AuthContext,
    pub audit: PeerAudit,
}

/// Decision about one connection. Write its audit record either way.
#[derive(Debug)]
#[must_use = "the decision belongs in the audit journal"]
pub enum Admission {
    Accepted(Accepted),
    /// The connection is closed already.
    Refused(PeerAudit),
}

impl Admission {
    pub fn audit(&self) -> &PeerAudit {
        match self {
            Self::Accepted(accepted) => &accepted.audit,
            Self::Refused(audit) => audit,
        }
    }
}

/// The control socket of routerd. The file goes away with it.
#[derive(Debug)]
pub struct RouterdListener {
    listener: UnixListener,
    path: PathBuf,
    /// Device and inode of the file.
    file: (u64, u64),
    policy: LocalSocketPolicy,
}

fn file_id(found: &Metadata) -> (u64, u64) {
    (found.dev(), found.ino())
}

impl RouterdListener {
    /// Create the socket. Nobody can connect before it has its final mode, whatever the
    /// umask is.
    ///
    /// Two processes must not call this for one path at the same time. The service manager
    /// takes care of that.
    pub async fn bind(config: &SocketConfig, policy: LocalSocketPolicy) -> Result<Self, BindError> {
        let path = &config.path;
        let directory = path
            .parent()
            .filter(|_| path.is_absolute() && path.file_name().is_some())
            .ok_or(BindError::InvalidPath)?;
        prepare_directory(directory)?;
        remove_stale(path).await?;
        let socket = UnixSocket::new_stream().map_err(cannot("create the socket"))?;
        socket.bind(path).map_err(cannot("bind the socket"))?;
        // Until `listen` every connection is refused.
        fs::set_permissions(path, Permissions::from_mode(config.mode.bits()))
            .map_err(cannot("set the mode of the socket"))?;
        let file = fs::symlink_metadata(path).map_err(cannot("read the socket"))?;
        let listener = socket
            .listen(BACKLOG)
            .map_err(cannot("listen on the socket"))?;
        Ok(Self {
            listener,
            path: path.clone(),
            file: file_id(&file),
            policy,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Wait for a connection and decide about it. A refused peer gets
    /// `close: peer_not_authorized`, and nothing it sent is read.
    ///
    /// An error is about one connection or about resources such as file descriptors. The
    /// listener stays usable. Wait a moment before the next call. Cancel safe.
    pub async fn accept(&self) -> io::Result<Admission> {
        let (stream, _) = self.listener.accept().await?;
        let unix = credentials(&stream)?;
        let peer = PeerIdentity::UnixSocket(unix);
        let result = authorize_peer(&peer, &self.policy);
        let audit = PeerAudit::new(peer, &result);
        match result {
            Ok(auth) => Ok(Admission::Accepted(Accepted {
                connection: Connection::new(stream, unix),
                auth,
                audit,
            })),
            Err(reason) => {
                // The peer may be gone. It is refused in any case.
                let _ = send_refusal(stream, reason.into());
                Ok(Admission::Refused(audit))
            }
        }
    }
}

/// The buffer of a new connection has room for this, so it never waits.
fn send_refusal(stream: UnixStream, error: ProtocolError) -> io::Result<()> {
    let close = RouterdFrame::Close(Close {
        code: CloseCode::PeerNotAuthorized,
        message: Text::new(error.message).ok(),
        protocols: Vec::new(),
    });
    let frame = close
        .encode(FrameLimit::MIN)
        .and_then(|payload| encode_frame(&payload, FrameLimit::MIN))
        .map_err(io::Error::other)?;
    stream.into_std()?.write_all(&frame)
}

impl Drop for RouterdListener {
    fn drop(&mut self) {
        // Another process may have put its own socket there.
        let own = fs::symlink_metadata(&self.path).is_ok_and(|found| file_id(&found) == self.file);
        if own {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("cannot connect to routerd: {0}")]
    Io(#[from] io::Error),
    /// Someone else listens there. Nothing was sent or read.
    #[error("UID {found} listens on the socket of routerd")]
    WrongUid { found: u32 },
}

/// Connect as Core. `routerd_uid` is the user that has to be listening.
pub async fn connect(path: &Path, routerd_uid: u32) -> Result<Connection, ConnectError> {
    let stream = UnixStream::connect(path).await?;
    let peer = credentials(&stream)?;
    if peer.uid != routerd_uid {
        return Err(ConnectError::WrongUid { found: peer.uid });
    }
    Ok(Connection::new(stream, peer))
}
