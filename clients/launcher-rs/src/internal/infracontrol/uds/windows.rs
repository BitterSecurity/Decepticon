use std::io::{self, Read as _, Write as _};
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;
use std::thread;
use std::time::Duration;

use socket2::{Domain, SockAddr, Socket, Type};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FindClose, FindFirstFileW, WIN32_FIND_DATAW,
};

use super::SocketStream;

const REPARSE_TAG_AF_UNIX: u32 = 0x8000_0023;
const BACKLOG: i32 = 128;
const BUFFER: usize = 16 * 1024;
const ACCEPT_RETRY: Duration = Duration::from_millis(50);

/// Accepts on a thread: tokio cannot poll an AF_UNIX socket on Windows.
pub struct UnixListener {
    accepted: mpsc::Receiver<Socket>,
}

pub fn bind(path: &Path) -> io::Result<UnixListener> {
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    socket.bind(&SockAddr::unix(path)?)?;
    socket.listen(BACKLOG)?;
    let (sender, accepted) = mpsc::channel(1);
    thread::spawn(move || {
        loop {
            match socket.accept() {
                Ok((stream, _)) => {
                    if sender.blocking_send(stream).is_err() {
                        return;
                    }
                }
                Err(_) if sender.is_closed() => return,
                Err(_) => thread::sleep(ACCEPT_RETRY),
            }
        }
    });
    Ok(UnixListener { accepted })
}

impl axum::serve::Listener for UnixListener {
    type Io = DuplexStream;
    type Addr = ();

    async fn accept(&mut self) -> (DuplexStream, ()) {
        loop {
            let Some(socket) = self.accepted.recv().await else {
                std::future::pending::<()>().await;
                continue;
            };
            if let Ok(stream) = bridge(socket) {
                return (stream, ());
            }
        }
    }

    fn local_addr(&self) -> io::Result<()> {
        Ok(())
    }
}

/// Two threads move bytes between the blocking socket and an async stream.
fn bridge(socket: Socket) -> io::Result<DuplexStream> {
    let (server_side, socket_side) = tokio::io::duplex(BUFFER);
    let (mut from_server, mut to_server) = tokio::io::split(socket_side);
    let (mut reader, mut writer) = (socket.try_clone()?, socket);
    let (read_runtime, write_runtime) = (Handle::current(), Handle::current());
    thread::spawn(move || {
        let mut buffer = [0; BUFFER];
        while let Ok(count @ 1..) = reader.read(&mut buffer) {
            if read_runtime
                .block_on(to_server.write_all(&buffer[..count]))
                .is_err()
            {
                return;
            }
        }
        // The peer closed or failed; the server sees end of file either way.
        drop(read_runtime.block_on(to_server.shutdown()));
    });
    thread::spawn(move || {
        let mut buffer = [0; BUFFER];
        while let Ok(count @ 1..) = write_runtime.block_on(from_server.read(&mut buffer)) {
            if writer.write_all(&buffer[..count]).is_err() {
                return;
            }
        }
        drop(writer.shutdown(std::net::Shutdown::Both));
    });
    Ok(server_side)
}

pub fn connect(path: &Path, timeout: Duration) -> io::Result<Box<dyn SocketStream>> {
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    socket.connect(&SockAddr::unix(path)?)?;
    socket.set_read_timeout(Some(timeout))?;
    socket.set_write_timeout(Some(timeout))?;
    Ok(Box::new(socket))
}

pub fn is_socket_itself(path: &Path) -> bool {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut found = WIN32_FIND_DATAW::default();
    // SAFETY: `wide` ends with a zero and `found` is writable for the call.
    let handle = unsafe { FindFirstFileW(wide.as_ptr(), &raw mut found) };
    if handle == INVALID_HANDLE_VALUE {
        return false;
    }
    // SAFETY: `handle` is a search handle that nothing else closes.
    unsafe { FindClose(handle) };
    found.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        && found.dwReserved0 == REPARSE_TAG_AF_UNIX
}
