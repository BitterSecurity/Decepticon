use std::future::{Future, IntoFuture as _};
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll, ready};
use std::time::Duration;

use axum::serve::Listener;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::oneshot;
use tokio::time::{Instant, Sleep};

use super::error::wrap;
use super::gofs;
use super::uds::{UnixListener, bind, is_socket_itself};
use super::{Error, Server};
use crate::internal::platform::go::{ErrorKind, errno_text};

const HEADER_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
const HEADER_END: &[u8] = b"\r\n\r\n";

impl Server {
    /// Binds the socket and serves until `shutdown` resolves, which ends in
    /// [`ErrorKind::Canceled`]. The socket is removed on the way out.
    pub async fn listen(
        self: Arc<Self>,
        shutdown: impl Future<Output = ()> + Send,
        socket_path: &Path,
    ) -> Result<(), Error> {
        self.clear_socket_path(socket_path)?;
        let listener = bind(socket_path).map_err(|error| {
            let path = socket_path.display();
            Error::new(format!(
                "opscontrol: listen unix {path}: listen unix {path}: bind: {}",
                errno_text(&error)
            ))
        })?;
        gofs::chmod(socket_path, 0o666).map_err(|error| wrap("opscontrol: chmod socket", error))?;
        self.logger.info(
            "opscontrol daemon up",
            &[
                ("socket", &socket_path.to_string_lossy()),
                ("backend", self.backend.name()),
                (
                    "allowlist_size",
                    &self.allowlist.members().len().to_string(),
                ),
            ],
        );
        self.serve(HeaderDeadlineListener(listener), shutdown, socket_path)
            .await
    }

    async fn serve(
        self: Arc<Self>,
        listener: HeaderDeadlineListener<UnixListener>,
        shutdown: impl Future<Output = ()> + Send,
        socket_path: &Path,
    ) -> Result<(), Error> {
        let (stop, stopped) = oneshot::channel::<()>();
        let mut serving = tokio::spawn(
            axum::serve(listener, self.router())
                .with_graceful_shutdown(async move {
                    // A dropped sender also means that the daemon is ending.
                    drop(stopped.await);
                })
                .into_future(),
        );
        tokio::select! {
            () = shutdown => {}
            result = &mut serving => {
                return match result {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(error)) => Err(Error::new(errno_text(&error))),
                    Err(error) => Err(Error::new(error.to_string())),
                };
            }
        }
        drop(stop);
        // Open requests get a grace period; after it the process ends anyway.
        if tokio::time::timeout(SHUTDOWN_GRACE, &mut serving)
            .await
            .is_err()
        {
            serving.abort();
        }
        gofs::remove_if_present(socket_path)
            .map_err(|error| wrap("opscontrol: remove socket", error))?;
        Err(Error::with_kind(ErrorKind::Canceled, "context canceled"))
    }

    /// Makes room for the bind without destroying anything that is not a stale
    /// socket. Links are never followed.
    fn clear_socket_path(&self, socket_path: &Path) -> Result<(), Error> {
        let info = match std::fs::symlink_metadata(socket_path) {
            Ok(info) => info,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(wrap(
                    "opscontrol: inspect socket path",
                    Error::file("lstat", socket_path, &error),
                ));
            }
        };
        if info.is_dir() {
            return self.set_directory_aside(socket_path);
        }
        if !is_socket_itself(socket_path) {
            return Err(Error::new(format!(
                "opscontrol: {} exists and is not a socket; refusing to overwrite",
                socket_path.display()
            )));
        }
        std::fs::remove_file(socket_path).map_err(|error| {
            wrap(
                "opscontrol: remove stale socket",
                Error::file("remove", socket_path, &error),
            )
        })
    }

    /// Older compose bind mounts created a directory when the daemon was down.
    /// An empty one is renamed next to itself, because docker may own it and then
    /// its parent entry cannot be changed. One with contents is refused.
    fn set_directory_aside(&self, socket_path: &Path) -> Result<(), Error> {
        let fail = |what: &str, error: &io::Error| {
            Error::new(format!("opscontrol: {what}: {}", errno_text(error)))
        };
        let mut entries = std::fs::read_dir(socket_path)
            .map_err(|error| fail("inspect socket directory", &error))?;
        if entries.next().is_some() {
            return Err(Error::new(format!(
                "opscontrol: {} is a nonempty directory; move it aside before restarting",
                socket_path.display()
            )));
        }
        let name = socket_path.file_name().unwrap_or_default();
        let parent = socket_path.parent().unwrap_or(Path::new("."));
        let backup = tempfile::Builder::new()
            .prefix(&format!("{}.backup-", name.to_string_lossy()))
            .tempdir_in(parent)
            .map_err(|error| fail("create socket directory backup", &error))?
            .keep();
        // Rename needs an absent destination; only our empty placeholder goes.
        std::fs::remove_dir(&backup)
            .map_err(|error| fail("prepare socket directory backup", &error))?;
        std::fs::rename(socket_path, &backup)
            .map_err(|error| fail("preserve socket directory", &error))?;
        self.logger.warn(
            "opscontrol preserved empty socket directory",
            &[
                ("path", &socket_path.to_string_lossy()),
                ("backup", &backup.to_string_lossy()),
            ],
        );
        Ok(())
    }
}

/// Go's `ReadHeaderTimeout`, which axum's server does not offer: a connection
/// must finish its first header within the limit after connecting, and each later
/// header within the limit after its first byte. An idle connection may stay.
struct HeaderDeadlineListener<L>(L);

impl<L: Listener> Listener for HeaderDeadlineListener<L> {
    type Io = HeaderDeadline<L::Io>;
    type Addr = L::Addr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (io, addr) = self.0.accept().await;
        (HeaderDeadline::new(io, HEADER_TIMEOUT), addr)
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Reading a header, with this many bytes of its end already seen.
    Header(usize),
    /// The header is complete; the body and the response follow.
    Request,
    /// A response began, so the next byte read starts another header.
    Response,
}

pub(super) struct HeaderDeadline<T> {
    io: T,
    phase: Phase,
    deadline: Pin<Box<Sleep>>,
    limit: Duration,
}

impl<T> HeaderDeadline<T> {
    pub(super) fn new(io: T, limit: Duration) -> Self {
        Self {
            io,
            phase: Phase::Header(0),
            deadline: Box::pin(tokio::time::sleep(limit)),
            limit,
        }
    }

    fn observe(&mut self, bytes: &[u8]) {
        if self.phase == Phase::Response && !bytes.is_empty() {
            self.phase = Phase::Header(0);
            self.deadline.as_mut().reset(Instant::now() + self.limit);
        }
        let Phase::Header(mut matched) = self.phase else {
            return;
        };
        for &byte in bytes {
            matched = if byte == HEADER_END[matched] {
                matched + 1
            } else {
                usize::from(byte == HEADER_END[0])
            };
            if matched == HEADER_END.len() {
                self.phase = Phase::Request;
                return;
            }
        }
        self.phase = Phase::Header(matched);
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for HeaderDeadline<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let filled = buf.filled().len();
        let read = Pin::new(&mut self.io).poll_read(cx, buf);
        if read.is_pending() {
            if matches!(self.phase, Phase::Header(_)) {
                ready!(self.deadline.as_mut().poll(cx));
                return Poll::Ready(Err(io::ErrorKind::TimedOut.into()));
            }
            return Poll::Pending;
        }
        self.observe(&buf.filled()[filled..]);
        read
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for HeaderDeadline<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.phase = Phase::Response;
        Pin::new(&mut self.io).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}
