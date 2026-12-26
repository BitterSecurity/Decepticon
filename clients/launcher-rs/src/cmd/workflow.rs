//! The workflow that a start selects, checked before anything else happens.

use crate::cobra::Invocation;
use crate::internal::config::{self, Env};
use crate::internal::platform::go::{Error, Result};

#[cfg(test)]
mod tests;

const PREFIXES: [&str; 2] = ["DECEPTICON_WORKFLOW", "DECEPTICON_PLANNING_WORKFLOW"];

/// The selectors for the agent container. A flag wins over the process
/// environment, which wins over `.env`.
pub fn workflow_environment(call: &Invocation<'_>) -> Result<Env> {
    let configured = if config::env_exists() {
        config::load_env(config::env_path()).map_err(|err| err.wrap("load workflow config"))?
    } else {
        Env::new()
    };
    let mut selected = Env::new();
    for prefix in PREFIXES {
        for key in [format!("{prefix}_ID"), format!("{prefix}_VERSION")] {
            let value = match std::env::var_os(&key) {
                Some(value) => value.to_string_lossy().into_owned(),
                None => config::get(&configured, &key, ""),
            };
            if !value.is_empty() {
                selected.insert(key, value);
            }
        }
    }
    for (flag, key) in [
        ("workflow", "DECEPTICON_WORKFLOW_ID"),
        ("workflow-version", "DECEPTICON_WORKFLOW_VERSION"),
    ] {
        if call.changed(flag) {
            let value = call.string(flag);
            if value.is_empty() {
                return Err(Error::new(format!("--{flag} must not be empty")));
            }
            selected.insert(key.to_owned(), value.to_owned());
        }
    }
    PREFIXES
        .iter()
        .try_for_each(|prefix| check(&selected, prefix))?;
    Ok(selected)
}

fn check(selected: &Env, prefix: &str) -> Result<()> {
    let id = selected.get(&format!("{prefix}_ID"));
    let version = selected.get(&format!("{prefix}_VERSION"));
    if version.is_some() && id.is_none() {
        return Err(Error::new(format!("{prefix}_VERSION requires {prefix}_ID")));
    }
    if id.is_some_and(|id| !is_id(id)) {
        return Err(Error::new(format!(
            "invalid {prefix}_ID: use 1-128 lowercase letters, digits, underscores or hyphens, starting with a letter"
        )));
    }
    if version.is_some_and(|version| !is_version(version)) {
        return Err(Error::new(format!(
            "invalid {prefix}_VERSION: use 1-128 letters, digits, dots, underscores, plus signs or hyphens, starting with a letter or digit"
        )));
    }
    Ok(())
}

fn is_id(value: &str) -> bool {
    let allowed = |c: u8| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-');
    value.len() <= 128
        && value.starts_with(|c: char| c.is_ascii_lowercase())
        && value.bytes().all(allowed)
}

fn is_version(value: &str) -> bool {
    let allowed = |c: u8| c.is_ascii_alphanumeric() || b"._+-".contains(&c);
    value.len() <= 128
        && value.starts_with(|c: char| c.is_ascii_alphanumeric())
        && value.bytes().all(allowed)
}
