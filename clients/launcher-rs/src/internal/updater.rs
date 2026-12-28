//! Finds published releases and installs them: configuration, images and the
//! launcher itself. Whatever a release has checksums for is verified before it
//! takes effect.

mod checksums;
mod config_files;
mod prompt;
mod recover;
mod reexec;
mod release;
mod rollback;
mod self_update;
#[cfg(test)]
mod tests;
mod version;

pub use config_files::sync_config_files;
pub use prompt::prompt_if_update_available;
pub use recover::recover_release_config;
pub use release::{Channel, Release, fetch_release, resolve_channel};
pub use self_update::cleanup_old_binary;
pub use version::compare_versions;

use std::io::Write;
use std::path::{Path, PathBuf};

use super::compose::Compose;
use super::config;
use super::platform::go::{self, Error, Result};
use super::ui;

/// The checksums of the configuration files, in the format of `sha256sum`.
pub const CONFIG_MANIFEST_ASSET: &str = "config-checksums.txt";

/// The checksums of the launcher's binaries, in the same format.
pub const BINARY_CHECKSUMS_ASSET: &str = "checksums.txt";

const REPO: &str = "BitterSecurity/Decepticon";

fn api_base() -> String {
    endpoint("api", &format!("https://api.github.com/repos/{REPO}"))
}

fn raw_base() -> String {
    let base = format!("https://raw.githubusercontent.com/{REPO}");
    endpoint(&format!("raw/{REPO}"), &base)
}

#[cfg(not(test))]
fn endpoint(_path: &str, base: &str) -> String {
    base.to_string()
}

/// Tests of whole commands run them in child processes, which find their
/// loopback server through this variable.
#[cfg(test)]
fn endpoint(path: &str, base: &str) -> String {
    match go::getenv("DECEPTICON_UPDATE_TEST_URL") {
        url if url.is_empty() => base.to_string(),
        url => format!("{url}/{path}"),
    }
}

/// Records the installed version for Compose, without a leading `v`. The file
/// is replaced as a whole, so that a failure keeps the earlier version.
pub fn write_version(version: &str) -> Result<()> {
    let path = go::join(&[&config::decepticon_home(), Path::new(".version")]);
    let mut file = go::create_temp(self_update::directory(&path), ".version.tmp-*")?;
    file.write_all(version::bare(version).as_bytes())
        .map_err(|err| Error::file("write", file.path(), &err))?;
    rollback::set_mode(file.path(), 0o644)?;
    file.as_file()
        .sync_all()
        .map_err(|err| Error::file("sync", file.path(), &err))?;
    let file = file.into_temp_path();
    go::rename(&file, &path)
}

/// Installs a release. `reference` is what the configuration comes from: the
/// release's tag, or a branch.
///
/// It stops at the first failure. What was already refreshed stays, and the
/// error says so. The recorded version changes only when everything worked, and
/// without it the earlier launcher comes back.
pub fn apply_update(release: &Release, reference: &str) -> Result<()> {
    refresh_config_and_images(release, reference)?;
    apply_binary_and_version(release, go::executable, write_version, rollback::restore)
}

/// Keeps the earlier launcher until the version of the new one is recorded.
fn apply_binary_and_version(
    release: &Release,
    executable: impl FnOnce() -> Result<PathBuf>,
    write_version: impl FnOnce(&str) -> Result<()>,
    restore: impl FnOnce(&Path, &Path) -> Result<()>,
) -> Result<()> {
    let mut kept = None;
    let updated = self_update::self_update(release, executable, |launcher| {
        let backup = rollback::backup(launcher)?;
        kept = Some((backup, launcher.to_path_buf()));
        Ok(())
    });
    let retained = |err: &Error, backup: &Path| {
        let text = format!("{err}; previous binary retained at {}", backup.display());
        Error::with_kind(err.kind(), text)
    };
    let refreshed = "configuration and Docker images refreshed";
    let updated = updated.map_err(|err| err.wrap(format!("{refreshed}; binary update")));
    let Some((backup, launcher)) = kept else {
        return updated;
    };
    updated.map_err(|err| retained(&err, &backup))?;
    if let Err(err) = write_version(&release.tag_name) {
        let Err(failure) = restore(&backup, &launcher) else {
            return Err(err.wrap(format!(
                "{refreshed}; binary restored after version stamp failure"
            )));
        };
        let err = err.wrap("write version stamp");
        let text = format!("{err}; binary restore failed: {failure}");
        return Err(retained(&Error::with_kind(err.kind(), text), &backup));
    }
    if let Err(err) = std::fs::remove_file(&backup) {
        let err = Error::file("remove", &backup, &err);
        let path = backup.display();
        ui::warning(&format!(
            "Previous launcher backup retained at {path}: {err}"
        ));
    }
    ui::success(&format!("Binary updated to {}", release.tag_name));
    Ok(())
}

/// Refreshes everything but the launcher and the recorded version.
pub fn refresh_config_and_images(release: &Release, reference: &str) -> Result<()> {
    refresh_from(&raw_base(), release, reference)
}

fn refresh_from(raw_base: &str, release: &Release, reference: &str) -> Result<()> {
    ui::info("Syncing configuration files...");
    let version = version::bare(&release.tag_name);
    // A branch differs from the release, so its checksums cannot match.
    let pinned = reference == release.tag_name || reference == version;
    config_files::sync_from(raw_base, reference, pinned.then_some(release)).map_err(|err| {
        err.wrap("config sync (some configuration files may have changed; binary and version stamp unchanged)")
    })?;
    ui::info(&format!("Pulling Docker images ({version})..."));
    Compose::new().pull(version).map_err(|err| {
        err.wrap("configuration refreshed; image pull (some images may have downloaded; binary and version stamp unchanged)")
    })
}
