//! Replaces the running launcher with the binary of a release.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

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
pub fn self_update(release: &Release) -> Result<()> {
    self_update_at(release, go::executable)
}

pub(super) fn self_update_at(
    release: &Release,
    executable: impl FnOnce() -> Result<PathBuf>,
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
    let mut download = Download::new(executable());
    let result = download
        .fetch(&client, url)
        .and_then(|()| download.verify(&client, release, &name))
        .and_then(|()| download.install());
    if result.is_err() {
        download.discard();
    }
    result?;
    ui::success(&format!("Binary updated to {}", release.tag_name));
    Ok(())
}

/// The new binary next to the present one. The file appears only with the
/// first byte of a successful answer, and only its owner can read it.
struct Download {
    executable: Result<PathBuf>,
    file: Option<File>,
    created: bool,
    failure: Option<Error>,
}

impl Download {
    fn new(executable: Result<PathBuf>) -> Self {
        Self {
            executable: executable.map_err(|err| err.wrap("get executable path")),
            file: None,
            created: false,
            failure: None,
        }
    }

    fn executable(&self) -> Result<&Path> {
        self.executable.as_deref().map_err(Clone::clone)
    }

    fn path(&self) -> Result<PathBuf> {
        let executable = self.executable()?;
        Ok(PathBuf::from(format!("{}.tmp", executable.display())))
    }

    fn create(&self) -> Result<File> {
        let path = self.path()?;
        let mut options = File::options();
        options.write(true).create(true).truncate(true);
        go::set_create_mode(&mut options, 0o600);
        options
            .open(&path)
            .map_err(|err| Error::file("open", &path, &err).wrap("create temp file"))
    }

    fn append(&mut self, data: &[u8]) -> Result<()> {
        let file = match self.file.take() {
            Some(file) => file,
            None => self.create()?,
        };
        self.created = true;
        let path = self.path()?;
        self.file
            .insert(file)
            .write_all(data)
            .map_err(|err| Error::file("write", &path, &err).wrap("write binary"))
    }

    fn fetch(&mut self, client: &HttpClient, url: &str) -> Result<()> {
        let request = Request::get(url);
        let answer = client
            .download(&Context::background(), &request, self)
            .map_err(|failure| Error::from(failure).wrap("download binary"))?;
        if answer.status != 200 {
            let status = answer.status;
            return Err(Error::new(format!("download binary: HTTP {status}")));
        }
        // An empty answer still makes a file.
        self.append(&[])?;
        self.file = None;
        match (self.failure.take(), answer.error) {
            (Some(err), _) => Err(err),
            (None, Some(err)) => Err(err.wrap("write binary")),
            (None, None) => Ok(()),
        }
    }

    fn verify(&self, client: &HttpClient, release: &Release, name: &str) -> Result<()> {
        let manifest = fetch_manifest(client, Some(release), BINARY_CHECKSUMS_ASSET)
            .map_err(|err| err.wrap("fetch binary checksums"))?;
        let Some(manifest) = manifest else {
            return Ok(());
        };
        verify_against_manifest(&self.path()?, name, &manifest)
            .map_err(|err| err.wrap("verify binary"))
    }

    fn install(&self) -> Result<()> {
        let path = self.path()?;
        make_executable(&path).map_err(|err| err.wrap("chmod temp file"))?;
        replace_executable(&path, self.executable()?).map_err(|err| err.wrap("replace binary"))
    }

    /// Leaves a file alone that this download did not write.
    fn discard(&mut self) {
        self.file = None;
        if !self.created {
            return;
        }
        if let Ok(path) = self.path() {
            // The failure to report is the one before.
            let _ = std::fs::remove_file(path);
        }
    }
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
