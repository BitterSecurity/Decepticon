use crate::work::WorkRuntime;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tauri::State;
use tokio::sync::Mutex;

static SETTINGS_WRITE: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();

const MAX_PROFILE: u64 = 16_384;
const MAX_KEY: usize = 8_192;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConnectionProfile {
    pub model_base_url: String,
    pub forced_model: String,
    pub openshell_endpoint: String,
    pub openshell_image: String,
    pub browser_provider: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedProfile {
    profile: ConnectionProfile,
    key_revision: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveConnectionInput {
    pub profile: ConnectionProfile,
    pub api_key: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct ConnectionStatus {
    pub profile: Option<ConnectionProfile>,
    pub key_present: bool,
    pub ready: bool,
    pub source: &'static str,
    pub restart_required: bool,
}

fn config_dir() -> Result<PathBuf, String> {
    dirs::config_dir()
        .map(|path| path.join("decepticon-desktop"))
        .ok_or_else(|| "Local settings directory is unavailable.".into())
}

fn profile_path(dir: &Path) -> PathBuf {
    dir.join("connection.json")
}
fn key_path(dir: &Path, revision: &str) -> PathBuf {
    dir.join(format!("model-{revision}.key"))
}

fn valid_short(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

fn validate(profile: &ConnectionProfile) -> Result<(), String> {
    let url = reqwest::Url::parse(&profile.model_base_url)
        .map_err(|_| "Enter a valid model server URL.")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || profile.model_base_url.len() > 2048
    {
        return Err("Enter an HTTP(S) model server URL without embedded credentials.".into());
    }
    if !valid_short(&profile.forced_model, 256) {
        return Err("Enter a model ID up to 256 characters.".into());
    }
    let endpoint = reqwest::Url::parse(&profile.openshell_endpoint)
        .map_err(|_| "Enter a valid OpenShell gateway URL.")?;
    if !matches!(endpoint.scheme(), "http" | "https")
        || endpoint.host_str().is_none()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
        || profile.openshell_endpoint.len() > 2048
    {
        return Err("Enter an HTTP(S) OpenShell gateway URL without embedded credentials.".into());
    }
    let Some((repository, digest)) = profile.openshell_image.rsplit_once("@sha256:") else {
        return Err("Enter a sandbox image pinned by SHA-256 digest.".into());
    };
    if !valid_short(repository, 512)
        || digest.len() != 64
        || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("Enter a valid pinned sandbox image.".into());
    }
    if !matches!(profile.browser_provider.as_str(), "none" | "obscura") {
        return Err("Choose a supported browser provider.".into());
    }
    Ok(())
}

fn read_profile(dir: &Path) -> Result<Option<SavedProfile>, String> {
    let path = profile_path(dir);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Could not inspect local settings.".into()),
    };
    if !metadata.is_file() || metadata.len() > MAX_PROFILE {
        return Err("Local settings need repair.".into());
    }
    let bytes = fs::read(path).map_err(|_| "Could not read local settings.")?;
    let saved: SavedProfile =
        serde_json::from_slice(&bytes).map_err(|_| "Local settings need repair.")?;
    validate(&saved.profile).map_err(|_| "Local settings need repair.".to_owned())?;
    if uuid::Uuid::parse_str(&saved.key_revision)
        .ok()
        .is_none_or(|value| value.to_string() != saved.key_revision)
    {
        return Err("Local settings need repair.".into());
    }
    Ok(Some(saved))
}

fn key_present(dir: &Path, revision: &str) -> bool {
    fs::symlink_metadata(key_path(dir, revision))
        .ok()
        .is_some_and(|metadata| {
            metadata.is_file() && metadata.len() > 0 && metadata.len() <= MAX_KEY as u64
        })
}

fn inherited_profile() -> Option<ConnectionProfile> {
    let get = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
    };
    let key_file = get("DECEPTICON_QUANTUM_MODEL_KEY_FILE")?;
    if fs::read_to_string(key_file)
        .ok()
        .is_none_or(|value| value.trim().is_empty())
    {
        return None;
    }
    let profile = ConnectionProfile {
        model_base_url: get("DECEPTICON_QUANTUM_MODEL_BASE_URL")?,
        forced_model: get("DECEPTICON_FORCED_MODEL")
            .or_else(|| get("DECEPTICON_DESKTOP_MODEL"))
            .or_else(|| get("DECEPTICON_QUANTUM_MODEL"))?,
        openshell_endpoint: get("DECEPTICON_OPENSHELL_ENDPOINT")?,
        openshell_image: get("DECEPTICON_OPENSHELL_IMAGE")?,
        browser_provider: get("DECEPTICON_BROWSER_PROVIDER").unwrap_or_else(|| "none".into()),
    };
    validate(&profile).ok()?;
    Some(profile)
}

fn inherited_ready() -> bool {
    let get = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
    };
    let Some(base) = get("DECEPTICON_QUANTUM_MODEL_BASE_URL") else {
        return false;
    };
    let Some(key) = get("DECEPTICON_QUANTUM_MODEL_KEY_FILE") else {
        return false;
    };
    let Some(endpoint) = get("DECEPTICON_OPENSHELL_ENDPOINT") else {
        return false;
    };
    let Some(image) = get("DECEPTICON_OPENSHELL_IMAGE") else {
        return false;
    };
    let route = get("DECEPTICON_FORCED_MODEL")
        .or_else(|| get("DECEPTICON_DESKTOP_MODEL"))
        .or_else(|| get("DECEPTICON_QUANTUM_MODEL"))
        .is_some()
        || get("DECEPTICON_QUANTUM_MODEL_ROUTE_MODE").as_deref() == Some("litellm");
    route
        && !fs::read_to_string(key)
            .ok()
            .is_none_or(|value| value.trim().is_empty())
        && reqwest::Url::parse(&base).is_ok()
        && reqwest::Url::parse(&endpoint).is_ok()
        && image.rsplit_once("@sha256:").is_some_and(|(repo, digest)| {
            !repo.is_empty()
                && digest.len() == 64
                && digest.bytes().all(|value| value.is_ascii_hexdigit())
        })
}

