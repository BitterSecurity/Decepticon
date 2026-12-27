//! Rebuilds the PostHog dashboard on how the harness is used.
//!
//! Port of `telemetry-gateway/build_dashboard.py`.

use std::io::{self, stderr, stdout};
use std::process::ExitCode;

use decepticon_quantum_runtime::cli::Console;
use decepticon_quantum_runtime::telemetry_corpus::{self, dashboard};

#[tokio::main]
async fn main() -> io::Result<ExitCode> {
    let mut console = Console {
        out: &mut stdout(),
        err: &mut stderr(),
        env: telemetry_corpus::environment(),
    };
    let code = dashboard::run(&mut console).await?;
    Ok(ExitCode::from(code))
}
