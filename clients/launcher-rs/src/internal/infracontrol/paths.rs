use std::path::{Path, PathBuf};

use super::gostd::join;
use super::{Error, gofs};
use crate::internal::config;
use crate::internal::platform::go::{getenv, mkdir_all};

/// The path of the socket inside the langgraph container (ADR-0006 §1'). Each
/// stack has its own langgraph container, so this path carries no stack name.
pub const CONTAINER_SOCKET_PATH: &str = "/var/run/decepticon-ops.sock";

const STACK_NAME_LIMIT: usize = 32;

/// `DECEPTICON_STACK_NAME` reduced to `[a-z0-9-]{1,32}`, or empty without a
/// named stack. Two stacks on one host then cannot share socket files, PID files
/// or service units, and a malformed name never reaches one of those paths.
#[must_use]
pub fn stack_name() -> String {
    let requested = getenv("DECEPTICON_STACK_NAME");
    let name = requested.trim().as_bytes();
    let name = &name[..name.len().min(STACK_NAME_LIMIT)];
    let mut clean = String::with_capacity(name.len());
    // The limit counts bytes, so it can split a character: Go then sees each
    // leftover byte as one replacement character.
    for chunk in name.utf8_chunks() {
        clean.extend(chunk.valid().chars().map(stack_char));
        clean.extend(chunk.invalid().iter().map(|_| '-'));
    }
    clean
}

fn stack_char(c: char) -> char {
    if c.is_ascii_lowercase() || c.is_ascii_digit() {
        c
    } else {
        '-'
    }
}

/// `.stack2` for a named stack, empty otherwise.
pub fn stack_suffix() -> String {
    match stack_name() {
        name if name.is_empty() => name,
        name => format!(".{name}"),
    }
}

/// The explicit absolute run directory, if any. A relative value is ignored.
#[must_use]
pub fn run_dir_override() -> Option<String> {
    let requested = getenv("DECEPTICON_OPSCONTROL_RUN_DIR");
    let path = requested.trim();
    Path::new(path).is_absolute().then(|| path.to_owned())
}

pub fn run_dir() -> PathBuf {
    run_dir_override().map_or_else(|| join(config::decepticon_home(), ["run"]), PathBuf::from)
}

/// The host side of the daemon's socket. It lives under `$DECEPTICON_HOME` so
/// rootless, WSL2 and macOS users need no write access to /var/run. Compose maps
/// it to [`CONTAINER_SOCKET_PATH`].
#[must_use]
pub fn host_socket_path() -> PathBuf {
    join(run_dir(), [format!("ops{}.sock", stack_suffix())])
}

/// The daemon's PID file, which start and stop use to find it.
#[must_use]
pub fn pid_file_path() -> PathBuf {
    join(run_dir(), [format!("opscontrol{}.pid", stack_suffix())])
}

/// Creates the run directory with mode 0700, or tightens an existing one.
pub fn ensure_run_dir() -> Result<(), Error> {
    let dir = run_dir();
    mkdir_all(&dir, 0o700)?;
    gofs::chmod(&dir, 0o700)
}

/// The service identifier for this stack, for example
/// `decepticon-opscontrol-stack2`.
#[must_use]
pub fn service_unit_name() -> String {
    match stack_name() {
        name if name.is_empty() => "decepticon-opscontrol".to_owned(),
        name => format!("decepticon-opscontrol-{name}"),
    }
}
