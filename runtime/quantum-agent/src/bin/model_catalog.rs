//! Offline generator for the shared model catalog.

use std::io::{Write, stderr, stdout};
use std::process::ExitCode;

use decepticon_quantum_runtime::model_catalog::run;

fn main() -> std::io::Result<ExitCode> {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let reply = run(&args);
    stdout().write_all(reply.stdout.as_bytes())?;
    stderr().write_all(reply.stderr.as_bytes())?;
    Ok(ExitCode::from(reply.code))
}
