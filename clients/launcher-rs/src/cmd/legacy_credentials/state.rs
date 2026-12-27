use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use serde::Serialize;
use sha2::{Digest as _, Sha256};

use super::{BACKUP_SUFFIX, LEGACY_SALT_MARKER, PUBLISHED_SALT, is_blank, is_legacy_credential};
use crate::internal::config::{self, Env};
use crate::internal::infracontrol::compose_project_name;
use crate::internal::platform::go::{self, Error, Result, hex, join};
use crate::internal::platform::gojson::{go_struct, marshal, unmarshal};

#[derive(Serialize)]
struct State<'a> {
    updates: &'a Env,
}

go_struct! {
    struct SavedState {
        updates: Env = "Updates", "updates";
    }
}

/// Each stack in a home has databases of its own, and so a marker of its own.
pub fn completion_path(home: &Path) -> PathBuf {
    let project = Sha256::digest(compose_project_name().as_bytes());
    let name = format!(".credential-migration-{}.complete", hex(&project[..8]));
    join(&[home, Path::new(&name)])
}

pub fn mark_complete(path: &Path) -> Result<()> {
    write_exclusive_private(path, b"complete\n")
        .map(drop)
        .map_err(|err| err.wrap("mark stack credential migration complete"))
}

/// The new values. They are saved before the first database changes, so that an
/// interrupted upgrade continues with the same passwords.
pub fn load_or_create(path: &Path, env: &Env) -> Result<Env> {
    match go::read_file(path) {
        Ok(data) => {
            let state = unmarshal::<SavedState>(&data).ok();
            return state
                .map(|state| state.updates)
                .filter(|updates| !updates.is_empty())
                .ok_or_else(|| {
                    Error::new(format!(
                        "invalid credential migration state at {}",
                        path.display()
                    ))
                });
        }
        Err(err) if err.is_not_found() => {}
        Err(err) => return Err(err),
    }
    let updates = new_values(env)?;
    let data = marshal(&State { updates: &updates })?;
    if !write_exclusive_private(path, data.as_bytes())? {
        return Err(Error::new(format!("open {}: file exists", path.display())));
    }
    Ok(updates)
}

fn new_values(env: &Env) -> Result<Env> {
    let secrets = config::new_installation_secrets()?;
    let mut updates = Env::new();
    for (key, value) in [
        ("LITELLM_MASTER_KEY", secrets.litellm_master_key),
        ("POSTGRES_PASSWORD", secrets.postgres_password),
        ("NEO4J_PASSWORD", secrets.neo4j_password),
    ] {
        if is_legacy_credential(env, key) {
            updates.insert(key.to_owned(), value);
        }
    }
    if is_legacy_credential(env, "LITELLM_SALT_KEY") {
        updates.insert(LEGACY_SALT_MARKER.to_owned(), "true".to_owned());
        if is_blank(env, "LITELLM_SALT_KEY") {
            updates.insert("LITELLM_SALT_KEY".to_owned(), PUBLISHED_SALT.to_owned());
        }
    }
    Ok(updates)
}

pub fn backup_path(env_path: &Path) -> PathBuf {
    let mut path = env_path.as_os_str().to_owned();
    path.push(BACKUP_SUFFIX);
    path.into()
}

/// Keeps the first copy: a repeated attempt may see a file that has changed.
pub fn back_up(env_path: &Path) -> Result<()> {
    let data = go::read_file(env_path)?;
    write_exclusive_private(&backup_path(env_path), &data)
        .map(drop)
        .map_err(|err| err.wrap("back up configuration"))
}

/// Creates a file that only this user can read, or returns `false` when there
/// is one already. A file that could not be written completely is removed.
fn write_exclusive_private(path: &Path, data: &[u8]) -> Result<bool> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    go::set_create_mode(&mut options, 0o600);
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::AlreadyExists => return Ok(false),
        Err(err) => return Err(Error::file("open", path, &err)),
    };
    let written = file
        .write_all(data)
        .map_err(|err| Error::file("write", path, &err))
        .and_then(|()| {
            file.sync_all()
                .map_err(|err| Error::file("sync", path, &err))
        });
    drop(file);
    if let Err(err) = written {
        // The write error is the one to report.
        drop(std::fs::remove_file(path));
        return Err(err);
    }
    Ok(true)
}
