//! Compiles the skill corpus into `skills.cypher`.
//!
//! Port of `python -m decepticon.skillogy.builder`.

use std::process::ExitCode;

use decepticon_quantum_runtime::skillogy::builder::cli;

fn main() -> ExitCode {
    match cli::run(std::env::args().skip(1)) {
        Ok(exit) => {
            print!("{}", exit.stdout);
            eprint!("{}", exit.stderr);
            ExitCode::from(exit.code)
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
