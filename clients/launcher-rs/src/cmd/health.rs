//! The command `kg-health`.

use std::time::Duration;

use crate::cobra::{Command, Failure, Invocation};
use crate::internal::config;
use crate::internal::health::diagnose_quantum_and_kg;
use crate::internal::platform::go::{Context, Error};
use crate::internal::platform::gojson::json_html_escape;
use crate::internal::ui;

const TIMEOUT: Duration = Duration::from_secs(15);

const LONG: &str = "Run read-only host diagnostics against the running Quantum Agent
runtime and the published Neo4j HTTP endpoint, then print a JSON
report. Exit code 0 when both are healthy, 1 otherwise.

The stack must be running: start it with 'decepticon start' first,
and inspect service logs with 'decepticon logs langgraph' when a
check fails.";

pub fn command() -> Command {
    Command::new("kg-health")
        .aliases(&["graph-health"])
        .short("Diagnose the running Quantum runtime and knowledge graph")
        .long(LONG)
        .example(
            "  decepticon kg-health       Run diagnostics (also: decepticon graph-health)
  decepticon graph-health    Same diagnostics as kg-health",
        )
        .run(run)
}

fn run(_call: &Invocation<'_>) -> Result<(), Failure> {
    ui::info("Running Quantum runtime and knowledge graph diagnostics...");
    let env = config::load_env(config::env_path())?;
    let context = Context::background().with_timeout(TIMEOUT);
    let report = diagnose_quantum_and_kg(&context, &env);
    let json = serde_json::to_string_pretty(&report)
        .map_err(|err| Error::new(format!("encode health report: {err}")))?;
    ui::print_raw(&format!("{}\n", json_html_escape(&json)));
    match report.ok {
        true => Ok(()),
        false => Err(Error::new("Quantum runtime or knowledge graph is unhealthy").into()),
    }
}
