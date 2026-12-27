//! Installs an operator-reviewed RoE into an existing engagement.

use std::io::{self, stderr, stdout};
use std::process::ExitCode;

use decepticon_quantum_runtime::provision_roe::run;

fn main() -> io::Result<ExitCode> {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    run(&args, &mut stdout(), &mut stderr()).map(ExitCode::from)
}
