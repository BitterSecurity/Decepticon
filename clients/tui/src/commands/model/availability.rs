//! Which model routes this installation has credentials for.

use std::collections::BTreeSet;
use std::path::PathBuf;

use indexmap::{IndexMap, IndexSet};

use super::routes::CONFIGURED_MODEL_ROUTES;
use crate::env::Env;
use crate::js;
use crate::utils::dotenv::parse_env;

pub type Environment = IndexMap<String, String>;

/// The local Compose settings under the process environment. Values are never
/// logged or shown.
pub fn model_environment(env: &Env) -> Environment {
    let path: PathBuf = env.get("DECEPTICON_COMPOSE_ENV_FILE").map_or_else(
        || {
            PathBuf::from(
                env.get("DECEPTICON_HOME")
                    .unwrap_or_else(|| "/decepticon-home".into()),
            )
            .join(".env")
        },
        Into::into,
    );
    // Without the file, a standalone client uses its own environment.
    let configured = std::fs::read(path)
        .map(|bytes| parse_env(&String::from_utf8_lossy(&bytes)))
        .unwrap_or_default();
    configured.into_iter().chain(env.pairs()).collect()
}

/// The placeholder rule shared by all Decepticon components. A template value
/// next to a real one must not count as configured.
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

fn is_placeholder(value: &str) -> bool {
    let lower = js::trim(value).to_lowercase();
    // `__…__` and `<…>` with content, anywhere in the value.
    let wrapped = |open: &str, close: &str| {
        let Some(start) = lower.find(open).map(|index| index + open.len()) else {
            return false;
        };
        lower[start..].find(close).is_some_and(|end| end > 0)
    };
    matches!(
        lower.as_str(),
        "" | "none" | "null" | "-" | "n/a" | "na" | "todo"
    ) || lower.starts_with("your-")
        || lower.ends_with("-here")
        || wrapped("__", "__")
        || wrapped("<", ">")
        || PLACEHOLDER_TOKENS.iter().any(|token| lower.contains(token))
}

/// A model setting may carry its provider prefix.
fn is_placeholder_model(value: &str, prefixes: &[&str]) -> bool {
    let text = js::trim(value);
    let bare = |prefix: &&str| {
        text.get(..prefix.len())
            .filter(|start| start.eq_ignore_ascii_case(prefix))
            .map(|_| &text[prefix.len()..])
    };
    is_placeholder(text) || prefixes.iter().filter_map(bare).any(is_placeholder)
}

/// A full `provider/model` ID, where the model part counts too.
fn is_placeholder_id(id: &str) -> bool {
    is_placeholder(id)
        || id
            .split_once('/')
            .is_some_and(|(_, model)| is_placeholder(model))
}

fn present(value: &str, name: &str) -> bool {
    let text = js::trim(value);
    if is_placeholder(text) {
        return false;
    }
    if name.starts_with("DECEPTICON_AUTH_") {
        return ["true", "1", "yes", "on"].contains(&text.to_ascii_lowercase().as_str());
    }
    let is_secret = ["API_KEY", "_TOKEN", "SECRET_ACCESS_KEY"]
        .iter()
        .any(|suffix| name.ends_with(suffix));
    !is_secret || js::len(text) >= 24
}

fn has(env: &Environment, name: &str) -> bool {
    env.get(name).is_some_and(|value| present(value, name))
}

/// Unset is neutral, because providers have defaults. A placeholder is not: it
/// marks an unfinished template and blocks the whole provider.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Empty,
    Placeholder,
    Real,
}

/// The state of alternative names for one setting; one real value wins.
fn field(env: &Environment, names: &[&str], prefixes: &[&str]) -> Field {
    let states = names.iter().map(|name| {
        let text = env
            .get(*name)
            .map(|value| js::trim(value))
            .unwrap_or_default();
        if text.is_empty() {
            Field::Empty
        } else if is_placeholder_model(text, prefixes) {
            Field::Placeholder
        } else if present(text, name) {
            Field::Real
        } else {
            Field::Empty
        }
    });
    let states: Vec<Field> = states.collect();
    [Field::Real, Field::Placeholder]
        .into_iter()
        .find(|state| states.contains(state))
        .unwrap_or(Field::Empty)
}

