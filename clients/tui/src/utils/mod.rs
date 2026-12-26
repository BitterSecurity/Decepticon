//! Formatting, persistence and parsing helpers.

pub mod agents;
pub mod blue_bookmarks;
pub mod blue_cursor;
pub mod blue_text;
pub mod dotenv;
pub mod export_session;
pub mod format;
pub mod group_events;
pub mod keyboard_help;
pub mod markdown;
pub mod run_controls;
pub mod session_question;
pub mod terminal_text;
pub mod theme;
pub mod thread_store;
pub mod untrusted;

use sha2::{Digest, Sha256};

/// Lowercase hexadecimal SHA-256.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The CLI state directory for a file family.
pub fn state_dir(env: &crate::env::Env) -> std::path::PathBuf {
    env.get("DECEPTICON_STATE_DIR")
        .or_else(|| env.get("DECEPTICON_HOME"))
        .map_or_else(|| env.home().join(".decepticon"), std::path::PathBuf::from)
}

/// `writeFileSync(path, contents, { mode: 0o600 })`.
pub fn write_private(path: &str, contents: &str) -> crate::error::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(path)
        .map_err(|error| crate::error::Error::io(&error, "open", path))?;
    file.write_all(contents.as_bytes())
        .map_err(|error| crate::error::Error::io(&error, "write", ""))
}
