//! The models that environment variables ask for.

use std::collections::BTreeSet;

use serde_json::Value;

use super::{Env, variable};
use crate::python_json::loads;
use crate::python_tool::strip;
use crate::python_url::SplitUrl;
use crate::python_value::text;

const PLACEHOLDER_TOKENS: [&str; 9] = [
    "placeholder",
    "not-used",
    "not_used",
    "dummy",
    "fake",
    "example",
    "changeme",
    "replace-me",
    "replace_me",
];

/// Names that end so choose how a model is used, not which one.
const CONTROL_SUFFIXES: [&str; 4] = ["PROFILE", "PROVIDER", "TEMPERATURE", "MAX_TOKENS"];

/// Whether a value was left as the template had it.
///
/// `role_models` has a wider check for whole model ids. This one is exactly the
/// check of the proxy.
fn is_placeholder(value: &str) -> bool {
    let value = strip(value);
    let lower = value.to_lowercase();
    let enclosed = |open: &str, close: &str| value.starts_with(open) && value.ends_with(close);
    matches!(
        lower.as_str(),
        "" | "none" | "null" | "-" | "n/a" | "na" | "todo"
    ) || lower.starts_with("your-")
        || lower.ends_with("-here")
        || (enclosed("__", "__") && value.chars().count() > 4)
        || enclosed("<", ">")
        || PLACEHOLDER_TOKENS.iter().any(|token| lower.contains(token))
}

/// Whether the variable holds a value that is not a placeholder.
pub(super) fn is_configured(env: &Env, name: &str) -> bool {
    !is_placeholder(variable(env, name))
}

/// The model that a value names, unless it is a placeholder.
fn clean(value: &str) -> Option<&str> {
    let value = strip(value);
    let slug = value.split_once('/').map_or(value, |(_, slug)| slug);
    (!is_placeholder(value) && !is_placeholder(slug)).then_some(value)
}

fn clean_variable<'a>(env: &'a Env, name: &str) -> Option<&'a str> {
    clean(variable(env, name))
}

fn names_a_model(variable: &str) -> bool {
    if matches!(variable, "DECEPTICON_MODEL" | "DECEPTICON_MODEL_FALLBACK") {
        return true;
    }
    let suffix = variable.strip_prefix("DECEPTICON_MODEL_");
    suffix.is_some_and(|suffix| !CONTROL_SUFFIXES.iter().any(|end| suffix.ends_with(end)))
}

/// Reads a JSON list, or names with commas between them.
fn extra_models(value: &str) -> Vec<String> {
    let Some(value) = clean(value) else {
        return Vec::new();
    };
    let names: Vec<String> = match loads(value) {
        Ok(Value::Array(items)) => items.iter().map(text).collect(),
        _ => value.split(',').map(str::to_owned).collect(),
    };
    let names = names.iter().filter_map(|name| clean(name));
    names.map(str::to_owned).collect()
}

fn has_prefix(model: &str, prefixes: &[&str]) -> bool {
    let lower = model.to_lowercase();
    prefixes.iter().any(|prefix| lower.starts_with(prefix))
}

fn ollama_model(env: &Env) -> Option<String> {
    let base = clean_variable(env, "OLLAMA_API_BASE");
    let model = clean_variable(env, "OLLAMA_MODEL");
    if model.is_none() && !strip(variable(env, "OLLAMA_MODEL")).is_empty() {
        return None;
    }
    let model = model.or(base.map(|_| "llama3.2"))?;
    // The old prefix is kept, so that the check of the name can explain it.
    Some(if has_prefix(model, &["ollama_chat/", "ollama/"]) {
        model.to_owned()
    } else {
        format!("ollama_chat/{model}")
    })
}

fn vllm_model(env: &Env) -> Option<String> {
    let either = |first: &str, second: &str| {
        clean_variable(env, first).or_else(|| clean_variable(env, second))
    };
    either("VLLM_API_BASE", "HOSTED_VLLM_API_BASE")?;
    let model = either("VLLM_MODEL", "HOSTED_VLLM_MODEL")?;
    Some(if has_prefix(model, &["hosted_vllm/", "vllm/"]) {
        model.to_owned()
    } else {
        format!("hosted_vllm/{model}")
    })
}

fn custom_openai_model(env: &Env) -> Option<String> {
    clean_variable(env, "CUSTOM_OPENAI_API_BASE")?;
    if !is_configured(env, "CUSTOM_OPENAI_API_KEY") {
        return None;
    }
    let given = strip(variable(env, "CUSTOM_OPENAI_MODEL"));
    let mut slug = if given.is_empty() {
        "gpt-4o-mini"
    } else {
        clean(given)?
    };
    while has_prefix(slug, &["custom/"]) {
        slug = &slug["custom/".len()..];
    }
    (!slug.is_empty()).then(|| format!("custom/{slug}"))
}

fn has_space(text: &str) -> bool {
    text.contains(|ch: char| ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}'))
}

fn compat_model(value: &str) -> Option<String> {
    let model = strip(value);
    let prefixed = has_prefix(model, &["compat/"]);
    let slug = if prefixed {
        &model["compat/".len()..]
    } else {
        model
    };
    if is_placeholder(slug) || has_space(slug) {
        return None;
    }
    Some(if prefixed {
        model.to_owned()
    } else {
        format!("compat/{model}")
    })
}

fn is_compat_endpoint(base: &str) -> bool {
    let Ok(url) = SplitUrl::parse(base) else {
        return false;
    };
    matches!(url.scheme.as_str(), "http" | "https")
        && url.hostname_or_none().is_some()
        && url.port().is_ok_and(|port| port != Some(0))
        && !has_space(base)
}

fn is_compat_key(key: &str) -> bool {
    let lower = key.to_lowercase();
    key.chars().count() >= 24
        && !lower.starts_with("your-")
        && !lower.ends_with("-key-here")
        // The first six tokens; the other checks accept the rest here.
        && !PLACEHOLDER_TOKENS[..6].iter().any(|token| lower.contains(token))
}

/// The models of the generic gateway, which is off until it has a URL and a key.
fn compat_models(env: &Env) -> Vec<String> {
    let base = clean_variable(env, "OPENAI_COMPAT_GATEWAY_API_BASE");
    let key = strip(variable(env, "OPENAI_COMPAT_GATEWAY_API_KEY"));
    if !base.is_some_and(is_compat_endpoint) || !is_compat_key(key) {
        return Vec::new();
    }
    let single = compat_model(variable(env, "OPENAI_COMPAT_GATEWAY_MODEL"));
    ["HIGH", "MID", "LOW"]
        .iter()
        .filter_map(|tier| {
            let name = format!("OPENAI_COMPAT_GATEWAY_MODEL_{tier}");
            compat_model(variable(env, &name)).or_else(|| single.clone())
        })
        .collect()
}

/// Every requested model id, sorted.
pub(super) fn requested_models(env: &Env) -> BTreeSet<String> {
    let direct = env.iter().filter(|(name, _)| names_a_model(name));
    let mut models: BTreeSet<String> = direct
        .filter_map(|(_, value)| clean(value))
        .map(str::to_owned)
        .collect();
    models.extend(extra_models(variable(env, "DECEPTICON_LITELLM_MODELS")));
    models.extend(ollama_model(env));
    models.extend(vllm_model(env));
    models.extend(custom_openai_model(env));
    models.extend(compat_models(env));
    models
}
