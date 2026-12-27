//! File digests, path checks and private temporary directories.

use std::fs::{self, DirBuilder, File};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use quantum_agent_harness::prelude::Fail;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::python_file::os_fail;
use crate::python_tool::python_error;

/// A directory that only this user can read. It is removed when dropped.
pub(super) struct TemporaryDirectory(PathBuf);

impl TemporaryDirectory {
    pub(super) fn new(parent: &Path, prefix: &str) -> Result<Self, Fail> {
        let path = parent.join(format!("{prefix}{}", Uuid::new_v4().simple()));
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|error| os_fail(&error, &path))?;
        Ok(Self(path))
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TemporaryDirectory {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("cannot remove {}: {error}", self.0.display());
        }
    }
}

struct Hashing<W> {
    target: W,
    digest: Sha256,
}

impl<W: Write> Write for Hashing<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let written = self.target.write(data)?;
        self.digest.update(&data[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.target.flush()
    }
}

pub(super) fn digest_file(path: &Path) -> Result<String, Fail> {
    let read = || {
        let mut hashing = Hashing {
            target: io::sink(),
            digest: Sha256::new(),
        };
        io::copy(&mut File::open(path)?, &mut hashing)?;
        Ok(format!("{:x}", hashing.digest.finalize()))
    };
    read().map_err(|error: io::Error| os_fail(&error, path))
}

/// The real path of a binary, which must be a file inside the workspace.
pub(super) fn validated_source(raw: &str, workspace: &Path) -> Result<PathBuf, Fail> {
    if raw.contains('\0') {
        let message = "lstat: embedded null character in path";
        return Err(python_error("ValueError", message));
    }
    // Python resolves an empty path to the working directory.
    let raw = Path::new(if raw.is_empty() { "." } else { raw });
    let source = fs::canonicalize(raw).map_err(|error| os_fail(&error, raw))?;
    if !source.is_file() || !source.starts_with(workspace) {
        let message = "binary must be a file inside /workspace";
        return Err(python_error("ValueError", message));
    }
    Ok(source)
}

/// Copies `source` to a read-only file and checks that it is still the same.
pub(super) fn pin(
    source: &Path,
    sha256: &str,
    parent: &Path,
) -> Result<(TemporaryDirectory, PathBuf), Fail> {
    let pinned = TemporaryDirectory::new(parent, "decepticon-rea-source-")?;
    let copy = pinned.path().join(source.file_name().unwrap_or_default());
    let failed = |error: io::Error| os_fail(&error, &copy);
    let mut original = File::open(source).map_err(|error| os_fail(&error, source))?;
    let mut target = File::create_new(&copy).map_err(failed)?;
    io::copy(&mut original, &mut target).map_err(failed)?;
    drop(target);
    if digest_file(&copy)? != sha256 {
        let message = "binary changed while REA copied it";
        return Err(python_error("ValueError", message));
    }
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o400)).map_err(failed)?;
    Ok((pinned, copy))
}

/// Writes a file under a temporary name first, so that readers see all or nothing.
pub(super) fn replace(path: &Path, content: &[u8]) -> Result<(), Fail> {
    let name = format!(".{}.tmp", Uuid::new_v4().simple());
    let temporary = path.with_file_name(name);
    fs::write(&temporary, content).map_err(|error| os_fail(&error, &temporary))?;
    fs::rename(&temporary, path).map_err(|error| os_fail(&error, path))
}
