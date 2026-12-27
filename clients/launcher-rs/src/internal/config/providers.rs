//! Which model providers a `.env` file configures completely.
//!
//! The onboarding wizard, the decision to keep an existing `.env` and the
//! startup check share this judgment. A provider counts only when its whole
//! credential set holds real values: an OAuth toggle without a token or a
//! credential file is an intention, and a real base URL beside a placeholder
//! model is the stock template. Method names are those of `AuthMethod` in
//! decepticon_core. Providers the wizard does not offer are included, so that a
//! `.env` written by hand is not overwritten.

use std::path::{Path, PathBuf};

use super::auth::{
    has_claude_credentials_at, has_key_rule, is_truthy, json_object_file, key_format_problem,
};
use super::{Env, is_placeholder, value};
use crate::internal::platform::go;

mod tables;

pub(super) use tables::OAUTH_PROVIDERS;
use tables::{OAuthProvider, PROVIDER_METHODS, SINGLE_KEY_PROVIDERS};

/// The methods whose credentials are complete. `home_dir` is where OAuth
/// credential files are; empty means the user's home directory.
pub fn usable_providers(env: &Env, home_dir: &str) -> Vec<String> {
    PROVIDER_METHODS
        .into_iter()
        .filter(|method| provider_problem(env, home_dir, method).is_none())
        .map(str::to_string)
        .collect()
}

pub fn has_usable_provider(env: &Env, home_dir: &str) -> bool {
    PROVIDER_METHODS
        .into_iter()
        .any(|method| provider_problem(env, home_dir, method).is_none())
}

/// Why `method` is not usable, naming variables and files but never a value;
/// `None` when it is usable.
pub fn provider_problem(env: &Env, home_dir: &str, method: &str) -> Option<String> {
    let single_key = SINGLE_KEY_PROVIDERS
        .iter()
        .find(|(name, _)| *name == method);
    if let Some((_, key)) = single_key {
        return key_problem(env, key);
    }
    if let Some(provider) = OAUTH_PROVIDERS.iter().find(|p| p.method == method) {
        return oauth_problem(env, home_dir, provider);
    }
    if let Some(names) = local_fields(method) {
        return local_problem(env, names);
    }
    match method {
        "github_models_api" => github_problem(env),
        "bedrock_api" => bedrock_problem(env),
        "vertex_api" => vertex_problem(env),
        "azure_api" => fields_problem(env, &["AZURE_API_KEY", "AZURE_API_BASE"])
            .or_else(|| optional_fields_problem(env, &["AZURE_API_VERSION"])),
        "cloudflare_gateway_api" => fields_problem(
            env,
            &[
                "CLOUDFLARE_AI_GATEWAY_API_KEY",
                "CLOUDFLARE_AI_GATEWAY_API_BASE",
            ],
        ),
        "custom_openai_api" => {
            fields_problem(env, &["CUSTOM_OPENAI_API_BASE", "CUSTOM_OPENAI_API_KEY"])
                .or_else(|| optional_fields_problem(env, &["CUSTOM_OPENAI_MODEL"]))
        }
        "openai_compat_gateway_api" => compat_gateway_problem(env),
        _ => Some(format!("unknown auth method {}", go::quote(method))),
    }
}

fn local_fields(method: &str) -> Option<&'static [&'static str]> {
    Some(match method {
        "lmstudio_local" => &["LMSTUDIO_API_BASE", "LMSTUDIO_MODEL"],
        "ollama_local" => &["OLLAMA_API_BASE", "OLLAMA_MODEL"],
        "llamacpp_local" => &["LLAMACPP_API_BASE", "LLAMACPP_MODEL"],
        "ollama_cloud" => &[
            "OLLAMA_CLOUD_API_BASE",
            "OLLAMA_CLOUD_MODEL",
            "OLLAMA_CLOUD_API_KEY",
            "OLLAMA_API_KEY",
        ],
        _ => return None,
    })
}

/// LiteLLM reads `GITHUB_API_KEY` and the documentation names `GITHUB_TOKEN`;
/// a file written by hand may have either.
fn github_problem(env: &Env) -> Option<String> {
    if key_problem(env, "GITHUB_TOKEN").is_none() || real_value(env, "GITHUB_API_KEY") {
        return None;
    }
    Some("GITHUB_TOKEN is missing or a placeholder".to_string())
}

/// Access key IDs are shorter than the general key length, so they have their
/// own rule. The region is optional, but a placeholder would be sent as it is.
fn bedrock_problem(env: &Env) -> Option<String> {
    if !valid_aws_access_key_id(value(env, "AWS_ACCESS_KEY_ID").trim()) {
        return Some(
            "AWS_ACCESS_KEY_ID is missing, a placeholder, or not a 20-character AKIA/ASIA id"
                .to_string(),
        );
    }
    let secret = value(env, "AWS_SECRET_ACCESS_KEY").trim();
    if is_placeholder(secret) || secret.len() < 40 {
        return Some("AWS_SECRET_ACCESS_KEY is missing, a placeholder, or shorter than a real 40-character secret".to_string());
    }
    optional_fields_problem(env, &["AWS_REGION_NAME", "AWS_REGION"])
}

fn vertex_problem(env: &Env) -> Option<String> {
    const CREDENTIALS: &str = "GOOGLE_APPLICATION_CREDENTIALS";
    if let Some(problem) = fields_problem(env, &[CREDENTIALS, "VERTEXAI_PROJECT"]) {
        return Some(problem);
    }
    let file = std::fs::metadata(value(env, CREDENTIALS).trim());
    if !file.is_ok_and(|info| !info.is_dir()) {
        return Some(format!("{CREDENTIALS} does not point at an existing file"));
    }
    optional_fields_problem(env, &["VERTEXAI_LOCATION"])
}

