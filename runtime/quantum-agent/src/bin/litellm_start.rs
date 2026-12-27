//! Prepares and starts the LiteLLM proxy.
//!
//! `litellm-start PROGRAM [ARGS...]` ends as `python PROGRAM ARGS...`, with the
//! runtime configuration in the arguments. PROGRAM registers the provider
//! handlers and runs the proxy.

use std::process::ExitCode;

#[cfg(unix)]
#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    use decepticon_quantum_runtime::litellm::{Paths, start};

    let command: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    if command.is_empty() {
        eprintln!("usage: litellm-start PROGRAM [ARGS...]");
        return ExitCode::from(2);
    }
    let stop = start(command, &Paths::default()).await;
    eprintln!("{}", stop.0);
    ExitCode::FAILURE
}

#[cfg(not(unix))]
fn main() -> ExitCode {
    eprintln!("the LiteLLM start needs Unix users");
    ExitCode::FAILURE
}
