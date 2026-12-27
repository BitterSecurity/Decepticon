//! Measures the retrieval of a running Skillogy service.
//!
//! Port of `python -m decepticon.skillogy.evaluation`.

use std::io::{self, stderr, stdout};
use std::process::ExitCode;

use decepticon_quantum_runtime::cli::Console;
use decepticon_quantum_runtime::skillogy::evaluation::cli;

#[tokio::main]
async fn main() -> io::Result<ExitCode> {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let env = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)));
    let mut console = Console {
        out: &mut stdout(),
        err: &mut stderr(),
        env: env.collect(),
    };
    Ok(ExitCode::from(cli::run(&args, &mut console).await?))
}
