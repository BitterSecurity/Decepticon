//! Port of `clients/launcher/cmd/infracontrol`: the `decepticon infracontrol`
//! command tree.
//!
//! ADR-0006 §1' makes a host daemon the only process that touches the docker
//! socket. It is part of the launcher binary, so there is one artifact to ship.

use clap::{Arg, ArgMatches, Command};

use crate::internal::infracontrol::DockerComposeBackend;
use crate::internal::platform::go::Error;

mod daemon;
mod install;
#[cfg_attr(unix, path = "infracontrol/supervisor_unix.rs")]
#[cfg_attr(windows, path = "infracontrol/supervisor_windows.rs")]
mod process;
mod status;
mod supervisor;
mod uninstall;

pub use install::ensure_installed;
pub use supervisor::{ensure_running, stop};

const LONG: &str = "infracontrol owns the docker socket on behalf of the agent so the
orchestrator can spawn domain-specific workloads (BHCE for AD,
Sliver C2 for post-exploit, etc.) at runtime rather than booting
the entire stack up front.

The daemon HTTP API is reachable only over a Unix domain socket
bind-mounted into the langgraph container. See
docs/adr/0006-agent-driven-container-lifecycle.md.";

const DAEMON_LONG: &str = "Runs the infracontrol HTTP server on the Unix domain socket at
$DECEPTICON_HOME/run/ops.sock. Intended to be supervised by
`decepticon start` (which spawns it detached and writes the
PID file). Operators can also invoke it directly for debugging:

    DECEPTICON_HOME=/tmp/dogfood decepticon infracontrol daemon

ADR-0006 §1' is the authoritative spec.";

const INSTALL_LONG: &str = "Installs the infracontrol daemon as a systemd user unit (Linux,
including WSL2 with systemd=true) or a launchd LaunchAgent (macOS).

After install the daemon survives reboots, restarts automatically on
crash, and runs independently of the launcher — `decepticon start` /
`decepticon stop` only manage the compose stack, not the daemon.

When the host does not have a recognized init system (Windows, WSL2
without systemd, Linux without per-user systemd), this command exits
with an explanatory note and the launcher keeps using the legacy
\"spawn-as-child\" mode automatically.";

const UNINSTALL_LONG: &str = "Stops the service, removes the systemd unit / launchd plist, and
reloads the init system so a subsequent `decepticon infracontrol install`
starts from a clean state.

If the service was never installed via `decepticon infracontrol install`,
this command is a no-op.";

const STATUS_LONG: &str = "Shows three pieces of state operators usually need together:

  1. Service manager — systemd-user / launchd / none (= fallback)
  2. Service install + active status, when a manager is available
  3. Daemon /v1/health envelope, when the socket is reachable";

/// The command tree for the launcher's root command. Extra arguments of a
/// subcommand are accepted and ignored.
#[must_use]
pub fn command() -> Command {
    let subcommand = |name: &'static str, about: &'static str, long: &'static str| {
        Command::new(name)
            .about(about)
            .long_about(long)
            .arg(Arg::new("ignored").num_args(0..).hide(true))
    };
    Command::new("infracontrol")
        .alias("opscontrol")
        .about("Manage the agent-driven workload lifecycle daemon (ADR-0006)")
        .long_about(LONG)
        .allow_external_subcommands(true)
        .subcommand(subcommand(
            "daemon",
            "Run the infracontrol daemon in the foreground",
            DAEMON_LONG,
        ))
        .subcommand(subcommand(
            "install",
            "Install infracontrol as a managed background service",
            INSTALL_LONG,
        ))
        .subcommand(subcommand(
            "uninstall",
            "Remove the infracontrol managed service (reverts to launcher-spawn fallback)",
            UNINSTALL_LONG,
        ))
        .subcommand(subcommand(
            "status",
            "Report infracontrol service + daemon health",
            STATUS_LONG,
        ))
}

/// Runs the selected subcommand. Without a known one this prints the help and
/// succeeds.
pub fn run(matches: &ArgMatches) -> Result<(), Error> {
    match matches.subcommand_name() {
        Some("daemon") => daemon::run(DockerComposeBackend::new),
        Some("install") => ensure_installed(),
        Some("uninstall") => uninstall::run(),
        Some("status") => status::run(),
        _ => {
            print!("{}", command().render_long_help());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests;
