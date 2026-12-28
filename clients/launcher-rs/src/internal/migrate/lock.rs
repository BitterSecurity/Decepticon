//! One launcher at a time decides about the old threads. The Go launcher uses
//! the same file.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

use crate::internal::platform::go::{self, Error, Result, errno_text};

/// The file stays: a second process could otherwise lock a new one while the
/// first still holds the removed one.
const FILE_NAME: &str = ".python-checkpoint-migration.lock";

/// Until it is dropped, no other launcher changes or acts on a decision.
#[derive(Debug)]
pub struct DecisionLock(#[allow(dead_code, reason = "closing the file unlocks it")] File);

impl DecisionLock {
    pub(super) fn acquire(home: &Path) -> Result<Self> {
        go::mkdir_all(home, 0o700).map_err(|err| err.wrap("prepare checkpoint migration lock"))?;
        let path = go::join(&[home, Path::new(FILE_NAME)]);
        let irregular = || Error::new("checkpoint migration lock is not a regular file");
        match std::fs::symlink_metadata(&path) {
            Ok(found) if !found.is_file() => return Err(irregular()),
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                let err = Error::file("lstat", &path, &err);
                return Err(err.wrap("inspect checkpoint migration lock"));
            }
            _ => {}
        }
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        go::set_create_mode(&mut options, 0o600);
        let file = options.open(&path).map_err(|err| {
            Error::file("open", &path, &err).wrap("open checkpoint migration lock")
        })?;
        if !file.metadata().is_ok_and(|found| found.is_file()) {
            return Err(irregular());
        }
        file.try_lock().map_err(|err| {
            let err = match err {
                TryLockError::Error(err) => err,
                TryLockError::WouldBlock => held(),
            };
            Error::new(format!(
                "another checkpoint migration is in progress or its lock is unavailable: {}",
                errno_text(&err)
            ))
        })?;
        Ok(Self(file))
    }
}

/// The system's own error for a lock that somebody else holds.
fn held() -> io::Error {
    #[cfg(unix)]
    let code = libc::EWOULDBLOCK;
    #[cfg(windows)]
    let code = windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION.cast_signed();
    io::Error::from_raw_os_error(code)
}
