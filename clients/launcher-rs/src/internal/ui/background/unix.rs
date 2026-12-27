//! The question over a Unix terminal.

use std::os::fd::{AsFd, BorrowedFd};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::{Errno, read, write};
use rustix::termios::{OptionalActions, Termios, tcgetattr, tcsetattr};

use super::{QUERY, Reply};

/// Tries both files as long as there is no answer: either may be opened in one
/// direction only.
pub fn is_dark(input: &impl AsFd, output: &impl AsFd, timeout: Duration) -> bool {
    let files = [input.as_fd(), output.as_fd()];
    let mut answers = files.into_iter().filter_map(|file| ask(file, timeout).ok());
    answers.next().unwrap_or(true)
}

/// Puts the terminal back into its earlier mode.
struct RawMode<'a> {
    terminal: BorrowedFd<'a>,
    earlier: Termios,
}

impl<'a> RawMode<'a> {
    fn enter(terminal: BorrowedFd<'a>) -> Result<Self, Errno> {
        let earlier = tcgetattr(terminal)?;
        let mut raw = earlier.clone();
        raw.make_raw();
        tcsetattr(terminal, OptionalActions::Now, &raw)?;
        Ok(Self { terminal, earlier })
    }
}

impl Drop for RawMode<'_> {
    fn drop(&mut self) {
        // The terminal may be gone, and then there is nothing to restore.
        let _ = tcsetattr(self.terminal, OptionalActions::Now, &self.earlier);
    }
}

fn ask(terminal: BorrowedFd<'_>, timeout: Duration) -> Result<bool, Errno> {
    let _raw = RawMode::enter(terminal)?;
    check_waiting(terminal)?;
    let deadline = Instant::now() + timeout;
    write_all(terminal, QUERY)?;
    let mut reply = Reply::default();
    loop {
        wait_for_input(terminal, deadline)?;
        let mut buffer = [0; 256];
        let count = match read(terminal, &mut buffer) {
            Err(Errno::INTR) => continue,
            result => result?,
        };
        if count == 0 {
            return Err(Errno::IO);
        }
        if let Some(verdict) = reply.add(&buffer[..count]) {
            return Ok(verdict);
        }
    }
}

/// macOS cannot wait for `/dev/tty`, and a read there might never return. The
/// question must not be sent then, or its answer would become a key press.
fn check_waiting(terminal: BorrowedFd<'_>) -> Result<(), Errno> {
    let mut files = [PollFd::from_borrowed_fd(terminal, PollFlags::IN)];
    poll(&mut files, Some(&Timespec::default()))?;
    if files[0].revents().contains(PollFlags::NVAL) {
        return Err(Errno::NOTSUP);
    }
    Ok(())
}

fn write_all(terminal: BorrowedFd<'_>, mut bytes: &[u8]) -> Result<(), Errno> {
    while !bytes.is_empty() {
        match write(terminal, bytes) {
            Err(Errno::INTR) => {}
            result => bytes = &bytes[result?..],
        }
    }
    Ok(())
}

fn wait_for_input(terminal: BorrowedFd<'_>, deadline: Instant) -> Result<(), Errno> {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let left = left.try_into().map_err(|_| Errno::INVAL)?;
        let mut files = [PollFd::from_borrowed_fd(terminal, PollFlags::IN)];
        match poll(&mut files, Some(&left)) {
            Err(Errno::INTR) => {}
            Ok(0) => return Err(Errno::TIMEDOUT),
            result => return result.map(drop),
        }
    }
}