fn create_private_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|_| "Could not create local settings directory.")?;
    if !fs::symlink_metadata(dir)
        .map_err(|_| "Could not inspect local settings directory.")?
        .file_type()
        .is_dir()
    {
        return Err("Local settings directory needs repair.".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|_| "Could not protect local settings directory.")?;
    }
    Ok(())
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let temporary = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temporary)
            .map_err(|_| "Could not save local settings.")?;
        file.write_all(bytes)
            .map_err(|_| "Could not save local settings.")?;
        file.sync_all()
            .map_err(|_| "Could not save local settings.")?;
        fs::rename(&temporary, path).map_err(|_| "Could not replace local settings.")?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

pub(crate) fn child_environment() -> Result<Option<Vec<(&'static str, String)>>, String> {
    let dir = config_dir()?;
    let Some(saved) = read_profile(&dir)? else {
        return Ok(None);
    };
    if !key_present(&dir, &saved.key_revision) {
        return Err("The saved model key is unavailable.".into());
    }
    let profile = saved.profile;
    Ok(Some(vec![
        ("DECEPTICON_QUANTUM_MODEL_BASE_URL", profile.model_base_url),
        (
            "DECEPTICON_QUANTUM_MODEL_KEY_FILE",
            key_path(&dir, &saved.key_revision)
                .to_string_lossy()
                .into_owned(),
        ),
        ("DECEPTICON_FORCED_MODEL", profile.forced_model),
        ("DECEPTICON_OPENSHELL_ENDPOINT", profile.openshell_endpoint),
        ("DECEPTICON_OPENSHELL_IMAGE", profile.openshell_image),
        ("DECEPTICON_BROWSER_PROVIDER", profile.browser_provider),
    ]))
}

