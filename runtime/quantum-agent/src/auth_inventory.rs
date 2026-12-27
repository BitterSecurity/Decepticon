//! Which provider credentials are set up, and the fallback chain they give:
//! Python's `auth_inventory`, for `decepticon-cli auth`.
//!
//! `role_models` picks the models of a run by its own, slightly different
//! rules, so the detection here is separate and reports what Python would.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use quantum_agent_harness::prelude::Fail;
use serde::Deserialize;
use std::collections::BTreeMap;

use crate::python_file::{decode_utf8, universal_newlines};
use crate::python_json;
use crate::python_tool::strip;
use crate::python_url::SplitUrl;
use crate::python_value::python_repr_str;
use crate::role_models::{clean_compat_model, is_placeholder};

/// Every method and its label, in the order of Python's `AuthMethod`.
const METHODS: [(&str, &str); 46] = [
    ("anthropic_api", "Anthropic — API key"),
    ("anthropic_oauth", "Anthropic — Claude Code (Max/Pro/Team)"),
    ("openai_api", "OpenAI — API key"),
    ("openai_oauth", "OpenAI — ChatGPT (Pro/Plus/Team)"),
    ("google_api", "Google — Gemini API key"),
    ("google_oauth", "Google — Gemini Advanced (Google One)"),
    ("minimax_api", "MiniMax — API key"),
    ("deepseek_api", "DeepSeek — API key"),
    ("xai_api", "xAI — API key"),
    ("mistral_api", "Mistral — API key"),
    ("openrouter_api", "OpenRouter — API key"),
    ("nvidia_api", "NVIDIA NIM — API key"),
    ("ollama_local", "Ollama — local"),
    ("ollama_cloud", "Ollama Cloud — API key"),
    ("copilot_oauth", "GitHub Copilot — Pro subscription"),
    ("grok_oauth", "xAI SuperGrok — X Premium+"),
    ("perplexity_oauth", "Perplexity — Pro subscription"),
    ("bedrock_api", "AWS Bedrock — AWS credentials"),
    ("vertex_api", "GCP Vertex AI — service account"),
    ("azure_api", "Azure OpenAI — API key"),
    ("groq_api", "Groq — API key"),
    ("together_api", "Together AI — API key"),
    ("fireworks_api", "Fireworks AI — API key"),
    ("cohere_api", "Cohere — API key"),
    ("moonshot_api", "Moonshot (Kimi) — API key"),
    ("kimi_api", "Kimi for Coding (K3/K2.7) — API key"),
    ("zai_api", "Z.ai (GLM) — API key"),
    ("dashscope_api", "Alibaba DashScope (Qwen) — API key"),
    ("github_models_api", "GitHub Models — PAT"),
    ("lmstudio_local", "LM Studio — local"),
    ("llamacpp_local", "llama.cpp — local"),
    ("custom_openai_api", "Custom OpenAI-compatible endpoint"),
    ("cerebras_api", "Cerebras — API key"),
    ("xiaomi_mimo_api", "Xiaomi MiMo — API key"),
    ("opencode_api", "OpenCode Zen — API key"),
    ("opencode_go_api", "OpenCode Go — API key"),
    ("vercel_gateway_api", "Vercel AI Gateway — API key"),
    ("huggingface_api", "Hugging Face Router — token"),
    ("venice_api", "Venice AI — API key"),
    ("nanogpt_api", "NanoGPT — API key"),
    ("synthetic_api", "Synthetic — API key"),
    ("zenmux_api", "ZenMux — API key"),
    ("qianfan_api", "Baidu Qianfan (ERNIE) — API key"),
    (
        "cloudflare_gateway_api",
        "Cloudflare AI Gateway — API key + base URL",
    ),
    ("cheaper_inference_api", "Cheaper Inference — API key"),
    (
        "openai_compat_gateway_api",
        "OpenAI-compatible gateway — base URL + key (opt-in)",
    ),
];

const KEY_MIN_CHARS: usize = 24;

#[derive(Deserialize)]
struct Method {
    key_env: Option<String>,
    oauth_flag: Option<String>,
    prefixes: Vec<String>,
    oauth_paths: Vec<(String, String)>,
    oauth_env: Vec<String>,
}

