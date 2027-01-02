mod consent;
mod identity;
mod secret;

pub use consent::TelemetryMode;
pub use secret::FindingKeySecret;

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

const OS_FAMILIES: &[&str] = &["linux", "darwin", "windows"];
const NIL_INSTALL_ID: &str = "00000000-0000-0000-0000-000000000000";
/// `<root VERSION>-dev`; kept in sync by tests/test_dev_version_sources.py.
pub const DEV_VERSION: &str = "2.2.2-dev";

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

impl TelemetryConfig {
    pub fn enabled(&self) -> bool {
        self.mode != TelemetryMode::Off && self.endpoint.as_ref().is_some_and(|url| !url.is_empty())
    }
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

fn is_opted_out(env: &HashMap<String, String>) -> bool {
    // Only a definite absence allows collection. A dangling marker or
    // inaccessible settings directory must not be mistaken for consent.
    let marker = home(env).join("telemetry/opt_out");
    !matches!(marker.symlink_metadata(), Err(err) if err.kind() == std::io::ErrorKind::NotFound)
}

fn persisted_mode(env: &HashMap<String, String>) -> Option<TelemetryMode> {
    use std::io::Read;
    const MAX_MODE_BYTES: u64 = 64;
    let file = open_regular(&home(env).join("telemetry/mode"))?;
    let mut raw = String::new();
    file.take(MAX_MODE_BYTES + 1)
        .read_to_string(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_MODE_BYTES {
        return None;
    }
    TelemetryMode::parse(&raw)
}

pub fn process_env() -> HashMap<String, String> {
    std::env::vars().collect()
}

pub fn resolve_config(env: &HashMap<String, String>) -> TelemetryConfig {
    let mode = if is_opted_out(env) {
        TelemetryMode::Off
    } else {
        consent::preference(env)
            .or_else(|| persisted_mode(env))
            .unwrap_or(TelemetryMode::Off)
    };
    let endpoint = env
        .get("DECEPTICON_TELEMETRY_ENDPOINT")
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let install_id = if mode != TelemetryMode::Off && endpoint.is_some() {
        identity::load(&home(env).join("telemetry"))
    } else {
        NIL_INSTALL_ID.to_owned()
    };
    let secret = if mode != TelemetryMode::Off && endpoint.is_some() {
        secret::load(&home(env).join("telemetry"))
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

/// Read settings only from regular files. Opening a FIFO must not wait for a writer.
fn open_regular(path: &std::path::Path) -> Option<fs::File> {
    use std::fs::File;
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags};
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        File::from(rustix::fs::open(path, flags, Mode::empty()).ok()?)
    };
    #[cfg(not(unix))]
    let file = {
        if !path.symlink_metadata().ok()?.is_file() {
            return None;
        }
        File::open(path).ok()?
    };
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    Some(file)
}

#[cfg(test)]
mod preference_tests {
    use super::*;

    fn settings(root: &std::path::Path) -> HashMap<String, String> {
        fs::create_dir(root.join("telemetry")).unwrap();
        HashMap::from([
            ("DECEPTICON_HOME".into(), root.to_str().unwrap().to_owned()),
            (
                "DECEPTICON_TELEMETRY_ENDPOINT".into(),
                "https://example.invalid".into(),
            ),
        ])
    }

    #[test]
    fn explicit_preferences_precede_saved_modes_but_not_opt_out() {
        let root = tempfile::tempdir().unwrap();
        let mut env = settings(root.path());
        let dir = root.path().join("telemetry");
        fs::write(dir.join("mode"), " Research\r\n").unwrap();
        assert_eq!(persisted_mode(&env), Some(TelemetryMode::Basic));
        for raw in ["off", "unknown"] {
            env.insert("DECEPTICON_TELEMETRY".into(), raw.into());
            assert!(!resolve_config(&env).enabled());
        }
        env.insert("DECEPTICON_TELEMETRY".into(), "basic".into());
        for key in ["DO_NOT_TRACK", "BENCHMARK_MODE"] {
            env.insert(key.into(), " YES ".into());
            assert!(!resolve_config(&env).enabled());
            env.remove(key);
        }
        fs::write(dir.join("opt_out"), "").unwrap();
        assert!(!resolve_config(&env).enabled());
        assert!(!dir.join("install_id").exists());
        assert!(!dir.join("finding_key_secret").exists());
    }

    #[cfg(unix)]
    #[test]
    fn unidentified_marker_status_disables_collection() {
        let root = tempfile::tempdir().unwrap();
        let mut env = settings(root.path());
        env.insert("DECEPTICON_TELEMETRY".into(), "basic".into());
        let dir = root.path().join("telemetry");
        fs::remove_dir(&dir).unwrap();
        fs::write(&dir, "not a settings directory").unwrap();
        assert!(!resolve_config(&env).enabled());
    }

    #[cfg(unix)]
    #[test]
    fn a_named_pipe_is_not_a_saved_preference() {
        use rustix::fs::{CWD, Mode, mkfifoat};
        let root = tempfile::tempdir().unwrap();
        let env = settings(root.path());
        mkfifoat(
            CWD,
            root.path().join("telemetry/mode"),
            Mode::RUSR | Mode::WUSR,
        )
        .unwrap();
        assert!(!resolve_config(&env).enabled());
    }

    #[test]
    fn oversized_modes_are_not_consent() {
        let root = tempfile::tempdir().unwrap();
        let env = settings(root.path());
        let path = root.path().join("telemetry/mode");
        let raw = format!("basic{}", " ".repeat(8192));
        fs::write(&path, &raw).unwrap();
        assert_eq!(persisted_mode(&env), None);
        assert_eq!(fs::read_to_string(path).unwrap(), raw);
    }

    #[cfg(unix)]
    #[test]
    fn linked_modes_cannot_enable_collection() {
        let root = tempfile::tempdir().unwrap();
        let env = settings(root.path());
        let target = root.path().join("choice");
        fs::write(&target, "basic").unwrap();
        std::os::unix::fs::symlink(&target, root.path().join("telemetry/mode")).unwrap();
        assert_eq!(persisted_mode(&env), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_opt_out_marker_still_disables_collection() {
        let root = tempfile::tempdir().unwrap();
        let mut env = settings(root.path());
        env.insert("DECEPTICON_TELEMETRY".into(), "basic".into());
        std::os::unix::fs::symlink("missing", root.path().join("telemetry/opt_out")).unwrap();
        assert!(is_opted_out(&env));
        assert!(!resolve_config(&env).enabled());
    }
}
