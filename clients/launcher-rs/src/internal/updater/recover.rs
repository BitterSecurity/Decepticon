use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tempfile::NamedTempFile;

use super::checksums::{Manifest, parse_checksum_manifest, verify_against_manifest};
use super::version::display_version;
use super::{CONFIG_MANIFEST_ASSET, Release, api_base, raw_base};
use crate::internal::config;
use crate::internal::platform::go::{self, Context, Error, Result};
use crate::internal::platform::http::{HttpClient, Request, Response};

const LIMIT: usize = 4 << 20;

/// Restores configuration files that are missing, from the installed release.
/// It never follows the update channel and never overwrites a file.
pub fn recover_release_config(ctx: &Context, version: &str) -> Result<()> {
    let home = config::decepticon_home();
    let tag = display_version(version);
    recover_from(ctx, &home, &tag, &api_base(), &raw_base())
}

pub(super) fn recover_from(
    ctx: &Context,
    home: &Path,
    tag: &str,
    api_base: &str,
    raw_base: &str,
) -> Result<()> {
    let missing = missing_files(home)?;
    if missing.is_empty() {
        return Ok(());
    }
    let ctx = ctx.with_timeout(Duration::from_secs(30));
    let manifest = fetch_manifest(&ctx, tag, api_base)?;
    let mut staged = Vec::new();
    for name in missing {
        let url = format!("{raw_base}/{}/{name}", path_escape(tag));
        let target = go::join(&[home, Path::new(name)]);
        staged.push((stage(&ctx, &url, name, &target, &manifest)?, target));
    }
    // Only now, when every file is verified. A link fails if a file appeared.
    for (file, target) in staged {
        std::fs::hard_link(file.path(), &target).map_err(|err| {
            Error::link("link", file.path(), &target, &err)
                .wrap("restore missing configuration without overwriting existing files")
        })?;
    }
    Ok(())
}

fn missing_files(home: &Path) -> Result<Vec<&'static str>> {
    let mut missing = Vec::new();
    for name in ["config/litellm.yaml", "docker-compose.yml"] {
        let path = go::join(&[home, Path::new(name)]);
        match std::fs::symlink_metadata(&path) {
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => missing.push(name),
            Err(err) => {
                let err = Error::file("lstat", &path, &err);
                return Err(err.wrap(format!("inspect {name}")));
            }
        }
    }
    Ok(missing)
}

fn open(ctx: &Context, url: &str) -> Result<Response> {
    let client = HttpClient::new(Duration::from_secs(10));
    let response = client.send(ctx, &Request::get(url), LIMIT + 1)?;
    if response.status != 200 {
        return Err(Error::new(format!("HTTP {}", response.status)));
    }
    Ok(response)
}

/// The checksums of exactly this release, without which nothing is restored.
fn fetch_manifest(ctx: &Context, tag: &str, api_base: &str) -> Result<Manifest> {
    let url = format!("{api_base}/releases/tags/{}", path_escape(tag));
    let mut response =
        open(ctx, &url).map_err(|err| err.wrap(format!("fetch installed release {tag}")))?;
    response.body.truncate(LIMIT);
    let release: Release = response
        .decode()
        .map_err(|err| err.wrap(format!("decode installed release {tag}")))?;
    let url = release
        .asset_url(CONFIG_MANIFEST_ASSET)
        .filter(|_| release.tag_name == tag && !release.draft)
        .ok_or_else(|| {
            Error::new(format!(
                "no published configuration manifest for installed release {tag}"
            ))
        })?;
    let response =
        open(ctx, url).map_err(|err| err.wrap(format!("fetch {CONFIG_MANIFEST_ASSET}")))?;
    let manifest = parse_checksum_manifest(&response.body, response.body_error.as_ref())
        .map_err(|err| err.wrap(format!("read {CONFIG_MANIFEST_ASSET}")))?;
    if response.body.len() > LIMIT {
        return Err(too_large(CONFIG_MANIFEST_ASSET));
    }
    Ok(manifest)
}

fn too_large(name: &str) -> Error {
    Error::new(format!("{name} exceeds the download limit"))
}

/// Downloads a file next to its target and verifies it there.
fn stage(
    ctx: &Context,
    url: &str,
    name: &str,
    target: &Path,
    manifest: &Manifest,
) -> Result<NamedTempFile> {
    let dir = target.parent().map_or_else(PathBuf::new, Path::to_path_buf);
    go::mkdir_all(&dir, 0o755)?;
    let mut file = go::create_temp(&dir, ".release-config-*")?;
    let response = open(ctx, url).map_err(|err| err.wrap(format!("download {name}")))?;
    let staging = |err: Error| err.wrap(format!("stage {name}"));
    let body = response.read_all().map_err(staging)?;
    file.write_all(body)
        .map_err(|err| staging(Error::file("write", file.path(), &err)))?;
    if body.len() > LIMIT {
        return Err(too_large(name));
    }
    verify_against_manifest(file.path(), name, manifest)?;
    Ok(file)
}

/// `url.PathEscape`.
pub(super) fn path_escape(text: &str) -> String {
    let keep = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.~$&+=:@".contains(&byte);
    text.bytes()
        .map(|byte| match keep(byte) {
            true => char::from(byte).to_string(),
            false => format!("%{byte:02X}"),
        })
        .collect()
}
