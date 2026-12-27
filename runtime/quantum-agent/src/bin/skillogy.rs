//! The Skillogy REST service.
//!
//! Port of `python -m decepticon.skillogy`, with the same environment variables.

use std::process::ExitCode;

use decepticon_quantum_runtime::skillogy::service::{Settings, serve};

#[cfg(unix)]
async fn stopped() {
    use tokio::signal::unix::{SignalKind, signal};
    match signal(SignalKind::terminate()) {
        Ok(mut terminate) => {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        }
        Err(error) => eprintln!("cannot listen for SIGTERM: {error}"),
    }
}

#[cfg(not(unix))]
async fn stopped() {
    if let Err(error) = tokio::signal::ctrl_c().await {
        eprintln!("cannot listen for an interrupt: {error}");
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let result = match Settings::from_env() {
        Ok(settings) => serve(settings, stopped()).await,
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
