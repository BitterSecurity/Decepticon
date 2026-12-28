//! Ported from `modelAvailability.test.ts`.

use super::*;

const MODELS: [(&str, &[&str]); 4] = [
    ("Anthropic", &["anthropic/claude-sonnet-4-6"]),
    ("OpenAI", &["openai/gpt-5.5"]),
    ("ChatGPT", &["auth/gpt-6.1-sol"]),
    ("Local", &["ollama_chat/qwen3-coder:30b"]),
];
const CUSTOM_GROUP: &str = "Configured custom / local";
const KEY: &str = "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxx";

fn env(pairs: &[(&str, &str)]) -> Environment {
    pairs
        .iter()
        .map(|(name, value)| ((*name).into(), (*value).into()))
        .collect()
}

fn configured(id: &str, pairs: &[(&str, &str)]) -> bool {
    is_configured_model(id, &env(pairs))
}

fn groups(pairs: &[(&str, &str)]) -> IndexMap<String, Vec<String>> {
    configured_model_groups(MODELS, &env(pairs))
}

/// `base` with extra settings.
fn with<'a>(base: &[(&'a str, &'a str)], extra: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    base.iter().chain(extra).copied().collect()
}

#[test]
fn shows_only_configured_routes_and_never_credential_text() {
    let secret = format!("sk-ant-{}", "a".repeat(40));
    let groups = groups(&[("ANTHROPIC_API_KEY", &secret)]);
    assert_eq!(
        groups,
        IndexMap::from([(
            "Anthropic".to_owned(),
            vec!["anthropic/claude-sonnet-4-6".to_owned()]
        )])
    );
}

#[test]
fn requires_the_oauth_opt_in_and_excludes_placeholder_keys() {
    assert!(!configured("auth/gpt-6.1-sol", &[]));
    assert!(configured(
        "auth/gpt-6.1-sol",
        &[("DECEPTICON_AUTH_CHATGPT", "true")]
    ));
    let keys = [
        "your-anthropic-key-here".to_owned(),
        format!("sk-ant-{}", "example".repeat(5)),
        "none".into(),
        "null".into(),
        "-".into(),
        "n/a".into(),
        "na".into(),
        "todo".into(),
        "replace_me".into(),
        "your-anthropic-key".into(),
        "sk-ant-model-here".into(),
        "__ANTHROPIC_API_KEY__".into(),
        "sk-ant-__MODEL__".into(),
        "<your anthropic key>".into(),
        format!("sk-ant-{}", "placeholder".repeat(3)),
        format!("sk-ant-{}", "not-used".repeat(4)),
        format!("sk-ant-{}", "dummy".repeat(6)),
        format!("sk-ant-{}", "fake".repeat(7)),
        format!("sk-ant-{}", "changeme".repeat(4)),
        format!("sk-ant-{}", "replace-me".repeat(3)),
        // Not in the original suite: too short to be a key.
        "sk-ant-short".into(),
    ];
    for key in keys {
        assert!(
            !configured(
                "anthropic/claude-sonnet-4-6",
                &[("ANTHROPIC_API_KEY", &key)]
            ),
            "{key}"
        );
    }
}

#[test]
fn preserves_locally_configured_ollama_and_custom_endpoint_ids() {
    let groups = groups(&[
        ("OLLAMA_API_BASE", "http://localhost:11434"),
        ("OLLAMA_MODEL", "qwen3-coder:30b"),
        ("CUSTOM_OPENAI_API_BASE", "http://localhost:9000/v1"),
        ("CUSTOM_OPENAI_API_KEY", KEY),
        ("DECEPTICON_LITELLM_MODELS", "custom/my-model"),
    ]);
    assert_eq!(groups["Local"], ["ollama_chat/qwen3-coder:30b"]);
    assert_eq!(groups[CUSTOM_GROUP], ["custom/my-model"]);
}

#[test]
fn blocks_lm_studio_when_a_real_base_sits_next_to_a_placeholder_model() {
    let id = "lm_studio/qwen2.5-coder-7b-instruct";
    let base = ("LMSTUDIO_API_BASE", "http://localhost:1234/v1");
    let template = [
        base,
        ("LMSTUDIO_MODEL", "your-lmstudio-model-here"),
        ("DECEPTICON_MODEL", id),
    ];
    assert!(!configured(id, &template));
    assert!(groups(&template).is_empty());
    assert!(!configured(
        id,
        &[
            ("LMSTUDIO_API_BASE", "your-lmstudio-base-here"),
            ("LMSTUDIO_MODEL", "qwen2.5-coder-7b-instruct"),
            ("DECEPTICON_MODEL", id),
        ]
    ));
    assert!(configured(id, &[base, ("DECEPTICON_MODEL", id)]));
    let loaded = "lm_studio/my-loaded-model";
    assert!(configured(
        loaded,
        &[
            ("LMSTUDIO_MODEL", "my-loaded-model"),
            ("DECEPTICON_MODEL", loaded)
        ]
    ));
    let placeholder = "lm_studio/your-lmstudio-model-here";
    assert!(!configured(
        placeholder,
        &[base, ("DECEPTICON_MODEL", placeholder)]
    ));
}