fn compat_gateway_problem(env: &Env) -> Option<String> {
    let required = [
        "OPENAI_COMPAT_GATEWAY_API_BASE",
        "OPENAI_COMPAT_GATEWAY_API_KEY",
    ];
    if let Some(problem) = fields_problem(env, &required) {
        return Some(problem);
    }
    let models = [
        "OPENAI_COMPAT_GATEWAY_MODEL",
        "OPENAI_COMPAT_GATEWAY_MODEL_HIGH",
        "OPENAI_COMPAT_GATEWAY_MODEL_MID",
        "OPENAI_COMPAT_GATEWAY_MODEL_LOW",
    ];
    if models.iter().any(|name| real_value(env, name)) {
        return None;
    }
    Some("OPENAI_COMPAT_GATEWAY_MODEL (or a per-tier _HIGH/_MID/_LOW variant) is missing or a placeholder".to_string())
}

fn real_value(env: &Env, name: &str) -> bool {
    !is_placeholder(value(env, name))
}

fn key_problem(env: &Env, name: &str) -> Option<String> {
    if !real_value(env, name) {
        return Some(format!("{name} is missing or a placeholder"));
    }
    if !has_key_rule(name) {
        return None;
    }
    key_format_problem(name, value(env, name).trim())
        .map(|reason| format!("{name} looks malformed ({reason})"))
}

/// Requires a real value in every field.
fn fields_problem(env: &Env, names: &[&str]) -> Option<String> {
    let missing: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| !real_value(env, name) || embedded_placeholder(name, value(env, name)))
        .collect();
    (!missing.is_empty()).then(|| format!("{} missing or placeholder", missing.join(", ")))
}

/// Finds a template part inside a value, such as the host name
/// `your-resource.openai.azure.com`. Real keys can contain these by chance.
fn embedded_placeholder(name: &str, value: &str) -> bool {
    if name.ends_with("_KEY") || name.ends_with("_TOKEN") {
        return false;
    }
    let lower = value.to_lowercase();
    lower.contains("your-") || lower.contains("-here")
}

/// As the runtime does for local servers: one real field is enough, and a
/// placeholder in any field rules the provider out.
fn local_problem(env: &Env, names: &[&str]) -> Option<String> {
    let mut real = false;
    for name in names {
        let value = value(env, name).trim();
        if value.is_empty() {
            continue;
        }
        if is_placeholder(value) || embedded_placeholder(name, value) {
            return Some(format!("{name} is a placeholder"));
        }
        real = true;
    }
    (!real).then(|| format!("{} are all unset", names.join(", ")))
}

fn valid_aws_access_key_id(id: &str) -> bool {
    id.len() == 20
        && !is_placeholder(id)
        && (id.starts_with("AKIA") || id.starts_with("ASIA"))
        && id
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

/// A field may be absent, but a placeholder in it would be sent as it is.
fn optional_fields_problem(env: &Env, names: &[&str]) -> Option<String> {
    names
        .iter()
        .find(|name| !value(env, name).trim().is_empty() && !real_value(env, name))
        .map(|name| format!("{name} is a placeholder"))
}

fn oauth_problem(env: &Env, home_dir: &str, provider: &OAuthProvider) -> Option<String> {
    if !is_truthy(value(env, provider.toggle)) {
        return Some(format!("{} is not enabled", provider.toggle));
    }
    if provider
        .token_envs
        .iter()
        .any(|name| usable_token(env, name))
    {
        return None;
    }
    let path = credential_file_path(env, home_dir, provider.path_env, provider.rel_path);
    let found = match provider.method {
        "anthropic_oauth" => has_claude_credentials_at(&path),
        "grok_oauth" => {
            let older = credential_file_path(
                env,
                home_dir,
                "GROK_TOKENS_PATH",
                ".config/grok/tokens.json",
            );
            json_credential_file(&path) || json_credential_file(&older)
        }
        _ => json_credential_file(&path),
    };
    if found {
        return None;
    }
    let path = path.display();
    Some(if provider.token_envs.is_empty() {
        format!("no credential found — log in so {path} exists")
    } else {
        let tokens = provider.token_envs.join(" or ");
        format!("no credential found — set {tokens}, or create {path}")
    })
}

/// A Claude setup token has a fixed shape; an API key pasted in its place would
/// fail only at runtime.
fn usable_token(env: &Env, name: &str) -> bool {
    real_value(env, name)
        && (name != "ANTHROPIC_OAUTH_TOKEN" || value(env, name).trim().starts_with("sk-ant-oat01-"))
}

/// The path variable wins, with `~` expanded; otherwise the usual place.
fn credential_file_path(env: &Env, home_dir: &str, path_env: &str, rel_path: &str) -> PathBuf {
    let home = if home_dir.is_empty() {
        go::user_home_dir().unwrap_or_default()
    } else {
        PathBuf::from(home_dir)
    };
    let path = value(env, path_env).trim();
    if path.is_empty() {
        return go::join(&[home, rel_path.into()]);
    }
    if (path == "~" || path.starts_with("~/")) && !home.as_os_str().is_empty() {
        return go::join(&[home, path.strip_prefix("~/").unwrap_or(path).into()]);
    }
    PathBuf::from(path)
}

/// Whether the file holds a JSON object with something in it, the shape of
/// every OAuth token store. The provider judges the token itself.
fn json_credential_file(path: &Path) -> bool {
    json_object_file(path).is_some_and(|object| !object.is_empty())
}
