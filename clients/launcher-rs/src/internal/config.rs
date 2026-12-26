//! Port of `clients/launcher/internal/config`: the launcher's home directory
//! and its `.env` file.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::internal::platform::go::{self, Result};

mod auth;
mod envfile;
mod private;
mod providers;
mod role_coverage;
mod secrets;
mod startup;

pub use auth::{API_KEY_NAMES, is_placeholder, validate_api_keys, validate_auth};
pub use envfile::{
    append_env_line, backfill_env_from_embed, migrate_active_compose_profiles, set_env_key,
    set_env_keys, write_env, write_env_from_embed,
};
pub use private::{protect_private_file, write_private_file};
pub use providers::{has_usable_provider, provider_problem, usable_providers};
pub use role_coverage::profile_coverage_problem;
pub use secrets::{InstallationSecrets, new_installation_secrets};
pub use startup::startup_timeout_seconds;

/// The `.env` file a new installation starts from.
pub const ENV_TEMPLATE: &str = include_str!("config/env.example");

pub const DEFAULT_HOME: &str = ".decepticon";
pub const ENV_FILE_NAME: &str = ".env";

/// Settings by name. Ordered, so that settings added to a file and reported
/// problems come in the same order every time.
pub type Env = BTreeMap<String, String>;

/// `$DECEPTICON_HOME`, or `~/.decepticon`.
pub fn decepticon_home() -> PathBuf {
    if let Some(home) = std::env::var_os("DECEPTICON_HOME").filter(|home| !home.is_empty()) {
        return PathBuf::from(home);
    }
    let home = go::user_home_dir().unwrap_or_else(|_| PathBuf::from("~"));
    go::join(&[home.as_path(), Path::new(DEFAULT_HOME)])
}

pub fn env_path() -> PathBuf {
    go::join(&[decepticon_home().as_path(), Path::new(ENV_FILE_NAME)])
}

pub fn env_exists() -> bool {
    go::exists(env_path())
}

/// Reads a `.env` file, skipping comments and lines that set nothing.
pub fn load_env(path: impl AsRef<Path>) -> Result<Env> {
    let data = go::read_file(path).map_err(|err| err.wrap("open env file"))?;
    let lines = go::scan_lines(&data).map_err(|err| err.wrap("read env file"))?;
    let mut env = Env::new();
    for line in lines {
        let line = String::from_utf8_lossy(line);
        if let Some((key, value)) = active_setting(&line) {
            env.insert(key.to_string(), value.to_string());
        }
    }
    Ok(env)
}

/// A setting's value, or `fallback` when it is unset or empty.
pub fn get(env: &Env, key: &str, fallback: &str) -> String {
    env.get(key)
        .filter(|value| !value.is_empty())
        .map_or(fallback, String::as_str)
        .to_string()
}

/// The setting on a line that is neither blank nor a comment.
fn active_setting(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    parse_env_line(line)
}

/// Splits `KEY=VALUE` and removes one pair of matching quotes.
fn parse_env_line(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.split_once('=').filter(|(key, _)| !key.is_empty())?;
    let value = value.trim();
    let unquoted = ['"', '\'']
        .into_iter()
        .find_map(|quote| value.strip_prefix(quote)?.strip_suffix(quote));
    Some((key.trim(), unquoted.unwrap_or(value)))
}

/// `env[name]`, empty when it is unset.
fn value<'a>(env: &'a Env, name: &str) -> &'a str {
    env.get(name).map_or("", String::as_str)
}

#[cfg(test)]
mod tests;