#[tauri::command]
pub(crate) async fn connection_status(
    runtime: State<'_, WorkRuntime>,
) -> Result<ConnectionStatus, String> {
    let dir = config_dir()?;
    let saved = read_profile(&dir)?;
    let source = if saved.is_some() {
        "saved"
    } else {
        "environment"
    };
    let key_present = saved
        .as_ref()
        .is_some_and(|value| key_present(&dir, &value.key_revision));
    let profile = saved.map(|value| value.profile).or_else(inherited_profile);
    let ready = if source == "saved" {
        key_present
    } else {
        inherited_ready()
    };
    Ok(ConnectionStatus {
        key_present: key_present || (source == "environment" && ready),
        ready,
        profile,
        source,
        restart_required: runtime.has_child().await,
    })
}

#[tauri::command]
pub(crate) async fn connection_save(
    runtime: State<'_, WorkRuntime>,
    input: SaveConnectionInput,
) -> Result<ConnectionStatus, String> {
    let _write = SETTINGS_WRITE.get_or_init(|| Mutex::new(())).lock().await;
    validate(&input.profile)?;
    let dir = config_dir()?;
    create_private_dir(&dir)?;
    let existing = if input.api_key.is_some() {
        read_profile(&dir).unwrap_or(None)
    } else {
        read_profile(&dir)?
    };
    let mut new_key = false;
    let key_revision = if let Some(key) = input.api_key {
        if key.trim().is_empty() || key.len() > MAX_KEY || key.chars().any(char::is_control) {
            return Err("Enter a model API key up to 8 KiB without line breaks.".into());
        }
        let revision = uuid::Uuid::new_v4().to_string();
        write_private(&key_path(&dir, &revision), key.as_bytes())?;
        new_key = true;
        revision
    } else {
        let revision = existing.ok_or("Enter a model API key.")?.key_revision;
        if !key_present(&dir, &revision) {
            return Err("The saved model key is unavailable.".into());
        }
        revision
    };
    let bytes = serde_json::to_vec(&SavedProfile {
        profile: input.profile.clone(),
        key_revision: key_revision.clone(),
    })
    .map_err(|_| "Could not encode settings.")?;
    if let Err(error) = write_private(&profile_path(&dir), &bytes) {
        if new_key {
            let _ = fs::remove_file(key_path(&dir, &key_revision));
        }
        return Err(error);
    }
    Ok(ConnectionStatus {
        profile: Some(input.profile),
        key_present: true,
        ready: true,
        source: "saved",
        restart_required: runtime.has_child().await,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profile_validation_and_secret_separation() {
        let dir =
            std::env::temp_dir().join(format!("decepticon-settings-test-{}", uuid::Uuid::new_v4()));
        create_private_dir(&dir).unwrap();
        let profile = ConnectionProfile {
            model_base_url: "http://127.0.0.1:4000/v1".into(),
            forced_model: "test-model".into(),
            openshell_endpoint: "http://127.0.0.1:8080".into(),
            openshell_image: format!("example/sandbox@sha256:{}", "a".repeat(64)),
            browser_provider: "none".into(),
        };
        validate(&profile).unwrap();
        let mut tokenized = profile.clone();
        tokenized.model_base_url.push_str("?api_key=secret");
        assert!(validate(&tokenized).is_err());
        let revision = uuid::Uuid::new_v4().to_string();
        write_private(&key_path(&dir, &revision), b"secret-key").unwrap();
        write_private(
            &profile_path(&dir),
            &serde_json::to_vec(&SavedProfile {
                profile: profile.clone(),
                key_revision: revision.clone(),
            })
            .unwrap(),
        )
        .unwrap();
        assert!(key_present(&dir, &revision));
        let next = uuid::Uuid::new_v4().to_string();
        write_private(&key_path(&dir, &next), b"next-key").unwrap();
        write_private(
            &profile_path(&dir),
            &serde_json::to_vec(&SavedProfile {
                profile,
                key_revision: next.clone(),
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(read_profile(&dir).unwrap().unwrap().key_revision, next);
        assert_eq!(fs::read(key_path(&dir, &revision)).unwrap(), b"secret-key");
        assert!(
            !fs::read_to_string(profile_path(&dir))
                .unwrap()
                .contains("secret-key")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(key_path(&dir, &revision))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
