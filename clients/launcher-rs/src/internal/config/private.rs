//! Files that hold credentials.

use std::io::Write;
use std::path::Path;

use crate::internal::platform::go::{self, Error, Result};

/// Replaces `path` in one step with a file that is private from its first byte.
/// Writing in place would keep the mode of an existing, more open file.
pub fn write_private_file(path: &Path, data: &[u8]) -> Result<()> {
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let mut file =
        go::create_temp(dir, ".env.tmp-*").map_err(|err| err.wrap("create temporary env"))?;
    protect_private_file(file.path()).map_err(|err| err.wrap("secure temporary env"))?;
    let temporary = file.path().to_path_buf();
    file.write_all(data)
        .map_err(|err| Error::file("write", &temporary, &err).wrap("write temporary env"))?;
    file.persist(path).map_err(|err| {
        let cause = go::errno_text(&err.error);
        Error::new(format!(
            "replace env: rename {} {}: {cause}",
            temporary.display(),
            path.display()
        ))
    })?;
    Ok(())
}

/// Leaves only the current user able to open the file.
#[cfg(unix)]
pub fn protect_private_file(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|err| Error::file("chmod", path, &err))
}

#[cfg(windows)]
pub use windows::protect_private_file;

#[cfg(windows)]
mod windows;
