use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use sha2::{Digest, Sha256};

use super::Release;
use crate::internal::platform::go::{self, Context, Error, Result, quote};
use crate::internal::platform::http::{HttpClient, Request};
use crate::internal::ui;

/// The digest of each path.
pub(super) type Manifest = BTreeMap<String, String>;

/// The checksums that a release published. Without a release, or for one that
/// is older than the checksums, there are none, and the user is told.
pub(super) fn fetch_manifest(
    client: &HttpClient,
    release: Option<&Release>,
    asset: &str,
) -> Result<Option<Manifest>> {
    let Some(release) = release else {
        ui::warning("No release pinned for sync — skipping checksum verification (branch mode).");
        return Ok(None);
    };
    let Some(url) = release.asset_url(asset) else {
        ui::warning(&format!(
            "{asset} missing from release {} — skipping checksum verification (pre-1.0.27 release).",
            release.tag_name
        ));
        return Ok(None);
    };
    let response = client
        .send(&Context::background(), &Request::get(url), usize::MAX)
        .map_err(|failure| Error::from(failure).wrap(format!("download {asset}")))?;
    if response.status != 200 {
        let status = response.status;
        return Err(Error::new(format!("download {asset}: HTTP {status}")));
    }
    parse_checksum_manifest(&response.body, response.body_error.as_ref()).map(Some)
}

/// Reads `<digest>  <path>` lines, where a `*` may mark a binary. An unreadable
/// line fails, because leaving it out would lose a check. `cut` tells why the
/// data is incomplete.
pub(super) fn parse_checksum_manifest(data: &[u8], cut: Option<&Error>) -> Result<Manifest> {
    let read = |err: &Error| err.wrap("read manifest");
    let mut manifest = Manifest::new();
    for line in go::scan_lines(data).map_err(|err| read(&err))? {
        let line = String::from_utf8_lossy(line);
        let mut fields = line.split_whitespace();
        let Some(digest) = fields.next() else {
            continue;
        };
        let path = fields.collect::<Vec<_>>().join(" ");
        if path.is_empty() {
            let line = quote(line.trim());
            return Err(Error::new(format!("malformed manifest line: {line}")));
        }
        let path = path.strip_prefix('*').unwrap_or(&path);
        manifest.insert(path.to_string(), digest.to_string());
    }
    cut.map_or(Ok(manifest), |err| Err(read(err)))
}

/// Checks the file against the entry for `name`.
pub(super) fn verify_against_manifest(file: &Path, name: &str, manifest: &Manifest) -> Result<()> {
    let expected = manifest.get(name).ok_or_else(|| {
        let name = quote(name);
        Error::new(format!("no checksum entry for {name} in manifest"))
    })?;
    let actual = sha256_file(file).map_err(|err| err.wrap(format!("hash {}", file.display())))?;
    if actual != *expected {
        return Err(Error::new(format!(
            "checksum mismatch for {name}\n  expected: {expected}\n  got:      {actual}"
        )));
    }
    Ok(())
}

pub(super) fn sha256_file(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path).map_err(|err| Error::file("open", path, &err))?;
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash).map_err(|err| Error::file("read", path, &err))?;
    Ok(go::hex(&hash.finalize()))
}
