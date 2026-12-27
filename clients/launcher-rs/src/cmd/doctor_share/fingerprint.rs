use std::fs::Metadata;
use std::io::{self, Read as _};
use std::path::Path;

use serde::Serialize;
use sha2::{Digest as _, Sha256};

use crate::internal::config;
use crate::internal::platform::go::{hex, join};

const LIMIT: u64 = 4 << 20;

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ConfigFingerprint {
    pub name: &'static str,
    pub status: &'static str,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sha256: String,
}

/// Describes a file by its digest. A link is not followed, and a file that
/// changes while it is read has no digest.
pub fn fingerprint_config(name: &'static str) -> ConfigFingerprint {
    let path = join(&[&*config::decepticon_home(), Path::new(name)]);
    let status = |status| ConfigFingerprint {
        name,
        status,
        sha256: String::new(),
    };
    let info = match std::fs::symlink_metadata(&path) {
        Ok(info) if info.is_file() => info,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return status("missing"),
        _ => return status("unavailable"),
    };
    if info.len() > LIMIT {
        return status("too_large");
    }
    match digest(&path, &info) {
        Ok(Some(sha256)) => ConfigFingerprint {
            name,
            status: "observed",
            sha256,
        },
        _ => status("unavailable"),
    }
}

fn digest(path: &Path, before: &Metadata) -> io::Result<Option<String>> {
    let mut digest = Sha256::new();
    let mut file = std::fs::File::open(path)?.take(LIMIT + 1);
    let count = io::copy(&mut file, &mut digest)?;
    let after = std::fs::metadata(path)?;
    let unchanged = count == before.len()
        && after.len() == count
        && same_file(before, &after)
        && after.modified()? == before.modified()?;
    Ok(unchanged.then(|| hex(&digest.finalize())))
}

#[cfg(unix)]
fn same_file(a: &Metadata, b: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

/// The standard library offers no file index here, so the creation time has to
/// tell a replaced file from the one before.
#[cfg(windows)]
fn same_file(a: &Metadata, b: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    a.creation_time() == b.creation_time() && a.file_attributes() == b.file_attributes()
}
