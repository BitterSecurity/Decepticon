use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::reporting::export::{ExportError, mkdir_p, os_error};

const TRUTHY: &[&str] = &["1", "true", "yes", "on"];
const OS_FAMILIES: &[&str] = &["linux", "darwin", "windows"];
const NIL_INSTALL_ID: &str = "00000000-0000-0000-0000-000000000000";
/// `<root VERSION>-dev`; kept in sync by tests/test_dev_version_sources.py.
pub const DEV_VERSION: &str = "2.2.2-dev";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TelemetryMode {
    Off,
    Basic,
}

impl TelemetryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Basic => "basic",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "basic" | "research" => Some(Self::Basic),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct TelemetryConfig {
    pub mode: TelemetryMode,
    pub endpoint: Option<String>,
    pub install_id: String,
    pub version: String,
    pub os_name: String,
    pub arch: String,
}

impl TelemetryConfig {
    pub fn enabled(&self) -> bool {
        self.mode != TelemetryMode::Off && self.endpoint.as_ref().is_some_and(|url| !url.is_empty())
    }
}

fn truthy(raw: Option<&str>) -> bool {
    raw.is_some_and(|value| TRUTHY.contains(&value.trim().to_ascii_lowercase().as_str()))
}

fn home(env: &HashMap<String, String>) -> PathBuf {
    PathBuf::from(
        env.get("DECEPTICON_HOME")
            .map(String::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or("~/.decepticon"),
    )
    .expand_home()
}

trait ExpandHome {
    fn expand_home(self) -> PathBuf;
}

impl ExpandHome for PathBuf {
    fn expand_home(self) -> PathBuf {
        let text = self.to_string_lossy();
        if let Some(rest) = text.strip_prefix("~/")
            && let Some(home) = std::env::var_os("HOME")
        {
            return PathBuf::from(home).join(rest);
        }
        if text == "~"
            && let Some(home) = std::env::var_os("HOME")
        {
            return PathBuf::from(home);
        }
        self
    }
}

fn opt_out_marker(env: &HashMap<String, String>) -> PathBuf {
    home(env).join("telemetry").join("opt_out")
}

fn mode_file(env: &HashMap<String, String>) -> PathBuf {
    home(env).join("telemetry").join("mode")
}

pub fn is_opted_out(env: &HashMap<String, String>) -> bool {
    opt_out_marker(env).exists()
}

pub fn persisted_mode(env: &HashMap<String, String>) -> Option<TelemetryMode> {
    let raw = fs::read_to_string(mode_file(env)).ok()?;
    TelemetryMode::parse(&raw)
}

fn write_state(path: &Path, text: &str) -> Result<(), ExportError> {
    if let Some(parent) = path.parent() {
        mkdir_p(parent)?;
    }
    fs::write(path, text).map_err(|error| os_error(path, error))
}

fn remove_if_present(path: &Path) -> Result<(), ExportError> {
    if path.exists() {
        fs::remove_file(path).map_err(|error| os_error(path, error))?;
    }
    Ok(())
}

/// Saves an explicit consent choice. `Off` leaves the opt-out marker and no
/// mode; `Basic` leaves the mode and no marker.
pub(crate) fn set_persisted_mode(
    mode: TelemetryMode,
    env: &HashMap<String, String>,
) -> Result<(), ExportError> {
    let (marker, file) = (opt_out_marker(env), mode_file(env));
    match mode {
        TelemetryMode::Off => {
            write_state(&marker, "opted out\n")?;
            remove_if_present(&file)
        }
        TelemetryMode::Basic => {
            remove_if_present(&marker)?;
            write_state(&file, mode.as_str())
        }
    }
}

pub fn resolve_mode(env: &HashMap<String, String>) -> TelemetryMode {
    if truthy(env.get("DO_NOT_TRACK").map(String::as_str)) {
        return TelemetryMode::Off;
    }
    let raw = env
        .get("DECEPTICON_TELEMETRY")
        .map(String::as_str)
        .unwrap_or("off");
    TelemetryMode::parse(raw).unwrap_or(TelemetryMode::Off)
}

pub fn install_id(env: &HashMap<String, String>) -> String {
    let path = home(env).join("telemetry").join("install_id");
    if let Ok(existing) = fs::read_to_string(&path) {
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    let new_id = Uuid::new_v4().to_string();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if fs::write(&path, &new_id).is_err() {
        return Uuid::new_v4().to_string();
    }
    new_id
}

pub fn process_env() -> HashMap<String, String> {
    std::env::vars().collect()
}

pub fn resolve_config(env: &HashMap<String, String>) -> TelemetryConfig {
    let mode = if truthy(env.get("DO_NOT_TRACK").map(String::as_str))
        || truthy(env.get("BENCHMARK_MODE").map(String::as_str))
        || is_opted_out(env)
    {
        TelemetryMode::Off
    } else if env
        .get("DECEPTICON_TELEMETRY")
        .is_some_and(|value| !value.trim().is_empty())
    {
        resolve_mode(env)
    } else {
        persisted_mode(env).unwrap_or(TelemetryMode::Off)
    };
    let endpoint = env
        .get("DECEPTICON_TELEMETRY_ENDPOINT")
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let install_id = if mode != TelemetryMode::Off && endpoint.is_some() {
        install_id(env)
    } else {
        NIL_INSTALL_ID.to_owned()
    };
    TelemetryConfig {
        mode,
        endpoint,
        install_id,
        version: resolve_version(env),
        os_name: os_family(env),
        arch: arch_slug(),
    }
}

fn os_family(env: &HashMap<String, String>) -> String {
    let raw = env
        .get("DECEPTICON_HOST_OS")
        .map(|value| value.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if OS_FAMILIES.contains(&raw.as_str()) {
        return raw;
    }
    match std::env::consts::OS {
        "macos" => "darwin".into(),
        "windows" => "windows".into(),
        _ => "linux".into(),
    }
}

fn arch_slug() -> String {
    let raw = std::env::consts::ARCH.to_ascii_lowercase();
    let ok = raw
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_alphanumeric())
        && raw.len() <= 64
        && raw
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'));
    if ok { raw } else { String::new() }
}

fn normalize_version(raw: &str) -> Option<String> {
    let value = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    match value.to_ascii_lowercase().as_str() {
        "" | "0.0.0" | "dev" | "latest" => None,
        // PEP 440 dev form from Python package metadata.
        _ => match value.strip_suffix(".dev0") {
            Some(base) => Some(format!("{base}-dev")),
            None => Some(value.to_owned()),
        },
    }
}

fn resolve_version(env: &HashMap<String, String>) -> String {
    match env.get("DECEPTICON_VERSION") {
        Some(value) => normalize_version(value).unwrap_or_else(|| DEV_VERSION.into()),
        None => normalize_version(env!("CARGO_PKG_VERSION")).unwrap_or_else(|| DEV_VERSION.into()),
    }
}
