//! Native Rust CLI for auditing `SKILL.md` corpora.
//!
//! Parity port of `python -m decepticon.skill_audit`.

use std::path::PathBuf;

use decepticon_quantum_runtime::skill_audit::{AuditExitCode, format_report, scan_corpus};

const USAGE: &str = "Usage: skill_audit [--root <PATH>] [--mode warn|strict] [--json] [-h|--help]";
const DEFAULT_ROOT: &str = "packages/decepticon/decepticon/skills";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Warn,
    Strict,
}

#[derive(Debug)]
struct Args {
    root: PathBuf,
    mode: Mode,
    json: bool,
}

fn parse_args<I>(mut args: I) -> Result<Option<Args>, String>
where
    I: Iterator<Item = String>,
{
    let mut root = PathBuf::from(DEFAULT_ROOT);
    let mut mode = Mode::Warn;
    let mut json = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--root" => {
                let value = args
                    .next()
                    .ok_or_else(|| "missing value for --root".to_owned())?;
                root = PathBuf::from(value);
            }
            "--mode" => {
                let value = args
                    .next()
                    .ok_or_else(|| "missing value for --mode".to_owned())?;
                mode = match value.as_str() {
                    "warn" => Mode::Warn,
                    "strict" => Mode::Strict,
                    other => {
                        return Err(format!(
                            "invalid --mode '{other}' (expected 'warn' or 'strict')"
                        ));
                    }
                };
            }
            "--json" => json = true,
            other => return Err(format!("unrecognized argument: {other}")),
        }
    }

    Ok(Some(Args { root, mode, json }))
}

fn main() -> std::process::ExitCode {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(Some(args)) => args,
        Ok(None) => {
            println!(
                "{USAGE}\n\nValidate SKILL.md frontmatter against the canonical schema.\n\n  --root <PATH>       Corpus root to scan (default: {DEFAULT_ROOT})\n  --mode warn|strict  warn: exit 0 even with violations; strict: exit 1 on any\n  --json              Emit machine-readable JSON report\n  -h, --help          Show this help"
            );
            return AuditExitCode::Ok.into();
        }
        Err(err) => {
            eprintln!("{USAGE}\nerror: {err}");
            return AuditExitCode::UsageError.into();
        }
    };

    if !args.root.exists() {
        eprintln!("error: --root {} does not exist", args.root.display());
        return AuditExitCode::UsageError.into();
    }

    let report = scan_corpus(&args.root);
    if args.json {
        match serde_json::to_string_pretty(&report) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("error: failed to serialize report as JSON: {err}");
                return AuditExitCode::UsageError.into();
            }
        }
    } else {
        println!("{}", format_report(&report));
    }

    if args.mode == Mode::Strict && !report.violations.is_empty() {
        return AuditExitCode::ViolationsFound.into();
    }
    AuditExitCode::Ok.into()
}
