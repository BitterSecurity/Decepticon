//! Finds published releases and installs them: configuration, images and the
//! launcher itself. Whatever a release has checksums for is verified before it
//! takes effect.

mod checksums;
mod config_files;
mod prompt;
mod recover;
mod reexec;
mod release;
mod self_update;
#[cfg(test)]
mod tests;
mod version;

pub use config_files::sync_config_files;
pub use prompt::{notify_if_update_available, prompt_if_update_available};
pub use recover::recover_release_config;
pub use release::{Asset, Channel, Release, fetch_release, resolve_channel};
pub use self_update::{cleanup_old_binary, self_update};
pub use version::compare_versions;

use std::path::Path;

use super::compose::Compose;
use super::config;
use super::platform::go::{self, Result};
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

/// Records the installed version for Compose, without a leading `v`.
pub fn write_version(version: &str) -> Result<()> {
    let path = go::join(&[&config::decepticon_home(), Path::new(".version")]);
    go::write_file(path, version::bare(version).as_bytes(), 0o644)
}

/// Installs a release. `reference` is what the configuration comes from: the
/// release's tag, or a branch.
///
/// It stops at the first failure. What was already refreshed stays, and the
/// error says so. The recorded version changes only when everything worked.
pub fn apply_update(release: &Release, reference: &str) -> Result<()> {
    refresh_config_and_images(release, reference)?;
    self_update(release)
        .map_err(|err| err.wrap("configuration and Docker images refreshed; binary update"))?;
    write_version(&release.tag_name).map_err(|err| {
        err.wrap(format!(
            "configuration, Docker images, and binary updated to {}; write version stamp",
            release.tag_name
        ))
    })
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
