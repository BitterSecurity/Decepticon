//! The private Compose files that a start from the desktop app adds.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use tempfile::NamedTempFile;

use crate::internal::config;
use crate::internal::platform::go::{Error, Result, create_temp, read_file};

/// The text of the overlay that a further one extends, or `fallback`.
pub fn base_text(existing: Option<&Path>, fallback: &str) -> Result<String> {
    let Some(path) = existing else {
        return Ok(fallback.to_owned());
    };
    let bytes = read_file(path)?;
    String::from_utf8(bytes)
        .map_err(|_| Error::new(format!("read {}: invalid UTF-8", path.display())))
}

/// Creates an overlay that only this user can read. It is removed again unless
/// `finish` writes it.
pub fn create(home: &Path, pattern: &str) -> Result<NamedTempFile> {
    let file = create_temp(home, pattern)?;
    config::protect_private_file(file.path())?;
    Ok(file)
}

/// Writes the overlay and keeps it. Whoever starts Compose removes it.
pub fn finish(mut file: NamedTempFile, content: &str) -> Result<PathBuf> {
    let path = file.path().to_path_buf();
    let failed = |err: std::io::Error| Error::file("write", &path, &err);
    file.write_all(content.as_bytes()).map_err(failed)?;
    file.into_temp_path()
        .keep()
        .map_err(|err| failed(err.error))
}
