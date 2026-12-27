//! Unix domain sockets on every platform the launcher ships for. Rust's standard
//! library and tokio only cover Unix; Windows goes through WinSock.

use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

#[cfg(unix)]
#[path = "uds/unix.rs"]
mod imp;
#[cfg(windows)]
#[path = "uds/windows.rs"]
mod imp;

pub(super) use imp::{UnixListener, bind};

/// A connected socket.
pub trait SocketStream: Read + Write {}
impl<T: Read + Write> SocketStream for T {}

/// Connects to a socket. `timeout` bounds each later read and write.
pub fn connect_unix(path: &Path, timeout: Duration) -> io::Result<Box<dyn SocketStream>> {
    imp::connect(path, timeout)
}

/// Whether `path`, after following links, is a Unix domain socket.
#[must_use]
pub fn is_socket(path: &Path) -> bool {
    std::fs::canonicalize(path).is_ok_and(|path| is_socket_itself(&path))
}

/// Whether `path` itself, not a link's target, is a Unix domain socket.
pub(super) fn is_socket_itself(path: &Path) -> bool {
    imp::is_socket_itself(path)
}