#[test]
fn applies_the_same_semantics_to_ollama_and_llamacpp() {
    let base = ("OLLAMA_API_BASE", "http://localhost:11434");
    assert!(groups(&[base, ("OLLAMA_MODEL", "__OLLAMA_MODEL__")]).is_empty());
    assert!(
        groups(&[
            ("OLLAMA_API_BASE", "<your ollama base>"),
            ("OLLAMA_MODEL", "qwen3-coder:30b")
        ])
        .is_empty()
    );
    assert_eq!(groups(&[base])[CUSTOM_GROUP], ["ollama_chat/llama3.2"]);
    assert_eq!(
        groups(&[("OLLAMA_MODEL", "qwen3-coder:30b")])["Local"],
        ["ollama_chat/qwen3-coder:30b"]
    );
    let id = "llamacpp/qwen2.5-coder-7b-instruct-q4_k_m";
    let llama = [
        ("LLAMACPP_API_BASE", "http://localhost:8080/v1"),
        ("DECEPTICON_MODEL", id),
    ];
    assert!(!configured(
        id,
        &with(&llama, &[("LLAMACPP_MODEL", "your-llamacpp-model-here")])
    ));
    assert!(configured(id, &llama));
}

#[test]
fn blocks_custom_placeholders() {
    let id = "custom/my-model";
    let custom = [
        ("CUSTOM_OPENAI_API_BASE", "http://localhost:9000/v1"),
        ("CUSTOM_OPENAI_API_KEY", KEY),
        ("DECEPTICON_LITELLM_MODELS", id),
    ];
    assert!(configured(id, &custom));
    assert!(!configured(
        id,
        &with(
            &custom,
            &[("CUSTOM_OPENAI_MODEL", "your-custom-model-here")]
        )
    ));
    assert!(configured(
        id,
        &with(&custom, &[("CUSTOM_OPENAI_MODEL", "my-model")])
    ));
    assert!(!configured(
        id,
        &with(
            &custom,
            &[("CUSTOM_OPENAI_API_BASE", "http://example.com/v1")]
        )
    ));
}

#[test]
fn blocks_ollama_cloud_and_compat_placeholders() {
    let id = "ollama_cloud/kimi-k3";
    let key = ("OLLAMA_CLOUD_API_KEY", KEY);
    assert!(configured(id, &[key]));
    assert!(!configured(
        id,
        &[key, ("OLLAMA_CLOUD_MODEL", "your-ollama-cloud-model-here")]
    ));
    assert!(!configured(
        id,
        &[key, ("OLLAMA_CLOUD_API_BASE", "https://example.com")]
    ));
    assert!(configured(
        id,
        &[
            ("OLLAMA_CLOUD_API_KEY", "your-ollama-cloud-key-here"),
            ("OLLAMA_API_KEY", KEY),
            ("OLLAMA_CLOUD_MODEL", "kimi-k3"),
        ]
    ));
    let compat = [
        ("OPENAI_COMPAT_GATEWAY_API_BASE", "http://localhost:4000/v1"),
        ("OPENAI_COMPAT_GATEWAY_API_KEY", KEY),
    ];
    let shared = ("OPENAI_COMPAT_GATEWAY_MODEL", "shared/model");
    assert!(
        groups(&with(
            &compat,
            &[("OPENAI_COMPAT_GATEWAY_MODEL", "your-gateway-model-here")]
        ))
        .is_empty()
    );
    let tier = groups(&with(
        &compat,
        &[("OPENAI_COMPAT_GATEWAY_MODEL_HIGH", "none"), shared],
    ));
    assert_eq!(tier[CUSTOM_GROUP], ["compat/shared/model"]);
    let base = ("OPENAI_COMPAT_GATEWAY_API_BASE", "http://example.com/v1");
    assert!(groups(&with(&compat, &[base, shared])).is_empty());
}

