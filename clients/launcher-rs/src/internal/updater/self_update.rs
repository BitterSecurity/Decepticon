//! Replaces the running launcher with the binary of a release.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tempfile::{NamedTempFile, TempPath};

use super::checksums::{fetch_manifest, verify_against_manifest};
use super::{BINARY_CHECKSUMS_ASSET, Release};
use crate::internal::platform::go::{self, Context, Error, Result};
use crate::internal::platform::http::{HttpClient, Request};
use crate::internal::platform::{goarch, goos};
use crate::internal::ui;

pub(super) fn binary_asset_name(goos: &str, goarch: &str) -> String {
    let extension = if goos == "windows" { ".exe" } else { "" };
    format!("decepticon-{goos}-{goarch}{extension}")
}

/// Downloads the binary for this machine. It is checked before it can run. For
/// a release without checksums, which only old ones are, the user is warned.
/// `before_replace` gets the path of the launcher while it is still in place.
pub(super) fn self_update(
    release: &Release,
    executable: impl FnOnce() -> Result<PathBuf>,
    before_replace: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let name = binary_asset_name(goos(), goarch());
    let Some(url) = release.asset_url(&name) else {
        return Err(Error::new(format!(
            "no binary found for {}/{} in release {}",
            goos(),
            goarch(),
            release.tag_name
        )));
    };
    ui::info(&format!("Downloading {name}..."));
    let client = HttpClient::new(Duration::from_secs(120));
    let executable = executable().map_err(|err| err.wrap("get executable path"));
    let (new, executable) = Download::fetch(&client, url, executable)?;
    verify(&client, release, &name, &new)?;
    make_executable(&new).map_err(|err| err.wrap("chmod temp file"))?;
    before_replace(&executable).map_err(|err| err.wrap("preserve current binary"))?;
    replace_executable(&new, &executable).map_err(|err| err.wrap("replace binary"))
}

fn verify(client: &HttpClient, release: &Release, name: &str, new: &Path) -> Result<()> {
    let manifest = fetch_manifest(client, Some(release), BINARY_CHECKSUMS_ASSET)
        .map_err(|err| err.wrap("fetch binary checksums"))?;
    let Some(manifest) = manifest else {
        return Ok(());
    };
    verify_against_manifest(new, name, &manifest).map_err(|err| err.wrap("verify binary"))
}

/// The new binary next to the present one, under a name of its own. The file
/// appears only with the first byte of a successful answer, only its owner can
/// read it, and it goes away unless it is installed.
struct Download {
    executable: Result<PathBuf>,
    file: Option<NamedTempFile>,
    failure: Option<Error>,
}

impl Download {
    /// Returns the new binary and the path of the present one.
    fn fetch(
        client: &HttpClient,
        url: &str,
        executable: Result<PathBuf>,
    ) -> Result<(TempPath, PathBuf)> {
        let mut download = Self {
            executable,
            file: None,
            failure: None,
        };
        let request = Request::get(url);
        let answer = client
            .download(&Context::background(), &request, &mut download)
            .map_err(|failure| Error::from(failure).wrap("download binary"))?;
        if answer.status != 200 {
            let status = answer.status;
            return Err(Error::new(format!("download binary: HTTP {status}")));
        }
        if let Some(err) = download.failure.take() {
            return Err(err);
        }
        if let Some(err) = answer.error {
            return Err(err.wrap("write binary"));
        }
        // An empty answer still makes a file.
        let file = match download.file.take() {
            Some(file) => file,
            None => download.create()?,
        };
        Ok((file.into_temp_path(), download.executable?))
    }

    fn create(&self) -> Result<NamedTempFile> {
        let executable = self.executable.as_deref().map_err(Clone::clone)?;
        go::create_temp(directory(executable), ".decepticon.download-*")
            .map_err(|err| err.wrap("create temp file"))
    }

    fn append(&mut self, data: &[u8]) -> Result<()> {
        let file = match self.file.take() {
            Some(file) => file,
            None => self.create()?,
        };
        let file = self.file.insert(file);
        file.write_all(data)
            .map_err(|err| Error::file("write", file.path(), &err).wrap("write binary"))
    }
}

pub(super) fn directory(path: &Path) -> &Path {
    path.parent().unwrap_or(Path::new("."))
}

impl Write for Download {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.append(data).map_err(|err| {
            let text = err.to_string();
            self.failure = Some(err);
            io::Error::other(text)
        })?;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .map_err(|err| Error::file("chmod", path, &err))
}

/// Without permission bits, there is only the read-only flag to clear.
#[cfg(windows)]
#[expect(
    clippy::permissions_set_readonly_false,
    reason = "the lint is about Unix, where this would allow everyone to write"
)]
fn make_executable(path: &Path) -> Result<()> {
    let failed = |err: io::Error| Error::file("chmod", path, &err);
    let mut permissions = std::fs::metadata(path).map_err(failed)?.permissions();
    permissions.set_readonly(false);
    std::fs::set_permissions(path, permissions).map_err(failed)
}

fn backup_path(executable: &Path) -> PathBuf {
    PathBuf::from(format!("{}.old", executable.display()))
}

#[cfg(not(windows))]
pub(super) fn replace_executable(new: &Path, executable: &Path) -> Result<()> {
    go::rename(new, executable)
}

/// Windows cannot overwrite a running program, but it can move it away.
#[cfg(windows)]
pub(super) fn replace_executable(new: &Path, executable: &Path) -> Result<()> {
    let backup = backup_path(executable);
    match std::fs::remove_file(&backup) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => {
            return Err(Error::file("remove", &backup, &err).wrap("remove previous backup"));
        }
        _ => {}
    }
    go::rename(executable, &backup).map_err(|err| err.wrap("backup running binary"))?;
    go::rename(new, executable).map_err(|err| {
        let err = err.wrap("install new binary");
        match go::rename(&backup, executable) {
            Ok(()) => err,
            Err(rollback) => {
                Error::with_kind(err.kind(), format!("{err} (rollback failed: {rollback})"))
            }
        }
    })
}

/// Removes what an update on Windows left. The old program may still run right
/// after the update, and then a later start removes it.
pub fn cleanup_old_binary() {
    if !cfg!(windows) {
        return;
    }
    if let Ok(executable) = go::executable() {
        let _ = std::fs::remove_file(backup_path(&executable));
    }
}
