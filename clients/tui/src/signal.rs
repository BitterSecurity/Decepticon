//! `AbortController` / `AbortSignal` for single-threaded tasks.

use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;

use crate::error::{Error, Result};

#[derive(Debug, Default)]
struct Inner {
    reason: RefCell<Option<Error>>,
    changed: Notify,
}

/// Owns the ability to abort; cloning shares the same operation.
#[derive(Clone, Debug, Default)]
pub struct AbortController(Rc<Inner>);

/// Observes one or more abort sources and an optional deadline.
#[derive(Clone, Debug, Default)]
pub struct AbortSignal {
    sources: Vec<Rc<Inner>>,
    deadline: Option<Instant>,
}

impl AbortController {
    pub fn abort(&self) {
        self.abort_with(Error::aborted());
    }

    pub fn abort_with(&self, reason: Error) {
        let mut slot = self.0.reason.borrow_mut();
        if slot.is_none() {
            *slot = Some(reason);
            drop(slot);
            self.0.changed.notify_waiters();
        }
    }

    pub fn is_aborted(&self) -> bool {
        self.0.reason.borrow().is_some()
    }

    pub fn signal(&self) -> AbortSignal {
        AbortSignal {
            sources: vec![self.0.clone()],
            deadline: None,
        }
    }

    /// Identity comparison, as `===` on controllers.
    pub fn same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl AbortSignal {
    /// `AbortSignal.timeout(duration)`.
    pub fn timeout(duration: Duration) -> Self {
        Self {
            sources: Vec::new(),
            deadline: Some(Instant::now() + duration),
        }
    }

    pub fn reason(&self) -> Option<Error> {
        let aborted = self
            .sources
            .iter()
            .find_map(|source| source.reason.borrow().clone());
        aborted.or_else(|| {
            self.deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
                .then(Error::timed_out)
        })
    }

    pub fn is_aborted(&self) -> bool {
        self.reason().is_some()
    }

    pub fn check(&self) -> Result<()> {
        self.reason().map_or(Ok(()), Err)
    }

    /// Resolves with the reason once aborted; pending forever otherwise.
    pub async fn aborted(&self) -> Error {
        loop {
            let mut waiting: Vec<_> = self
                .sources
                .iter()
                .map(|source| Box::pin(source.changed.notified()))
                .collect();
            if let Some(reason) = self.reason() {
                return reason;
            }
            let changed = async {
                if waiting.is_empty() {
                    std::future::pending::<()>().await;
                }
                futures::future::select_all(waiting.iter_mut()).await;
            };
            match self.deadline {
                Some(deadline) => {
                    tokio::select! { () = changed => {}, () = tokio::time::sleep_until(deadline) => {} }
                }
                None => changed.await,
            }
        }
    }

    /// Run `work` unless the signal aborts first.
    pub async fn race<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        self.check()?;
        tokio::select! {
            biased;
            result = work => result,
            reason = self.aborted() => Err(reason),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn aborting_interrupts_work_with_the_first_reason() {
        let controller = AbortController::default();
        let signal = controller.signal();
        let work = signal.race(std::future::pending::<Result<()>>());
        let abort = async {
            controller.abort_with(Error::new("first"));
            controller.abort_with(Error::new("second"));
        };
        let (result, ()) = tokio::join!(work, abort);
        assert_eq!(result, Err(Error::new("first")));
        assert_eq!(signal.race(async { Ok(1) }).await, Err(Error::new("first")));
    }

    #[tokio::test]
    async fn timeouts_abort_with_a_timeout_error() {
        let signal = AbortSignal::timeout(Duration::from_millis(5));
        let result = signal.race(std::future::pending::<Result<()>>()).await;
        assert_eq!(result.map_err(|error| error.name), Err("TimeoutError"));
    }
}
