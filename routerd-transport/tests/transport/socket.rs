//! What only the local transport has: the socket file and credentials from the kernel.

use std::fs::{self, Permissions};
use std::os::unix::fs::{chown, symlink, FileTypeExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

use routerd_protocol::handshake::Principal;
use routerd_protocol::RouterdFrame;
use routerd_transport::policy::Decision;
use routerd_transport::unix::{BindError, ConnectError};
use routerd_transport::{
    connect, connect_admin, AdminListener, AdminSocketPolicy, Admission, AuthError, PeerIdentity,
    RouterdListener, SocketConfig, SocketMode,
};
use tokio::net::UnixStream;
use tokio::time::timeout;

use crate::setup::*;

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

/// Needs to be root, as in CI. The policy tests cover the rule for everyone else.
#[tokio::test]
async fn a_real_root_is_refused_even_if_the_policy_names_it() {
    if own().uid != 0 {
        return;
    }
    let place = Place::new();
    let listener = place.listen(own_policy()).await;
    let mut core = connect(place.path(), 0).await.unwrap();
    let Admission::Refused(audit) = listener.accept().await.unwrap() else {
        panic!("root was let in");
    };
    let reason = AuthError::RootRefused;
    assert_eq!(audit.decision, Decision::Refused { reason });
    match &read_frames(&mut core).await[..] {
        [RouterdFrame::Close(close)] => assert_refusal(close),
        other => panic!("{other:?}"),
    }
}

/// The administrator looks at every directory above the socket, and the one for temporary files
/// of a builder can be in a place that a group can write. This one is not.
fn shared_memory_place() -> Place {
    let mut place = Place::new();
    if let Ok(directory) = tempfile::tempdir_in("/dev/shm") {
        place.config.path = directory.path().join("run/routerd.sock");
        place.directory = directory;
    }
    place
}

async fn admin_socket(place: &mut Place) -> AdminListener {
    place.config.mode = SocketMode::Owner;
    let listener = AdminListener::bind(&place.config, AdminSocketPolicy).await;
    listener.unwrap()
}

/// Needs to be root, as in CI.
#[tokio::test]
async fn a_real_root_is_the_local_administrator() {
    if own().uid != 0 {
        return;
    }
    let mut place = shared_memory_place();
    let listener = admin_socket(&mut place).await;
    let _admin = connect_admin(place.path()).await.unwrap();
    let peer = accepted(listener.accept().await.unwrap());
    assert_eq!(peer.auth.principal, Principal::LocalAdmin);
}

/// The owner of the socket can open it, and is refused by its UID.
#[tokio::test]
async fn the_admin_socket_refuses_its_own_user() {
    if !is_ordinary_user("socket::the_admin_socket_refuses_its_own_user") {
        return;
    }
    let mut place = shared_memory_place();
    let listener = admin_socket(&mut place).await;
    for _ in 0..2 {
        let mut peer = connect_admin(place.path()).await.unwrap();
        let Admission::Refused(audit) = listener.accept().await.unwrap() else {
            panic!("an ordinary user was let in");
        };
        let reason = AuthError::NotRoot;
        assert_eq!(audit.decision, Decision::Refused { reason });
        match &read_frames(&mut peer).await[..] {
            [RouterdFrame::Close(close)] => assert_refusal(close),
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn an_administrator_looks_who_could_have_put_the_socket_there() {
    let mut place = shared_memory_place();
    let listener = admin_socket(&mut place).await;
    let directory = place.path().parent().unwrap();
    let above = place.directory.path();
    let chmod =
        |path: &Path, bits| fs::set_permissions(path, Permissions::from_mode(bits)).unwrap();
    for (last, first, unsafe_one) in [
        (0o700, 0o700, None),
        (0o2750, 0o755, None),
        // Others cannot replace what this user has there.
        (0o700, 0o1777, None),
        (0o770, 0o700, Some(directory)),
        (0o1777, 0o700, Some(directory)),
        (0o700, 0o777, Some(above)),
        (0o700, 0o770, Some(above)),
    ] {
        chmod(directory, last);
        chmod(above, first);
        let result = connect_admin(place.path()).await;
        match (result, unsafe_one) {
            (Ok(_), None) => drop(listener.accept().await.unwrap()),
            (Err(ConnectError::UnsafeDirectory(found)), Some(expected)) => {
                assert_eq!(found, expected, "{last:o} {first:o}");
            }
            (other, _) => panic!("{last:o} {first:o}: {other:?}"),
        }
    }
    chmod(above, 0o700);
    // Nobody was connected to by the calls that were refused.
    let next = timeout(Duration::from_millis(50), listener.accept()).await;
    assert!(next.is_err(), "{next:?}");
}

/// A listener would notice a connection, so it is refused by the path alone.
#[tokio::test]
async fn an_administrator_goes_to_a_socket_by_its_real_path() {
    let mut place = shared_memory_place();
    let listener = admin_socket(&mut place).await;
    let directory = place.path().parent().unwrap();
    let base = place.directory.path();
    let link = directory.join("link");
    symlink(place.path(), &link).unwrap();
    let file = directory.join("file");
    fs::write(&file, "data").unwrap();
    symlink(directory, base.join("other")).unwrap();
    let relative = Path::new("run/routerd.sock");
    for (path, expected) in [
        (relative.to_owned(), "InvalidPath"),
        ("/".into(), "InvalidPath"),
        (base.join("run/../run/routerd.sock"), "InvalidPath"),
        (link, "NotASocket"),
        (file, "NotASocket"),
        (directory.join("missing"), "Io"),
        (base.join("other/routerd.sock"), "UnsafeDirectory"),
    ] {
        let error = connect_admin(&path).await.unwrap_err();
        assert!(
            format!("{error:?}").starts_with(expected),
            "{path:?}: {error:?}"
        );
    }
    let next = timeout(Duration::from_millis(50), listener.accept()).await;
    assert!(next.is_err(), "{next:?}");
}

/// Needs to be root, as in CI. Somebody makes a directory with the name of the one of routerd,
/// and listens in it.
#[tokio::test]
async fn root_does_not_go_where_others_could_have_been_first() {
    const OTHER: u32 = 47_114;
    if own().uid != 0 {
        return;
    }
    let mut place = shared_memory_place();
    let listener = admin_socket(&mut place).await;
    let directory = place.path().parent().unwrap();
    let above = place.directory.path();
    chown(directory, Some(OTHER), None).unwrap();
    // Only root can have put it there, so this can be the user of routerd. The listener is root,
    // though, and that is somebody else.
    let error = connect_admin(place.path()).await.unwrap_err();
    assert!(
        matches!(error, ConnectError::WrongUid { found: 0 }),
        "{error}"
    );
    drop(listener.accept().await.unwrap());

    fs::set_permissions(above, Permissions::from_mode(0o1777)).unwrap();
    let error = connect_admin(place.path()).await.unwrap_err();
    assert!(
        matches!(&error, ConnectError::UnsafeDirectory(d) if d == directory),
        "{error}"
    );
    // A home of somebody.
    fs::set_permissions(above, Permissions::from_mode(0o700)).unwrap();
    chown(directory, Some(0), None).unwrap();
    chown(above, Some(OTHER), None).unwrap();
    let error = connect_admin(place.path()).await.unwrap_err();
    assert!(
        matches!(&error, ConnectError::UnsafeDirectory(d) if d == above),
        "{error}"
    );
    let next = timeout(Duration::from_millis(50), listener.accept()).await;
    assert!(next.is_err(), "{next:?}");
}

#[tokio::test]
async fn a_refusal_does_not_stop_the_listener() {
    if !is_ordinary_user("socket::a_refusal_does_not_stop_the_listener") {
        return;
    }
    let place = Place::new();
    let listener = place.listen(own_policy()).await;
    // Gone before anyone looked.
    drop(UnixStream::connect(place.path()).await.unwrap());
    let _client = UnixStream::connect(place.path()).await.unwrap();
    for _ in 0..2 {
        let peer = accepted(listener.accept().await.unwrap());
        assert_eq!(*peer.connection.peer(), PeerIdentity::UnixSocket(own()));
        assert_eq!(peer.audit.peer, PeerIdentity::UnixSocket(own()));
    }
}

#[tokio::test]
async fn others_have_no_access_to_the_files() {
    for (kind, bits, directory) in [
        (SocketMode::Group, 0o660, 0o750),
        (SocketMode::Owner, 0o600, 0o700),
    ] {
        let mut place = Place::new();
        place.config.mode = kind;
        let listener = place.listen(own_policy()).await;
        let found = fs::symlink_metadata(place.path()).unwrap();
        assert!(found.file_type().is_socket());
        assert_eq!(mode(place.path()), bits);
        assert_eq!(mode(place.path().parent().unwrap()) & 0o777, directory);
        assert_eq!(listener.path(), place.path());
        drop(listener);
        assert!(!place.path().exists(), "the file goes away with it");
    }
}

#[tokio::test]
async fn only_a_dead_socket_is_replaced() {
    let place = Place::new();
    let path = place.path();
    let bind = || RouterdListener::bind(&place.config, own_policy());

    let first = bind().await.unwrap();
    assert!(matches!(bind().await, Err(BindError::InUse(_))));
    assert!(path.exists(), "the live one is still there");
    drop(first);

    // A process that was killed leaves its file.
    drop(std::os::unix::net::UnixListener::bind(path).unwrap());
    assert!(path.exists());
    let second = bind().await.unwrap();
    assert_eq!(mode(path), 0o660);

    // The old process does not remove the socket of a new one.
    fs::remove_file(path).unwrap();
    let other = std::os::unix::net::UnixListener::bind(path).unwrap();
    drop(second);
    assert!(path.exists());
    drop(other);
    fs::remove_file(path).unwrap();

    fs::write(path, "data").unwrap();
    assert!(matches!(bind().await, Err(BindError::NotASocket(_))));
    assert_eq!(fs::read(path).unwrap(), b"data");
    fs::remove_file(path).unwrap();

    let target = place.directory.path().join("target");
    fs::write(&target, "data").unwrap();
    symlink(&target, path).unwrap();
    assert!(matches!(bind().await, Err(BindError::NotASocket(_))));
    assert!(target.exists());
}

#[tokio::test]
async fn a_directory_that_others_can_write_is_refused() {
    let place = Place::new();
    let directory = place.path().parent().unwrap();
    fs::create_dir(directory).unwrap();
    for (bits, is_safe) in [
        (0o2750, true),
        (0o700, true),
        (0o770, false),
        (0o1777, false),
    ] {
        fs::set_permissions(directory, Permissions::from_mode(bits)).unwrap();
        let result = RouterdListener::bind(&place.config, own_policy()).await;
        match result {
            Ok(_) => assert!(is_safe, "{bits:o}"),
            Err(BindError::UnsafeDirectory(_)) => assert!(!is_safe, "{bits:o}"),
            Err(error) => panic!("{error}"),
        }
    }
    // A link could be pointed somewhere else later.
    let link = place.directory.path().join("link");
    fs::set_permissions(directory, Permissions::from_mode(0o700)).unwrap();
    symlink(directory, &link).unwrap();
    for (path, expected) in [
        (link.join("routerd.sock"), "UnsafeDirectory"),
        ("routerd.sock".into(), "InvalidPath"),
        ("/".into(), "InvalidPath"),
    ] {
        let config = SocketConfig {
            path,
            mode: SocketMode::Group,
        };
        let error = RouterdListener::bind(&config, own_policy())
            .await
            .unwrap_err();
        assert!(format!("{error:?}").starts_with(expected), "{error:?}");
    }
}

#[tokio::test]
async fn core_checks_who_listens() {
    let place = Place::new();
    let missing = connect(place.path(), own().uid).await.unwrap_err();
    assert!(matches!(missing, ConnectError::Io(_)));
    let _listener = place.listen(own_policy()).await;
    let error = connect(place.path(), own().uid + 1).await.unwrap_err();
    let uid = own().uid;
    assert!(matches!(error, ConnectError::WrongUid { found } if found == uid));
    let connection = connect(place.path(), uid).await.unwrap();
    assert_eq!(*connection.peer(), PeerIdentity::UnixSocket(own()));
}
