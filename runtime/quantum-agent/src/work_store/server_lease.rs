use std::{
    fs::File,
    fs::TryLockError,
    path::Path,
    time::{Duration, Instant},
};

use super::{Result, WorkStoreError};

const LEASE_NAME: &str = ".work-server.lock";
const INIT_NAME: &str = ".work-index-init.lock";

/// A private OS file lock. The service lease holds it for the process lifetime.
pub struct WorkServerLease {
    _file: File,
    #[cfg(unix)]
    _parent: File,
    #[cfg(windows)]
    _parents: Vec<File>,
}

pub(super) fn acquire(home: &Path) -> Result<WorkServerLease> {
    let lease = open_lock_file(home, LEASE_NAME)?;
    lease._file.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => WorkStoreError::ServerAlreadyRunning,
        TryLockError::Error(error) => WorkStoreError::Io(error),
    })?;
    Ok(lease)
}

pub(super) async fn acquire_init(home: &Path) -> Result<WorkServerLease> {
    let lease = open_lock_file(home, INIT_NAME)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match lease._file.try_lock() {
            Ok(()) => return Ok(lease),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(TryLockError::WouldBlock) => {
                return Err(WorkStoreError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "timed out waiting for work index initialization",
                )));
            }
            Err(TryLockError::Error(error)) => return Err(WorkStoreError::Io(error)),
        }
    }
}

fn open_lock_file(home: &Path, name: &str) -> Result<WorkServerLease> {
    let parent_path = home.join("state").join("engagements");
    let lease_path = parent_path.join(name);
    #[cfg(unix)]
    let (file, parent) = open_private_lease(&parent_path, &lease_path, name)?;
    #[cfg(windows)]
    let (file, parents) = open_private_lease(&parent_path, &lease_path)?;
    Ok(WorkServerLease {
        _file: file,
        #[cfg(unix)]
        _parent: parent,
        #[cfg(windows)]
        _parents: parents,
    })
}

#[cfg(unix)]
fn open_private_lease(parent_path: &Path, lease_path: &Path, name: &str) -> Result<(File, File)> {
    use std::os::unix::fs::MetadataExt;

    use rustix::{
        fs::{Mode, OFlags, fchmod, open, openat},
        process::geteuid,
    };

    let directory = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let parent = File::from(
        open(parent_path, directory, Mode::empty())
            .map_err(|_| WorkStoreError::UnsafePath(parent_path.to_path_buf()))?,
    );
    let parent_meta = parent.metadata()?;
    if !parent_meta.is_dir()
        || parent_meta.uid() != geteuid().as_raw()
        || parent_meta.mode() & 0o077 != 0
    {
        return Err(WorkStoreError::UnsafePath(parent_path.to_path_buf()));
    }
    let file = File::from(
        openat(
            &parent,
            name,
            OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .map_err(|_| WorkStoreError::UnsafePath(lease_path.to_path_buf()))?,
    );
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != geteuid().as_raw() {
        return Err(WorkStoreError::UnsafePath(lease_path.to_path_buf()));
    }
    fchmod(&file, Mode::from_raw_mode(0o600)).map_err(|error| {
        WorkStoreError::Io(std::io::Error::from_raw_os_error(error.raw_os_error()))
    })?;
    let fresh = File::from(
        open(parent_path, directory, Mode::empty())
            .map_err(|_| WorkStoreError::UnsafePath(parent_path.to_path_buf()))?,
    );
    let fresh_meta = fresh.metadata()?;
    if parent_meta.dev() != fresh_meta.dev() || parent_meta.ino() != fresh_meta.ino() {
        return Err(WorkStoreError::UnsafePath(parent_path.to_path_buf()));
    }
    Ok((file, parent))
}

#[cfg(windows)]
fn open_private_lease(parent_path: &Path, lease_path: &Path) -> Result<(File, Vec<File>)> {
    use super::windows_security;

    let parents = windows_security::open_chain(parent_path)?;
    let created = windows_security::ensure_file_held(lease_path)?;
    let file = windows_security::verify_private_path(lease_path, false)?;
    windows_security::same_chain(&parents, parent_path)?;
    drop(created);
    Ok((file, parents))
}
