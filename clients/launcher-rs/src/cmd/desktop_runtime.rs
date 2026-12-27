//! The model that the desktop app selected, and the Compose overlay for it.

use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use super::desktop_overlay;
use super::desktop_settings_policy::desktop_policy_overlay;
use crate::internal::config;
use crate::internal::platform::go::{self, Error, Result, getenv, quote};
use crate::internal::platform::goaddr::parse_addr;
use crate::internal::platform::gourl::GoUrl;

#[cfg(test)]
mod tests;

const MAX_ACCOUNT_FILE: u64 = 1024 * 1024;
const HOST_OLLAMA: &str = "http://host.docker.internal:11434";

#[derive(Clone, Default, PartialEq, Eq)]
pub struct DesktopModelRuntime {
    pub provider: String,
    pub model: String,
    /// The variable that takes the API key, for a provider that has one.
    pub key_env: &'static str,
    /// The API key, which only the environment of Compose may hold.
    pub secret: String,
    /// The relay to an Ollama on the host, or empty for the default address.
    pub ollama_base: String,
    /// The account file of a subscription.
    pub auth_file: Option<PathBuf>,
}

impl fmt::Debug for DesktopModelRuntime {
    /// Leaves out the API key.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesktopModelRuntime")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

/// The variable for a provider's API key, and the prefix of its models.
fn api_provider(provider: &str) -> Option<(&'static str, &str)> {
    let key_env = match provider {
        "openai" => "OPENAI_API_KEY",
        "anthropic" => "ANTHROPIC_API_KEY",
        "google" => "GOOGLE_API_KEY",
        "minimax" | "minimax_plan" => "MINIMAX_API_KEY",
        "deepseek" => "DEEPSEEK_API_KEY",
        "xai" => "XAI_API_KEY",
        "mistral" => "MISTRAL_API_KEY",
        "openrouter" => "OPENROUTER_API_KEY",
        "nvidia" => "NVIDIA_API_KEY",
        "moonshot" => "MOONSHOT_API_KEY",
        "zai" => "ZAI_API_KEY",
        "groq" => "GROQ_API_KEY",
        "cerebras" => "CEREBRAS_API_KEY",
        "together" => "TOGETHERAI_API_KEY",
        "fireworks" => "FIREWORKS_AI_API_KEY",
        "deepinfra" => "DEEPINFRA_API_KEY",
        "sambanova" => "SAMBANOVA_API_KEY",
        "alibaba" => "DASHSCOPE_API_KEY",
        "upstage" => "UPSTAGE_API_KEY",
        "cohere" => "COHERE_API_KEY",
        "huggingface" => "HUGGINGFACE_API_KEY",
        "nebius" => "NEBIUS_API_KEY",
        "novita" => "NOVITA_API_KEY",
        "siliconflow" => "SILICONFLOW_API_KEY",
        "requesty" => "REQUESTY_API_KEY",
        "vercel" => "VERCEL_AI_GATEWAY_API_KEY",
        "kilo" => "KILO_API_KEY",
        "opencode_zen" => "OPENCODE_API_KEY",
        "chutes" => "CHUTES_API_KEY",
        "synthetic" => "SYNTHETIC_API_KEY",
        "ollama_cloud" => "OLLAMA_CLOUD_API_KEY",
        "kimi_code" => "KIMI_API_KEY",
        _ => return None,
    };
    let prefix = match provider {
        "google" => "gemini",
        "nvidia" => "nvidia_nim",
        "together" => "together_ai",
        "fireworks" => "fireworks_ai",
        "alibaba" => "dashscope",
        _ => provider,
    };
    Some((key_env, prefix))
}

/// The prefix of the models that a subscription serves.
fn subscription_prefix(provider: &str) -> Option<&'static str> {
    match provider {
        "chatgpt" => Some("auth/gpt-"),
        "claude_code" => Some("auth/claude-"),
        "grok" => Some("grok-sub/"),
        _ => None,
    }
}

fn is_model(value: &str) -> bool {
    let allowed = |c: char| c.is_ascii_alphanumeric() || "_./:-".contains(c);
    (3..=256).contains(&value.len()) && value.contains('/') && value.chars().all(allowed)
}

