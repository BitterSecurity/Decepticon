mod client;
mod consent;
mod identity;
mod local_files;
mod secret;

pub use consent::{TelemetryMode, resolve_mode};
pub use secret::FindingKeySecret;

use local_files::LocalFiles;
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;

const NIL_INSTALL_ID: &str = "00000000-0000-0000-0000-000000000000";
/// `<root VERSION>-dev`; kept in sync by tests/test_dev_version_sources.py.
pub const DEV_VERSION: &str = "3.0.0-dev";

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

pub fn is_opted_out(env: &HashMap<String, String>) -> bool {
    match LocalFiles::open(&home(env), false) {
        Ok(Some(files)) => files.marker_exists(),
        Ok(None) => false,
        Err(_) => true,
    }
}

pub fn persisted_mode(env: &HashMap<String, String>) -> Option<TelemetryMode> {
    let files = LocalFiles::open(&home(env), false).ok()??;
    read_saved_mode(&files)
}

fn read_saved_mode(files: &LocalFiles) -> Option<TelemetryMode> {
    const MAX_MODE_BYTES: u64 = 64;
    let file = files.open_regular("mode")?;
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
    let endpoint = env
        .get("DECEPTICON_TELEMETRY_ENDPOINT")
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let (mode, install_id, secret) = resolve_local(env, endpoint.is_some());
    TelemetryConfig {
        mode,
        endpoint,
        install_id,
        version: client::resolve_version(env),
        os_name: client::os_family(env),
        arch: client::arch_slug(),
        finding_key_secret: secret,
    }
}

/// Resolve the consent, saved choice, identity, and secret through one settings
/// directory handle. A path rename after opening cannot change that boundary.
fn resolve_local(
    env: &HashMap<String, String>,
    has_endpoint: bool,
) -> (TelemetryMode, String, Option<FindingKeySecret>) {
    let off = || (TelemetryMode::Off, NIL_INSTALL_ID.to_owned(), None);
    let preference = consent::preference(env);
    if preference == Some(TelemetryMode::Off) {
        return off();
    }
    let root = home(env);
    let files = match LocalFiles::open(
        &root,
        preference == Some(TelemetryMode::Basic) && has_endpoint,
    ) {
        Ok(files) => files,
        Err(_) => return off(),
    };
    resolve_in_directory(preference, has_endpoint, files.as_ref())
}

fn resolve_in_directory(
    preference: Option<TelemetryMode>,
    has_endpoint: bool,
    files: Option<&LocalFiles>,
) -> (TelemetryMode, String, Option<FindingKeySecret>) {
    let off = || (TelemetryMode::Off, NIL_INSTALL_ID.to_owned(), None);
    if files.is_some_and(LocalFiles::marker_exists) {
        return off();
    }
    let mode = preference
        .or_else(|| files.and_then(read_saved_mode))
        .unwrap_or(TelemetryMode::Off);
    if mode == TelemetryMode::Off || !has_endpoint {
        return (mode, NIL_INSTALL_ID.to_owned(), None);
    }
    let Some(files) = files else {
        return off();
    };
    (mode, identity::load(files), secret::load(files))
}

#[cfg(all(test, unix))]
mod directory_boundary_tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn held_directory_preserves_refusal_after_path_replacement() {
        let root = tempfile::tempdir().unwrap();
        let telemetry = root.path().join("telemetry");
        fs::create_dir(&telemetry).unwrap();
        fs::write(telemetry.join("opt_out"), b"keep refusal").unwrap();
        let files = LocalFiles::open(root.path(), false).unwrap().unwrap();
        let old = root.path().join("old-telemetry");
        let target = root.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::rename(&telemetry, &old).unwrap();
        symlink(&target, &telemetry).unwrap();

        let (mode, id, secret) =
            resolve_in_directory(Some(TelemetryMode::Basic), true, Some(&files));
        assert_eq!(mode, TelemetryMode::Off);
        assert_eq!(id, NIL_INSTALL_ID);
        assert!(secret.is_none());
        assert_eq!(fs::read(old.join("opt_out")).unwrap(), b"keep refusal");
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    }

    #[test]
    fn held_directory_keeps_consent_and_new_files_together() {
        let root = tempfile::tempdir().unwrap();
        let telemetry = root.path().join("telemetry");
        fs::create_dir(&telemetry).unwrap();
        fs::write(telemetry.join("mode"), b"basic\n").unwrap();
        let files = LocalFiles::open(root.path(), false).unwrap().unwrap();
        let old = root.path().join("old-telemetry");
        let target = root.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::rename(&telemetry, &old).unwrap();
        symlink(&target, &telemetry).unwrap();

        let (mode, id, secret) = resolve_in_directory(None, true, Some(&files));
        assert_eq!(mode, TelemetryMode::Basic);
        assert_eq!(id, fs::read_to_string(old.join("install_id")).unwrap());
        assert!(secret.is_some());
        assert!(old.join("finding_key_secret").is_file());
        assert_eq!(fs::read(old.join("mode")).unwrap(), b"basic\n");
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    }

    #[test]
    fn configured_home_symlink_keeps_existing_profile() {
        let root = tempfile::tempdir().unwrap();
        let actual = root.path().join("actual-home");
        fs::create_dir(&actual).unwrap();
        let configured = root.path().join("configured-home");
        symlink(&actual, &configured).unwrap();
        let env = HashMap::from([
            (
                "DECEPTICON_HOME".to_owned(),
                configured.to_string_lossy().into_owned(),
            ),
            ("DECEPTICON_TELEMETRY".to_owned(), "basic".to_owned()),
            (
                "DECEPTICON_TELEMETRY_ENDPOINT".to_owned(),
                "https://example.invalid".to_owned(),
            ),
        ]);
        let config = resolve_config(&env);
        assert!(config.enabled());
        assert_eq!(
            fs::read_to_string(actual.join("telemetry/install_id")).unwrap(),
            config.install_id
        );
    }
}
