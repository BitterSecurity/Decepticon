//! Unix filesystem primitives for offline backups. Keep descriptor-relative access
//! and checks for changed input together, independent of the archive format.
use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{self, AtFlags, Dir, Mode, OFlags, Stat, Timespec, Timestamps};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

const READ: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const DIRECTORY: OFlags = READ.union(OFlags::DIRECTORY);
const NEW_FILE: OFlags = OFlags::WRONLY
    .union(OFlags::CREATE)
    .union(OFlags::EXCL)
    .union(OFlags::CLOEXEC);

type Identity = (i128, u64);

pub(super) fn absolute(path: &OsStr) -> io::Result<PathBuf> {
    let bytes = path.as_bytes();
    let path = Path::new(path);
    if bytes.is_empty()
        || (bytes.starts_with(b"//") && !bytes.starts_with(b"///"))
        || path.components().any(|part| part == Component::ParentDir)
    {
        return Err(io::Error::other(format!("unsafe path: {path:?}")));
    }
    let absolute = std::path::absolute(path)?;
    if absolute.file_name().is_none() {
        return Err(io::Error::other(format!("unsafe path: {path:?}")));
    }
    Ok(absolute)
}

pub(super) fn identity(stat: &Stat) -> Identity {
    (stat.st_dev.into(), stat.st_ino)
}

pub(super) fn directory(parent: impl AsFd, name: impl AsRef<OsStr>) -> io::Result<OwnedFd> {
    Ok(fs::openat(parent, name.as_ref(), DIRECTORY, Mode::empty())?)
}

pub(super) fn open_path(path: &Path) -> io::Result<(OwnedFd, Vec<Identity>)> {
    let mut fd = directory(fs::CWD, "/")?;
    let mut ancestors = vec![identity(&fs::fstat(&fd)?)];
    for name in path.components() {
        if let Component::Normal(name) = name {
            fd = directory(&fd, name)?;
            ancestors.push(identity(&fs::fstat(&fd)?));
        }
    }
    Ok((fd, ancestors))
}

pub(super) fn names(fd: &OwnedFd) -> io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    // Reopening "." needs search permission even on an empty, readable directory.
    // The duplicate shares the offset, so start each traversal at the beginning.
    let mut entries = Dir::new(fd.try_clone()?)?;
    entries.rewind();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        if name != b"." && name != b".." {
            names.push(OsStr::from_bytes(name).to_owned());
        }
    }
    Ok(names)
}

pub(super) fn stat_at(parent: &OwnedFd, name: impl AsRef<OsStr>) -> rustix::io::Result<Stat> {
    fs::statat(parent, name.as_ref(), AtFlags::SYMLINK_NOFOLLOW)
}

pub(super) fn mode(info: &Stat) -> Mode {
    Mode::from_raw_mode(info.st_mode)
}

pub(super) fn unchanged(
    before: &Stat,
    fd: impl AsFd,
    name: impl std::fmt::Debug,
) -> io::Result<()> {
    let after = fs::fstat(fd)?;
    if identity(before) != identity(&after)
        || before.st_mode != after.st_mode
        || before.st_nlink != after.st_nlink
        || before.st_size != after.st_size
        || before.st_mtime != after.st_mtime
        || before.st_mtime_nsec != after.st_mtime_nsec
        || before.st_ctime != after.st_ctime
        || before.st_ctime_nsec != after.st_ctime_nsec
    {
        return Err(io::Error::other(format!(
            "input changed during operation: {name:?}"
        )));
    }
    Ok(())
}

pub(super) fn preserve(fd: impl AsFd, info: &Stat) -> io::Result<()> {
    fs::fchmod(&fd, mode(info))?;
    fs::futimens(
        &fd,
        &Timestamps {
            last_access: Timespec {
                tv_sec: info.st_atime,
                tv_nsec: info.st_atime_nsec as _,
            },
            last_modification: Timespec {
                tv_sec: info.st_mtime,
                tv_nsec: info.st_mtime_nsec as _,
            },
        },
    )?;
    Ok(fs::fsync(fd)?)
}

pub(super) fn create_file(parent: &OwnedFd, name: impl AsRef<OsStr>) -> io::Result<File> {
    Ok(fs::openat(parent, name.as_ref(), NEW_FILE, Mode::RUSR | Mode::WUSR)?.into())
}

pub(super) fn read_file(parent: &OwnedFd, name: &OsStr, info: &Stat) -> io::Result<File> {
    let fd = fs::openat(parent, name, READ | OFlags::NONBLOCK, Mode::empty())?;
    unchanged(info, &fd, name)?;
    Ok(fd.into())
}
