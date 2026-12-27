//! The HTTP front of the REA reversing workload.
//!
//! Port of `uvicorn rea_service:app`, with the same environment variables.

use std::process::ExitCode;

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

#[cfg(unix)]
#[tokio::main]
async fn main() -> ExitCode {
    use decepticon_quantum_runtime::rea_service::{Failure, Settings, address, serve};

    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let address = match address(&args) {
        Ok(address) => address,
        Err(usage) => {
            eprint!("{usage}");
            return ExitCode::from(2);
        }
    };
    match serve(Settings::from_env(), address, stopped()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Startup(error)) => {
            eprintln!("{error}\nApplication startup failed. Exiting.");
            ExitCode::from(3)
        }
        Err(Failure::Shutdown(error)) => {
            eprintln!("{error}\nApplication shutdown failed. Exiting.");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(unix))]
fn main() -> ExitCode {
    eprintln!("the REA service needs Unix process groups");
    ExitCode::FAILURE
}
