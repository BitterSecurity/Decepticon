//! File operations that report failures with the text of Go's `os` package.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::Error;
use crate::internal::platform::go::clean;

/// Go's `os.Chmod` for the permission bits. Windows only knows read-only, which
/// none of the modes used here ask for.
#[cfg_attr(not(unix), allow(unused_variables))]
pub fn chmod(path: &Path, mode: u32) -> Result<(), Error> {
    #[cfg(unix)]
    fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode))
        .map_err(|error| Error::file("chmod", path, &error))?;
    Ok(())
}

/// Go's `os.Remove`: a file or an empty directory.
pub fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) => match fs::remove_dir(path) {
            Err(dir_error) if dir_error.kind() == io::ErrorKind::NotADirectory => Err(error),
            other => other,
        },
    }
}

/// `os.Remove` where a missing file is success.
pub fn remove_if_present(path: &Path) -> Result<(), Error> {
    match remove(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(Error::file("remove", path, &error))
        }
        _ => Ok(()),
    }
}

/// Whether `path` exists, with every failure other than absence reported.
pub fn exists(path: &Path) -> Result<bool, Error> {
    match fs::metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Error::file("stat", path, &error)),
    }
}

/// Go's `filepath.EvalSymlinks`. Windows' canonical form carries a verbatim
/// prefix that Go does not add and compose does not accept.
pub fn eval_symlinks(path: &Path) -> Result<PathBuf, Error> {
    let resolved = fs::canonicalize(path)
        .map_err(|error| Error::file("lstat", &unresolvable_part(path), &error))?;
    #[cfg(windows)]
    if let Some(plain) = resolved
        .to_str()
        .and_then(|text| text.strip_prefix(r"\\?\"))
        && !plain.starts_with("UNC")
    {
        return Ok(PathBuf::from(plain));
    }
    Ok(resolved)
}

/// The first part of `path` that is missing, which is what Go's error names. A
/// link to a missing file is named by its target.
fn unresolvable_part(path: &Path) -> PathBuf {
    let ancestors: Vec<&Path> = path.ancestors().collect();
    let broken = ancestors
        .iter()
        .rev()
        .find(|part| !part.as_os_str().is_empty() && fs::canonicalize(part).is_err());
    let Some(broken) = broken else {
        return path.to_path_buf();
    };
    let parent = broken.parent().map(fs::canonicalize);
    let parent = parent.and_then(Result::ok).unwrap_or_default();
    match fs::read_link(broken) {
        Ok(target) => clean(&parent.join(target)),
        Err(_) => parent.join(broken.file_name().unwrap_or_default()),
    }
}
