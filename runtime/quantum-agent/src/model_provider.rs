//! What the model families behind the proxy need from a request, as Python's
//! `LLMFactory` decides it from the model id.

mod client;
pub mod errors;
mod payload;
pub(crate) mod settings;
mod transport;

use quantum_agent_harness::prelude::{Fail, OpenAiConfig};
use quantum_agent_harness::quantum_agent_llm::openai::Streaming;

pub(crate) use client::{ProviderModel, read_key};
pub(crate) use transport::Key;

use crate::model_output::claude_base;

/// Gateways that list no sampling controls for these models.
const ROUTE_SAMPLING_EXCLUSIONS: [&str; 2] = ["kilo/openai/gpt-5.4", "vercel/moonshotai/kimi-k3"];
const SAMPLING: [&str; 3] = ["temperature", "top_k", "top_p"];

/// Messages that a model family sends or expects in its own form.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Family {
    Plain,
    /// Returns `reasoning_content` and wants it back with every tool turn.
    DeepSeekThinking,
    /// Returns signed `thinking_blocks` and wants them back unchanged.
    ClaudeAdaptive,
    /// Accepts message content only as one string.
    NvidiaNim,
}

impl Family {
    pub(crate) fn of(model: &str) -> Self {
        if is_deepseek_thinking(model) {
            Self::DeepSeekThinking
        } else if is_claude_adaptive(model) {
            Self::ClaudeAdaptive
        } else if model.to_lowercase().starts_with("nvidia_nim/") {
            Self::NvidiaNim
        } else {
            Self::Plain
        }
    }
}

fn slug(model: &str) -> String {
    model.rsplit('/').next().unwrap_or(model).to_lowercase()
}

fn is_deepseek_thinking(model: &str) -> bool {
    matches!(
        slug(model).as_str(),
        "deepseek-v4-pro" | "deepseek-v4-flash" | "deepseek-reasoner"
    )
}

fn is_claude_adaptive(model: &str) -> bool {
    claude_base(model).is_some_and(|base| {
        [
            "claude-fable-5",
            "claude-opus-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
        ]
        .iter()
        .any(|family| base.starts_with(family))
    })
}

/// Kimi for Coding accepts no temperature other than 1, its default.
fn is_kimi_coding(model: &str) -> bool {
    let slug = slug(model);
    slug.starts_with("kimi-for-coding") || matches!(slug.as_str(), "k3" | "k3-256k")
}

/// GPT-6 agent tool calls need the Responses API.
pub(crate) fn uses_responses_api(model: &str) -> bool {
    model.starts_with("openai/gpt-6-") || model.starts_with("openai/gpt-6.1-")
}

fn is_sampling_exclusion(model: &str) -> bool {
    ROUTE_SAMPLING_EXCLUSIONS.contains(&model.to_lowercase().as_str())
}

/// Whether the model refuses the `temperature` parameter.
pub(crate) fn drops_temperature(model: &str) -> bool {
    let slug = claude_base(model).unwrap_or_else(|| slug(model));
    is_sampling_exclusion(model)
        || [
            "claude-opus-4",
            "claude-opus-5",
            "claude-sonnet-5",
            "claude-fable-5",
            "claude-haiku-5-5",
        ]
        .iter()
        .any(|family| slug.starts_with(family))
        || is_kimi_coding(model)
        || model.ends_with("/gemini-3.8-flash")
        || model.starts_with("openai/gpt-5.6-")
        || uses_responses_api(model)
}

/// Parameters that must not reach the model, whoever sets them.
pub(crate) fn disabled_params(model: &str) -> &'static [&'static str] {
    if drops_temperature(model) {
        let all = is_sampling_exclusion(model)
            || model.ends_with("/gemini-3.8-flash")
            || is_claude_adaptive(model);
        return if all { &SAMPLING } else { &SAMPLING[..1] };
    }
    if is_deepseek_thinking(model) {
        return &SAMPLING[..1];
    }
    &[]
}

/// Whether requests with tools are answered in one piece. LiteLLM loses
/// Ollama's `tool_calls` finish reason in a stream, and Claude's thinking
/// blocks must arrive together with their signatures.
pub(crate) fn buffers_tool_calls(model: &str) -> bool {
    model.to_lowercase().starts_with("ollama_chat/") || is_claude_adaptive(model)
}

/// Applies the model's parameter rules and the operator's settings from `env`.
pub(crate) fn configure(
    config: &mut OpenAiConfig,
    env: impl Fn(&str) -> Option<String>,
) -> Result<(), Fail> {
    for name in disabled_params(&config.model) {
        config.model_kwargs.remove(*name);
        config.extra_body.remove(*name);
        match *name {
            "temperature" => config.temperature = None,
            "top_p" => config.top_p = None,
            _ => {}
        }
    }
    if uses_responses_api(&config.model) {
        config.use_responses_api = Some(true);
    }
    let buffered = settings::disable_streaming(env(settings::DISABLE_STREAMING_ENV).as_deref())?;
    if buffered {
        config.streaming = Streaming::Never;
    }
    // Streamed answers carry their token usage only when it is asked for.
    config.stream_usage = Some(!buffered);
    let headers = settings::extra_headers(env(settings::EXTRA_HEADERS_ENV).as_deref())?;
    for (name, value) in headers {
        config
            .default_headers
            .retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
        config.default_headers.push((name, value));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod loopback;
#[cfg(test)]
mod tests;