/// The settings of one endpoint provider.
struct Provider {
    base: &'static [&'static str],
    model: &'static [&'static str],
    prefixes: &'static [&'static str],
    key: &'static [&'static str],
}

struct ProviderState {
    blocked: bool,
    base: bool,
    model: bool,
    key: bool,
}

impl ProviderState {
    fn any(&self) -> bool {
        self.base || self.model || self.key
    }
}

impl Provider {
    fn state(&self, env: &Environment) -> ProviderState {
        let fields = [
            field(env, self.base, &[]),
            field(env, self.model, self.prefixes),
            field(env, self.key, &[]),
        ];
        let [base, model, key] = fields.map(|state| state == Field::Real);
        ProviderState {
            blocked: fields.contains(&Field::Placeholder),
            base,
            model,
            key,
        }
    }
}

const COMPAT_MODELS: [&str; 4] = [
    "OPENAI_COMPAT_GATEWAY_MODEL",
    "OPENAI_COMPAT_GATEWAY_MODEL_HIGH",
    "OPENAI_COMPAT_GATEWAY_MODEL_MID",
    "OPENAI_COMPAT_GATEWAY_MODEL_LOW",
];
const OLLAMA: Provider = Provider {
    base: &["OLLAMA_API_BASE"],
    model: &["OLLAMA_MODEL"],
    prefixes: &["ollama_chat/", "ollama/"],
    key: &[],
};
const VLLM: Provider = Provider {
    base: &["VLLM_API_BASE", "HOSTED_VLLM_API_BASE"],
    model: &["VLLM_MODEL", "HOSTED_VLLM_MODEL"],
    prefixes: &["hosted_vllm/", "vllm/"],
    key: &[],
};
const OLLAMA_CLOUD: Provider = Provider {
    base: &["OLLAMA_CLOUD_API_BASE"],
    model: &["OLLAMA_CLOUD_MODEL"],
    prefixes: &["ollama_cloud/"],
    key: &["OLLAMA_CLOUD_API_KEY", "OLLAMA_API_KEY"],
};
const CUSTOM: Provider = Provider {
    base: &["CUSTOM_OPENAI_API_BASE"],
    model: &["CUSTOM_OPENAI_MODEL"],
    prefixes: &["custom/"],
    key: &["CUSTOM_OPENAI_API_KEY"],
};
const COMPAT: Provider = Provider {
    base: &["OPENAI_COMPAT_GATEWAY_API_BASE"],
    model: &COMPAT_MODELS,
    prefixes: &["compat/"],
    key: &["OPENAI_COMPAT_GATEWAY_API_KEY"],
};
const LM_STUDIO: Provider = Provider {
    base: &["LMSTUDIO_API_BASE"],
    model: &["LMSTUDIO_MODEL"],
    prefixes: &["lm_studio/"],
    key: &[],
};
const LLAMACPP: Provider = Provider {
    base: &["LLAMACPP_API_BASE"],
    model: &["LLAMACPP_MODEL"],
    prefixes: &["llamacpp/"],
    key: &[],
};

fn prefixed(prefix: &str, model: &str) -> String {
    if model.starts_with(prefix) {
        model.into()
    } else {
        format!("{prefix}{model}")
    }
}

/// Models behind the configured gateway.
fn compat_model_ids(env: &Environment) -> Vec<String> {
    if !has(env, "OPENAI_COMPAT_GATEWAY_API_BASE") || !has(env, "OPENAI_COMPAT_GATEWAY_API_KEY") {
        return Vec::new();
    }
    let models = COMPAT_MODELS
        .iter()
        .map(|name| env.get(*name).map_or("", |value| js::trim(value)));
    models
        .filter(|model| {
            !is_placeholder_model(model, COMPAT.prefixes) && !model.contains(js::is_space)
        })
        .map(|model| prefixed("compat/", model))
        .collect()
}

