use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::internal::infracontrol::{
    InstallSpec, ServiceManager, detect_service_manager, ensure_run_dir, host_socket_path,
    is_socket, run_dir_override, service_unit_name, stack_name,
};
use crate::internal::platform::go::{Error, errno_text, mkdir_all};
use crate::internal::{config, ui};

const ACTIVE_TIMEOUT: Duration = Duration::from_secs(10);
const ACTIVE_POLL: Duration = Duration::from_millis(200);

/// `decepticon infracontrol install`, also run by the onboarding wizard.
///
/// A repeated install rewrites the unit, so an upgraded launcher updates the
/// binary path. A host without a service manager only gets a note, because the
/// launcher can spawn the daemon itself.
pub fn ensure_installed() -> Result<(), Error> {
    let manager = detect_service_manager();
    if !manager.available() {
        ui::warning(
            "No supported service manager on this host (looked for systemd-user, launchd).",
        );
        ui::info(
            "infracontrol will use the launcher-spawn path automatically. No install action required.",
        );
        return Ok(());
    }
    install(&manager, ACTIVE_TIMEOUT)
}

pub(super) fn install(manager: &ServiceManager, timeout: Duration) -> Result<(), Error> {
    let binary = own_executable()
        .map_err(|error| Error::new(format!("infracontrol: resolve binary path: {error}")))?;
    // systemd's ReadWritePaths= refuses a path that does not exist yet.
    let home = config::decepticon_home();
    mkdir_all(&home, 0o700).map_err(|error| error.wrap("infracontrol: pre-create home"))?;
    ensure_run_dir().map_err(|error| error.wrap("infracontrol: pre-create run dir"))?;
    let spec = InstallSpec {
        binary_path: binary.to_string_lossy().into_owned(),
        home_path: home.to_string_lossy().into_owned(),
        stack_name: stack_name(),
        run_dir: run_dir_override().unwrap_or_default(),
    };
    ui::info(&format!(
        "Installing infracontrol via {} (unit={})...",
        manager.name(),
        service_unit_name()
    ));
    manager.install(&spec)?;
    wait_for_active(manager, timeout)?;
    ui::success(&format!(
        "infracontrol service is active. Socket: {}",
        host_socket_path().display()
    ));
    Ok(())
}

/// Waits until the service is active and its socket exists. `active` alone
/// proves nothing: a crash-looping unit passes through that state without ever
/// binding, and the socket is what the agent uses.
pub(super) fn wait_for_active(manager: &ServiceManager, timeout: Duration) -> Result<(), Error> {
    let deadline = Instant::now() + timeout;
    let socket_path = host_socket_path();
    while Instant::now() < deadline {
        if manager.active() && is_socket(&socket_path) {
            return Ok(());
        }
        std::thread::sleep(ACTIVE_POLL);
    }
    Err(Error::new(format!(
        "infracontrol: service did not reach active+socket-ready within {}s; \
         check `journalctl --user -u {}` or `launchctl print` output",
        timeout.as_secs(),
        service_unit_name()
    )))
}

/// Go's `os.Executable`. Linux marks a replaced binary as deleted; its path is
/// still the one to use after an update.
pub(super) fn own_executable() -> Result<PathBuf, String> {
    let path = std::env::current_exe().map_err(|error| errno_text(&error))?;
    let stripped = path
        .to_str()
        .and_then(|text| text.strip_suffix(" (deleted)"))
        .map(PathBuf::from);
    Ok(match stripped {
        Some(stripped) if cfg!(target_os = "linux") => stripped,
        _ => path,
    })
}
