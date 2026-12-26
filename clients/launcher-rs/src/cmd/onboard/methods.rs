//! The authentication methods, named as in `decepticon/llm/models.py`.

pub const ANTHROPIC_OAUTH: &str = "anthropic_oauth";
pub const OPENAI_OAUTH: &str = "openai_oauth";
pub const GOOGLE_OAUTH: &str = "google_oauth";
pub const GROK_OAUTH: &str = "grok_oauth";
pub const COPILOT_OAUTH: &str = "copilot_oauth";
pub const PERPLEXITY_OAUTH: &str = "perplexity_oauth";
pub const LMSTUDIO_LOCAL: &str = "lmstudio_local";
pub const OLLAMA_LOCAL: &str = "ollama_local";
pub const OLLAMA_CLOUD: &str = "ollama_cloud";
pub const CUSTOM_OPENAI_API: &str = "custom_openai_api";

/// The methods in the order in which a provider falls back to the next. A
/// subscription comes before the paid API of the same vendor, and local models
/// come last. The two plans of OpenCode share a key format but not a balance,
/// and neither side reports the wrong one, so both are listed.
pub const METHOD_ORDER: [&str; 33] = [
    "anthropic_oauth",
    "anthropic_api",
    "openai_oauth",
    "openai_api",
    "google_oauth",
    "google_api",
    "minimax_api",
    "deepseek_api",
    "xai_api",
    "grok_oauth",
    "mistral_api",
    "openrouter_api",
    "nvidia_api",
    "copilot_oauth",
    "perplexity_oauth",
    "bedrock_api",
    "vertex_api",
    "azure_api",
    "github_models_api",
    "groq_api",
    "together_api",
    "fireworks_api",
    "cohere_api",
    "moonshot_api",
    "kimi_api",
    "opencode_api",
    "opencode_go_api",
    "zai_api",
    "dashscope_api",
    "lmstudio_local",
    "ollama_local",
    "ollama_cloud",
    "custom_openai_api",
];

/// The methods as the wizard lists them.
pub const CHOICES: [(&str, &str); 33] = [
    (
        "anthropic_oauth",
        "Claude Code OAuth — Anthropic subscription (auth/*)",
    ),
    ("anthropic_api", "Anthropic API Key — sk-ant-..."),
    (
        "openai_oauth",
        "ChatGPT OAuth     — ChatGPT Pro/Plus/Team subscription via `codex login` (auth/gpt-*)",
    ),
    ("openai_api", "OpenAI API Key    — sk-..."),
    (
        "google_api",
        "Google API Key    — AIza... or AQ... (Gemini)",
    ),
    ("minimax_api", "MiniMax API Key   — eyJ..."),
    ("deepseek_api", "DeepSeek API Key  — sk-..."),
    ("xai_api", "xAI API Key       — xai-... (Grok)"),
    ("mistral_api", "Mistral API Key   — (no fixed prefix)"),
    ("openrouter_api", "OpenRouter API Key — sk-or-..."),
    ("nvidia_api", "Nvidia NIM API Key — nvapi-..."),
    (
        "google_oauth",
        "Gemini Advanced     — Google One AI Premium subscription (gemini-sub/*)",
    ),
    (
        "grok_oauth",
        "SuperGrok           — Grok subscription via `grok login` (grok-sub/*)",
    ),
    (
        "copilot_oauth",
        "GitHub Copilot Pro  — Copilot subscription (copilot/*)",
    ),
    (
        "perplexity_oauth",
        "Perplexity Pro      — Perplexity subscription (pplx-sub/*)",
    ),
    (
        "bedrock_api",
        "AWS Bedrock         — Anthropic models on AWS (bedrock/*)",
    ),
    (
        "vertex_api",
        "GCP Vertex AI       — Anthropic + Gemini on GCP (vertex_ai/*)",
    ),
    (
        "azure_api",
        "Azure OpenAI        — Azure-hosted GPT deployments (azure/*)",
    ),
    (
        "github_models_api",
        "GitHub Models       — GPT family via GitHub PAT (github/*)",
    ),
    (
        "groq_api",
        "Groq Cloud          — LPU-accelerated Llama (groq/*)",
    ),
    (
        "together_api",
        "Together AI         — Llama / Mixtral hub (together_ai/*)",
    ),
    (
        "fireworks_api",
        "Fireworks AI        — Llama / Mixtral hub (fireworks_ai/*)",
    ),
    (
        "cohere_api",
        "Cohere Command      — Command-A / Command-R (cohere/*)",
    ),
    ("moonshot_api", "Moonshot Kimi K2    — Kimi K2 (moonshot/*)"),
    (
        "kimi_api",
        "Kimi for Coding     — Kimi K3 / K2.7 Coding (kimi/*)",
    ),
    (
        "opencode_api",
        "OpenCode Zen        — pay-as-you-go credits (opencode/*)",
    ),
    (
        "opencode_go_api",
        "OpenCode Go         — Go plan allowance; Extra Usage may bill credits",
    ),
    (
        "zai_api",
        "Z.ai GLM-4.5        — GLM-4.5 / GLM-4.5-Air (zai/*)",
    ),
    (
        "dashscope_api",
        "Alibaba DashScope   — Qwen Max/Plus/Turbo (dashscope/*)",
    ),
    (
        "lmstudio_local",
        "LM Studio (local)   — local OpenAI-compatible server (lm_studio/*)",
    ),
    (
        "ollama_local",
        "Local LLM (Ollama)  — any pulled model, no API key",
    ),
    (
        "ollama_cloud",
        "Ollama Cloud        — hosted Ollama (ollama_chat/* via cloud)",
    ),
    (
        "custom_openai_api",
        "Custom OpenAI Endpoint — bring-your-own OpenAI-compatible URL",
    ),
];
