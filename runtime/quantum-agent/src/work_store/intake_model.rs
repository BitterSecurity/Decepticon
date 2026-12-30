//! Operator-chosen model connection for tool-free intake.
//!
//! The profile names a key revision, so a server address and its key are
//! always replaced together. The directory is host-owned trusted state and is
//! never mapped into a sandbox.

use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Result, WorkStoreError};

const PROFILE: &str = "model.json";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IntakeModel {
    pub base_url: String,
    pub model: String,
    pub has_key: bool,
    pub revision: Uuid,
}

impl IntakeModel {
    pub fn key_file(&self, home: &Path) -> Option<PathBuf> {
        self.has_key
            .then(|| directory(home).join(format!("{}.key", self.revision)))
    }
}

fn directory(home: &Path) -> PathBuf {
    home.join("state").join("model")
}

pub fn load(home: &Path) -> Result<Option<IntakeModel>> {
    match fs::read(directory(home).join(PROFILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|_| {
            WorkStoreError::InvalidStoredState("saved model settings are unreadable".into())
        }),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Write the key under a new revision without replacing the current profile.
pub fn stage(
    home: &Path,
    base_url: String,
    model: String,
    key: Option<&str>,
) -> Result<IntakeModel> {
    let state = home.join("state");
    let directory = directory(home);
    #[cfg(windows)]
    {
        super::windows_security::ensure_directory_held(home, false)?;
        super::windows_security::ensure_directory_held(&state, true)?;
        super::windows_security::ensure_directory_held(&directory, true)?;
    }
    #[cfg(not(windows))]
    {
        super::ensure_directory(home)?;
        for path in [&state, &directory] {
            super::ensure_directory(path)?;
            super::protect_directory(path)?;
        }
    }
    let staged = IntakeModel {
        base_url,
        model,
        has_key: key.is_some(),
        revision: Uuid::new_v4(),
    };
    if let (Some(path), Some(key)) = (staged.key_file(home), key) {
        write_private(&path, key.as_bytes())?;
    }
    Ok(staged)
}

/// Make a staged model current, then remove the keys it supersedes.
pub fn publish(home: &Path, staged: &IntakeModel) -> Result<()> {
    let directory = directory(home);
    let temporary = directory.join(format!("{}.json", staged.revision));
    let bytes = serde_json::to_vec(staged)
        .map_err(|error| WorkStoreError::InvalidStoredState(error.to_string()))?;
    write_private(&temporary, &bytes)?;
    if let Err(error) = fs::rename(&temporary, directory.join(PROFILE)) {
        let _ = fs::remove_file(&temporary);
        return Err(error.into());
    }
    // The new profile is durable here, so a cleanup problem is not a failure.
    let current = staged.key_file(home);
    for entry in fs::read_dir(&directory).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|extension| extension == "key")
            && Some(&path) != current.as_ref()
            && let Err(error) = fs::remove_file(&path)
        {
            eprintln!("cannot remove a superseded model key: {error}");
        }
    }
    Ok(())
}

pub fn discard(home: &Path, staged: &IntakeModel) {
    if let Some(path) = staged.key_file(home)
        && let Err(error) = fs::remove_file(path)
    {
        eprintln!("cannot remove a rejected model key: {error}");
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true);
    #[cfg(windows)]
    drop(super::windows_security::ensure_file_held(path)?);
    #[cfg(not(windows))]
    options.create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}
