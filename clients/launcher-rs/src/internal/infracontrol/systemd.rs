use std::io::Write as _;
use std::path::{Path, PathBuf};

use super::error::{check_output, wrap};
use super::gofs;
use super::gostd::join;
use super::{Error, InstallSpec, service_unit_name};
use crate::internal::platform::go::{self, Command, Context, mkdir_all, user_home_dir, write_file};

/// The systemd user unit `~/.config/systemd/user/<unit>.service`.
///
/// A user unit, not a system one: the daemon runs as the operator, who has the
/// docker group membership, and it writes only to `$DECEPTICON_HOME`.
#[derive(Debug, Clone)]
pub struct SystemdManager {
    pub unit_name: String,
    /// The `systemctl` to run, looked up in `PATH`.
    pub systemctl: String,
}

impl Default for SystemdManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemdManager {
    #[must_use]
    pub fn new() -> Self {
        Self {
            unit_name: service_unit_name(),
            systemctl: "systemctl".to_owned(),
        }
    }

    fn service(&self) -> String {
        format!("{}.service", self.unit_name)
    }

    fn command(&self, args: &[&str]) -> Command {
        Command::new(&self.systemctl, &[&["--user"], args].concat())
    }

    fn run(&self, args: &[&str], what: &str) -> Result<(), Error> {
        let output = self.command(args).combined_output(&Context::background());
        check_output(&output, what)
    }

    /// For calls whose failure is expected when nothing is installed.
    fn succeeds(&self, args: &[&str]) -> bool {
        self.command(args).run(&Context::background()).is_ok()
    }

    /// Whether systemd is PID 1 and this process can reach its user manager.
    #[must_use]
    pub fn available(&self) -> bool {
        Path::new("/run/systemd/system").exists() && self.succeeds(&["--version"])
    }

    pub(super) fn unit_path(&self) -> Result<PathBuf, Error> {
        Ok(unit_dir()?.join(self.service()))
    }

    /// Only the exact answer `active` counts, so `activating` is not ready.
    #[must_use]
    pub fn active(&self) -> bool {
        let state = self
            .command(&["is-active", &self.service()])
            .output(&Context::background());
        state.result.is_ok() && String::from_utf8_lossy(&state.stdout).trim() == "active"
    }

    pub fn install(&self, spec: &InstallSpec) -> Result<(), Error> {
        spec.check()?;
        let was_active = self.active();
        let dir = unit_dir()?;
        mkdir_all(&dir, 0o755)
            .map_err(|error| wrap("infracontrol: create systemd user dir", error))?;
        // Drop-ins override the unit and outlive uninstall. One that points at a
        // deleted binary makes the daemon fail without any visible cause.
        let drop_in_removed =
            self.remove_stale_drop_ins(&dir.join(format!("{}.d", self.service())));
        write_file(
            dir.join(self.service()),
            self.render_unit(spec).as_bytes(),
            0o644,
        )
        .map_err(|error| wrap("infracontrol: write unit", error))?;
        self.load_unit(drop_in_removed, was_active)
    }

    fn load_unit(&self, drop_in_removed: bool, was_active: bool) -> Result<(), Error> {
        let service = self.service();
        self.run(&["daemon-reload"], "infracontrol: daemon-reload")?;
        if drop_in_removed {
            self.succeeds(&["reset-failed", &service]);
        }
        self.run(&["enable", "--now", &service], "infracontrol: enable --now")?;
        // `enable --now` leaves an active service alone, but a repeated install
        // must load the new environment and socket path.
        if was_active {
            self.run(
                &["restart", &service],
                "infracontrol: restart updated service",
            )?;
        }
        Ok(())
    }

