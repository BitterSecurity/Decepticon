//! Downloads and verifies the MITRE STIX input of `skillogy_builder`.
//!
//! Port of `scripts/bootstrap_skillogy_stix.py`.

use std::path::PathBuf;
use std::process::ExitCode;

use decepticon_quantum_runtime::skillogy::builder::stix_bootstrap::{Release, ensure_stix_bundle};

const USAGE: &str = "usage: skillogy_stix [-h] [--out OUT]";

fn out_path(argv: &[String]) -> Option<Option<PathBuf>> {
    match argv {
        [] => Some(None),
        [flag, path] if flag == "--out" && !path.starts_with('-') => Some(Some(path.into())),
        [flag] => flag
            .strip_prefix("--out=")
            .map(|path| Some(PathBuf::from(path))),
        _ => None,
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let argv: Vec<_> = std::env::args().skip(1).collect();
    if matches!(argv.first().map(String::as_str), Some("-h" | "--help")) {
        println!("{USAGE}\n\nFetch the pinned MITRE ATT&CK Enterprise STIX v19.1 bundle.");
        return ExitCode::SUCCESS;
    }
    let Some(out) = out_path(&argv) else {
        eprintln!("{USAGE}\nskillogy_stix: error: expected only --out OUT");
        return ExitCode::from(2);
    };
    match ensure_stix_bundle(out.as_deref(), &Release::PINNED).await {
        Ok(path) => {
            println!("verified MITRE STIX bundle: {}", path.display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