#[test]
fn never_offers_placeholder_dynamic_model_ids() {
    let groups = groups(&[
        (
            "DECEPTICON_LITELLM_MODELS",
            "lm_studio/your-model-here,custom/real-model",
        ),
        ("CUSTOM_OPENAI_API_BASE", "http://localhost:9000/v1"),
        ("CUSTOM_OPENAI_API_KEY", KEY),
        ("VLLM_API_BASE", "http://localhost:8000/v1"),
        ("VLLM_MODEL", "your-vllm-model-here"),
    ]);
    assert_eq!(groups[CUSTOM_GROUP], ["custom/real-model"]);
}

#[test]
fn requires_real_companion_fields_for_azure_vertex_and_cloudflare() {
    let azure = |extra| configured("azure/gpt-5.5", &with(&[("AZURE_API_KEY", KEY)], extra));
    assert!(!azure(&[("AZURE_API_BASE", "your-azure-endpoint-here")]));
    assert!(!azure(&[(
        "AZURE_API_BASE",
        "https://<resource>.openai.azure.com"
    )]));
    assert!(!azure(&[]));
    assert!(azure(&[(
        "AZURE_API_BASE",
        "https://my-resource.openai.azure.com"
    )]));

    let credentials = (
        "GOOGLE_APPLICATION_CREDENTIALS",
        "/home/user/.config/gcp/service-account.json",
    );
    let project = ("VERTEXAI_PROJECT", "my-gcp-project");
    let vertex = |pairs: &[(&str, &str)]| configured("vertex_ai/claude-opus-4-7@latest", pairs);
    assert!(!vertex(&[
        credentials,
        ("VERTEXAI_PROJECT", "your-gcp-project-id-here")
    ]));
    assert!(!vertex(&[credentials]) && !vertex(&[project]));
    assert!(vertex(&[credentials, project]));

    let key = ("CLOUDFLARE_AI_GATEWAY_API_KEY", KEY);
    let base = "CLOUDFLARE_AI_GATEWAY_API_BASE";
    let cloudflare =
        |pairs: &[(&str, &str)]| configured("cfgateway/anthropic/claude-opus-4-6", pairs);
    assert!(!cloudflare(&[
        key,
        (base, "your-cloudflare-gateway-base-here")
    ]));
    assert!(!cloudflare(&[key]));
    assert!(cloudflare(&[
        key,
        (
            base,
            "https://gateway.ai.cloudflare.com/v1/account/gateway/compat"
        )
    ]));
}

#[test]
fn rejects_placeholder_oauth_tokens() {
    let claude = |extra| {
        configured(
            "auth/claude-sonnet-5",
            &with(&[("DECEPTICON_AUTH_CLAUDE_CODE", "true")], extra),
        )
    };
    assert!(!claude(&[(
        "ANTHROPIC_OAUTH_TOKEN",
        "your-claude-oauth-token-here"
    )]));
    assert!(claude(&[("ANTHROPIC_OAUTH_TOKEN", KEY)]));
    // An empty token is neutral: the credential file lives on the host.
    assert!(claude(&[]));
    assert!(configured(
        "grok-sub/grok-4.3",
        &[("DECEPTICON_AUTH_GROK", "true")]
    ));
    assert!(!configured("grok-sub/grok-4.3", &[]));
    assert!(!configured(
        "gemini-sub/gemini-2.5-pro",
        &[
            ("DECEPTICON_AUTH_GEMINI", "true"),
            ("GEMINI_ACCESS_TOKEN", "your-gemini-access-token-here")
        ]
    ));
    assert!(configured(
        "copilot/gpt-5.5",
        &[
            ("DECEPTICON_AUTH_COPILOT", "true"),
            ("COPILOT_ACCESS_TOKEN", "your-copilot-token-here"),
            ("COPILOT_REFRESH_TOKEN", KEY),
        ]
    ));
}

#[test]
fn reads_the_compose_settings_under_the_process_environment() {
    let directory = tempfile::tempdir().expect("directory");
    let path = directory.path().join(".env");
    let secret = format!("sk-ant-{}", "b".repeat(40));
    std::fs::write(
        &path,
        format!("ANTHROPIC_API_KEY={secret}\nOLLAMA_MODEL=other\n"),
    )
    .expect("settings");
    let process = Env::from_pairs([
        (
            "DECEPTICON_COMPOSE_ENV_FILE",
            path.to_string_lossy().into_owned(),
        ),
        ("OLLAMA_MODEL", "qwen3-coder:30b".into()),
    ]);
    let groups = configured_model_groups(MODELS, &model_environment(&process));
    assert_eq!(groups["Anthropic"], ["anthropic/claude-sonnet-4-6"]);
    assert_eq!(groups["Local"], ["ollama_chat/qwen3-coder:30b"]);
}
