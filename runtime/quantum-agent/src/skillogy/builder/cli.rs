//! Command line of the graph builder.

use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, Timelike, Utc};
use quantum_agent_harness::prelude::Fail;

use super::stix_bootstrap::default_bundle_path;
use super::{build_graph, emit};
use crate::python_file::universal_newlines;
use crate::python_tool::os_error;

const SKILLS_ROOT: &str = "packages/decepticon/decepticon/skills";
const OUT: &str = "packages/decepticon/decepticon/skills/.graph/skills.cypher";
const FROZEN_BUILT_AT: &str = "1970-01-01T00:00:00+00:00";
const USAGE: &str = "usage: skillogy_builder [-h] [--skills-root SKILLS_ROOT] [--stix-bundle STIX_BUNDLE] [--no-mitre] [--out OUT] [--check] [--frozen-built-at]";
const HELP: &str = "Compile SKILL.md + seeds + MITRE STIX into skills.cypher.

options:
  -h, --help            show this help message and exit
  --skills-root SKILLS_ROOT
                        Corpus root to scan.
  --stix-bundle STIX_BUNDLE
                        Path to a pinned MITRE ATT&CK Enterprise STIX 2.1 bundle.
                        Default reads $SKILLOGY_STIX_BUNDLE or
                        ~/.cache/skillogy/mitre/enterprise-attack-19.1.json.
  --no-mitre            Skip the MITRE STIX importer (skills-only dump for fast iteration).
  --out OUT             Output Cypher dump path.
  --check               Exit 1 if the on-disk dump differs from the built output (no write).
  --frozen-built-at     Use a fixed built_at timestamp (1970-01-01T00:00:00+00:00) so the dump is
                        byte-identical across CI runs. Required for --check.";

const OK: u8 = 0;
const DIFF_FOUND: u8 = 1;
const USAGE_ERROR: u8 = 2;

/// Exit code and output of one run.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct Exit {
    pub code: u8,
    pub stdout: String,
    pub stderr: String,
}

impl Exit {
    fn printed(line: String) -> Self {
        Self {
            code: OK,
            stdout: line + "\n",
            ..Self::default()
        }
    }

    fn failed(code: u8, line: String) -> Self {
        Self {
            code,
            stderr: line + "\n",
            ..Self::default()
        }
    }
}

struct Args {
    skills_root: PathBuf,
    stix_bundle: PathBuf,
    no_mitre: bool,
    out: PathBuf,
    check: bool,
    frozen_built_at: bool,
}

fn parse(mut argv: impl Iterator<Item = String>) -> Result<Args, Exit> {
    let mut args = Args {
        skills_root: SKILLS_ROOT.into(),
        stix_bundle: default_bundle_path(),
        no_mitre: false,
        out: OUT.into(),
        check: false,
        frozen_built_at: false,
    };
    let usage = |message: String| {
        let text = format!("{USAGE}\nskillogy_builder: error: {message}");
        Exit::failed(USAGE_ERROR, text)
    };
    while let Some(argument) = argv.next() {
        let (name, value) = match argument.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_owned())),
            _ => (argument.as_str(), None),
        };
        let path = match name {
            "--skills-root" => &mut args.skills_root,
            "--stix-bundle" => &mut args.stix_bundle,
            "--out" => &mut args.out,
            _ => {
                match (name, value) {
                    ("-h" | "--help", None) => {
                        return Err(Exit::printed(format!("{USAGE}\n\n{HELP}")));
                    }
                    ("--no-mitre", None) => args.no_mitre = true,
                    ("--check", None) => args.check = true,
                    ("--frozen-built-at", None) => args.frozen_built_at = true,
                    _ => return Err(usage(format!("unrecognized arguments: {argument}"))),
                }
                continue;
            }
        };
        let value = value.or_else(|| argv.next().filter(|value| !value.starts_with('-')));
        *path = value
            .ok_or_else(|| usage(format!("argument {name}: expected one argument")))?
            .into();
    }
    Ok(args)
}

/// The current commit, or nothing if git gives none.
fn git_head() -> String {
    match Command::new("git").args(["rev-parse", "HEAD"]).output() {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        }
        _ => String::new(),
    }
}

/// Python `datetime.isoformat()`.
fn iso_format(time: DateTime<Utc>) -> String {
    let format = if time.nanosecond() / 1000 == 0 {
        "%Y-%m-%dT%H:%M:%S+00:00"
    } else {
        "%Y-%m-%dT%H:%M:%S%.6f+00:00"
    };
    time.format(format).to_string()
}

fn missing_input(args: &Args) -> Option<Exit> {
    if !args.skills_root.exists() {
        let root = args.skills_root.display();
        let message = format!("error: --skills-root {root} does not exist");
        return Some(Exit::failed(USAGE_ERROR, message));
    }
    if !args.no_mitre && !args.stix_bundle.exists() {
        let message = format!(
            "error: --stix-bundle {} does not exist; download it from github.com/mitre-attack/attack-stix-data or pass --no-mitre",
            args.stix_bundle.display()
        );
        return Some(Exit::failed(USAGE_ERROR, message));
    }
    None
}

/// Builds the graph and writes or compares the dump. `argv` has no program name.
pub fn run(argv: impl Iterator<Item = String>) -> Result<Exit, Fail> {
    let args = match parse(argv) {
        Ok(args) => args,
        Err(exit) => return Ok(exit),
    };
    if let Some(exit) = missing_input(&args) {
        return Ok(exit);
    }
    let (commit_sha, built_at) = if args.check || args.frozen_built_at {
        (String::new(), FROZEN_BUILT_AT.to_owned())
    } else {
        (git_head(), iso_format(Utc::now()))
    };
    let bundle = (!args.no_mitre).then_some(args.stix_bundle.as_path());
    let graph = build_graph(&args.skills_root, bundle, &commit_sha, &built_at)?;
    let text = emit::cypher(&graph);
    let counts = format!("{} nodes, {} edges", graph.nodes.len(), graph.edges.len());
    if args.check {
        return check(&args.out, &text, &counts);
    }
    if let Some(parent) = args.out.parent() {
        std::fs::create_dir_all(parent).map_err(os_error)?;
    }
    std::fs::write(&args.out, &text).map_err(os_error)?;
    // Python prints the character count under the name "bytes".
    Ok(Exit::printed(format!(
        "wrote {} ({} bytes, {counts})",
        args.out.display(),
        text.chars().count()
    )))
}

fn check(out: &Path, text: &str, counts: &str) -> Result<Exit, Fail> {
    let shown = out.display();
    if !out.exists() {
        let message = format!("error: --check but {shown} does not exist");
        return Ok(Exit::failed(DIFF_FOUND, message));
    }
    let existing = universal_newlines(&std::fs::read_to_string(out).map_err(os_error)?);
    if existing == text {
        return Ok(Exit::printed(format!(
            "OK: {shown} matches build output ({counts})"
        )));
    }
    Ok(Exit::failed(
        DIFF_FOUND,
        format!(
            "DIFF: {shown} differs from build output. Run `python -m decepticon.skillogy.builder` to regenerate."
        ),
    ))
}
