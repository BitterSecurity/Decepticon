//! `context.Context`: a deadline and cancel flags that blocking helpers poll.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::{Error, ErrorKind, Result, remaining};

const POLL: Duration = Duration::from_millis(10);

#[derive(Debug, Clone, Default)]
pub struct Context {
    deadline: Option<Instant>,
    cancelled: Vec<CancelFlag>,
}

/// Cancels the context it came with, and every context derived from it.
#[derive(Debug, Clone, Default)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    fn is_set(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

impl Context {
    pub fn background() -> Self {
        Self::default()
    }

    /// A child context that also ends after `timeout`.
    pub fn with_timeout(&self, timeout: Duration) -> Self {
        let mut child = self.clone();
        let own = Instant::now().checked_add(timeout);
        child.deadline = match (self.deadline, own) {
            (Some(parent), Some(own)) => Some(parent.min(own)),
            (parent, own) => parent.or(own),
        };
        child
    }

    pub fn with_cancel(&self) -> (Self, CancelFlag) {
        let flag = CancelFlag::default();
        let mut child = self.clone();
        child.cancelled.push(flag.clone());
        (child, flag)
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// `ctx.Err()`.
    pub fn err(&self) -> Option<Error> {
        if self.cancelled.iter().any(CancelFlag::is_set) {
            return Some(Error::with_kind(ErrorKind::Canceled, "context canceled"));
        }
        match self.deadline {
            Some(deadline) if remaining(deadline).is_zero() => Some(Error::with_kind(
                ErrorKind::DeadlineExceeded,
                "context deadline exceeded",
            )),
            _ => None,
        }
    }

    pub fn check(&self) -> Result<()> {
        self.err().map_or(Ok(()), Err)
    }

    /// Whether anything can ever end this context.
    pub(super) fn can_end(&self) -> bool {
        self.deadline.is_some() || !self.cancelled.is_empty()
    }

    /// Waits for `duration`, or fails as soon as the context ends.
    pub fn sleep(&self, duration: Duration) -> Result<()> {
        let end = Instant::now() + duration;
        loop {
            self.check()?;
            let left = remaining(end);
            if left.is_zero() {
                return Ok(());
            }
            let left = self.deadline.map_or(left, |at| left.min(remaining(at)));
            std::thread::sleep(left.min(if self.can_end() { POLL } else { left }));
        }
    }

    /// Resolves with the context's error once it ends; never otherwise.
    pub async fn done(&self) -> Error {
        loop {
            if let Some(err) = self.err() {
                return err;
            }
            tokio::time::sleep(POLL).await;
        }
    }
}
