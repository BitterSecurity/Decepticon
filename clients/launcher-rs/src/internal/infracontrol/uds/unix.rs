use std::io;
use std::os::unix::fs::FileTypeExt as _;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use super::SocketStream;

pub type UnixListener = tokio::net::UnixListener;

pub fn bind(path: &Path) -> io::Result<UnixListener> {
    tokio::net::UnixListener::bind(path)
}

pub fn connect(path: &Path, timeout: Duration) -> io::Result<Box<dyn SocketStream>> {
    let stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    Ok(Box::new(stream))
}

pub fn is_socket_itself(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|info| info.file_type().is_socket())
}
