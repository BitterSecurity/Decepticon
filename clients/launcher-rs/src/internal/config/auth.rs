//! The checks on model credentials that run before the stack starts.

use std::path::Path;

use serde_json::{Map, Value};

use super::providers::{OAUTH_PROVIDERS, has_usable_provider, provider_problem};
use super::{Env, profile_coverage_problem, value};
use crate::internal::platform::go::{self, Error, Result};

/// An API key variable, the prefix its keys must have (empty when they have no
/// fixed shape), and what to tell the user about it. Only obvious typing errors
/// are rejected, because providers change their key shapes.
struct KeyRule {
    name: &'static str,
    prefix: &'static str,
    hint: &'static str,
}

const fn rule(name: &'static str, prefix: &'static str, hint: &'static str) -> KeyRule {
    KeyRule { name, prefix, hint }
}

const GOOGLE_CREDENTIALS: &str = "GOOGLE_APPLICATION_CREDENTIALS";

/// Keep in step with `_API_METHOD_ENV` in `decepticon/llm/factory.py`.
const KEY_RULES: [KeyRule; 24] = [
    rule(
        "ANTHROPIC_API_KEY",
        "sk-",
        "Anthropic keys start with 'sk-'",
    ),
    rule("OPENAI_API_KEY", "sk-", "OpenAI keys start with 'sk-'"),
    // Two prefixes; see `key_format_problem`.
    rule("GEMINI_API_KEY", "", ""),
    rule("MINIMAX_API_KEY", "", ""),
    rule(
        "OPENROUTER_API_KEY",
        "sk-or-",
        "OpenRouter keys start with 'sk-or-'",
    ),
    rule(
        "NVIDIA_API_KEY",
        "nvapi-",
        "NVIDIA keys start with 'nvapi-'",
    ),
    rule("DEEPSEEK_API_KEY", "sk-", "DeepSeek keys start with 'sk-'"),
    rule("XAI_API_KEY", "xai-", "xAI keys start with 'xai-'"),
    rule("MISTRAL_API_KEY", "", ""),
    rule("GROQ_API_KEY", "gsk_", "Groq keys start with 'gsk_'"),
    rule("TOGETHER_API_KEY", "", ""),
    rule(
        "FIREWORKS_API_KEY",
        "fw_",
        "Fireworks keys start with 'fw_'",
    ),
    rule("COHERE_API_KEY", "", ""),
    rule("MOONSHOT_API_KEY", "sk-", "Moonshot keys start with 'sk-'"),
    rule(
        "KIMI_API_KEY",
        "sk-kimi-",
        "Kimi for Coding keys start with 'sk-kimi-'",
    ),
    rule("ZAI_API_KEY", "", ""),
    rule(
        "DASHSCOPE_API_KEY",
        "sk-",
        "DashScope keys start with 'sk-'",
    ),
    rule(
        "OPENCODE_API_KEY",
        "oc_sk_",
        "OpenCode keys start with 'oc_sk_'",
    ),
    rule(
        "OPENCODE_GO_API_KEY",
        "oc_sk_",
        "OpenCode keys start with 'oc_sk_'",
    ),
    // Fine-grained and classic tokens start differently.
    rule("GITHUB_TOKEN", "", ""),
    rule(
        "AWS_ACCESS_KEY_ID",
        "AKIA",
        "AWS access key IDs start with 'AKIA'",
    ),
    rule("AZURE_API_KEY", "", ""),
    // A path rather than a key.
    rule(GOOGLE_CREDENTIALS, "", ""),
    rule("CUSTOM_OPENAI_API_KEY", "", ""),
];

/// The API key variables, any one of which can satisfy the startup check.
pub const API_KEY_NAMES: [&str; KEY_RULES.len()] = {
    let mut names = [""; KEY_RULES.len()];
    let mut at = 0;
    while at < names.len() {
        names[at] = KEY_RULES[at].name;
        at += 1;
    }
    names
};

/// Parts that mark a value as a template placeholder wherever they appear.
/// The Python and TypeScript checks share this list.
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

/// Whether a value looks like a template placeholder rather than a real
/// credential, endpoint or model name.
pub fn is_placeholder(value: &str) -> bool {
    const WORDS: [&str; 7] = ["", "none", "null", "-", "n/a", "na", "todo"];
    let lower = value.trim().to_lowercase();
    let wrapped = |open: &str, close: &str| {
        let after = lower.split_once(open).map(|(_, after)| after);
        after.and_then(|after| after.find(close)) > Some(0)
    };
    WORDS.contains(&lower.as_str())
        || lower.starts_with("your-")
        || lower.ends_with("-here")
        || wrapped("__", "__")
        || wrapped("<", ">")
        || PLACEHOLDER_TOKENS.iter().any(|part| lower.contains(part))
}

