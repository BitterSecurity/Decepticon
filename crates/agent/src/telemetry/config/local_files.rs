//! Settings files under one held telemetry directory.
//!
//! Unix child lookups use this directory fd. The configured home is the
//! authority at open time, including existing symlinks to a user's home.
//! Windows retains path-based access and does not claim a concurrent rename
//! guarantee.

#[cfg(not(unix))]
use std::fs::OpenOptions;
use std::fs::{self, File};
use std::io;
use std::path::Path;
#[cfg(not(unix))]
use std::path::PathBuf;

pub(super) struct LocalFiles {
    #[cfg(unix)]
    directory: File,
    #[cfg(not(unix))]
    directory: PathBuf,
}

impl LocalFiles {
    pub(super) fn open(home: &Path, create: bool) -> io::Result<Option<Self>> {
        #[cfg(unix)]
        {
            use rustix::fs::{Mode, OFlags, mkdirat, open, openat};
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
            if create {
                fs::create_dir_all(home)?;
            }
            // Deliberately permit a configured home symlink for older users.
            // Child telemetry lookups remain relative to this opened home.
            let parent = match open(home, flags, Mode::empty()) {
                Ok(fd) => fd,
                Err(rustix::io::Errno::NOENT) => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            let child_flags = flags | OFlags::NOFOLLOW | OFlags::NONBLOCK;
            let directory = match openat(&parent, "telemetry", child_flags, Mode::empty()) {
                Ok(fd) => fd,
                Err(rustix::io::Errno::NOENT) if !create => return Ok(None),
                Err(rustix::io::Errno::NOENT) => {
                    match mkdirat(&parent, "telemetry", Mode::RUSR | Mode::WUSR | Mode::XUSR) {
                        Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                        Err(error) => return Err(error.into()),
                    }
                    openat(&parent, "telemetry", child_flags, Mode::empty())?
                }
                Err(error) => return Err(error.into()),
            };
            Ok(Some(Self {
                directory: directory.into(),
            }))
        }
        #[cfg(not(unix))]
        {
            let directory = home.join("telemetry");
            if create {
                fs::create_dir_all(&directory)?;
            }
            let metadata = match fs::symlink_metadata(&directory) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            };
            if !metadata.file_type().is_dir() {
                return Err(io::Error::other("telemetry settings are not a directory"));
            }
            Ok(Some(Self { directory }))
        }
    }

    pub(super) fn marker_exists(&self) -> bool {
        #[cfg(unix)]
        {
            use rustix::fs::{AtFlags, statat};
            !matches!(
                statat(&self.directory, "opt_out", AtFlags::SYMLINK_NOFOLLOW),
                Err(rustix::io::Errno::NOENT)
            )
        }
        #[cfg(not(unix))]
        {
            !matches!(
                fs::symlink_metadata(self.directory.join("opt_out")),
                Err(error) if error.kind() == io::ErrorKind::NotFound
            )
        }
    }

    pub(super) fn open_regular(&self, name: &str) -> Option<File> {
        #[cfg(unix)]
        let file = {
            use rustix::fs::{Mode, OFlags, openat};
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
            File::from(openat(&self.directory, name, flags, Mode::empty()).ok()?)
        };
        #[cfg(not(unix))]
        let file = {
            let path = self.directory.join(name);
            if !path.symlink_metadata().ok()?.file_type().is_file() {
                return None;
            }
            File::open(path).ok()?
        };
        file.metadata().ok()?.is_file().then_some(file)
    }

    pub(super) fn create_new(&self, name: &str) -> io::Result<File> {
        #[cfg(unix)]
        {
            use rustix::fs::{Mode, OFlags, openat};
            let flags =
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let file = openat(&self.directory, name, flags, Mode::RUSR | Mode::WUSR)?;
            Ok(file.into())
        }
        #[cfg(not(unix))]
        {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            options.open(self.directory.join(name))
        }
    }
}
