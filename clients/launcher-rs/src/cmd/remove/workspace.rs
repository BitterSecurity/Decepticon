//! Keeps the workspace of all engagements when the installation goes.

use std::path::{Path, PathBuf};

use super::remove_all::remove_all;
use crate::internal::compose::Compose;
use crate::internal::platform::go::{self, Context, Error, Result};

const BACKUP_NAME: &str = "decepticon-workspace-backup";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Backup {
    pub source: PathBuf,
    pub target: PathBuf,
}

/// Nothing without a workspace, and an error if there already is a backup.
pub(super) fn plan_backup(home: &Path) -> Result<Option<Backup>> {
    let user_home =
        go::user_home_dir().map_err(|err| err.wrap("locate workspace backup directory"))?;
    let source = go::join(&[home, Path::new("workspace")]);
    if let Err(err) = std::fs::metadata(&source) {
        let err = Error::file("stat", &source, &err);
        return match err.is_not_found() {
            true => Ok(None),
            false => Err(err.wrap("inspect workspace before removal")),
        };
    }
    let target = go::join(&[&user_home, Path::new(BACKUP_NAME)]);
    match std::fs::symlink_metadata(&target) {
        Ok(_) => Err(Error::new(format!(
            "workspace backup already exists: {}",
            target.display()
        ))),
        Err(err) => {
            let err = Error::file("lstat", &target, &err);
            match err.is_not_found() {
                true => Ok(Some(Backup { source, target })),
                false => Err(err.wrap("inspect workspace backup")),
            }
        }
    }
}

/// The volumes only go once the backup is complete.
pub(super) fn stop_and_back_up(compose: &Compose, backup: Option<&Backup>) -> Result<()> {
    if let Some(backup) = backup {
        compose
            .down()
            .map_err(|err| err.wrap("stop services before workspace backup"))?;
        move_directory(backup).map_err(|err| err.wrap("preserve workspace before removal"))?;
    }
    compose
        .down_and_purge()
        .map_err(|err| err.wrap("purge services before removal"))
}

fn move_directory(Backup { source, target }: &Backup) -> Result<()> {
    if std::fs::symlink_metadata(target).is_ok() {
        let target = target.display();
        return Err(Error::new(format!(
            "backup target already exists: {target}"
        )));
    }
    if go::rename(source, target).is_ok() {
        return Ok(());
    }
    // Both can be on different file systems.
    let copied = match cfg!(windows) {
        true => copy(source, target),
        false => {
            let args = [
                "-r".into(),
                source.to_string_lossy(),
                target.to_string_lossy(),
            ];
            let output = go::Command::new("cp", &args).combined_output(&Context::background());
            output.result
        }
    };
    let (from, to) = (source.display(), target.display());
    copied.map_err(|err| err.wrap(format!("copy {from} → {to}")))?;
    remove_all(source)
}

/// The copy of a link is what it points to.
fn copy(source: &Path, target: &Path) -> Result<()> {
    let metadata =
        std::fs::symlink_metadata(source).map_err(|err| Error::file("lstat", source, &err))?;
    if !metadata.is_dir() {
        go::write_file(target, &go::read_file(source)?, 0o666)?;
        return std::fs::set_permissions(target, metadata.permissions())
            .map_err(|err| Error::file("chmod", target, &err));
    }
    go::mkdir_all(target, 0o777)?;
    let unreadable = |err| Error::file("open", source, &err);
    for entry in std::fs::read_dir(source).map_err(unreadable)? {
        let name = entry.map_err(unreadable)?.file_name();
        copy(&source.join(&name), &target.join(&name))?;
    }
    Ok(())
}