/// What the desktop app selected for a service start, if it selected anything.
pub fn parse_desktop_runtime(serve: bool) -> Result<Option<DesktopModelRuntime>> {
    if !serve {
        return Ok(None);
    }
    let provider = getenv("DECEPTICON_DESKTOP_PROVIDER");
    let model = getenv("DECEPTICON_DESKTOP_MODEL");
    let key = getenv("DECEPTICON_DESKTOP_API_KEY");
    let auth_file = getenv("DECEPTICON_DESKTOP_AUTH_FILE");
    let values = [&provider, &model, &key, &auth_file];
    if values.iter().all(|value| value.is_empty()) {
        return Ok(None);
    }
    if !is_model(&model) {
        return Err("select a valid Desktop model before starting the service".into());
    }
    let auth_file = selected_account(&provider, &auth_file)?;
    let mut selected = DesktopModelRuntime {
        provider,
        model,
        ..DesktopModelRuntime::default()
    };
    if selected.provider == "ollama" {
        selected.ollama_base = selected_ollama(&selected.model, &key)?;
    } else if let Some(prefix) = subscription_prefix(&selected.provider) {
        if !selected.model.starts_with(prefix) || !key.is_empty() {
            return Err(
                "Desktop subscription requires a matching auth model and no API key".into(),
            );
        }
        selected.auth_file = auth_file;
    } else {
        selected.key_env = selected_key(&selected, &key)?;
        selected.secret = key;
    }
    Ok(Some(selected))
}

fn selected_account(provider: &str, auth_file: &str) -> Result<Option<PathBuf>> {
    if auth_file.is_empty() {
        return Ok(None);
    }
    if subscription_prefix(provider).is_none() {
        return Err("a native account file requires the selected subscription provider".into());
    }
    let path = PathBuf::from(auth_file);
    let usable = std::fs::symlink_metadata(&path)
        .is_ok_and(|info| info.is_file() && info.len() <= MAX_ACCOUNT_FILE);
    if !path.is_absolute() || !usable {
        return Err("the selected native account file is unavailable or invalid".into());
    }
    Ok(Some(path))
}

fn selected_ollama(model: &str, key: &str) -> Result<String> {
    if !model.starts_with("ollama_chat/") || !key.is_empty() {
        return Err("Desktop Ollama requires an ollama_chat model and no API key".into());
    }
    let base = getenv("DECEPTICON_DESKTOP_OLLAMA_BASE");
    if !base.is_empty() && !is_private_relay(&base) {
        return Err("invalid native Local model relay".into());
    }
    Ok(base)
}

/// Whether the address is plain HTTP to a port in a private network, and
/// nothing else.
fn is_private_relay(base: &str) -> bool {
    let Ok(url) = GoUrl::parse(base) else {
        return false;
    };
    let bare = url.user.is_none()
        && url.path.decoded.is_empty()
        && url.raw_query.is_empty()
        && url.fragment.decoded.is_empty();
    let private = parse_addr(url.hostname())
        .is_ok_and(|(address, zone)| zone.is_empty() && is_private(address));
    let port = url.port().parse::<u16>();
    url.scheme == "http" && bare && private && port.is_ok_and(|port| port > 0)
}

fn is_private(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(address) => address.is_private(),
        IpAddr::V6(address) => address.is_unique_local(),
    }
}

fn selected_key(selected: &DesktopModelRuntime, key: &str) -> Result<&'static str> {
    let provider = &selected.provider;
    let Some((key_env, prefix)) = api_provider(provider) else {
        return Err(Error::new(format!(
            "Desktop provider {} is not yet supported by the OSS model router",
            quote(provider)
        )));
    };
    let model = selected.model.strip_prefix(prefix);
    let printable = key.chars().all(|c| c > ' ' && c != '\u{7f}');
    if !model.is_some_and(|model| model.starts_with('/'))
        || !(16..=4096).contains(&key.len())
        || !printable
    {
        return Err(Error::new(format!(
            "Desktop model or credential is invalid for provider {}",
            quote(provider)
        )));
    }
    Ok(key_env)
}

