//! Port of `clients/launcher/internal/platform`: which host this is, and
//! whether it can run the container stack.

use std::path::Path;

pub mod go;
pub(crate) mod goaddr;
pub(crate) mod gojson;
pub(crate) mod gotime;
pub(crate) mod gourl;
pub mod http;
mod system;
#[cfg(test)]
pub mod testenv;
#[cfg(test)]
pub mod testserver;

pub use system::{SystemInfo, detect, linux_distro};

/// The kernel version file, which every WSL release marks with its name.
const PROC_VERSION_PATH: &str = "/proc/version";

/// Where WSL2 records the Windows host as the first name server.
const RESOLV_CONF_PATH: &str = "/etc/resolv.conf";

/// Go's name for the operating system.
pub fn goos() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    }
}

/// Go's name for the processor architecture.
pub fn goarch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        other => other,
    }
}

/// The telemetry OS family of this process, or `""` when it has none.
pub fn host_os_family() -> &'static str {
    host_os_family_for(goos())
}

/// Maps a GOOS value onto the telemetry allow-list.
pub fn host_os_family_for(goos: &str) -> &'static str {
    match goos {
        "linux" => "linux",
        "darwin" => "darwin",
        "windows" => "windows",
        _ => "",
    }
}

/// Whether the launcher runs inside the Windows Subsystem for Linux.
pub fn is_wsl() -> bool {
    is_wsl_at(Path::new(PROC_VERSION_PATH))
}

fn is_wsl_at(proc_version: &Path) -> bool {
    if goos() != "linux" {
        return false;
    }
    let Ok(data) = std::fs::read(proc_version) else {
        return false;
    };
    let version = String::from_utf8_lossy(&data).to_lowercase();
    version.contains("microsoft") || version.contains("wsl")
}

/// The address at which a WSL2 distribution reaches the Windows host under NAT
/// networking, or `""` when `/etc/resolv.conf` does not tell.
pub fn wsl_host_ip() -> String {
    wsl_host_ip_at(Path::new(RESOLV_CONF_PATH))
}

fn wsl_host_ip_at(resolv_conf: &Path) -> String {
    let Ok(data) = std::fs::read(resolv_conf) else {
        return String::new();
    };
    String::from_utf8_lossy(&data)
        .split('\n')
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            (fields.next() == Some("nameserver"))
                .then(|| fields.next())
                .flatten()
                .map(str::to_string)
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
