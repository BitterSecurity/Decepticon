//! The settings of one session that a flag, the environment or `.env` chooses.

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::cobra::Invocation;
use crate::internal::config::{self, Env};
use crate::internal::platform::go::{Error, Result};
use crate::internal::platform::gojson;

const FALLBACK_MODELS: &str = "DECEPTICON_LLM__FALLBACK_MODELS";
const EFFORT: &str = "DECEPTICON_LLM__EFFORT";
const AUTOCOMPACT: &str = "DECEPTICON_LLM__AUTOCOMPACT";
const MAX_FALLBACK_MODELS: usize = 8;

static MODEL_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new("^[A-Za-z0-9][A-Za-z0-9._:/+@-]{0,255}$").expect("the pattern is a constant")
});

/// The checked settings by the name of their variable. One that nothing
/// chooses is left out.
pub fn runtime_controls_environment(call: &Invocation<'_>) -> Result<Env> {
    let loaded = match config::env_exists() {
        true => {
            config::load_env(config::env_path()).map_err(|err| err.wrap("load runtime controls"))?
        }
        false => Env::new(),
    };
    let mut selected = Env::new();
    let settings = [
        ("fallback-model", FALLBACK_MODELS, fallback_models as Check),
        ("effort", EFFORT, effort),
        ("autocompact", AUTOCOMPACT, autocompact),
    ];
    for (flag, name, _) in settings {
        let value = chosen(call, &loaded, flag, name)?;
        if !value.is_empty() {
            selected.insert(name.to_string(), value);
        }
    }
    for (_, name, check) in settings {
        if let Some(value) = selected.get_mut(name) {
            *value = check(value)?;
        }
    }
    Ok(selected)
}

type Check = fn(&str) -> Result<String>;

/// A variable counts even if it is empty; an empty flag is a mistake.
fn chosen(call: &Invocation<'_>, loaded: &Env, flag: &str, name: &str) -> Result<String> {
    if call.changed(flag) {
        return match call.string(flag).trim() {
            "" => Err(Error::new(format!("--{flag} must not be empty"))),
            value => Ok(value.to_string()),
        };
    }
    let inherited = std::env::var_os(name).map(|value| value.to_string_lossy().into_owned());
    let value = inherited.or_else(|| loaded.get(name).cloned());
    Ok(value.unwrap_or_default().trim().to_string())
}

fn fallback_models(value: &str) -> Result<String> {
    let models: Vec<String> = match value {
        "auto" | "null" => return Ok("null".to_string()),
        "none" => Vec::new(),
        list if list.starts_with('[') => gojson::unmarshal(list.as_bytes())
            .map_err(|_| Error::new("fallback models must be a model list, auto or none"))?,
        list => list.split(',').map(|id| id.trim().to_string()).collect(),
    };
    if models.len() > MAX_FALLBACK_MODELS {
        return Err(Error::new("fallback models allow at most 8 IDs"));
    }
    let mut seen = HashSet::new();
    if !models
        .iter()
        .all(|id| MODEL_ID.is_match(id) && seen.insert(id))
    {
        return Err(Error::new("fallback models must be unique valid model IDs"));
    }
    serde_json::to_string(&models).map_err(|err| Error::new(err.to_string()))
}

fn effort(value: &str) -> Result<String> {
    match value {
        "auto" | "low" | "medium" | "high" | "max" => Ok(value.to_string()),
        _ => Err(Error::new("effort must be auto, low, medium, high or max")),
    }
}

fn autocompact(value: &str) -> Result<String> {
    if value == "auto" {
        return Ok(value.to_string());
    }
    let digits = value.bytes().all(|byte| byte.is_ascii_digit());
    let tokens = value.parse::<u64>().ok().filter(|_| digits);
    match tokens {
        Some(tokens @ 1024..=10_000_000) => Ok(tokens.to_string()),
        _ => Err(Error::new(
            "autocompact must be auto or 1024–10000000 tokens",
        )),
    }
}
