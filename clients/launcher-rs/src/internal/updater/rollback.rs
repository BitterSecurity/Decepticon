//! Keeps the present launcher aside while a new one is installed.

use std::fs::File;
use std::path::{Path, PathBuf};

use super::self_update::directory;
use crate::internal::platform::go::{self, Error, Result};

/// Copies the launcher next to itself and returns where. A link is kept as one.
pub(super) fn backup(executable: &Path) -> Result<PathBuf> {
    let info = executable
        .symlink_metadata()
        .map_err(|err| Error::file("lstat", executable, &err))?;
    if !info.is_file() && !info.is_symlink() {
        return Err(Error::new(format!(
            "launcher path is not a regular file or symlink: {}",
            executable.display()
        )));
    }
    let mut copy = go::create_temp(directory(executable), ".decepticon.rollback-*")?;
    if info.is_symlink() {
        let path = copy.path().to_path_buf();
        // Frees the name for the link.
        copy.close()
            .map_err(|err| Error::file("remove", &path, &err))?;
        copy_link(executable, &path)?;
        return Ok(path);
    }
    let failed = |op: &str, path: &Path, err| Error::file(op, path, &err);
    let mut source = File::open(executable).map_err(|err| failed("open", executable, err))?;
    std::io::copy(&mut source, &mut copy).map_err(|err| failed("write", copy.path(), err))?;
    std::fs::set_permissions(copy.path(), info.permissions())
        .map_err(|err| failed("chmod", copy.path(), err))?;
    copy.as_file()
        .sync_all()
        .map_err(|err| failed("sync", copy.path(), err))?;
    let path = copy.path().to_path_buf();
    copy.into_temp_path()
        .keep()
        .map_err(|err| failed("keep", &path, err.error))
}

#[cfg(unix)]
fn copy_link(link: &Path, copy: &Path) -> Result<()> {
    let target = std::fs::read_link(link).map_err(|err| Error::file("readlink", link, &err))?;
    std::os::unix::fs::symlink(&target, copy)
        .map_err(|err| Error::link("symlink", &target, copy, &err))
}

#[cfg(windows)]
fn copy_link(link: &Path, copy: &Path) -> Result<()> {
    let target = std::fs::read_link(link).map_err(|err| Error::file("readlink", link, &err))?;
    std::os::windows::fs::symlink_file(&target, copy)
        .map_err(|err| Error::link("symlink", &target, copy, &err))
}

/// Puts the kept launcher back in the place of the new one.
#[cfg(not(windows))]
pub(super) fn restore(backup: &Path, executable: &Path) -> Result<()> {
    go::rename(backup, executable)
}

/// Windows cannot overwrite a program that may run, but it can move it away.
#[cfg(windows)]
pub(super) fn restore(backup: &Path, executable: &Path) -> Result<()> {
    let failed = go::create_temp(directory(executable), ".decepticon.failed-*")?;
    let new = failed.path().to_path_buf();
    // Frees the name for the new launcher.
    failed
        .close()
        .map_err(|err| Error::file("remove", &new, &err))?;
    go::rename(executable, &new).map_err(|err| err.wrap("move candidate aside"))?;
    go::rename(backup, executable).map_err(|err| {
        let err = err.wrap("restore previous binary");
        match go::rename(&new, executable) {
            Ok(()) => err,
            Err(candidate) => {
                let path = new.display();
                let text = format!(
                    "{err} (candidate restore failed: {candidate}; candidate retained at {path})"
                );
                Error::with_kind(err.kind(), text)
            }
        }
    })?;
    if std::fs::remove_file(&new).is_err() {
        let path = new.display();
        crate::internal::ui::warning(&format!(
            "Previous binary restored; uncommitted candidate retained at {path}"
        ));
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|err| Error::file("chmod", path, &err))
}

/// Without permission bits, a new file is as writable as it should be.
#[cfg(windows)]
pub(super) fn set_mode(_path: &Path, _mode: u32) -> Result<()> {
    Ok(())
}