#[derive(Deserialize)]
struct Catalog {
    default_priority: Vec<String>,
    methods: BTreeMap<String, Method>,
}

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../role_model_catalog.json"))
        .expect("role model catalog is valid")
});

/// The variables of an endpoint that the operator runs or names.
struct Endpoint {
    base: &'static str,
    model: &'static str,
    keys: &'static [&'static str],
    /// Shown as the variable to set.
    signal: &'static str,
}

fn endpoint(method: &str) -> Option<Endpoint> {
    let (base, model, keys): (_, _, &[&str]) = match method {
        "ollama_local" => ("OLLAMA_API_BASE", "OLLAMA_MODEL", &[]),
        "ollama_cloud" => (
            "OLLAMA_CLOUD_API_BASE",
            "OLLAMA_CLOUD_MODEL",
            &["OLLAMA_CLOUD_API_KEY", "OLLAMA_API_KEY"],
        ),
        "lmstudio_local" => ("LMSTUDIO_API_BASE", "LMSTUDIO_MODEL", &[]),
        "llamacpp_local" => ("LLAMACPP_API_BASE", "LLAMACPP_MODEL", &[]),
        "custom_openai_api" => (
            "CUSTOM_OPENAI_API_BASE",
            "CUSTOM_OPENAI_MODEL",
            &["CUSTOM_OPENAI_API_KEY"],
        ),
        "openai_compat_gateway_api" => (
            "OPENAI_COMPAT_GATEWAY_API_BASE",
            "OPENAI_COMPAT_GATEWAY_MODEL",
            &["OPENAI_COMPAT_GATEWAY_API_KEY"],
        ),
        _ => return None,
    };
    let signal = if method == "openai_compat_gateway_api" {
        keys[0]
    } else {
        base
    };
    Some(Endpoint {
        base,
        model,
        keys,
        signal,
    })
}

fn is_local(method: &str) -> bool {
    endpoint(method).is_some() && !matches!(method, "ollama_cloud" | "openai_compat_gateway_api")
}

/// One authentication method and whether it can be used.
#[derive(Clone, Debug, PartialEq)]
pub struct MethodStatus {
    pub method: &'static str,
    /// `api`, `subscription` or `local`.
    pub kind: &'static str,
    pub label: &'static str,
    pub env_var: &'static str,
    pub configured: bool,
    pub in_priority: bool,
    /// Configured and part of the fallback chain.
    pub active: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AuthInventory {
    pub statuses: Vec<MethodStatus>,
    pub resolved_chain: Vec<&'static str>,
    pub priority_explicit: bool,
    /// Names in `DECEPTICON_AUTH_PRIORITY` that are no method.
    pub unknown_methods: Vec<String>,
}

impl AuthInventory {
    /// Reads the environment and credential files; contacts nothing.
    pub fn read(env: &dyn Fn(&str) -> Option<String>) -> Result<Self, Fail> {
        let probe = Probe { env };
        let (priority, priority_explicit, unknown_methods) = probe.priority();
        let mut resolved_chain = Vec::new();
        for method in &priority {
            if probe.is_configured(method)? {
                resolved_chain.push(*method);
            }
        }
        let mut statuses = Vec::new();
        for (method, label) in METHODS {
            let configured = probe.is_configured(method)?;
            statuses.push(MethodStatus {
                method,
                kind: kind(method),
                label,
                env_var: env_var(method),
                configured,
                in_priority: priority.contains(&method),
                active: resolved_chain.contains(&method),
                detail: probe.detail(method, configured),
            });
        }
        Ok(Self {
            statuses,
            resolved_chain,
            priority_explicit,
            unknown_methods,
        })
    }

    pub fn any_active(&self) -> bool {
        !self.resolved_chain.is_empty()
    }

    /// Usable methods that no request goes to, because the priority leaves
    /// them out.
    pub fn configured_but_idle(&self) -> impl Iterator<Item = &MethodStatus> {
        let idle = |status: &&MethodStatus| status.configured && !status.active;
        self.statuses.iter().filter(idle)
    }
}

fn spec(method: &str) -> &'static Method {
    &CATALOG.methods[method]
}

