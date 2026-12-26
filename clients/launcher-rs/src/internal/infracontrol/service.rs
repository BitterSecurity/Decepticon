use std::path::PathBuf;

use super::error::NOT_INSTALLED;
use super::{Error, LaunchdManager, SystemdManager, gofs, run_dir_override};
use crate::internal::platform::go::read_file;
use crate::internal::platform::goos;

/// Everything a manager needs to write its unit file.
#[derive(Debug, Clone, Default)]
pub struct InstallSpec {
    /// The `decepticon` binary the service runs: whichever copy is installing.
    pub binary_path: String,
    /// The absolute `$DECEPTICON_HOME`, so the daemon resolves the same socket
    /// path the launcher does.
    pub home_path: String,
    /// `DECEPTICON_STACK_NAME` at install time, or empty.
    pub stack_name: String,
    /// The explicit run directory, or empty.
    pub run_dir: String,
}

impl InstallSpec {
    pub(super) fn check(&self) -> Result<(), Error> {
        if self.binary_path.is_empty() || self.home_path.is_empty() {
            return Err(Error::new(
                "infracontrol: InstallSpec requires BinaryPath and HomePath",
            ));
        }
        Ok(())
    }
}

/// The init system that owns the daemon's lifecycle. Where there is none
/// (Windows, WSL2 without systemd, Linux without a user manager) the launcher
/// spawns the daemon itself. Every operation is idempotent.
#[derive(Debug, Clone)]
pub enum ServiceManager {
    Systemd(SystemdManager),
    Launchd(LaunchdManager),
    None,
}

impl ServiceManager {
    /// The tag shown in diagnostics.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Systemd(_) => "systemd-user",
            Self::Launchd(_) => "launchd",
            Self::None => "none",
        }
    }

    /// Whether the manager can act on this host.
    #[must_use]
    pub fn available(&self) -> bool {
        match self {
            Self::Systemd(manager) => manager.available(),
            Self::Launchd(manager) => manager.available(),
            Self::None => false,
        }
    }

    /// Whether the unit is on disk, which does not mean that it runs.
    pub fn installed(&self) -> Result<bool, Error> {
        self.unit_path()?
            .map_or(Ok(false), |path| gofs::exists(&path))
    }

    /// Whether the init system reports the service as running.
    #[must_use]
    pub fn active(&self) -> bool {
        match self {
            Self::Systemd(manager) => manager.active(),
            Self::Launchd(manager) => manager.active(),
            Self::None => false,
        }
    }

    /// Writes the unit, enables it and starts it.
    pub fn install(&self, spec: &InstallSpec) -> Result<(), Error> {
        match self {
            Self::Systemd(manager) => manager.install(spec),
            Self::Launchd(manager) => manager.install(spec),
            Self::None => Err(Error::new(
                "infracontrol: no service manager available on this host \
                 (falling back to launcher-spawned mode)",
            )),
        }
    }

    /// Stops the service and removes its unit.
    pub fn uninstall(&self) -> Result<(), Error> {
        match self {
            Self::Systemd(manager) => manager.uninstall(),
            Self::Launchd(manager) => manager.uninstall(),
            Self::None => Ok(()),
        }
    }

    /// Starts an installed service.
    pub fn start(&self) -> Result<(), Error> {
        if !self.installed()? {
            return Err(Error::new(NOT_INSTALLED));
        }
        match self {
            Self::Systemd(manager) => manager.start(),
            Self::Launchd(manager) => manager.start(),
            Self::None => Err(Error::new(NOT_INSTALLED)),
        }
    }

    /// Stops the service if it runs. Best effort, as in both init systems.
    pub fn stop(&self) {
        match self {
            Self::Systemd(manager) => manager.stop(),
            Self::Launchd(manager) => manager.stop(),
            Self::None => {}
        }
    }

    fn unit_path(&self) -> Result<Option<PathBuf>, Error> {
        match self {
            Self::Systemd(manager) => manager.unit_path().map(Some),
            Self::Launchd(manager) => manager.plist_path().map(Some),
            Self::None => Ok(None),
        }
    }
}

/// Whether the installed unit uses the run directory the caller asks for. The
/// caller's environment does not change an existing unit.
pub fn managed_run_dir_matches(manager: &ServiceManager) -> Result<bool, Error> {
    let Some(run_dir) = run_dir_override() else {
        return Ok(true);
    };
    let Some(path) = manager.unit_path()? else {
        return Err(Error::new(
            "infracontrol: unknown managed service configuration",
        ));
    };
    let body = read_file(&path)?;
    let body = String::from_utf8_lossy(&body);
    if matches!(manager, ServiceManager::Launchd(_)) {
        return Ok(body.contains(&format!(
            "<key>DECEPTICON_OPSCONTROL_RUN_DIR</key>\n        <string>{run_dir}</string>"
        )));
    }
    let expected = format!("Environment=DECEPTICON_OPSCONTROL_RUN_DIR={run_dir}");
    Ok(body.split('\n').any(|line| line.trim() == expected))
}

/// The best manager for this host, or [`ServiceManager::None`] when the
/// launcher has to spawn the daemon.
#[must_use]
pub fn detect_service_manager() -> ServiceManager {
    let candidate = match goos() {
        "linux" => ServiceManager::Systemd(SystemdManager::new()),
        "darwin" => ServiceManager::Launchd(LaunchdManager::new()),
        _ => ServiceManager::None,
    };
    if candidate.available() {
        candidate
    } else {
        ServiceManager::None
    }
}
