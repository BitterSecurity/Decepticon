//! Runs the program that copies and checks the threads: from the release's
//! image, or the one that `PYTHON_CHECKPOINT_MIGRATE` names.

use std::fmt;
use std::path::PathBuf;

use super::engine;
use super::store::Store;
use super::target::Target;
use crate::internal::config;
use crate::internal::infracontrol::stack_name;
use crate::internal::migrate::Ctx;
use crate::internal::platform::go::{self, Command, Context, Error, Result};

pub(super) const PROGRAM: &str = "python_checkpoint_migrate";
pub(super) const PROGRAM_ENV: &str = "PYTHON_CHECKPOINT_MIGRATE";
const IMAGE: &str = "ghcr.io/bittersecurity/decepticon-quantum-agent";

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Action {
    Migrate,
    Verify,
}

/// How the program ended and what it printed.
#[derive(Debug)]
pub(super) struct Failed {
    error: Error,
    output: String,
}

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.error, self.output)
    }
}

impl Failed {
    /// What the program printed, which says more than its exit code.
    pub(super) fn message(self) -> String {
        if self.output.is_empty() {
            self.error.to_string()
        } else {
            self.output
        }
    }
}

fn named_program() -> Option<String> {
    let named = go::getenv(PROGRAM_ENV).trim().to_string();
    (!named.is_empty()).then_some(named)
}

/// The store as the program will read it.
pub(super) fn source(store: &Store) -> Result<Store> {
    match store {
        Store::Volume(_) if named_program().is_some() => Err(Error::new(
            "external Python checkpoint migrator cannot read a Docker volume; use the container helper",
        )),
        Store::Volume(_) => Ok(store.clone()),
        Store::Directory(path) => Store::in_directory(path)?
            .ok_or_else(|| Error::new("SOURCE is not a stopped .langgraph_api store")),
    }
}

/// The outer error means that the program could not be chosen.
pub(super) fn command(
    ctx: &Ctx,
    action: Action,
    source: &Store,
    target: &Target,
) -> Result<std::result::Result<(), Failed>> {
    let mut command = match named_program() {
        Some(program) => named_command(program, action, source, target)?,
        None => {
            let engine = engine().ok_or_else(|| {
                Error::new("container runtime is required for Python checkpoint migration")
            })?;
            Command::new(engine, &container_args(ctx, action, source, target)?)
        }
    };
    if action == Action::Migrate {
        // Away from the store, which must not become the program's own state.
        command = command.dir(std::env::temp_dir());
    }
    let output = command.combined_output(&Context::background());
    Ok(output.result.map_err(|error| Failed {
        error,
        output: String::from_utf8_lossy(&output.stdout).trim().to_string(),
    }))
}

fn action_name(action: Action) -> &'static str {
    match action {
        Action::Migrate => "migrate",
        Action::Verify => "verify",
    }
}

fn absolute(path: &std::path::Path) -> Result<PathBuf> {
    std::path::absolute(path).map_err(|err| Error::file("abs", path, &err))
}

fn named_command(
    program: String,
    action: Action,
    source: &Store,
    target: &Target,
) -> Result<Command> {
    if !go::exists(&program) {
        return Err(Error::new(format!(
            "{PROGRAM} is not installed; originals were left unchanged"
        )));
    }
    let source = match source {
        Store::Directory(path) => absolute(path)?.to_string_lossy().into_owned(),
        Store::Volume(name) => format!("volume:{name}"),
    };
    let args = [action_name(action), &source, &target.uri()];
    Ok(Command::new(program, &args))
}

pub(super) fn container_args(
    ctx: &Ctx,
    action: Action,
    source: &Store,
    target: &Target,
) -> Result<Vec<String>> {
    let from = match source {
        Store::Volume(name) if name.is_empty() => {
            return Err(Error::new("empty Python checkpoint volume"));
        }
        Store::Volume(name) => format!("type=volume,src={name}"),
        Store::Directory(path) => format!("type=bind,src={}", absolute(path)?.display()),
    };
    let postgres = match stack_name().as_str() {
        "" => "decepticon-postgres".to_string(),
        stack => format!("decepticon-{stack}-postgres"),
    };
    let version = config::get(ctx.env, "DECEPTICON_VERSION", "latest");
    let version = version.strip_prefix('v').unwrap_or(&version);
    let args = [
        "run",
        "--rm",
        "--network",
        &format!("container:{postgres}"),
        "--user",
        "0:0",
        "--mount",
        &format!("{from},dst=/source,readonly"),
        "--entrypoint",
        PROGRAM,
        &format!("{IMAGE}:{version}"),
        action_name(action),
        "/source",
        &target.uri_in_container(),
    ];
    Ok(args.map(str::to_string).to_vec())
}