fn kind(method: &str) -> &'static str {
    if spec(method).oauth_flag.is_some() {
        "subscription"
    } else if is_local(method) {
        "local"
    } else {
        "api"
    }
}

fn env_var(method: &str) -> &'static str {
    let spec = spec(method);
    let named = spec.key_env.as_deref().or(spec.oauth_flag.as_deref());
    named
        .or_else(|| endpoint(method).map(|endpoint| endpoint.signal))
        .unwrap_or_default()
}

fn is_real_key(value: &str, prefixes: &[String]) -> bool {
    let value = strip(value);
    value.chars().count() >= KEY_MIN_CHARS
        && !is_placeholder(value)
        && (prefixes.is_empty() || prefixes.iter().any(|prefix| value.starts_with(prefix)))
}

/// An environment, and the questions Python asks it.
struct Probe<'a> {
    env: &'a dyn Fn(&str) -> Option<String>,
}

impl Probe<'_> {
    fn value(&self, name: &str) -> String {
        let value = (self.env)(name).unwrap_or_default();
        strip(&value).to_owned()
    }

    fn is_real(&self, name: &str) -> bool {
        !is_placeholder(&self.value(name))
    }

    fn is_on(&self, name: &str) -> bool {
        let value = self.value(name).to_lowercase();
        matches!(value.as_str(), "true" | "1" | "yes" | "on")
    }

    /// The methods to use in order, whether the operator chose them, and the
    /// names that are no method.
    fn priority(&self) -> (Vec<&'static str>, bool, Vec<String>) {
        let known = |name: &str| {
            let mut methods = METHODS.iter();
            methods
                .find(|(method, _)| *method == name)
                .map(|(method, _)| *method)
        };
        let chosen = self.value("DECEPTICON_AUTH_PRIORITY");
        if chosen.is_empty() {
            let default = CATALOG.default_priority.iter();
            return (
                default.filter_map(|name| known(name)).collect(),
                false,
                vec![],
            );
        }
        let (mut priority, mut unknown) = (Vec::new(), Vec::new());
        for name in chosen.split(',') {
            let name = strip(name).to_lowercase();
            match known(&name) {
                Some(method) => priority.push(method),
                None if name.is_empty() => {}
                None => unknown.push(name),
            }
        }
        (priority, true, unknown)
    }

    fn is_configured(&self, method: &str) -> Result<bool, Fail> {
        let spec = spec(method);
        if method == "bedrock_api" {
            return Ok(self.has_aws_keys());
        }
        if let Some(name) = &spec.key_env {
            return Ok(is_real_key(&self.value(name), &spec.prefixes) && self.has_companion(method));
        }
        if let Some(flag) = &spec.oauth_flag {
            return Ok(self.is_on(flag)
                && (self.has_credential_file(spec)? || self.has_credential_env(spec)));
        }
        Ok(match method {
            "openai_compat_gateway_api" => self.has_compat_gateway(),
            _ => endpoint(method).is_some_and(|endpoint| {
                self.has_endpoint(&endpoint, method == "custom_openai_api")
            }),
        })
    }

    /// AWS key ids are shorter than other keys and have a fixed shape.
    fn has_aws_keys(&self) -> bool {
        let id = self.value("AWS_ACCESS_KEY_ID");
        let secret = self.value("AWS_SECRET_ACCESS_KEY");
        id.chars().count() == 20
            && (id.starts_with("AKIA") || id.starts_with("ASIA"))
            && id.chars().all(|ch| ch.is_uppercase() || ch.is_numeric())
            && secret.chars().count() >= 40
            && !is_placeholder(&secret)
    }

    /// Some keys are of no use without an address or project.
    fn has_companion(&self, method: &str) -> bool {
        match method {
            "azure_api" => self.is_real("AZURE_API_BASE"),
            "vertex_api" => self.is_real("VERTEXAI_PROJECT"),
            "cloudflare_gateway_api" => self.is_real("CLOUDFLARE_AI_GATEWAY_API_BASE"),
            _ => true,
        }
    }

    /// One placeholder rules the endpoint out, whatever else is set.
    fn has_endpoint(&self, endpoint: &Endpoint, needs_base_and_key: bool) -> bool {
        let (base, model) = (self.value(endpoint.base), self.value(endpoint.model));
        let keys: Vec<_> = endpoint.keys.iter().map(|name| self.value(name)).collect();
        let mut watched = [&base, &model].into_iter().chain(&keys);
        if watched.any(|value| !value.is_empty() && is_placeholder(value)) {
            return false;
        }
        let key = keys.iter().find(|key| !key.is_empty());
        if needs_base_and_key {
            return !base.is_empty() && key.is_some_and(|key| is_real_key(key, &[]));
        }
        !base.is_empty() || !model.is_empty() || key.is_some()
    }

    fn has_compat_gateway(&self) -> bool {
        let base = self.value("OPENAI_COMPAT_GATEWAY_API_BASE");
        let is_space = |ch: char| ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}');
        if is_placeholder(&base) || base.contains(is_space) {
            return false;
        }
        let Ok(url) = SplitUrl::parse(&base) else {
            return false;
        };
        let has_port = url.port().is_ok_and(|port| port != Some(0));
        if !matches!(url.scheme.as_str(), "http" | "https")
            || url.hostname().is_empty()
            || !has_port
        {
            return false;
        }
        is_real_key(&self.value("OPENAI_COMPAT_GATEWAY_API_KEY"), &[])
            && ["", "_HIGH", "_MID", "_LOW"].iter().any(|tier| {
                let name = format!("OPENAI_COMPAT_GATEWAY_MODEL{tier}");
                clean_compat_model((self.env)(&name)).is_some()
            })
    }

    /// Whether a credential file holds a JSON object with something in it.
    /// Python fails on a file that is not UTF-8, so this does too.
    fn has_credential_file(&self, spec: &Method) -> Result<bool, Fail> {
        for (name, default) in &spec.oauth_paths {
            let chosen = self.value(name);
            let path = if chosen.is_empty() { default } else { &chosen };
            let Ok(data) = std::fs::read(self.expand_user(path)) else {
                continue;
            };
            let text = universal_newlines(decode_utf8(&data)?);
            match python_json::loads(strip(&text)) {
                Ok(data) if data.as_object().is_some_and(|data| !data.is_empty()) => {
                    return Ok(true);
                }
                Ok(_) => {}
                Err(error) if error.is_decode_error() => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(false)
    }

    fn has_credential_env(&self, spec: &Method) -> bool {
        spec.oauth_env.iter().any(|name| self.is_real(name))
    }

    /// Python `Path(path).expanduser()` for the user's own home.
    fn expand_user(&self, path: &str) -> PathBuf {
        let rest = path.strip_prefix('~');
        let rest = rest.filter(|rest| rest.is_empty() || rest.starts_with('/'));
        match (rest, (self.env)("HOME")) {
            (Some(rest), Some(home)) => Path::new(&home).join(rest.trim_start_matches('/')),
            _ => path.into(),
        }
    }

    /// What confirms the method, or what to set for it.
    fn detail(&self, method: &str, configured: bool) -> String {
        let (spec, name) = (spec(method), env_var(method));
        if spec.oauth_flag.is_some() {
            return self.subscription_detail(spec, name, configured);
        }
        if configured {
            return format!("{name} set");
        }
        if is_local(method) || method == "ollama_cloud" {
            return format!("set {name} (and the matching *_MODEL)");
        }
        match spec.prefixes.first() {
            Some(prefix) => format!("set {name} (starts with {})", python_repr_str(prefix)),
            None => format!("set {name}"),
        }
    }

    fn subscription_detail(&self, spec: &Method, flag: &str, configured: bool) -> String {
        if configured && self.has_credential_env(spec) {
            return format!("{flag}=true and credential present (env)");
        }
        if configured {
            return format!("{flag}=true and credential file present");
        }
        if !self.is_on(flag) {
            return format!("set {flag}=true and provide the subscription credential");
        }
        let paths: Vec<_> = spec
            .oauth_paths
            .iter()
            .map(|(_, path)| path.as_str())
            .collect();
        let mut sources = paths.join(", ");
        if !spec.oauth_env.is_empty() {
            sources = format!("{sources} or {}", spec.oauth_env.join(", "));
        }
        format!("{flag}=true but no credential ({sources})")
    }
}