/// IDs the LiteLLM configuration derives from the environment. Other local
/// endpoints need an explicit `DECEPTICON_MODEL*` or extra-model ID.
fn dynamic_model_ids(env: &Environment) -> Vec<String> {
    let text = |name: &str| {
        env.get(name)
            .map(|value| js::trim(value))
            .unwrap_or_default()
    };
    let mut ids = Vec::new();
    let ollama = OLLAMA.state(env);
    if !ollama.blocked && ollama.any() {
        let model = if ollama.model {
            text("OLLAMA_MODEL")
        } else {
            "llama3.2"
        };
        if !model.starts_with("ollama/") {
            ids.push(prefixed("ollama_chat/", model));
        }
    }
    let vllm = VLLM.state(env);
    let mut models = VLLM.model.iter().map(|name| text(name));
    let model =
        models.find(|model| !model.is_empty() && !is_placeholder_model(model, VLLM.prefixes));
    if let Some(model) =
        model.filter(|model| !vllm.blocked && vllm.base && !model.starts_with("vllm/"))
    {
        ids.push(prefixed("hosted_vllm/", model));
    }
    ids.extend(compat_model_ids(env));
    ids.extend(extra_models(text("DECEPTICON_LITELLM_MODELS")));
    let explicit = env
        .iter()
        .filter(|(name, _)| is_model_setting(name))
        .map(|(_, value)| js::trim(value));
    ids.extend(
        explicit
            .filter(|id| id.contains('/') && !is_placeholder_id(id))
            .map(String::from),
    );
    ids
}

/// Comma-separated IDs or a JSON list.
fn extra_models(setting: &str) -> Vec<String> {
    let parsed = if setting.starts_with('[') {
        js::parse(setting).ok()
    } else {
        None
    };
    let entries: Vec<String> = match parsed.as_ref().and_then(|value| value.as_array()) {
        Some(items) => items
            .iter()
            .filter_map(|item| item.as_str())
            .map(String::from)
            .collect(),
        None => setting.split(',').map(String::from).collect(),
    };
    let trimmed = entries.iter().map(|entry| js::trim(entry));
    trimmed
        .filter(|id| id.contains('/') && !is_placeholder_id(id))
        .map(String::from)
        .collect()
}

fn is_model_setting(name: &str) -> bool {
    let tuning = ["PROFILE", "PROVIDER", "TEMPERATURE", "MAX_TOKENS"];
    name == "DECEPTICON_MODEL"
        || name == "DECEPTICON_MODEL_FALLBACK"
        || (name.starts_with("DECEPTICON_MODEL_")
            && !tuning.iter().any(|suffix| name.ends_with(suffix)))
}

/// Providers decided by an OAuth opt-in or by several settings together.
/// The opt-in flag shows intent, because the credential file lives on the host;
/// a placeholder token next to it still refuses the provider.
fn hosted_provider(id: &str, env: &Environment) -> Option<bool> {
    let oauth = |flag: &str, tokens: &[&str]| {
        has(env, flag) && field(env, tokens, &[]) != Field::Placeholder
    };
    let all = |names: &[&str]| names.iter().all(|name| has(env, name));
    let gpt = id.starts_with("auth/gpt-");
    let provider = id.split('/').next().unwrap_or_default();
    Some(match provider {
        "auth" if id.starts_with("auth/claude-") => {
            oauth("DECEPTICON_AUTH_CLAUDE_CODE", &["ANTHROPIC_OAUTH_TOKEN"])
        }
        "auth" if gpt => has(env, "DECEPTICON_AUTH_CHATGPT"),
        "grok-sub" => has(env, "DECEPTICON_AUTH_GROK"),
        "gemini-sub" => oauth(
            "DECEPTICON_AUTH_GEMINI",
            &["GEMINI_ACCESS_TOKEN", "GEMINI_SESSION_COOKIES"],
        ),
        "copilot" => oauth(
            "DECEPTICON_AUTH_COPILOT",
            &["COPILOT_ACCESS_TOKEN", "COPILOT_REFRESH_TOKEN"],
        ),
        "pplx-sub" => oauth(
            "DECEPTICON_AUTH_PERPLEXITY",
            &["PERPLEXITY_ACCESS_TOKEN", "PERPLEXITY_SESSION_TOKEN"],
        ),
        "bedrock" => {
            has(env, "AWS_PROFILE") || all(&["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"])
        }
        "vertex_ai" => all(&["GOOGLE_APPLICATION_CREDENTIALS", "VERTEXAI_PROJECT"]),
        "azure" => all(&["AZURE_API_KEY", "AZURE_API_BASE"]),
        "cfgateway" => all(&[
            "CLOUDFLARE_AI_GATEWAY_API_KEY",
            "CLOUDFLARE_AI_GATEWAY_API_BASE",
        ]),
        "ollama_cloud" => {
            let cloud = OLLAMA_CLOUD.state(env);
            !cloud.blocked && cloud.key
        }
        _ => return None,
    })
}

