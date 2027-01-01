//! Host-owned RoE and approval state for launcher-bound engagements.

use std::io::{self, Read};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

const ROOT_ENV: &str = "DECEPTICON_TRUSTED_STATE_ROOT";
const DIR_ENV: &str = "DECEPTICON_TRUSTED_STATE_DIR";
const BOUND_ENV: &str = "DECEPTICON_RUNTIME_ENGAGEMENT";
const MAX_ROE_BYTES: u64 = 1024 * 1024;

fn environment_value(key: &str) -> Result<String, String> {
    match std::env::var(key) {
        Ok(value) => Ok(value),
        Err(std::env::VarError::NotPresent) => Ok(String::new()),
        Err(std::env::VarError::NotUnicode(_)) => {
            Err(format!("Trusted state environment {key} is not UTF-8"))
        }
    }
}

fn location_from_value(value: Option<&str>, key: &str) -> Result<String, String> {
    let Some(value) = value else {
        return Ok(String::new());
    };
    let value = value.trim();
    if value.is_empty() {
        return Err(format!("Trusted state environment {key} is empty"));
    }
    if !Path::new(value).is_absolute() {
        return Err(format!("Trusted state environment {key} must be absolute"));
    }
    Ok(value.to_owned())
}

fn location_value(key: &str) -> Result<String, String> {
    match std::env::var(key) {
        Ok(value) => location_from_value(Some(&value), key),
        Err(std::env::VarError::NotPresent) => location_from_value(None, key),
        Err(std::env::VarError::NotUnicode(_)) => {
            Err(format!("Trusted state environment {key} is not UTF-8"))
        }
    }
}

fn valid_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn directory_from_values(
    workspace: &Path,
    explicit: &str,
    root: &str,
    bound: &str,
) -> Result<Option<PathBuf>, String> {
    if !root.trim().is_empty() && !Path::new(root.trim()).is_absolute() {
        return Err("Trusted state root must be absolute".into());
    }
    if !bound.is_empty() {
        if !valid_label(bound) {
            return Err("Invalid DECEPTICON_RUNTIME_ENGAGEMENT for trusted state".into());
        }
        if root.trim().is_empty() && explicit.trim().is_empty() {
            return Err("Launcher-bound engagement requires host-owned trusted state".into());
        }
        if let Ok(relative) = workspace.strip_prefix("/workspace")
            && !relative.as_os_str().is_empty()
            && relative != Path::new(bound)
        {
            return Err("Workspace does not match the launcher engagement".into());
        }
    }
    if !explicit.trim().is_empty() {
        if !Path::new(explicit.trim()).is_absolute() {
            return Err("Trusted state directory must be absolute".into());
        }
        return Ok(Some(PathBuf::from(explicit.trim())));
    }
    if root.trim().is_empty() {
        return Ok(None);
    }
    let key = if !bound.is_empty() {
        bound.to_owned()
    } else {
        let name = workspace.to_string_lossy().replace('\\', "/");
        let name = name.trim_end_matches('/');
        if name == "/workspace" {
            return Err(
                "Trusted state for /workspace requires DECEPTICON_RUNTIME_ENGAGEMENT".into(),
            );
        }
        if let Some(label) = name.strip_prefix("/workspace/") {
            if !valid_label(label) {
                return Err("Workspace is not a valid engagement binding for trusted state".into());
            }
            label.to_owned()
        } else {
            let canonical = workspace.canonicalize().map_err(|_| {
                "Trusted state requires an existing engagement workspace".to_string()
            })?;
            let label = canonical.file_name().and_then(|part| part.to_str());
            if let Some(label) = label
                && canonical
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(|part| part.to_str())
                    == Some("workspace")
                && valid_label(label)
            {
                label.to_owned()
            } else {
                format!(
                    "{:x}",
                    Sha256::digest(canonical.to_string_lossy().as_bytes())
                )
            }
        }
    };
    Ok(Some(Path::new(root.trim()).join(key)))
}

/// Resolve the configured host-owned authorization directory for a workspace.
pub fn directory(workspace: &Path) -> Result<Option<PathBuf>, String> {
    directory_from_values(
        workspace,
        &location_value(DIR_ENV)?,
        &location_value(ROOT_ENV)?,
        &environment_value(BOUND_ENV)?,
    )
}

pub(crate) fn approvals_dir(workspace: &Path) -> Result<PathBuf, String> {
    Ok(directory(workspace)?.map_or_else(
        || workspace.join("approvals"),
        |trusted| trusted.join("approvals"),
    ))
}

pub(crate) fn read_regular(path: &Path) -> io::Result<Vec<u8>> {
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags};
        let descriptor = rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )?;
        std::fs::File::from(descriptor)
    };
    #[cfg(not(unix))]
    let file = {
        if path.symlink_metadata()?.file_type().is_symlink() {
            return Err(io::Error::other("refusing a symlinked RoE"));
        }
        std::fs::File::open(path)?
    };
    let info = file.metadata()?;
    if !info.is_file() {
        return Err(io::Error::other("refusing a non-regular RoE"));
    }
    if info.len() > MAX_ROE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "RoE exceeds the 1 MiB limit; reduce plan/roe.json",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_ROE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_ROE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "RoE exceeds the 1 MiB limit; reduce plan/roe.json",
        ));
    }
    Ok(bytes)
}

pub(crate) fn roe_bytes(workspace: &Path) -> Result<Vec<u8>, String> {
    roe_bytes_with_values(
        workspace,
        &location_value(DIR_ENV)?,
        &location_value(ROOT_ENV)?,
        &environment_value(BOUND_ENV)?,
        &read_regular,
    )
}

