//! A one-shot snapshot of the host, which `decepticon onboard` shows before it
//! asks for credentials.

use std::path::Path;

use super::go::{self, Command, Context};
use super::{goarch, goos, is_wsl};
use crate::internal::runtime::{self, Runtime};

const OS_RELEASE_PATH: &str = "/etc/os-release";

#[derive(Debug, Clone, Default)]
pub struct SystemInfo {
    pub os: String,
    pub arch: String,
    /// The Linux distribution's name; empty elsewhere.
    pub distro: String,
    pub is_wsl: bool,
    pub runtime: Runtime,
    /// Why no container engine was selected.
    pub runtime_error: Option<go::Error>,
    /// The selected engine's Compose command works.
    pub compose_available: bool,
}

/// `PRETTY_NAME` from `/etc/os-release`, or `""`.
pub fn linux_distro() -> String {
    linux_distro_at(Path::new(OS_RELEASE_PATH))
}

pub(super) fn linux_distro_at(os_release: &Path) -> String {
    if goos() != "linux" {
        return String::new();
    }
    let Ok(data) = std::fs::read(os_release) else {
        return String::new();
    };
    String::from_utf8_lossy(&data)
        .split('\n')
        .find_map(|line| line.trim().strip_prefix("PRETTY_NAME="))
        .map(|name| name.trim_matches('"').to_string())
        .unwrap_or_default()
}

/// Probes the host once. A missing engine or Compose provider is part of the
/// snapshot, so onboarding can show a hint for it.
pub fn detect() -> SystemInfo {
    detect_with(runtime::detect, compose_probe)
}

pub(super) fn detect_with(
    detect_runtime: impl FnOnce() -> go::Result<Runtime>,
    compose_probe: impl FnOnce(&Runtime) -> bool,
) -> SystemInfo {
    let mut info = SystemInfo {
        os: goos().to_string(),
        arch: goarch().to_string(),
        distro: linux_distro(),
        is_wsl: is_wsl(),
        ..SystemInfo::default()
    };
    match detect_runtime() {
        Ok(runtime) => {
            info.compose_available = compose_probe(&runtime);
            info.runtime = runtime;
        }
        Err(err) => info.runtime_error = Some(err),
    }
    info
}

pub(super) fn compose_probe(runtime: &Runtime) -> bool {
    let mut args = runtime.compose_args.clone();
    args.push("version".to_string());
    Command::new(&runtime.bin, &args)
        .env(runtime.apply(go::environ()))
        .run(&Context::background())
        .is_ok()
}

impl SystemInfo {
    /// The operating system's name for display.
    pub fn os_label(&self) -> &str {
        match self.os.as_str() {
            "windows" => "Windows",
            "darwin" => "macOS",
            "linux" if self.distro.is_empty() => "Linux",
            "linux" => &self.distro,
            other => other,
        }
    }

    /// Whether the host can run the stack right now.
    pub fn ready(&self) -> bool {
        self.runtime_error.is_none() && !self.runtime.bin.is_empty() && self.compose_available
    }

    /// Why the selected container engine cannot run Compose; empty when it can.
    pub fn runtime_hint(&self) -> String {
        if self.ready() {
            return String::new();
        }
        if let Some(err) = &self.runtime_error {
            return self.engine_error_hint(err);
        }
        if self.runtime.bin.is_empty() {
            return match self.os.as_str() {
                "windows" | "darwin" => {
                    "Install Docker Desktop or Podman Desktop to run Decepticon."
                }
                _ => "Install Docker Engine, Podman, or nerdctl to run Decepticon.",
            }
            .to_string();
        }
        match self.runtime.name.as_str() {
            "docker" => "Docker Compose v2 is missing — install the compose plugin: https://docs.docker.com/compose/install/".to_string(),
            "podman" => "Podman Compose is unavailable — install a Compose provider or podman-compose.".to_string(),
            name => format!("{name} Compose is unavailable — install or enable its Compose provider."),
        }
    }

    fn engine_error_hint(&self, err: &go::Error) -> String {
        if go::look_path("docker").is_err() || go::look_path("podman").is_ok() {
            return format!(
                "Container runtime unavailable: {err}. Install or start Docker, Podman, or nerdctl."
            );
        }
        if self.os == "linux" && !self.is_wsl {
            return "Docker is installed but the daemon is not running — start it with: sudo systemctl start docker".to_string();
        }
        "Docker is installed but not running — start Docker Desktop, then re-run onboarding."
            .to_string()
    }
}
