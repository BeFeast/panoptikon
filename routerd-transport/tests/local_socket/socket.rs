//! The socket file, and the decision at accept time with credentials from the kernel.

use std::fs::{self, Permissions};
use std::os::unix::fs::{symlink, FileTypeExt, PermissionsExt};
use std::path::Path;

use routerd_protocol::common::FrameLimit;
use routerd_protocol::framing::FrameDecoder;
use routerd_protocol::handshake::CloseCode;
use routerd_protocol::RouterdFrame;
use routerd_transport::policy::Decision;
use routerd_transport::unix::{BindError, ConnectError};
use routerd_transport::{
    connect, Admission, AuthError, LocalSocketPolicy, PeerIdentity, RouterdListener, SocketConfig,
    SocketMode,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

use crate::setup::*;

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

/// Connect to a listener with this policy, and expect the refusal.
async fn assert_refused(policy: LocalSocketPolicy, reason: AuthError) {
    let place = Place::new();
    let listener = place.listen(policy).await;
    let mut client = UnixStream::connect(place.path()).await.unwrap();
    // What a refused peer sends is never looked at.
    client.write_all(b"\0\0\0\x02{}").await.unwrap();
    let admission = listener.accept().await.unwrap();
    let Admission::Refused(audit) = admission else {
        panic!("{admission:?}");
    };
    assert_eq!(audit.peer, PeerIdentity::UnixSocket(own()));
    assert_eq!(audit.decision, Decision::Refused { reason });

    // One `close` without details, no `hello`, and the end.
    let mut bytes = Vec::new();
    let mut buffer = [0; 1024];
    // The unread input of the peer can turn the end into a reset.
    while let Ok(count @ 1..) = client.read(&mut buffer).await {
        bytes.extend_from_slice(&buffer[..count]);
    }
    let mut decoder = FrameDecoder::new(FrameLimit::MIN);
    let mut input = &bytes[..];
    let payload = decoder.decode(&mut input).unwrap().unwrap();
    assert_eq!(input, b"");
    match RouterdFrame::decode(&payload, FrameLimit::MIN).unwrap() {
        RouterdFrame::Close(close) => {
            assert_eq!(close.code, CloseCode::PeerNotAuthorized);
            let message = close.message.unwrap();
            assert_eq!(message.as_str(), "the peer is not authorized");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_wrong_uid_is_refused_before_the_handshake() {
    if !is_ordinary_user("socket::a_wrong_uid_is_refused_before_the_handshake") {
        return;
    }
    let policy = LocalSocketPolicy {
        allowed_uid: own().uid + 1,
        ..own_policy()
    };
    assert_refused(policy, AuthError::WrongUid).await;
}

#[tokio::test]
async fn a_wrong_gid_is_refused_before_the_handshake() {
    if !is_ordinary_user("socket::a_wrong_gid_is_refused_before_the_handshake") {
        return;
    }
    let policy = LocalSocketPolicy {
        allowed_gid: own().gid + 1,
        ..own_policy()
    };
    assert_refused(policy, AuthError::WrongGid).await;
}

/// Needs to be root, as in CI. The policy tests cover the rule for everyone else.
#[tokio::test]
async fn a_real_root_is_refused_even_if_the_policy_names_it() {
    if own().uid == 0 {
        assert_refused(own_policy(), AuthError::RootRefused).await;
    }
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
        assert_eq!(peer.connection.peer(), own());
        assert_eq!(peer.audit.peer, PeerIdentity::UnixSocket(own()));
    }
}

#[tokio::test]
async fn others_have_no_access_to_the_files() {
    for (kind, bits) in [(SocketMode::Group, 0o660), (SocketMode::Owner, 0o600)] {
        let mut place = Place::new();
        place.config.mode = kind;
        let listener = place.listen(own_policy()).await;
        let found = fs::symlink_metadata(place.path()).unwrap();
        assert!(found.file_type().is_socket());
        assert_eq!(mode(place.path()), bits);
        assert_eq!(mode(place.path().parent().unwrap()) & 0o777, 0o750);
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
    assert_eq!(connection.peer(), own());
}