pub(super) fn has_key_rule(name: &str) -> bool {
    API_KEY_NAMES.contains(&name)
}

/// Why a key cannot be right, or `None` when it looks valid.
pub(super) fn key_format_problem(name: &str, key: &str) -> Option<String> {
    if name == GOOGLE_CREDENTIALS {
        return (!go::exists(key)).then(|| format!("file not found: {key}"));
    }
    if key.len() < 20 {
        return Some("value is too short to be a valid API key".to_string());
    }
    if name == "GEMINI_API_KEY" {
        return (!key.starts_with("AIza") && !key.starts_with("AQ."))
            .then(|| "Gemini keys start with 'AIza' or 'AQ.'".to_string());
    }
    KEY_RULES
        .iter()
        .find(|rule| rule.name == name && !key.starts_with(rule.prefix))
        .map(|rule| rule.hint.to_string())
}

/// Requires at least one well-formed API key, and lists the malformed ones.
pub fn validate_api_keys(env: &Env) -> Result<()> {
    let mut problems = String::new();
    for name in API_KEY_NAMES {
        let key = value(env, name);
        if is_placeholder(key) {
            continue;
        }
        match key_format_problem(name, key) {
            None => return Ok(()),
            Some(reason) => problems.push_str(&format!("\n  {name}: {reason}")),
        }
    }
    if !problems.is_empty() {
        problems.insert_str(0, " Detected malformed key(s):");
    }
    Err(Error::new(format!(
        "no valid API key found.{problems}\nRun 'decepticon onboard --reset' to reconfigure credentials."
    )))
}

/// Requires at least one usable authentication method, by the same rules as
/// the onboarding wizard, that serves every model tier of the selected profile.
/// When nothing is usable, the error is about the method the user chose.
pub fn validate_auth(env: &Env) -> Result<()> {
    if has_usable_provider(env, "") {
        return match profile_coverage_problem(env, "") {
            None => Ok(()),
            Some(problem) => Err(Error::new(format!(
                "{problem}\nRun 'decepticon onboard --reset' to reconfigure."
            ))),
        };
    }
    if let Some((method, problem)) = chosen_method_problem(env) {
        return Err(Error::new(format!(
            "{method}: {problem}\nRun 'decepticon onboard --reset' to (re)configure interactively."
        )));
    }
    if !value(env, "OLLAMA_API_BASE").is_empty() {
        let problem = provider_problem(env, "", "ollama_local").unwrap_or_default();
        return Err(Error::new(format!(
            "ollama_local: {problem}\nSet OLLAMA_API_BASE=http://host.docker.internal:11434 and OLLAMA_MODEL to a pulled tool-capable model in ~/.decepticon/.env, or run 'decepticon onboard --reset'."
        )));
    }
    Err(Error::new(
        "no usable model provider configured (missing or placeholder credentials).\nRun 'decepticon onboard' to configure at least one method.",
    ))
}

/// An enabled OAuth toggle comes first, then the authentication priority list.
fn chosen_method_problem(env: &Env) -> Option<(String, String)> {
    let problem = |method: &str| {
        let problem = provider_problem(env, "", method).unwrap_or_default();
        (method.to_string(), problem)
    };
    if let Some(provider) = OAUTH_PROVIDERS
        .iter()
        .find(|provider| is_truthy(value(env, provider.toggle)))
    {
        return Some(problem(provider.method));
    }
    value(env, "DECEPTICON_AUTH_PRIORITY")
        .split(',')
        .map(str::trim)
        .filter(|method| !method.is_empty())
        .map(problem)
        .find(|(_, problem)| !problem.starts_with("unknown auth method"))
}

pub(super) fn is_truthy(value: &str) -> bool {
    let value = value.trim().to_lowercase();
    matches!(value.as_str(), "true" | "1" | "yes" | "on")
}

/// Whether a Claude Code credentials file holds an access token. Compose
/// mounts this file into LiteLLM, where a bad one fails only at the first
/// prompt. The places are those `claude_code_handler.py` looks in: the current
/// nested format, then the two older top-level names.
pub(super) fn has_claude_credentials_at(path: &Path) -> bool {
    let Some(credentials) = json_object_file(path) else {
        return false;
    };
    let nested = credentials
        .get("claudeAiOauth")
        .and_then(|oauth| oauth.get("accessToken"));
    [
        nested,
        credentials.get("accessToken"),
        credentials.get("oauthToken"),
    ]
    .into_iter()
    .flatten()
    .any(|token| token.as_str().is_some_and(|token| !token.is_empty()))
}

/// The JSON object in a file, or `None` when there is no such thing.
pub(super) fn json_object_file(path: &Path) -> Option<Map<String, Value>> {
    let raw = std::fs::read(path).ok()?;
    serde_json::from_slice(&raw).ok()
}
