use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::install::own_executable;
use super::process::{process_alive, set_detached, terminate_daemon};
use crate::internal::config;
use crate::internal::infracontrol::{
    ServiceManager, detect_service_manager, ensure_run_dir, host_socket_path, is_socket,
    managed_run_dir_matches, pid_file_path,
};
use crate::internal::platform::go::{Error, errno_text, set_create_mode, write_file};

const DAEMON_TIMEOUT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(50);

/// The compose overlay that mounts the daemon's socket into langgraph. It is
/// part of the binary, so it always matches the launcher's version.
///
/// The short `source:target` form is deliberate: Docker Desktop on macOS starts
/// its host-socket forwarder only for that form, and the long form fails with
/// "bind source path does not exist" on a cold boot (#972, #971).
const COMPOSE_OVERLAY: &str = r"# docker-compose.opscontrol.yml — LAUNCHER-MANAGED runtime overlay (ADR-0006).
# Do NOT hand-edit. The launcher rewrites this file on every `decepticon start`
# (cmd/infracontrol/supervisor.go:writeComposeOverlay) so any manual edits are
# erased on the next boot.
#
# DECEPTICON_OPSCONTROL_SOCK_HOST is REQUIRED at compose interpolation
# time. There is no '/dev/null' fallback: a missing socket path means
# the daemon wiring is broken, and we'd rather fail at boot than mount
# a character device into the container and surface ECONNREFUSED
# mid-engagement. EnsureRunning (and compose.go's ArgsFor) only attach
# this overlay once the env var is exported and non-empty, so that
# guarantee lives at the call site, not in the mount syntax below.

services:
  langgraph:
    volumes:
      - ${DECEPTICON_OPSCONTROL_SOCK_HOST}:/var/run/decepticon-ops.sock
";

pub(super) fn write_compose_overlay() -> Result<(), Error> {
    let target = config::decepticon_home().join("docker-compose.opscontrol.yml");
    write_file(target, COMPOSE_OVERLAY.as_bytes(), 0o644)
}

/// Makes sure the daemon listens before `compose up`, and returns the socket
/// path for the caller to export to compose. Repeated calls are safe.
///
/// An installed service is started when it is inactive. Without one the launcher
/// spawns the daemon itself.
pub fn ensure_running() -> Result<PathBuf, Error> {
    ensure_running_with(&available_manager())
}

/// The host's service manager if it can act, or `None`.
fn available_manager() -> ServiceManager {
    let manager = detect_service_manager();
    if manager.available() {
        manager
    } else {
        ServiceManager::None
    }
}

pub(super) fn ensure_running_with(manager: &ServiceManager) -> Result<PathBuf, Error> {
    ensure_run_dir()?;
    // Compose attaches the overlay only when the file exists, so it is written
    // before the daemon starts.
    write_compose_overlay().map_err(|error| error.wrap("infracontrol: write compose overlay"))?;
    let socket_path = host_socket_path();
    if manager.installed()? {
        start_managed(manager, &socket_path)?;
    } else {
        ensure_spawned(&socket_path)?;
    }
    Ok(socket_path)
}

fn start_managed(manager: &ServiceManager, socket_path: &Path) -> Result<(), Error> {
    if !managed_run_dir_matches(manager)? {
        return Err(Error::new(
            "infracontrol: managed service run directory differs from \
             DECEPTICON_OPSCONTROL_RUN_DIR; run `decepticon infracontrol install` to update the \
             service",
        ));
    }
    if !manager.active() {
        manager.start()?;
    }
    wait_for_socket(socket_path, DAEMON_TIMEOUT).map_err(|error| {
        Error::new(format!(
            "infracontrol: managed service did not bind socket: {error} \
             (check `decepticon infracontrol status`)"
        ))
    })
}

/// Called by `decepticon stop` after `compose down`. An installed service stays
/// up across launcher sessions; a spawned daemon is terminated.
pub fn stop() -> Result<(), Error> {
    stop_with(&available_manager())
}

pub(super) fn stop_with(manager: &ServiceManager) -> Result<(), Error> {
    if manager.installed()? {
        return Ok(());
    }
    let (pid, true) = read_pid() else {
        return Ok(());
    };
    terminate_daemon(pid).map_err(|error| {
        Error::new(format!(
            "infracontrol: signal daemon: {}",
            errno_text(&error)
        ))
    })?;
    let deadline = Instant::now() + DAEMON_TIMEOUT;
    while Instant::now() < deadline {
        if !read_pid().1 {
            drop(std::fs::remove_file(host_socket_path()));
            return Ok(());
        }
        std::thread::sleep(POLL);
    }
    Err(Error::new("infracontrol: daemon did not exit within 5s"))
}

fn ensure_spawned(socket_path: &Path) -> Result<(), Error> {
    if let (pid, true) = read_pid() {
        if is_socket(socket_path) {
            return Ok(());
        }
        // Alive without a socket is broken: replace it, whatever the outcome.
        drop(terminate_daemon(pid));
        drop(std::fs::remove_file(pid_file_path()));
    }
    let binary = own_executable()
        .map_err(|error| Error::new(format!("infracontrol: locate self: {error}")))?;
    spawn_daemon(&binary)?;
    wait_for_socket(socket_path, DAEMON_TIMEOUT).map_err(|error| {
        Error::new(format!(
            "infracontrol: launcher-spawn daemon failed to bind socket: {error} (see {})",
            daemon_log_path().display()
        ))
    })
}

/// Starts a daemon that outlives this launcher.
pub(super) fn spawn_daemon(binary: &Path) -> Result<(), Error> {
    let mut command = Command::new(binary);
    command
        .args(["infracontrol", "daemon"])
        .env("DECEPTICON_OPSCONTROL_CHILD", "1")
        .stdin(Stdio::null());
    let logs = open_daemon_log().and_then(|log| Ok((log.try_clone()?, log)));
    match logs {
        Ok((stdout, stderr)) => command.stdout(stdout).stderr(stderr),
        Err(_) => command.stdout(Stdio::null()).stderr(Stdio::null()),
    };
    set_detached(&mut command);
    command.spawn().map(drop).map_err(|error| {
        Error::new(format!(
            "infracontrol: spawn daemon: fork/exec {}: {}",
            binary.display(),
            errno_text(&error)
        ))
    })
}

fn open_daemon_log() -> std::io::Result<File> {
    let mut options = File::options();
    options.append(true).create(true);
    set_create_mode(&mut options, 0o600);
    options.open(daemon_log_path())
}

pub(super) fn wait_for_socket(path: &Path, timeout: Duration) -> Result<(), Error> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if is_socket(path) {
            return Ok(());
        }
        std::thread::sleep(POLL);
    }
    Err(Error::new(format!(
        "socket {} did not appear within {}s",
        path.display(),
        timeout.as_secs()
    )))
}

/// The recorded PID and whether that process is alive. An unreadable file means
/// that there is no daemon.
pub(super) fn read_pid() -> (i32, bool) {
    let Ok(raw) = std::fs::read(pid_file_path()) else {
        return (0, false);
    };
    match String::from_utf8_lossy(&raw).trim().parse::<i32>() {
        Ok(pid) if pid > 0 => (pid, process_alive(pid)),
        _ => (0, false),
    }
}

fn daemon_log_path() -> PathBuf {
    let mut path = pid_file_path().into_os_string();
    path.push(".log");
    path.into()
}