/// Endpoint providers, for IDs the environment itself names.
fn local_provider(id: &str, env: &Environment) -> Option<bool> {
    let usable = |provider: &Provider, needs: fn(&ProviderState) -> bool| {
        let state = provider.state(env);
        !state.blocked && needs(&state)
    };
    let provider = id.split('/').next().unwrap_or_default();
    Some(match provider {
        "custom" => usable(&CUSTOM, |state| state.base && state.key),
        "compat" => usable(&COMPAT, |state| state.base && state.key),
        "ollama_chat" => usable(&OLLAMA, ProviderState::any),
        "lm_studio" => usable(&LM_STUDIO, ProviderState::any),
        "llamacpp" => usable(&LLAMACPP, ProviderState::any),
        "hosted_vllm" => usable(&VLLM, |state| state.base),
        _ => {
            let prefix = format!("{provider}/");
            let route = CONFIGURED_MODEL_ROUTES
                .iter()
                .find(|(route, names)| route.starts_with(&prefix) && !names.is_empty());
            return route.map(|(_, names)| names.iter().all(|name| has(env, name)));
        }
    })
}

pub fn is_configured_model(id: &str, env: &Environment) -> bool {
    if is_placeholder_id(id) {
        return false;
    }
    if let Some(configured) = hosted_provider(id, env) {
        return configured;
    }
    let local = dynamic_model_ids(env)
        .iter()
        .any(|known| known == id)
        .then(|| local_provider(id, env))
        .flatten();
    local.unwrap_or_else(|| {
        let route = CONFIGURED_MODEL_ROUTES
            .iter()
            .find(|(route, _)| *route == id);
        route.is_some_and(|(_, names)| !names.is_empty() && names.iter().all(|name| has(env, name)))
    })
}

/// The configured models of each group, each listed once, then those the
/// environment names itself.
pub fn configured_model_groups<'a>(
    groups: impl IntoIterator<Item = (&'a str, &'a [&'a str])>,
    env: &Environment,
) -> IndexMap<String, Vec<String>> {
    let mut result = IndexMap::new();
    let mut seen: IndexSet<String> = IndexSet::new();
    for (group, models) in groups {
        let usable = |id: &&&str| !seen.contains(**id) && is_configured_model(id, env);
        let available: Vec<String> = models
            .iter()
            .filter(usable)
            .map(|id| (*id).into())
            .collect();
        if !available.is_empty() {
            seen.extend(available.iter().cloned());
            result.insert(group.into(), available);
        }
    }
    let dynamic = dynamic_model_ids(env).into_iter();
    let custom: BTreeSet<String> = dynamic
        .filter(|id| !seen.contains(id) && is_configured_model(id, env))
        .collect();
    if !custom.is_empty() {
        result.insert(
            "Configured custom / local".into(),
            custom.into_iter().collect(),
        );
    }
    result
}

#[cfg(test)]
#[path = "availability_tests.rs"]
mod tests;