    /// Deletes `*.conf` drop-ins whose `ExecStart=` names a binary that no longer
    /// exists, and reports whether it deleted any. Overrides for live binaries
    /// stay.
    pub fn remove_stale_drop_ins(&self, dir: &Path) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| !kind.is_dir()))
            .map(|entry| entry.path())
            .filter(|path| path.to_string_lossy().ends_with(".conf"))
            .collect();
        paths.sort();
        let mut removed = false;
        for path in paths {
            let Some(binary) = missing_exec_start(&path) else {
                continue;
            };
            // Only a notice: the drop-in goes either way.
            drop(writeln!(
                go::stderr(),
                "infracontrol: removing stale drop-in {} — ExecStart={binary} no longer exists",
                path.display()
            ));
            removed |= gofs::remove(&path).is_ok();
        }
        // An empty directory would reopen as a ghost in `systemctl edit`.
        // remove_dir refuses a directory that still has overrides in it.
        drop(std::fs::remove_dir(dir));
        removed
    }

    pub fn uninstall(&self) -> Result<(), Error> {
        self.succeeds(&["disable", "--now", &self.service()]);
        gofs::remove_if_present(&self.unit_path()?)
            .map_err(|error| wrap("infracontrol: remove unit file", error))?;
        self.succeeds(&["daemon-reload"]);
        Ok(())
    }

    pub(super) fn start(&self) -> Result<(), Error> {
        self.run(&["start", &self.service()], "infracontrol: systemctl start")
    }

    /// The unit file.
    ///
    /// - `WorkingDirectory` must be `$DECEPTICON_HOME`: compose mixes the working
    ///   directory into its config hash, and a different one makes the next `up`
    ///   recreate every container.
    /// - `EnvironmentFile` gives compose the launcher's interpolation values. The
    ///   `-` allows it to be missing.
    /// - `ProtectSystem=full`, not `strict`, because docker-cli reads /etc.
    /// - No `PrivateTmp`: it breaks installs whose binary is under /tmp.
    pub(super) fn render_unit(&self, spec: &InstallSpec) -> String {
        let mut stack_env = String::new();
        if !spec.stack_name.is_empty() {
            stack_env = format!("Environment=DECEPTICON_STACK_NAME={}\n", spec.stack_name);
        }
        let mut read_write_paths = spec.home_path.clone();
        if !spec.run_dir.is_empty() {
            stack_env.push_str(&format!(
                "Environment=DECEPTICON_OPSCONTROL_RUN_DIR={}\n",
                spec.run_dir
            ));
            read_write_paths.push_str(&format!(" {}", spec.run_dir));
        }
        format!(
            "[Unit]
Description=Decepticon infracontrol daemon (ADR-0006)
Documentation=https://github.com/BitterSecurity/Decepticon/blob/main/docs/adr/0006-agent-driven-container-lifecycle.md
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart={binary} infracontrol daemon
WorkingDirectory={home}
EnvironmentFile=-{home}/.env
Environment=DECEPTICON_HOME={home}
{stack_env}Restart=on-failure
RestartSec=5s
NoNewPrivileges=true
ProtectSystem=full
ProtectHome=read-only
ReadWritePaths={read_write_paths}
SyslogIdentifier={unit}

[Install]
WantedBy=default.target
",
            binary = spec.binary_path,
            home = spec.home_path,
            unit = self.unit_name,
        )
    }
}

fn unit_dir() -> Result<PathBuf, Error> {
    let home = user_home_dir().map_err(|error| wrap("infracontrol: resolve user home", error))?;
    Ok(join(home, [".config", "systemd", "user"]))
}

/// The first `ExecStart=` binary of a drop-in that does not exist.
fn missing_exec_start(path: &Path) -> Option<String> {
    let body = std::fs::read(path).ok()?;
    String::from_utf8_lossy(&body)
        .split('\n')
        .filter_map(|line| line.trim().strip_prefix("ExecStart="))
        // systemd accepts these modifiers before the path.
        .map(|value| value.trim_start_matches(['-', '@', ':', '+', '!']))
        .filter_map(|value| value.split_whitespace().next())
        .find(|binary| {
            std::fs::metadata(binary)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        })
        .map(str::to_owned)
}
