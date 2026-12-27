//! Scans the web engine for hardcoded site names; exit code 1 on a finding.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use decepticon_sandbox_web::bias_check;

#[derive(Parser)]
#[command(name = "bias_check", about = "Scan engine for site-name bias")]
struct Cli {
    /// Also scan references/*.md (usually noisy — off by default)
    #[arg(long = "strict")]
    _strict: bool,
    /// Skill root directory. Defaults to the Python sandbox package of this checkout
    #[arg(long)]
    root: Option<PathBuf>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let root = cli.root.filter(|root| !root.as_os_str().is_empty());
    let package =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/decepticon/decepticon_sandbox");
    let (report, code) = bias_check::run(root.as_deref(), &package);
    match std::io::stdout().write_all(report.as_bytes()) {
        Ok(()) => ExitCode::from(code),
        Err(error) => {
            eprintln!("bias_check: {error}");
            ExitCode::FAILURE
        }
    }
}
