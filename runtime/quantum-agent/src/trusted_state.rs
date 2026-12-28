//! Host-owned RoE and approval state for launcher-bound engagements.

use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

const ROOT_ENV: &str = "DECEPTICON_TRUSTED_STATE_ROOT";
const DIR_ENV: &str = "DECEPTICON_TRUSTED_STATE_DIR";
const BOUND_ENV: &str = "DECEPTICON_RUNTIME_ENGAGEMENT";

pub(crate) fn enabled() -> bool {
    [ROOT_ENV, DIR_ENV]
        .into_iter()
        .any(|key| match std::env::var(key) {
            Ok(value) => !value.trim().is_empty(),
            Err(std::env::VarError::NotUnicode(_)) => true,
            Err(std::env::VarError::NotPresent) => false,
        })
}

fn environment_value(key: &str) -> Result<String, String> {
    match std::env::var(key) {
        Ok(value) => Ok(value),
        Err(std::env::VarError::NotPresent) => Ok(String::new()),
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
    if !explicit.trim().is_empty() {
        return Ok(Some(PathBuf::from(explicit.trim())));
    }
    if root.trim().is_empty() {
        return Ok(None);
    }
    let key = if !bound.trim().is_empty() {
        if !valid_label(bound.trim()) {
            return Err("Invalid DECEPTICON_RUNTIME_ENGAGEMENT for trusted state".into());
        }
        bound.trim().to_owned()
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

pub(crate) fn directory(workspace: &Path) -> Result<Option<PathBuf>, String> {
    directory_from_values(
        workspace,
        &environment_value(DIR_ENV)?,
        &environment_value(ROOT_ENV)?,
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
    if path.symlink_metadata()?.file_type().is_symlink() {
        return Err(io::Error::other("refusing a symlinked RoE"));
    }
    std::fs::read(path)
}

pub(crate) fn roe_bytes(workspace: &Path) -> Result<Vec<u8>, String> {
    roe_bytes_with(workspace, &read_regular)
}

pub(crate) fn roe_bytes_with(
    workspace: &Path,
    reader: &dyn Fn(&Path) -> io::Result<Vec<u8>>,
) -> Result<Vec<u8>, String> {
    roe_bytes_with_values(
        workspace,
        &environment_value(DIR_ENV)?,
        &environment_value(ROOT_ENV)?,
        &environment_value(BOUND_ENV)?,
        reader,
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
        assert_eq!(
            directory_from_values(Path::new("/workspace"), "", "/trusted", "eng-a").unwrap(),
            Some(PathBuf::from("/trusted/eng-a"))
        );
        assert_eq!(
            directory_from_values(Path::new("/workspace/eng-a"), "", "/trusted", "").unwrap(),
            Some(PathBuf::from("/trusted/eng-a"))
        );
        assert!(directory_from_values(Path::new("/workspace"), "", "/trusted", "").is_err());
        assert!(
            directory_from_values(Path::new("/workspace"), "", "/trusted", "../other").is_err()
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
}
