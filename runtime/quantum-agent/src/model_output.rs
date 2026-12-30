use std::sync::OnceLock;

use quantum_agent_harness::prelude::OpenAiConfig;
use regex::Regex;
use serde_json::json;

const DEFAULT_CLOUD_CAP: u32 = 64_000;

const CLAUDE_128K: &[&str] = &[
    "claude-fable-5",
    "claude-fable-5-1",
    "claude-opus-4-6",
    "claude-opus-4-7",
    "claude-opus-4-8",
    "claude-opus-5",
    "claude-opus-5-5",
    "claude-sonnet-4-6",
    "claude-sonnet-5",
    "claude-sonnet-5-5",
    "claude-haiku-5-5",
];

fn exact_publisher_cap(slug: &str) -> Option<u32> {
    match slug {
        "llama-3.1-nemotron-70b-instruct" | "llama-3.1-nemotron-70b-instruct-hf" => Some(4_000),
        _ => None,
    }
}

fn exact_route_cap(route: &str) -> Option<u32> {
    match route {
        "cerebras/qwen-3.8-27b"
        | "cerebras/gpt-oss-120b"
        | "groq/llama-3.3-70b-versatile"
        | "venice/deepseek-v4-flash" => Some(32_768),
        "dashscope/qwen-plus" | "dashscope/qwen-turbo" => Some(16_384),
        "dashscope/qwen-max" => Some(8_192),
        "qianfan/ernie-4.5-turbo-128k" | "qianfan/ernie-4.5-turbo-32k" => Some(12_288),
        "qianfan/ernie-speed-pro-128k" => Some(4_096),
        "cohere_chat/command-a-03-2025" => Some(8_000),
        "cohere_chat/command-r" | "cohere_chat/command-r-plus" => Some(4_000),
        "zenmux/anthropic/claude-sonnet-4.6" | "venice/claude-sonnet-4-6" => Some(64_000),
        _ => None,
    }
}

fn claude_base(model: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"^(?:(?:(?:us|eu|apac|global)\.)?anthropic\.)?(claude-(?:opus|sonnet|haiku|fable)-\d+(?:[-.]\d{1,2})?)(?:[-@]\d{8})?(?:-v\d+(?::\d+)?)?$",
        )
        .expect("Claude identity regex")
    });
    let slug = model.rsplit('/').next()?.to_ascii_lowercase();
    re.captures(&slug)
        .map(|capture| capture[1].replace('.', "-"))
}

fn route_default(model: &str) -> u32 {
    let route = model.to_ascii_lowercase();
    let publisher_cap = exact_publisher_cap(route.rsplit('/').next().unwrap_or(&route));
    if let Some(cap) = exact_route_cap(&route) {
        return publisher_cap.map_or(cap, |publisher| cap.min(publisher));
    }
    if let Some(cap) = publisher_cap {
        return DEFAULT_CLOUD_CAP.min(cap);
    }
    let claude = claude_base(model);
    if (route.starts_with("bedrock/") || route.starts_with("vertex_ai/"))
        && claude.as_deref() == Some("claude-sonnet-4-6")
    {
        return DEFAULT_CLOUD_CAP;
    }
    if claude
        .as_deref()
        .is_some_and(|name| CLAUDE_128K.contains(&name))
        || model.starts_with("openai/gpt-6-")
        || model.starts_with("openai/gpt-6.1-")
    {
        return 128_000;
    }
    DEFAULT_CLOUD_CAP
}

pub(crate) fn resolve_cap(
    model: &str,
    role_cap: Option<u32>,
    env_override: Option<&str>,
) -> Option<u32> {
    if let Some(cap) = env_override
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .filter(|cap| *cap > 0)
    {
        return Some(cap);
    }
    if let Some(cap) = role_cap.filter(|cap| *cap > 0) {
        return Some(cap);
    }
    let provider = model
        .split('/')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase();
    if matches!(
        provider.as_str(),
        "ollama_chat" | "lm_studio" | "llamacpp" | "custom"
    ) {
        return None;
    }
    Some(route_default(model))
}

