//! Installs the Decepticon skill for other coding agents, from a local
//! directory or from the release that matches the launcher.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Utc;
use sha2::{Digest, Sha256};

use super::platform::go::{self, Context, Error, Result};
use super::platform::http::{HttpClient, Request};

const FILES: [&str; 3] = ["SKILL.md", "reference.md", "examples.md"];

const RAW_BASE: &str = "https://raw.githubusercontent.com/BitterSecurity/Decepticon";
const RELEASE_BASE: &str = "https://github.com/BitterSecurity/Decepticon/releases/download";

const MAX_MANIFEST: usize = 16 << 10;
const MAX_FILE: usize = 256 << 10;

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// `codex`, `claude`, `opencode` or `both`, which means the first two.
    pub client: String,
    /// A directory to install from instead of the release.
    pub source: String,
    pub version: String,
    /// Replaces a skill that differs, after a backup.
    pub force: bool,
}

/// The content of each of [`FILES`], in the same order.
type Bundle = [Vec<u8>; FILES.len()];

/// Reports each directory that holds the skill now, also when a later one fails.
pub fn install(ctx: &Context, options: &Options, mut installed: impl FnMut(&Path)) -> Result<()> {
    let destinations = destinations(&options.client)?;
    let bundle = load(ctx, options)?;
    for destination in &destinations {
        write(destination, &bundle, options.force)?;
        installed(destination);
    }
    Ok(())
}

fn destinations(client: &str) -> Result<Vec<PathBuf>> {
    let home = go::user_home_dir().map_err(|err| err.wrap("resolve home directory"))?;
    let base = |variable: &str, fallback: &str| match go::getenv(variable) {
        value if value.is_empty() => home.join(fallback),
        value => PathBuf::from(value),
    };
    let codex = || go::join(&[base("CODEX_HOME", ".agents"), "skills/decepticon".into()]);
    let claude = || go::join(&[&home, Path::new(".claude/skills/decepticon")]);
    match client {
        "codex" => Ok(vec![codex()]),
        "claude" => Ok(vec![claude()]),
        "opencode" => {
            let config = base("XDG_CONFIG_HOME", ".config");
            Ok(vec![go::join(&[
                config,
                "opencode/skills/decepticon".into(),
            ])])
        }
        "both" => Ok(vec![codex(), claude()]),
        _ => Err(Error::new(
            "client must be codex, claude, opencode, or both",
        )),
    }
}

fn load(ctx: &Context, options: &Options) -> Result<Bundle> {
    if !options.source.is_empty() {
        return each_file(|name| {
            go::read_file(go::join(&[&options.source, name]))
                .map_err(|err| err.wrap(format!("read {name}")))
        });
    }
    let version = options.version.trim();
    let version = version.strip_prefix('v').unwrap_or(version);
    if version.is_empty() || version == "dev" {
        return Err(Error::new(
            "development builds require --from <skill-directory>",
        ));
    }
    fetch(ctx, version, RAW_BASE, RELEASE_BASE)
}

fn each_file(mut read: impl FnMut(&str) -> Result<Vec<u8>>) -> Result<Bundle> {
    let mut bundle = Bundle::default();
    for (content, name) in bundle.iter_mut().zip(FILES) {
        *content = read(name)?;
    }
    Ok(bundle)
}

/// Accepts a file only with the checksum that the release lists for it.
fn fetch(ctx: &Context, version: &str, raw_base: &str, release_base: &str) -> Result<Bundle> {
    let url = format!("{release_base}/v{version}/agent-skill-checksums.txt");
    let manifest = get(ctx, &url, MAX_MANIFEST).map_err(|err| err.wrap("fetch skill checksums"))?;
    let manifest = String::from_utf8_lossy(&manifest);
    each_file(|name| {
        let path = format!("skills/decepticon/{name}");
        let digest = listed_digest(&manifest, &path)
            .ok_or_else(|| Error::new(format!("skill checksums missing {path}")))?;
        let url = format!("{raw_base}/v{version}/{path}");
        let data = get(ctx, &url, MAX_FILE).map_err(|err| err.wrap(format!("fetch {name}")))?;
        if !go::hex(&Sha256::digest(&data)).eq_ignore_ascii_case(digest) {
            return Err(Error::new(format!("checksum mismatch for {name}")));
        }
        Ok(data)
    })
}

/// The last line of the manifest that names the path.
fn listed_digest<'a>(manifest: &'a str, path: &str) -> Option<&'a str> {
    manifest.lines().rev().find_map(|line| {
        let mut fields = line.split_whitespace();
        let entry = (fields.next()?, fields.next()?, fields.next());
        match entry {
            (digest, name, None) if name == path => Some(digest),
            _ => None,
        }
    })
}

fn get(ctx: &Context, url: &str, limit: usize) -> Result<Vec<u8>> {
    let client = HttpClient::new(Duration::from_secs(20));
    let response = client.send(ctx, &Request::get(url), limit + 1)?;
    if response.status != 200 {
        let status = response.status;
        return Err(Error::new(format!("HTTP {status} from {url}")));
    }
    let data = response.read_all()?;
    if data.len() > limit {
        return Err(Error::new(format!("response exceeds {limit} bytes")));
    }
    Ok(data.to_vec())
}

/// Whether there is a skill, without following a link in its place.
fn is_present(destination: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(destination) {
        Ok(info) if info.is_dir() => Ok(true),
        Ok(_) => Err(Error::new(format!(
            "{} exists and is not a directory",
            destination.display()
        ))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(Error::file("lstat", destination, &err)),
    }
}

fn is_equal(destination: &Path, bundle: &Bundle) -> bool {
    let same = |(name, content): (&str, &Vec<u8>)| {
        go::read_file(destination.join(name)).is_ok_and(|data| data == *content)
    };
    FILES.into_iter().zip(bundle).all(same)
}

/// Prepares the skill next to its destination and moves it there in one step.
fn write(destination: &Path, bundle: &Bundle, force: bool) -> Result<()> {
    let present = is_present(destination)?;
    if present && is_equal(destination, bundle) {
        return Ok(());
    }
    if present && !force {
        return Err(Error::new(format!(
            "{} already differs; use --force to back it up and replace it",
            destination.display()
        )));
    }
    let parent = destination.parent().unwrap_or(destination);
    go::mkdir_all(parent, 0o755)?;
    let mut stage = tempfile::Builder::new();
    stage.prefix(".decepticon-skill-");
    #[cfg(unix)]
    stage.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let stage = stage
        .tempdir_in(parent)
        .map_err(|err| Error::file("mkdir", &parent.join(".decepticon-skill-*"), &err))?;
    for (name, content) in FILES.into_iter().zip(bundle) {
        go::write_file(stage.path().join(name), content, 0o644)?;
    }
    if !present {
        return go::rename(stage.path(), destination);
    }
    let time = Utc::now().format("%Y%m%dT%H%M%S%.9f");
    let backup = PathBuf::from(format!("{}.backup-{time}", destination.display()));
    go::rename(destination, &backup)?;
    go::rename(stage.path(), destination).inspect_err(|_| {
        // The error to report is the one that made this necessary.
        let _ = go::rename(&backup, destination);
    })
}

#[cfg(test)]
mod tests;
