//! The redaction gate between the exported corpus and training.
//!
//! Port of `telemetry-gateway/redact_corpus.py`.

use std::io::{self, stderr, stdin, stdout};
use std::process::ExitCode;

use decepticon_quantum_runtime::cli::Console;
use decepticon_quantum_runtime::telemetry_corpus::{self, redact};

#[tokio::main]
async fn main() -> io::Result<ExitCode> {
    let mut console = Console {
        out: &mut stdout(),
        err: &mut stderr(),
        env: telemetry_corpus::environment(),
    };
    let code = redact::run(&telemetry_corpus::arguments(), &mut console, &mut stdin()).await?;
    Ok(ExitCode::from(code))
}