pub(crate) fn configure_cap(config: &mut OpenAiConfig, cap: Option<u32>) {
    for key in ["max_tokens", "max_completion_tokens"] {
        config.extra_body.remove(key);
        config.model_kwargs.remove(key);
    }
    if config.model.to_ascii_lowercase().starts_with("zai/") {
        config.max_tokens = None;
        if let Some(cap) = cap {
            config.extra_body.insert("max_tokens".into(), json!(cap));
        }
    } else {
        config.max_tokens = cap;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_output_cap_cases() {
        for (route, expected) in [
            ("anthropic/claude-opus-4-8", Some(128_000)),
            ("auth/claude-opus-4-8", Some(128_000)),
            ("openrouter/anthropic/claude-sonnet-4-6", Some(128_000)),
            ("anthropic/claude-opus-4-5", Some(64_000)),
            ("anthropic/claude-opus-4.5-20251101", Some(64_000)),
            (
                "bedrock/us.anthropic.claude-sonnet-4-6-20251101-v1:0",
                Some(64_000),
            ),
            (
                "nvidia_nim/nvidia/llama-3.1-nemotron-70b-instruct",
                Some(4_000),
            ),
            ("groq/llama-3.3-70b-versatile", Some(32_768)),
            ("openai/gpt-6.1-sol", Some(128_000)),
            ("openai/gpt-5-nano", Some(64_000)),
            ("ollama_chat/local", None),
            ("custom/local", None),
        ] {
            assert_eq!(resolve_cap(route, None, None), expected, "{route}");
        }
        assert_eq!(
            resolve_cap("anthropic/claude-opus-4-8", None, Some("8192")),
            Some(8192)
        );
        assert_eq!(
            resolve_cap("anthropic/claude-opus-4-8", None, Some(" 8192 ")),
            Some(8192)
        );
        assert_eq!(
            resolve_cap("anthropic/claude-opus-4-8", Some(4096), None),
            Some(4096)
        );
        assert_eq!(resolve_cap("custom/local", Some(4096), None), Some(4096));
        assert_eq!(resolve_cap("custom/local", None, Some("invalid")), None);
        assert_eq!(
            resolve_cap("groq/llama-3.3-70b-versatile", Some(0), Some("-1")),
            Some(32_768)
        );
        assert_eq!(
            resolve_cap("groq/llama-3.3-70b-versatile", Some(4096), Some("8192")),
            Some(8192)
        );
    }

    #[test]
    fn zai_cap_uses_extra_body_without_completion_token_field() {
        let mut zai = OpenAiConfig::new("http://127.0.0.1:1/v1", "zai/GLM-4.7");
        zai.model_kwargs
            .insert("max_completion_tokens".into(), json!(4096));
        zai.extra_body
            .insert("max_completion_tokens".into(), json!(4096));
        zai.model_kwargs.insert("max_tokens".into(), json!(4096));
        configure_cap(&mut zai, Some(64_000));
        assert_eq!(zai.max_tokens, None);
        assert_eq!(zai.extra_body.get("max_tokens"), Some(&json!(64_000)));
        assert!(!zai.extra_body.contains_key("max_completion_tokens"));
        assert!(!zai.model_kwargs.contains_key("max_completion_tokens"));
        assert!(!zai.model_kwargs.contains_key("max_tokens"));

        let mut other = OpenAiConfig::new("http://127.0.0.1:1/v1", "anthropic/claude-opus-4-8");
        other
            .model_kwargs
            .insert("max_completion_tokens".into(), json!(4096));
        other.extra_body.insert("max_tokens".into(), json!(4096));
        configure_cap(&mut other, Some(128_000));
        assert_eq!(other.max_tokens, Some(128_000));
        assert!(!other.extra_body.contains_key("max_tokens"));
        assert!(!other.model_kwargs.contains_key("max_completion_tokens"));
    }
}
