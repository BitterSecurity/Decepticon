//! Fetches and verifies the pinned MITRE ATT&CK STIX bundle.
//!
//! The builder itself stays offline. This explicit step downloads one immutable
//! release, checks its SHA-256 and moves it into place in one step.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use quantum_agent_harness::prelude::Fail;
use sha2::{Digest, Sha256};

use crate::python_tool::{os_error, python_error};

pub const ATTACK_VERSION: &str = "19.1";
pub const STIX_URL: &str = "https://raw.githubusercontent.com/mitre-attack/attack-stix-data/6c3719993d0401de199203ecc3f369544d9e091c/enterprise-attack/enterprise-attack-19.1.json";
pub const STIX_SHA256: &str = "bdf1ce86a4e604214c5076d37ae4dcb322678afc528df8492e6fdc1b554f5da3";

const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];
const TIMEOUT: Duration = Duration::from_secs(30);
const BLOCK: usize = 1024 * 1024;

/// What to download, what it must hash to, and the waits between attempts.
pub struct Release<'a> {
    pub url: &'a str,
    pub sha256: &'a str,
    pub retry_delays: &'a [Duration],
}

impl Release<'static> {
    pub const PINNED: Self = Self {
        url: STIX_URL,
        sha256: STIX_SHA256,
        retry_delays: &RETRY_DELAYS,
    };
}

fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| "/".into())
}

/// Python `Path.expanduser()` for the current user.
fn expand_user(path: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) => home().join(rest),
        Err(_) => path.into(),
    }
}

/// The path that the builder and this step both use when none is given.
pub fn default_bundle_path() -> PathBuf {
    match std::env::var_os("SKILLOGY_STIX_BUNDLE").filter(|path| !path.is_empty()) {
        Some(path) => expand_user(Path::new(&path)),
        None => home().join(format!(
            ".cache/skillogy/mitre/enterprise-attack-{ATTACK_VERSION}.json"
        )),
    }
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut digest = Sha256::new();
    let mut block = vec![0; BLOCK];
    loop {
        match file.read(&mut block)? {
            0 => return Ok(format!("{:x}", digest.finalize())),
            read => digest.update(&block[..read]),
        }
    }
}

fn validate(path: &Path, expected: &str) -> Result<(), Fail> {
    let actual = sha256_file(path).map_err(os_error)?;
    if actual == expected {
        return Ok(());
    }
    Err(python_error(
        "ValueError",
        format!(
            "{}: SHA-256 mismatch: expected {expected}, got {actual}. Delete the invalid file and rerun the bootstrap command.",
            path.display()
        ),
    ))
}

/// Opens the URL. Only transient HTTP failures are tried again.
async fn open(release: &Release<'_>) -> Result<reqwest::Response, Fail> {
    let failed = |error: reqwest::Error| python_error("URLError", error.to_string());
    let client = reqwest::Client::builder()
        .connect_timeout(TIMEOUT)
        .read_timeout(TIMEOUT)
        .build()
        .map_err(failed)?;
    let mut delays = release.retry_delays.iter();
    loop {
        let response = client.get(release.url).send().await.map_err(failed)?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        match delays.next() {
            Some(delay) if matches!(status.as_u16(), 429 | 500 | 502 | 503 | 504) => {
                tokio::time::sleep(*delay).await;
            }
            _ => return Err(python_error("HTTPError", format!("HTTP Error {status}"))),
        }
    }
}

async fn download(release: &Release<'_>, temporary: &Path) -> Result<(), Fail> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(temporary).map_err(os_error)?;
    let mut response = open(release).await?;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| python_error("IncompleteRead", error.to_string()))?
    {
        file.write_all(&chunk).map_err(os_error)?;
    }
    file.flush().map_err(os_error)?;
    validate(temporary, release.sha256)
}

/// Gives the path of a verified bundle, and downloads it only if it is absent.
///
/// An existing file is never replaced. If it has a wrong hash, the call fails.
pub async fn ensure_stix_bundle(
    destination: Option<&Path>,
    release: &Release<'_>,
) -> Result<PathBuf, Fail> {
    let output = destination.map_or_else(default_bundle_path, expand_user);
    if output.exists() {
        validate(&output, release.sha256)?;
        return Ok(output);
    }
    let name = output.file_name().unwrap_or_default().to_string_lossy();
    let temporary = output.with_file_name(format!(".{name}.{}", uuid::Uuid::new_v4().simple()));
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent).map_err(os_error)?;
    }
    let result = match download(release, &temporary).await {
        Ok(()) => std::fs::rename(&temporary, &output).map_err(os_error),
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => Ok(output),
        Err(error) => {
            if temporary.exists() {
                std::fs::remove_file(&temporary).map_err(os_error)?;
            }
            Err(error)
        }
    }
}
