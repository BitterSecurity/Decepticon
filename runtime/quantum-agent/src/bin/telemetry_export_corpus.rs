//! Exports the masked trajectory corpus from PostHog as JSON lines.
//!
//! Port of `telemetry-gateway/export_corpus.py`.

use std::io::{self, stderr, stdout};
use std::process::ExitCode;

use decepticon_quantum_runtime::cli::Console;
use decepticon_quantum_runtime::telemetry_corpus::{self, export};

#[tokio::main]
async fn main() -> io::Result<ExitCode> {
    let mut console = Console {
        out: &mut stdout(),
        err: &mut stderr(),
        env: telemetry_corpus::environment(),
    };
    let code = export::run(&telemetry_corpus::arguments(), &mut console).await?;
    Ok(ExitCode::from(code))
}
