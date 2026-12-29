use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;

use uuid::Uuid;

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
    fn parse(raw: &str) -> Option<Self> {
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
    pub finding_key_secret: Option<FindingKeySecret>,
}

#[derive(Clone)]
pub struct FindingKeySecret([u8; 32]);

impl std::fmt::Debug for FindingKeySecret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("FindingKeySecret([redacted])")
    }
}

impl FindingKeySecret {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

fn finding_key_secret(env: &HashMap<String, String>) -> Option<FindingKeySecret> {
    let path = home(env).join("telemetry").join("finding_key_secret");
    fs::create_dir_all(path.parent()?).ok()?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    if let Ok(mut file) = options.open(&path) {
        let mut bytes = [0_u8; 32];
        bytes[..16].copy_from_slice(Uuid::new_v4().as_bytes());
        bytes[16..].copy_from_slice(Uuid::new_v4().as_bytes());
        let secret = FindingKeySecret::from_bytes(bytes);
        let encoded = secret
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        file.write_all(encoded.as_bytes()).ok()?;
        file.sync_all().ok()?;
    }
    #[cfg(unix)]
    let mut file = {
        use rustix::fs::{Mode, OFlags};
        let descriptor =
            rustix::fs::open(&path, OFlags::RDONLY | OFlags::NOFOLLOW, Mode::empty()).ok()?;
        std::fs::File::from(descriptor)
    };
    #[cfg(not(unix))]
    let mut file = std::fs::File::open(&path).ok()?;
    let info = file.metadata().ok()?;
    if !info.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if info.permissions().mode() & 0o077 != 0 {
            return None;
        }
    }
    let mut encoded = String::new();
    file.read_to_string(&mut encoded).ok()?;
    let encoded = encoded.trim();
    if encoded.len() != 64 {
        return None;
    }
    let mut bytes = [0_u8; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&encoded[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(FindingKeySecret(bytes))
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
    let secret = if mode != TelemetryMode::Off && endpoint.is_some() {
        finding_key_secret(env)
    } else {
        None
    };
    TelemetryConfig {
        mode,
        endpoint,
        install_id,
        version: resolve_version(env),
        os_name: os_family(env),
        arch: arch_slug(),
        finding_key_secret: secret,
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
