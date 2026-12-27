//! Standard output and standard error as Go writes to them: without a buffer,
//! and with an end to the process once nobody reads any more.

use std::io::{self, Stderr, Stdout, Write};

pub struct Standard<W>(W);

pub fn stdout() -> Standard<Stdout> {
    Standard(io::stdout())
}

pub fn stderr() -> Standard<Stderr> {
    Standard(io::stderr())
}

impl<W: Write> Write for Standard<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .write_all(bytes)
            .and_then(|()| self.0.flush())
            .inspect_err(stop_without_reader)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Rust ignores the signal that a closed pipe sends. Without it, a command
/// that repeats its output or a question would go on for nobody.
#[cfg(unix)]
fn stop_without_reader(err: &io::Error) {
    if err.kind() == io::ErrorKind::BrokenPipe {
        // SAFETY: both calls only take constants.
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
            libc::raise(libc::SIGPIPE);
        }
    }
}

#[cfg(not(unix))]
fn stop_without_reader(_: &io::Error) {}