/// Read a host-approved RoE only when the workspace copy matches its bytes.
pub fn roe_bytes_from_dir(workspace: &Path, trusted: &Path) -> Result<Vec<u8>, String> {
    read_bound_roe(
        &workspace.join("plan/roe.json"),
        &trusted.join("roe.json"),
        &read_regular,
    )
}

fn roe_bytes_with_values(
    workspace: &Path,
    explicit: &str,
    root: &str,
    bound: &str,
    reader: &dyn Fn(&Path) -> io::Result<Vec<u8>>,
) -> Result<Vec<u8>, String> {
    let workspace_roe = workspace.join("plan/roe.json");
    let Some(trusted) = directory_from_values(workspace, explicit, root, bound)? else {
        return reader(&workspace_roe).map_err(|_| "RoE is missing or unreadable".into());
    };
    read_bound_roe(&workspace_roe, &trusted.join("roe.json"), reader)
}

fn read_bound_roe(
    workspace_roe: &Path,
    trusted_roe: &Path,
    reader: &dyn Fn(&Path) -> io::Result<Vec<u8>>,
) -> Result<Vec<u8>, String> {
    let approved =
        reader(trusted_roe).map_err(|_| "Trusted RoE is missing or unreadable".to_string())?;
    let copy = reader(workspace_roe)
        .map_err(|_| "Workspace plan/roe.json is missing or unreadable".to_string())?;
    if copy != approved {
        return Err("Workspace plan/roe.json differs from the trusted approved RoE".into());
    }
    Ok(approved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bound_workspace_uses_host_trusted_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_str().unwrap();
        assert_eq!(
            directory_from_values(Path::new("/workspace"), "", root, "eng-a").unwrap(),
            Some(Path::new(root).join("eng-a"))
        );
        assert_eq!(
            directory_from_values(Path::new("/workspace/eng-a"), "", root, "").unwrap(),
            Some(Path::new(root).join("eng-a"))
        );
        assert!(directory_from_values(Path::new("/workspace"), "", root, "").is_err());
        assert!(directory_from_values(Path::new("/workspace"), "", root, "../other").is_err());
    }

    #[test]
    fn launcher_binding_cannot_use_workspace_only_authority() {
        let workspace = Path::new("/workspace");
        assert!(directory_from_values(workspace, "", "", "eng-a").is_err());
        assert!(
            roe_bytes_with_values(workspace, "", "", "eng-a", &|_| {
                panic!("workspace-only approval must not be read")
            })
            .is_err()
        );
    }

    #[test]
    fn bound_engagement_rejects_other_workspace_labels() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().to_str().unwrap();
        let workspace = Path::new("/workspace/eng-b");
        assert!(directory_from_values(workspace, "", root, "eng-a").is_err());
        assert!(directory_from_values(workspace, root, "", "eng-a").is_err());
        assert!(directory_from_values(workspace, "", root, "eng-b").is_ok());
    }

    #[test]
    fn configured_trusted_locations_must_be_nonempty_and_absolute() {
        let root = tempfile::tempdir().unwrap();
        let absolute = root.path().to_str().unwrap();
        assert_eq!(location_from_value(None, ROOT_ENV).unwrap(), "");
        assert!(location_from_value(Some("  "), ROOT_ENV).is_err());
        assert!(location_from_value(Some("trusted"), ROOT_ENV).is_err());
        assert_eq!(
            location_from_value(Some(absolute), ROOT_ENV).unwrap(),
            absolute
        );
        assert!(directory_from_values(Path::new("/workspace"), "", "trusted", "eng-a").is_err());
        assert!(
            directory_from_values(Path::new("/workspace"), "approvals", absolute, "eng-a").is_err()
        );
    }

    #[test]
    fn trusted_roe_must_match_the_workspace_copy() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let trusted = temp.path().join("trusted").join("eng-a");
        std::fs::create_dir_all(workspace.join("plan")).unwrap();
        std::fs::create_dir_all(&trusted).unwrap();
        std::fs::write(workspace.join("plan/roe.json"), b"approved").unwrap();
        std::fs::write(trusted.join("roe.json"), b"approved").unwrap();
        let approved = roe_bytes_with_values(
            &workspace,
            "",
            &temp.path().join("trusted").to_string_lossy(),
            "eng-a",
            &read_regular,
        )
        .unwrap();
        assert_eq!(approved, b"approved");
        std::fs::write(workspace.join("plan/roe.json"), b"widened").unwrap();
        assert!(
            roe_bytes_with_values(
                &workspace,
                "",
                &temp.path().join("trusted").to_string_lossy(),
                "eng-a",
                &read_regular,
            )
            .is_err()
        );
        std::fs::write(workspace.join("plan/roe.json"), b"approved").unwrap();
        std::fs::remove_file(trusted.join("roe.json")).unwrap();
        assert!(
            roe_bytes_with_values(
                &workspace,
                "",
                &temp.path().join("trusted").to_string_lossy(),
                "eng-a",
                &read_regular,
            )
            .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn roe_reader_refuses_a_fifo_without_waiting_for_a_writer() {
        let temp = tempfile::tempdir().unwrap();
        let fifo = temp.path().join("roe.json");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        assert!(read_regular(&fifo).is_err());
    }

    #[test]
    fn roe_reader_refuses_oversized_workspace_copy() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("roe.json");
        std::fs::write(&path, vec![b'x'; MAX_ROE_BYTES as usize + 1]).unwrap();
        let error = read_regular(&path).unwrap_err();
        assert!(error.to_string().contains("1 MiB limit"));
    }
}
