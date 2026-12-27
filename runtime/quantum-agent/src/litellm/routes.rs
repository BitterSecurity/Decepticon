//! The route that LiteLLM needs for a requested model.

use quantum_agent_harness::prelude::Fail;

use super::tables::TABLES;
use super::{Env, variable};
use crate::python_tool::{python_error, strip};
use crate::python_value::python_repr_str;
use crate::python_yaml::{Fields, Node, fields};

fn provider(model: &str) -> String {
    let prefix = model.split('/').next().unwrap_or(model);
    prefix.to_lowercase().replace('-', "_")
}

/// Refuses models that cannot have a route with an API key.
pub(super) fn validate(model: &str) -> Result<(), Fail> {
    let name = python_repr_str(model);
    let provider = provider(model);
    let message = match model.split_once('/') {
        None => format!("model {name} must use LiteLLM provider/model format"),
        Some(_) if TABLES.subscription_prefixes.contains(&provider) => format!(
            "{provider}/* routes are not allowed as dynamic API-key model \
             routes. Enable the matching subscription via \
             DECEPTICON_AUTH_<provider>=true so the route is registered \
             through litellm_startup.py's custom_provider_map instead."
        ),
        Some(_) if TABLES.oauth_rejected.contains(&provider) => format!(
            "{provider}/* uses interactive OAuth device-flow auth, not an \
             API-key env var, so it cannot be registered as a dynamic model \
             route. It is not supported through DECEPTICON_LITELLM_MODELS."
        ),
        Some((_, slug)) if provider == "ollama" => format!(
            "model {name} uses the legacy ollama/ provider, which \
             routes to /api/generate and does not support tool/function \
             calling. Decepticon agents always emit tool calls — use \
             ollama_chat/{slug} (routes to /api/chat) instead."
        ),
        Some(_) if !TABLES.allowed.contains(&provider) => format!(
            "unsupported model provider {} for {name}; \
             {} providers are supported \
             (see the DECEPTICON_LITELLM_MODELS docs for the full list). \
             Use custom/<model> with CUSTOM_OPENAI_API_BASE for an \
             OpenAI-compatible gateway that isn't listed.",
            python_repr_str(&provider),
            TABLES.allowed.len()
        ),
        Some(_) => return Ok(()),
    };
    Err(python_error("ValueError", message))
}

fn is_set(env: &Env, name: &str) -> bool {
    !strip(variable(env, name)).is_empty()
}

fn reference(name: &str) -> Node {
    Node::text(format!("os.environ/{name}"))
}

/// The variable with the API key of `provider`: the first one that is set.
fn key_env(provider: &str, env: &Env) -> String {
    if let Some(names) = TABLES.key_env_aliases.get(provider) {
        let set = names.iter().find(|name| is_set(env, name));
        return set.or(names.first()).cloned().unwrap_or_default();
    }
    let known = TABLES.key_env.get(provider).cloned();
    known.unwrap_or_else(|| format!("{}_API_KEY", provider.to_uppercase()))
}

fn params<const N: usize>(entries: [(&str, Node); N]) -> Fields {
    let entries = entries.into_iter();
    entries.map(|(name, value)| (name.into(), value)).collect()
}

/// A route through LiteLLM's `openai/` provider.
fn openai(slug: &str, key: &str, base: Node) -> Fields {
    params([
        ("model", Node::text(format!("openai/{slug}"))),
        ("api_key", reference(key)),
        ("api_base", base),
    ])
}

fn gateway(provider: &str, slug: &str, base: &str, key: &str) -> Fields {
    let mut route = openai(slug, key, Node::text(base));
    if provider == "kimi" {
        let dropped = Node::list(vec![Node::text("temperature")]);
        route.insert("additional_drop_params".into(), dropped);
    }
    if provider == "opencode_go" {
        let headers = Node::map(fields(&TABLES.opencode_go_headers));
        route.insert("extra_headers".into(), headers);
    }
    route
}

fn ollama_cloud(slug: &str, env: &Env) -> Fields {
    let base = if is_set(env, "OLLAMA_CLOUD_API_BASE") {
        reference("OLLAMA_CLOUD_API_BASE")
    } else {
        Node::text("https://ollama.com/v1")
    };
    let key = if is_set(env, "OLLAMA_CLOUD_API_KEY") {
        "OLLAMA_CLOUD_API_KEY"
    } else {
        "OLLAMA_API_KEY"
    };
    openai(slug, key, base)
}

/// A provider that LiteLLM knows itself.
fn native(model: &str, provider: &str, env: &Env) -> Fields {
    let mut route = params([("model", Node::text(model))]);
    if let Some(extra) = TABLES.extra_params.get(provider) {
        route.extend(fields(extra));
    }
    if TABLES.no_api_key.contains(provider) {
        return route;
    }
    let mut key = key_env(provider, env);
    if provider == "hosted_vllm" {
        // The shorter names work too when only they are set.
        if !is_set(env, "HOSTED_VLLM_API_BASE") && is_set(env, "VLLM_API_BASE") {
            route.insert("api_base".into(), reference("VLLM_API_BASE"));
        }
        if !is_set(env, "HOSTED_VLLM_API_KEY") && is_set(env, "VLLM_API_KEY") {
            key = "VLLM_API_KEY".into();
        }
    }
    route.insert("api_key".into(), reference(&key));
    route
}

fn litellm_params(model: &str, env: &Env) -> Fields {
    let provider = provider(model);
    let slug = model.split_once('/').map_or("", |(_, slug)| slug);
    if let Some((base, key)) = TABLES.gateways.get(&provider) {
        return gateway(&provider, slug, base, key);
    }
    match provider.as_str() {
        "custom" => openai(
            slug,
            "CUSTOM_OPENAI_API_KEY",
            reference("CUSTOM_OPENAI_API_BASE"),
        ),
        "llamacpp" => openai(slug, "LLAMACPP_API_KEY", reference("LLAMACPP_API_BASE")),
        "xiaomi_mimo" => openai(
            slug,
            "XIAOMI_MIMO_API_KEY",
            reference("XIAOMI_MIMO_API_BASE"),
        ),
        "zai" => params([
            ("model", Node::text(model)),
            ("api_key", reference("ZAI_API_KEY")),
            (
                "additional_drop_params",
                Node::list(vec![Node::text("max_completion_tokens")]),
            ),
        ]),
        "lm_studio" => params([
            ("model", Node::text(model)),
            ("api_base", reference("LMSTUDIO_API_BASE")),
            ("api_key", reference("LMSTUDIO_API_KEY")),
        ]),
        "ollama_chat" => {
            let base = if is_set(env, "OLLAMA_API_BASE") {
                reference("OLLAMA_API_BASE")
            } else {
                Node::text("http://host.docker.internal:11434")
            };
            params([("model", Node::text(model)), ("api_base", base)])
        }
        "ollama_cloud" => ollama_cloud(slug, env),
        _ => native(model, &provider, env),
    }
}

/// The `model_list` entry of a requested model, under the id the agents use.
pub(super) fn model_entry(model: &str, env: &Env) -> Result<Node, Fail> {
    validate(model)?;
    Ok(Node::map(params([
        ("model_name", Node::text(model)),
        ("litellm_params", Node::map(litellm_params(model, env))),
    ])))
}
