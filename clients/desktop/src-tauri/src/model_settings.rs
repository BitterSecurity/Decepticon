use crate::work::WorkRuntime;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tauri::State;
use tokio::sync::Mutex;

static WRITE_LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();
const MAX_PROFILE: u64 = 4096;
const MAX_KEY: usize = 8192;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelProfile {
    pub model_base_url: String,
    pub model_id: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedProfile {
    profile: ModelProfile,
    key_revision: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveModelInput {
    profile: ModelProfile,
    api_key: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct ModelStatus {
    profile: Option<ModelProfile>,
    key_present: bool,
    source: &'static str,
    restart_required: bool,
}

fn config_dir() -> Result<PathBuf, String> {
    dirs::data_local_dir()
        .map(|path| path.join("decepticon-desktop"))
        .ok_or_else(|| "Local settings directory is unavailable.".into())
}

fn profile_path(dir: &Path) -> PathBuf {
    dir.join("model.json")
}
fn key_path(dir: &Path, revision: &str) -> PathBuf {
    dir.join(format!("model-{revision}.key"))
}

fn validate(profile: &ModelProfile) -> Result<(), String> {
    let url = reqwest::Url::parse(&profile.model_base_url)
        .map_err(|_| "Enter a valid model server URL.".to_owned())?;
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
    if url.scheme() == "http"
        && !url
            .host_str()
            .is_some_and(|host| matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1"))
    {
        return Err("Use HTTPS for a model server outside this device.".into());
    }
    if profile.model_id.trim().is_empty()
        || profile.model_id.len() > 256
        || profile.model_id.chars().any(char::is_control)
    {
        return Err("Enter a model ID up to 256 characters.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_model_requires_https() {
        let profile = |url: &str| ModelProfile {
            model_base_url: url.into(),
            model_id: "route".into(),
        };
        assert!(validate(&profile("http://model.example/v1")).is_err());
        assert!(validate(&profile("http://127.0.0.1:4000/v1")).is_ok());
        assert!(validate(&profile("http://localhost:4000/v1")).is_ok());
        assert!(validate(&profile("http://[::1]:4000/v1")).is_ok());
        assert!(validate(&profile("https://model.example/v1")).is_ok());
    }
}

fn create_private_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|_| "Could not create local model directory.")?;
    if !fs::symlink_metadata(dir)
        .map_err(|_| "Could not inspect model directory.")?
        .file_type()
        .is_dir()
    {
        return Err("Local model directory needs repair.".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|_| "Could not protect local model directory.")?;
    }
    Ok(())
}

fn read_profile(dir: &Path) -> Result<Option<SavedProfile>, String> {
    let path = profile_path(dir);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Could not inspect model settings.".into()),
    };
    if !metadata.file_type().is_file() || metadata.len() > MAX_PROFILE {
        return Err("Local model settings need repair.".into());
    }
    let saved: SavedProfile =
        serde_json::from_slice(&fs::read(path).map_err(|_| "Could not read model settings.")?)
            .map_err(|_| "Local model settings need repair.")?;
    validate(&saved.profile).map_err(|_| "Local model settings need repair.".to_owned())?;
    if saved.key_revision.len() != 32
        || !saved
            .key_revision
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("Local model settings need repair.".into());
    }
    Ok(Some(saved))
}

fn key_present(dir: &Path, revision: &str) -> bool {
    fs::symlink_metadata(key_path(dir, revision))
        .ok()
        .is_some_and(|meta| {
            meta.file_type().is_file() && meta.len() > 0 && meta.len() <= MAX_KEY as u64
        })
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|_| "Could not create model settings revision.")?;
    let temporary = path.with_extension(format!("tmp-{}", data_encoding::HEXLOWER.encode(&nonce)));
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
            .map_err(|_| "Could not save model settings.")?;
        file.write_all(bytes)
            .map_err(|_| "Could not save model settings.")?;
        file.sync_all()
            .map_err(|_| "Could not save model settings.")?;
        fs::rename(&temporary, path).map_err(|_| "Could not replace model settings.")?;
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
    Ok(Some(vec![
        (
            "DECEPTICON_QUANTUM_MODEL_BASE_URL",
            saved.profile.model_base_url,
        ),
        (
            "DECEPTICON_QUANTUM_MODEL_KEY_FILE",
            key_path(&dir, &saved.key_revision)
                .to_string_lossy()
                .into_owned(),
        ),
        ("DECEPTICON_FORCED_MODEL", saved.profile.model_id),
    ]))
}

fn inherited_profile() -> Option<ModelProfile> {
    let get = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
    };
    let profile = ModelProfile {
        model_base_url: get("DECEPTICON_QUANTUM_MODEL_BASE_URL")?,
        model_id: get("DECEPTICON_FORCED_MODEL")
            .or_else(|| get("DECEPTICON_DESKTOP_MODEL"))
            .or_else(|| get("DECEPTICON_QUANTUM_MODEL"))?,
    };
    validate(&profile).ok()?;
    Some(profile)
}

fn inherited_key_present() -> bool {
    let Some(path) = std::env::var_os("DECEPTICON_QUANTUM_MODEL_KEY_FILE") else {
        return false;
    };
    fs::symlink_metadata(path).ok().is_some_and(|meta| {
        meta.file_type().is_file() && meta.len() > 0 && meta.len() <= MAX_KEY as u64
    })
}

#[tauri::command]
pub(crate) async fn model_status(runtime: State<'_, WorkRuntime>) -> Result<ModelStatus, String> {
    let dir = config_dir()?;
    let saved = read_profile(&dir)?;
    let key_present = saved
        .as_ref()
        .is_some_and(|value| key_present(&dir, &value.key_revision));
    let profile = saved.as_ref().map(|value| value.profile.clone());
    let (profile, key_present, source) = if saved.is_some() {
        (profile, key_present, "saved")
    } else {
        (inherited_profile(), inherited_key_present(), "environment")
    };
    Ok(ModelStatus {
        profile,
        key_present,
        source,
        restart_required: runtime.has_child().await,
    })
}

#[tauri::command]
pub(crate) async fn model_save(
    runtime: State<'_, WorkRuntime>,
    input: SaveModelInput,
) -> Result<ModelStatus, String> {
    let _guard = WRITE_LOCK.get_or_init(|| Mutex::new(())).lock().await;
    validate(&input.profile)?;
    let dir = config_dir()?;
    create_private_dir(&dir)?;
    let existing = read_profile(&dir)?;
    let (revision, fresh) = if let Some(key) = input.api_key {
        if key.trim().is_empty() || key.len() > MAX_KEY || key.chars().any(char::is_control) {
            return Err("Enter an API key up to 8 KiB without line breaks.".into());
        }
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| "Could not create model key revision.")?;
        let revision = data_encoding::HEXLOWER.encode(&nonce);
        write_private(&key_path(&dir, &revision), key.as_bytes())?;
        (revision, true)
    } else {
        let revision = existing.ok_or("Enter a model API key.")?.key_revision;
        if !key_present(&dir, &revision) {
            return Err("The saved model key is unavailable.".into());
        }
        (revision, false)
    };
    let bytes = serde_json::to_vec(&SavedProfile {
        profile: input.profile.clone(),
        key_revision: revision.clone(),
    })
    .map_err(|_| "Could not encode model settings.")?;
    if let Err(error) = write_private(&profile_path(&dir), &bytes) {
        if fresh {
            let _ = fs::remove_file(key_path(&dir, &revision));
        }
        return Err(error);
    }
    Ok(ModelStatus {
        profile: Some(input.profile),
        key_present: true,
        source: "saved",
        restart_required: runtime.has_child().await,
    })
}
