//! The read-only report behind `decepticon doctor --deep`.
//!
//! Port of `python -m decepticon.diagnostics`.

use std::io::{self, stderr, stdout};
use std::process::ExitCode;

use decepticon_quantum_runtime::cli::Console;
use decepticon_quantum_runtime::diagnostics;

#[tokio::main]
async fn main() -> io::Result<ExitCode> {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let env = std::env::vars_os().filter_map(|(name, value)| {
        let name = name.into_string().ok()?;
        Some((name, value.into_string().ok()?))
    });
    let mut console = Console {
        out: &mut stdout(),
        err: &mut stderr(),
        env: env.collect(),
    };
    let code = diagnostics::run(&args, &mut console).await?;
    Ok(ExitCode::from(code))
}
