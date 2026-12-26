use std::path::{Path, PathBuf};
use std::time::Duration;

use super::checksums::{Manifest, fetch_manifest, verify_against_manifest};
use super::{CONFIG_MANIFEST_ASSET, Release, raw_base};
use crate::internal::config;
use crate::internal::platform::go::{self, Context, Error, Result};
use crate::internal::platform::http::{HttpClient, Request};
use crate::internal::ui;

/// The configuration that comes from the repository. The opscontrol overlay is
/// missing here because the launcher writes it itself.
const FILES: [&str; 2] = ["docker-compose.yml", "config/litellm.yaml"];

/// Downloads the configuration from a branch or tag. With a release, each file
/// has to match the release's checksums before it replaces the present one.
pub fn sync_config_files(branch: &str, release: Option<&Release>) -> Result<()> {
    sync_from(&raw_base(), branch, release)
}

pub(super) fn sync_from(raw_base: &str, branch: &str, release: Option<&Release>) -> Result<()> {
    let client = HttpClient::new(Duration::from_secs(30));
    let manifest = fetch_manifest(&client, release, CONFIG_MANIFEST_ASSET)?;
    let home = config::decepticon_home();
    for name in FILES {
        let url = format!("{raw_base}/{branch}/{name}");
        let target = go::join(&[&home, Path::new(name)]);
        replace(&client, &url, &target, name, manifest.as_ref()).map_err(|err| err.wrap(name))?;
        ui::success(&format!("Updated {name}"));
    }
    Ok(())
}

/// Removes the file at the end, whatever happened.
struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        // After success it was renamed and is not there.
        let _ = std::fs::remove_file(&self.0);
    }
}

fn replace(
    client: &HttpClient,
    url: &str,
    target: &Path,
    name: &str,
    manifest: Option<&Manifest>,
) -> Result<()> {
    let temporary = Temporary(PathBuf::from(format!("{}.tmp", target.display())));
    download_file(client, url, &temporary.0)?;
    if let Some(manifest) = manifest {
        verify_against_manifest(&temporary.0, name, manifest)?;
    }
    go::rename(&temporary.0, target).map_err(|err| err.wrap("rename"))
}

/// Writes nothing before the whole body arrived.
pub(super) fn download_file(client: &HttpClient, url: &str, target: &Path) -> Result<()> {
    let response = client
        .send(&Context::background(), &Request::get(url), usize::MAX)
        .map_err(|failure| Error::from(failure).wrap("download"))?;
    if response.status != 200 {
        let status = response.status;
        return Err(Error::new(format!("download: HTTP {status}")));
    }
    if let Some(dir) = target.parent() {
        go::mkdir_all(dir, 0o755)?;
    }
    let data = response.read_all().map_err(|err| err.wrap("read"))?;
    go::write_file(target, data, 0o600)
}
