use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};

use chrono::Utc;

use crate::internal::infracontrol::gofs::eval_symlinks;
use crate::internal::infracontrol::gostd::abs;
use crate::internal::platform::go::{Error, Result, join, read_file};
use crate::internal::platform::gojson::{
    Node, RawMessage, decode_first, go_struct, same_key, unmarshal,
};

const MAX_DESCRIPTOR: u64 = 16384;
const LIFETIME_MS: i64 = 60000;
const KEYS: [&str; 9] = [
    "protocol",
    "engagement_id",
    "run_id",
    "epoch",
    "endpoint",
    "transport",
    "bootstrap_token",
    "expires_at_ms",
    "host_commit",
];

go_struct! {
    struct Descriptor {
        protocol: String = "Protocol", "protocol";
        engagement: String = "EngagementID", "engagement_id";
        run: String = "RunID", "run_id";
        epoch: String = "Epoch", "epoch";
        endpoint: String = "Endpoint", "endpoint";
        transport: String = "Transport", "transport";
        bootstrap_token: String = "BootstrapToken", "bootstrap_token";
        expires_at_ms: i64 = "ExpiresAtMS", "expires_at_ms";
        host_commit: String = "HostCommit", "host_commit";
    }
}

fn unauthorized(why: impl std::fmt::Display) -> Error {
    Error::new(format!("UNAUTHORIZED_ADAPTER: {why}"))
}

fn incompatible(why: &str) -> Error {
    Error::new(format!("INCOMPATIBLE_RUNTIME: {why}"))
}

fn absolute(path: &Path) -> Result<PathBuf> {
    abs(path).map_err(|err| Error::file("getwd", path, &err))
}

fn is_private(info: &std::fs::Metadata) -> bool {
    info.mode() & 0o077 == 0
}

/// The registration and the socket to mount, with their paths in the container.
pub fn checked(
    home: &Path,
    source: &Path,
    engagement: &str,
) -> Result<[(PathBuf, &'static str); 2]> {
    let path = absolute(source)?;
    let run_dir = absolute(&join(&[home, Path::new("run")]))?;
    let canonical = eval_symlinks(&run_dir)
        .map_err(|err| unauthorized(format!("private Local run directory unavailable: {err}")))?;
    let direct = eval_symlinks(&path).is_ok_and(|resolved| {
        path.file_name()
            .is_some_and(|name| resolved == canonical.join(name))
    });
    if !direct || path.parent() != Some(&run_dir) {
        return Err(unauthorized(
            "descriptor must be a direct private Local run file",
        ));
    }
    let private = std::fs::symlink_metadata(&path)
        .is_ok_and(|info| info.is_file() && is_private(&info) && info.len() <= MAX_DESCRIPTOR);
    if !private {
        return Err(unauthorized("invalid descriptor file"));
    }
    let descriptor = parse(&read_file(&path)?)?;
    if !descriptor.is_current(engagement) {
        return Err(incompatible("browser registration mismatch or expiry"));
    }
    let socket = run_dir.join("browser.sock");
    if !std::fs::symlink_metadata(&socket).is_ok_and(|info| info.file_type().is_socket()) {
        return Err(incompatible("owned browser socket missing"));
    }
    Ok([
        (path, "/run/decepticon/browser.json"),
        (socket, "/run/decepticon/browser.sock"),
    ])
}

fn parse(raw: &[u8]) -> Result<Descriptor> {
    let malformed = |_| incompatible("malformed browser descriptor");
    let document: RawMessage = decode_first(raw).map_err(malformed)?;
    if let Some(Node::Object(members)) = &document.0 {
        let known = |key: &str| KEYS.iter().any(|name| same_key(key, name));
        if !members.iter().all(|(key, _)| known(key)) {
            return Err(incompatible("malformed browser descriptor"));
        }
    }
    let descriptor = decode_first(raw).map_err(malformed)?;
    unmarshal::<RawMessage>(raw).map_err(|_| incompatible("trailing browser descriptor data"))?;
    Ok(descriptor)
}

impl Descriptor {
    fn is_current(&self, engagement: &str) -> bool {
        let id = |byte: u8| byte.is_ascii_alphanumeric() || b"_-".contains(&byte);
        let now = Utc::now().timestamp_millis();
        let remaining = self.expires_at_ms.wrapping_sub(now);
        let bound = self.protocol == "owned-browser-v1"
            && self.transport == "unix"
            && self.endpoint == "http://127.0.0.1:1"
            && self.engagement == engagement;
        bound
            && (1..=128).contains(&self.run.len())
            && self.run.bytes().all(id)
            && is_lower_hex(&self.epoch, 64)
            && is_lower_hex(&self.bootstrap_token, 64)
            && is_lower_hex(&self.host_commit, 40)
            && (1..=LIFETIME_MS).contains(&remaining)
    }
}

fn is_lower_hex(value: &str, length: usize) -> bool {
    let hex = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
    value.len() == length && value.bytes().all(hex)
}

pub fn checked_directory(home: &Path, source: &Path) -> Result<PathBuf> {
    let expected = absolute(&join(&[home, Path::new("run/browser-runs")]))?;
    let Some(path) = abs(source).ok().filter(|path| *path == expected) else {
        return Err(unauthorized(
            "expected private Local run/browser-runs directory",
        ));
    };
    let private =
        std::fs::symlink_metadata(&path).is_ok_and(|info| info.is_dir() && is_private(&info));
    if !private {
        return Err(unauthorized("invalid private registration directory"));
    }
    Ok(path)
}
