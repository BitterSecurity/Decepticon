use std::fs;
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _, PermissionsExt as _, symlink};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::super::is_socket;
use super::super::server_listen::HeaderDeadline;
use super::server::{Daemon, FakeBackend, new_server};
use crate::internal::platform::go::ErrorKind;

fn socket_dir() -> tempfile::TempDir {
    // Short, because macOS limits socket paths to 104 bytes.
    tempfile::Builder::new().prefix("ops-").tempdir().unwrap()
}

#[test]
fn an_empty_directory_at_the_socket_path_is_set_aside() {
    let dir = socket_dir();
    let path = dir.path().join("ops.sock");
    fs::create_dir(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o555)).unwrap();
    let original = fs::metadata(&path).unwrap().ino();
    let daemon = Daemon::start_in(dir, Arc::new(FakeBackend::default()));
    assert_eq!(daemon.request("GET /v1/health").0, 200);
    let info = fs::metadata(&path).unwrap();
    assert!(info.file_type().is_socket() && is_socket(&path));
    assert_eq!(info.permissions().mode() & 0o777, 0o666);
    let backups: Vec<_> = fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("ops.sock.backup-")
        })
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(backups[0].metadata().unwrap().ino(), original);
    assert_eq!(daemon.shut_down().kind(), ErrorKind::Canceled);
    assert!(!path.exists(), "the socket outlived its daemon");
}

#[test]
fn a_stale_socket_is_replaced() {
    let dir = socket_dir();
    drop(UnixListener::bind(dir.path().join("ops.sock")).unwrap());
    let daemon = Daemon::start_in(dir, Arc::new(FakeBackend::default()));
    assert_eq!(daemon.request("GET /v1/health").0, 200);
}

fn occupy(kind: &str, path: &Path, target: &Path) -> Option<UnixListener> {
    match kind {
        "file" => fs::write(path, "keep").unwrap(),
        "nonempty-directory" => {
            fs::create_dir(path).unwrap();
            fs::write(path.join("keep"), "keep").unwrap();
        }
        "directory-symlink" => {
            fs::create_dir(target).unwrap();
            symlink(target, path).unwrap();
        }
        "socket-symlink" => {
            let listener = UnixListener::bind(target).unwrap();
            symlink(target, path).unwrap();
            return Some(listener);
        }
        _ => symlink(target, path).unwrap(),
    }
    None
}

#[tokio::test]
async fn anything_else_at_the_socket_path_is_preserved() {
    for kind in [
        "file",
        "nonempty-directory",
        "directory-symlink",
        "socket-symlink",
        "dangling-symlink",
    ] {
        let dir = socket_dir();
        let path = dir.path().join("ops.sock");
        let _listener = occupy(kind, &path, &dir.path().join("target"));
        let original = fs::symlink_metadata(&path).unwrap().ino();
        let server = new_server(Arc::new(FakeBackend::default()));
        let shutdown = tokio::time::sleep(Duration::from_millis(100));
        let error = server.listen(shutdown, &path).await.unwrap_err();
        let want = match kind {
            "nonempty-directory" => format!(
                "opscontrol: {} is a nonempty directory; move it aside before restarting",
                path.display()
            ),
            _ => format!(
                "opscontrol: {} exists and is not a socket; refusing to overwrite",
                path.display()
            ),
        };
        assert_eq!(error.to_string(), want);
        assert_eq!(fs::symlink_metadata(&path).unwrap().ino(), original);
    }
}

#[tokio::test]
async fn an_unfinished_header_times_out_but_an_idle_connection_does_not() {
    let (mut client, server) = tokio::io::duplex(1024);
    let mut server = HeaderDeadline::new(server, Duration::from_millis(100));
    let mut buffer = [0; 64];
    client.write_all(b"GET / HTTP/1.1\r\n\r").await.unwrap();
    assert_eq!(server.read(&mut buffer).await.unwrap(), 17);
    client.write_all(b"\nbody").await.unwrap();
    assert_eq!(server.read(&mut buffer).await.unwrap(), 5);
    let idle = Duration::from_millis(200);
    // The body and the wait for the next request have no limit.
    assert!(
        tokio::time::timeout(idle, server.read(&mut buffer))
            .await
            .is_err()
    );
    server.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
    assert!(
        tokio::time::timeout(idle, server.read(&mut buffer))
            .await
            .is_err()
    );
    client.write_all(b"GET /").await.unwrap();
    assert_eq!(server.read(&mut buffer).await.unwrap(), 5);
    let error = tokio::time::timeout(Duration::from_secs(6), server.read(&mut buffer))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
}
