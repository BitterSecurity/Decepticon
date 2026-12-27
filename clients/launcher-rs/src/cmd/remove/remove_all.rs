//! Go's `os.RemoveAll`: deletes as much as it can and reports the first
//! failure with the path that caused it.

use std::path::Path;

use crate::internal::platform::go::{Error, Result};

fn failed(op: &str, path: &Path, err: std::io::Error) -> Result<()> {
    match err.kind() {
        std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(Error::file(op, path, &err)),
    }
}

/// Works on open directories, so that a directory that becomes a link while
/// this runs cannot lead out of `path`.
#[cfg(unix)]
pub(super) fn remove_all(path: &Path) -> Result<()> {
    use rustix::fs::CWD;
    remove_at(CWD, path.as_os_str().as_encoded_bytes(), path)
}

#[cfg(unix)]
fn remove_at(parent: impl std::os::fd::AsFd, name: &[u8], path: &Path) -> Result<()> {
    use rustix::fs::{AtFlags, Mode, OFlags, openat, unlinkat};
    use rustix::io::Errno;

    let refused = match unlinkat(&parent, name, AtFlags::empty()) {
        Ok(()) => return Ok(()),
        Err(err) if [Errno::ISDIR, Errno::PERM, Errno::ACCESS].contains(&err) => err,
        Err(err) => return failed("unlinkat", path, err.into()),
    };
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let emptied = match openat(&parent, name, flags, Mode::empty()) {
        Ok(directory) => empty(&directory, path),
        Err(Errno::NOTDIR | Errno::LOOP) => return failed("unlinkat", path, refused.into()),
        Err(err) => failed("openfdat", path, err.into()),
    };
    match unlinkat(&parent, name, AtFlags::REMOVEDIR) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(err) => emptied.and_then(|()| failed("unlinkat", path, err.into())),
    }
}

#[cfg(unix)]
fn empty(directory: &std::os::fd::OwnedFd, path: &Path) -> Result<()> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let unreadable = |err: rustix::io::Errno| Error::file("readdirnames", path, &err.into());
    // All names first: deleting while reading can make the system skip some.
    let mut names = Vec::new();
    for entry in rustix::fs::Dir::read_from(directory).map_err(unreadable)? {
        let name = entry.map_err(unreadable)?.file_name().to_bytes().to_vec();
        if name != b"." && name != b".." {
            names.push(name);
        }
    }
    let mut result = Ok(());
    for name in names {
        let removed = remove_at(directory, &name, &path.join(OsStr::from_bytes(&name)));
        result = result.and(removed);
    }
    result
}

#[cfg(not(unix))]
pub(super) fn remove_all(path: &Path) -> Result<()> {
    let is_dir = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata.is_dir(),
        Err(err) => return failed("unlinkat", path, err),
    };
    let removed = match is_dir {
        true => std::fs::remove_dir_all(path),
        false => std::fs::remove_file(path),
    };
    removed.or_else(|err| failed("unlinkat", path, err))
}
