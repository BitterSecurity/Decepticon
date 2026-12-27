use std::time::{Duration, Instant};

use super::{Compose, strings};
use crate::internal::health;
use crate::internal::platform::go::{Command, Context, Error, ErrorKind, Result};

pub(super) const SCRIPT: &str = include_str!("cli_readiness.js");

const BUDGET: Duration = Duration::from_secs(5);
const ROUTE: &str = "LangGraph CLI route";

impl Compose {
    /// Asks LangGraph for its assistants from inside the CLI's service, which
    /// has the environment and network that `run_interactive` will use.
    pub fn probe_cli(&self, parent: &Context) -> Result<()> {
        let ctx = parent.with_timeout(BUDGET);
        ctx.check()?;
        let left = ctx
            .deadline()
            .map_or(BUDGET, |end| end.saturating_duration_since(Instant::now()));
        let millis = left.as_millis().max(1).to_string();
        let limit = health::MAX_CATALOG_BYTES.to_string();
        let args = ["exec", "-T", "cli", "node", "-e", SCRIPT, &millis, &limit];
        let output = Command::new(&self.runtime.bin, &self.with_base(&strings(&args)))
            .env(self.compose_env()?)
            .wait_delay(Duration::from_millis(100))
            .output(&ctx);
        if let Some(err) = ctx.err() {
            return Err(err.wrap(ROUTE));
        }
        if let Err(err) = &output.result {
            let err = err.clone().wrap(ROUTE);
            if !matches!(err.kind(), ErrorKind::Exit(_)) {
                return Err(err);
            }
            let message = format!("{err}: {}", output.exit_stderr().trim());
            return Err(Error::with_kind(err.kind(), message));
        }
        health::validate_assistant_catalog(&output.stdout).map_err(|err| err.wrap(ROUTE))
    }
}