/// Mounts the selected account file, and an empty file for the other
/// subscriptions.
pub fn apply_desktop_account_file(selected: Option<&DesktopModelRuntime>, fallback: &str) {
    let Some((selected, auth_file)) =
        selected.and_then(|selected| Some((selected, selected.auth_file.as_ref()?)))
    else {
        return;
    };
    let auth_file = auth_file.to_string_lossy();
    for (name, provider) in [
        ("CODEX_AUTH_VOLUME", "chatgpt"),
        ("CLAUDE_CREDENTIALS_VOLUME", "claude_code"),
        ("GROK_AUTH_VOLUME", "grok"),
    ] {
        let mounted = selected.provider == provider;
        go::setenv(name, if mounted { &auth_file } else { fallback });
    }
}

/// Writes the overlay that gives the model proxy and the agent the selected
/// model. It refers to the API key in the process environment.
pub fn write_desktop_runtime_overlay(
    home: &Path,
    selected: &DesktopModelRuntime,
) -> Result<PathBuf> {
    let image = agent_image()?;
    let policy = desktop_policy_overlay()?;
    let file = go::create_temp(home, ".desktop-compose-*.yml")
        .map_err(|err| err.wrap("create Desktop runtime overlay"))?;
    config::protect_private_file(file.path())
        .map_err(|err| err.wrap("protect Desktop runtime overlay"))?;
    let service = service_environment(selected);
    let timeout = if selected.provider == "ollama" {
        "      DECEPTICON_LLM__TIMEOUT: '600'\n"
    } else {
        ""
    };
    let content = format!(
        "services:\n  litellm:\n    environment:\n{service}  langgraph:\n{image}    environment:\n{service}{timeout}{policy}"
    );
    desktop_overlay::finish(file, &content).map_err(|err| err.wrap("write Desktop runtime overlay"))
}

/// The line for a pinned agent image. Only the image that the desktop app
/// builds is allowed, so the value cannot add other settings.
fn agent_image() -> Result<String> {
    let image = getenv("DECEPTICON_DESKTOP_AGENT_IMAGE");
    if image.is_empty() {
        return Ok(image);
    }
    let hex = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
    match image.strip_prefix("decepticon-desktop-agent:sha-") {
        Some(revision) if revision.len() == 40 && revision.bytes().all(hex) => {
            Ok(format!("    image: {image}\n"))
        }
        _ => Err("invalid native Desktop agent image".into()),
    }
}

fn service_environment(selected: &DesktopModelRuntime) -> String {
    const MODEL: &str = "${DECEPTICON_DESKTOP_MODEL:?Desktop model missing}";
    const KEY: &str = "${DECEPTICON_DESKTOP_API_KEY:?Desktop credential missing}";
    let subscription = |flag: &str, method: &str| {
        vec![
            (flag.to_owned(), "'true'".to_owned()),
            ("DECEPTICON_AUTH_PRIORITY".to_owned(), method.to_owned()),
        ]
    };
    let provider = match selected.provider.as_str() {
        "ollama" => {
            let base = Some(&*selected.ollama_base).filter(|base| !base.is_empty());
            let model = &*selected.model;
            let model = model.strip_prefix("ollama_chat/").unwrap_or(model);
            vec![
                (
                    "OLLAMA_API_BASE".to_owned(),
                    base.unwrap_or(HOST_OLLAMA).to_owned(),
                ),
                ("OLLAMA_MODEL".to_owned(), model.to_owned()),
            ]
        }
        "chatgpt" => subscription("DECEPTICON_AUTH_CHATGPT", "openai_oauth"),
        "claude_code" => subscription("DECEPTICON_AUTH_CLAUDE_CODE", "anthropic_oauth"),
        "grok" => subscription("DECEPTICON_AUTH_GROK", "grok_oauth"),
        provider => {
            let mut keys = vec![(selected.key_env.to_owned(), KEY.to_owned())];
            if provider == "google" {
                keys.push(("GEMINI_API_KEY".to_owned(), KEY.to_owned()));
            }
            keys
        }
    };
    let mut lines =
        format!("      DECEPTICON_MODEL: {MODEL}\n      DECEPTICON_DESKTOP_MODEL: {MODEL}\n");
    for (name, value) in provider {
        lines.push_str(&format!("      {name}: {value}\n"));
    }
    lines
}
