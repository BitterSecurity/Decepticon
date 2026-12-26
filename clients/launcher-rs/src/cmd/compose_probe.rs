//! Checks that the container runtime has Compose.

#[cfg(all(test, unix))]
mod tests;

use std::time::Duration;

use crate::internal::platform::go::{Context, Error, Output};

/// A cold Docker CLI can need more than three seconds on a busy machine.
const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeError {
    /// Only the time for this check ran out, so Compose may still work.
    TimedOut(Error),
    Failed(Error),
}

impl From<ProbeError> for Error {
    fn from(err: ProbeError) -> Self {
        match err {
            ProbeError::TimedOut(err) | ProbeError::Failed(err) => err,
        }
    }
}

/// `probe` runs `compose version` and collects all that it prints.
pub fn check_compose_version(
    ctx: &Context,
    runtime: &str,
    probe: impl FnOnce(&Context) -> Output,
) -> Result<(), ProbeError> {
    check_within(TIMEOUT, ctx, runtime, probe)
}

fn check_within(
    timeout: Duration,
    ctx: &Context,
    runtime: &str,
    probe: impl FnOnce(&Context) -> Output,
) -> Result<(), ProbeError> {
    let limited = ctx.with_timeout(timeout);
    let output = probe(&limited);
    let Err(err) = output.result else {
        return Ok(());
    };
    if let Some(ended) = ctx.err() {
        let context = format!("{runtime} Compose version check cancelled");
        return Err(ProbeError::Failed(ended.wrap(context)));
    }
    if let Some(ended) = limited.err() {
        let context = format!("Compose version discovery timed out; check {runtime} Compose");
        return Err(ProbeError::TimedOut(ended.wrap(context)));
    }
    let printed = String::from_utf8_lossy(&output.stdout);
    let details = match printed.trim() {
        "" => err.to_string(),
        printed => printed.to_string(),
    };
    Err(ProbeError::Failed(Error::new(format!(
        "{runtime} Compose is required. Got: {details}"
    ))))
}
