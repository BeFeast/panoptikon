//! The socket files, the listeners of routerd and the connecting sides of Core and `ctl`.

use std::fs::{self, DirBuilder, Metadata, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use routerd_protocol::handshake::AuthContext;
use tokio::net::{UnixListener, UnixSocket, UnixStream};

use crate::admission::{refusal_frame, Accepted, Admission};
use crate::connection::Connection;
use crate::policy::{
    authorize_peer, AdminSocketPolicy, AuthError, LocalSocketPolicy, PeerAudit, PeerIdentity,
    PeerPolicy, UnixPeer,
};

/// Where the packaged service listens.
pub const DEFAULT_PATH: &str = "/run/panoptikon-routerd/routerd.sock";

const BACKLOG: u32 = 16;

/// Who can open the socket file. Others never can, and the peer check comes on top.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SocketMode {
    /// `0660`, for a Core that runs as another user.
    #[default]
    Group,
    /// `0600`, for the break-glass socket. Root can open it whoever the owner is.
    Owner,
}

impl SocketMode {
    pub fn bits(self) -> u32 {
        match self {
            Self::Group => 0o660,
            Self::Owner => 0o600,
        }
    }

    /// Mode of a directory that is made for the socket.
    fn directory_bits(self) -> u32 {
        match self {
            // The setgid bit gives a new socket the group of the directory.
            Self::Group => 0o2750,
            Self::Owner => 0o700,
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

/// Whether it is a directory that only root and this user can write. Whoever else can do that
/// can replace the socket.
fn is_trusted(directory: &Metadata, user: u32) -> bool {
    let owner = directory.uid();
    directory.is_dir() && (owner == 0 || owner == user) && directory.mode() & 0o022 == 0
}

/// The user of this process. The kernel tells, without a dependency for `geteuid`.
fn own_uid() -> io::Result<u32> {
    let (stream, _peer) = UnixStream::pair()?;
    Ok(credentials(&stream)?.uid)
}

fn prepare_directory(directory: &Path, mode: u32) -> Result<(), BindError> {
    match DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => fs::set_permissions(directory, Permissions::from_mode(mode))
            .map_err(cannot("set the mode of the socket directory"))?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(cannot("create the socket directory")(error)),
    }
    let found = fs::symlink_metadata(directory).map_err(cannot("read the socket directory"))?;
    let own = own_uid().map_err(cannot("read the own credentials"))?;
    if !is_trusted(&found, own) {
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

/// A control socket of routerd: the one of Core, or with an [`AdminSocketPolicy`] the break-glass
/// one. The file goes away with it.
#[derive(Debug)]
pub struct RouterdListener<P = LocalSocketPolicy> {
    listener: UnixListener,
    path: PathBuf,
    /// Device and inode of the file.
    file: (u64, u64),
    policy: P,
}

/// The break-glass socket.
pub type AdminListener = RouterdListener<AdminSocketPolicy>;

fn file_id(found: &Metadata) -> (u64, u64) {
    (found.dev(), found.ino())
}

impl<P: PeerPolicy<Granted = AuthContext>> RouterdListener<P> {
    /// Create the socket. Nobody can connect before it has its final mode, whatever the
    /// umask is.
    ///
    /// Two processes must not call this for one path at the same time. The service manager
    /// takes care of that.
    pub async fn bind(config: &SocketConfig, policy: P) -> Result<Self, BindError> {
        let path = &config.path;
        let directory = path
            .parent()
            .filter(|_| path.is_absolute() && path.file_name().is_some())
            .ok_or(BindError::InvalidPath)?;
        prepare_directory(directory, config.mode.directory_bits())?;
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
        let peer = PeerIdentity::UnixSocket(credentials(&stream)?);
        let result = authorize_peer(&peer, &self.policy);
        let audit = PeerAudit::new(peer, &result);
        match result {
            Ok(auth) => Ok(Admission::Accepted(Accepted {
                connection: Connection::new(stream, audit.peer.clone()),
                auth,
                audit,
            })),
            Err(reason) => {
                // The peer may be gone. It is refused in any case.
                let _ = send_refusal(stream, reason);
                Ok(Admission::Refused(audit))
            }
        }
    }
}

/// The buffer of a new connection has room for this, so it never waits.
fn send_refusal(stream: UnixStream, reason: AuthError) -> io::Result<()> {
    let frame = refusal_frame(reason).map_err(io::Error::other)?;
    stream.into_std()?.write_all(&frame)
}

impl<P> Drop for RouterdListener<P> {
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
    #[error("the socket path has to be absolute, without `..`, and name a file")]
    InvalidPath,
    #[error("{0} is not a socket")]
    NotASocket(PathBuf),
    /// Nothing was sent or read.
    #[error(
        "{0} is not safe: it has to be a directory and no link, and nobody but root, this user \
         and routerd may be able to replace what is in it"
    )]
    UnsafeDirectory(PathBuf),
}

/// Connect as Core. `routerd_uid` is the user that has to be listening.
pub async fn connect(path: &Path, routerd_uid: u32) -> Result<Connection, ConnectError> {
    let stream = UnixStream::connect(path).await?;
    let peer = credentials(&stream)?;
    if peer.uid != routerd_uid {
        return Err(ConnectError::WrongUid { found: peer.uid });
    }
    Ok(Connection::new(stream, PeerIdentity::UnixSocket(peer)))
}

/// Check that nobody but root, this user and the owner of the last directory can put something
/// at this path. Returns what is known about the last directory.
///
/// Every directory above it has to belong to root or this user. Others may write one of them only
/// if it is sticky, like `/tmp`, and what is next in it belongs to root or this user, because then
/// they cannot replace that. The last one can belong to routerd, if it is where only root or this
/// user can put it: `/run/panoptikon-routerd` and not `/tmp/panoptikon-routerd`.
fn check_above(path: &Path, own: u32) -> Result<Metadata, ConnectError> {
    let directory = path
        .parent()
        .filter(|_| path.is_absolute() && path.file_name().is_some())
        .ok_or(ConnectError::InvalidPath)?;
    let mut here = PathBuf::new();
    let mut is_shared = false;
    let mut last = None;
    let mut parts = directory.components().peekable();
    while let Some(part) = parts.next() {
        if !matches!(part, Component::RootDir | Component::Normal(_)) {
            return Err(ConnectError::InvalidPath);
        }
        here.push(part);
        let is_last = parts.peek().is_none();
        let found = fs::symlink_metadata(&here)?;
        let is_own = found.uid() == 0 || found.uid() == own;
        let others_write = found.mode() & 0o022 != 0;
        let is_sticky = found.mode() & 0o1000 != 0;
        let has_safe_owner = is_own || (is_last && !is_shared);
        let has_safe_mode = !others_write || (is_sticky && !is_last);
        if !found.is_dir() || !has_safe_owner || !has_safe_mode {
            return Err(ConnectError::UnsafeDirectory(here));
        }
        is_shared = others_write;
        last = Some(found);
    }
    last.ok_or(ConnectError::InvalidPath)
}

/// Connect as the administrator of this device, who need not know as which user routerd runs.
///
/// Everything about the path is checked before the connection, so that root never talks to a socket
/// of somebody else. The checks hold until then, because only those who are trusted can change
/// what they were about. Who listens is checked after it.
pub async fn connect_admin(path: &Path) -> Result<Connection, ConnectError> {
    let directory = check_above(path, own_uid()?)?;
    if !fs::symlink_metadata(path)?.file_type().is_socket() {
        return Err(ConnectError::NotASocket(path.to_owned()));
    }
    let stream = UnixStream::connect(path).await?;
    let peer = credentials(&stream)?;
    if !is_trusted(&directory, peer.uid) {
        return Err(ConnectError::WrongUid { found: peer.uid });
    }
    Ok(Connection::new(stream, PeerIdentity::UnixSocket(peer)))
}
