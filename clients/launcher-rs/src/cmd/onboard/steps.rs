//! What the setup wizard asks for each authentication method.

use crate::internal::config::is_placeholder;

/// The address of the host for every container, no matter where Ollama runs.
/// `localhost` would be the container itself.
pub const DEFAULT_OLLAMA_API_BASE: &str = "http://host.docker.internal:11434";

/// The page of the wizard for one method.
pub struct Step {
    pub method: &'static str,
    pub title: &'static str,
    /// A title and an explanation.
    pub note: Option<(&'static str, &'static str)>,
    pub questions: &'static [Question],
}

/// One line of text to enter.
pub struct Question {
    /// The variable in `.env`.
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub placeholder: &'static str,
    pub secret: bool,
    pub default: &'static str,
    /// Saves the answer with the spaces around it.
    pub verbatim: bool,
    check: Check,
}

enum Check {
    /// With the advice for a missing answer.
    Required(&'static str),
    Optional(fn(&str, &str) -> Result<(), String>),
}

impl Question {
    const fn new(name: &'static str, check: Check) -> Self {
        Self {
            name,
            title: name,
            description: "",
            placeholder: "",
            secret: false,
            default: "",
            verbatim: false,
            check,
        }
    }

    const fn required(name: &'static str, advice: &'static str) -> Self {
        Self::new(name, Check::Required(advice))
    }

    const fn optional(name: &'static str, check: fn(&str, &str) -> Result<(), String>) -> Self {
        Self::new(name, Check::Optional(check))
    }

    const fn titled(mut self, title: &'static str) -> Self {
        self.title = title;
        self
    }

    const fn described(mut self, description: &'static str) -> Self {
        self.description = description;
        self
    }

    const fn placeholder(mut self, placeholder: &'static str) -> Self {
        self.placeholder = placeholder;
        self
    }

    const fn secret(mut self) -> Self {
        self.secret = true;
        self
    }

    const fn starting_with(mut self, answer: &'static str) -> Self {
        self.default = answer;
        self
    }

    const fn verbatim(mut self) -> Self {
        self.verbatim = true;
        self
    }

    /// Finds a missing answer and one from a template, which would only fail
    /// with the first request to the provider. The error never repeats the
    /// answer, because it may be a key.
    pub fn check(&self, answer: &str) -> Result<(), String> {
        let name = self.name;
        match self.check {
            Check::Optional(check) => check(name, answer),
            Check::Required(advice) if answer.trim().is_empty() => {
                Err(format!("{name} is required — {advice}"))
            }
            Check::Required(advice) if is_placeholder(answer) => Err(format!(
                "{name} looks like a placeholder, not a real value — {advice}"
            )),
            Check::Required(_) => Ok(()),
        }
    }
}

/// A blank answer selects the credential file.
fn credential_or_blank(name: &str, answer: &str) -> Result<(), String> {
    if answer.trim().is_empty() || !is_placeholder(answer) {
        return Ok(());
    }
    Err(format!(
        "{name} looks like a placeholder, not a real credential — paste the real value or leave it blank to use the credential file"
    ))
}

fn claude_token_or_blank(_name: &str, answer: &str) -> Result<(), String> {
    let token = answer.trim();
    if token.is_empty() || token.starts_with("sk-ant-oat01-") {
        return Ok(());
    }
    Err("expected a `claude setup-token` token starting with sk-ant-oat01- (leave blank to use the credentials file)".to_owned())
}

/// The key that turns on LangSmith.
pub const LANGSMITH_KEY: Question = Question::required(
    "LANGSMITH_API_KEY",
    "paste a real LangSmith API key (lsv2_...)",
)
.titled("LangSmith API Key")
.placeholder("lsv2_...")
.secret()
.verbatim();

pub const STEPS: [Step; 32] = [
    Step {
        method: "anthropic_oauth",
        title: "Claude Code Subscription",
        note: Some(("Claude Code Subscription — 1-year token", "Two steps:

1) Generate a 1-year token — run:
      claude setup-token
   (opens browser OAuth; needs a Pro / Max / Team /
   Enterprise plan). Docs / issue link:
   https://code.claude.com/docs/en/authentication

2) Paste the sk-ant-oat01-… token it prints into the
   field below.

Headless-safe: never refreshed, no live Claude Code
session. Leave blank to use a rotating
~/.claude/.credentials.json from a `claude` login.")),
        questions: &[
            Question::optional("ANTHROPIC_OAUTH_TOKEN", claude_token_or_blank).placeholder("sk-ant-oat01-...   (leave blank to use credentials file)").secret(),
        ],
    },
    Step {
        method: "anthropic_api",
        title: "Anthropic API",
        note: None,
        questions: &[
            Question::required("ANTHROPIC_API_KEY", "paste a real Anthropic API key (sk-ant-...)").titled("Anthropic API Key").placeholder("sk-ant-...").secret().verbatim(),
        ],
    },
    Step {
        method: "openai_api",
        title: "OpenAI API",
        note: None,
        questions: &[
            Question::required("OPENAI_API_KEY", "paste a real OpenAI API key (sk-...)").titled("OpenAI API Key").placeholder("sk-...").secret().verbatim(),
        ],
    },
    Step {
        method: "google_api",
        title: "Google API",
        note: None,
        questions: &[
            Question::required("GEMINI_API_KEY", "paste a real Google AI Studio API key (AIza... or AQ....)").titled("Google (Gemini) API Key").placeholder("AIza... or AQ....").secret().verbatim(),
        ],
    },
    Step {
        method: "minimax_api",
        title: "MiniMax API",
        note: None,
        questions: &[
            Question::required("MINIMAX_API_KEY", "paste a real MiniMax API key").titled("MiniMax API Key").placeholder("eyJ...").secret().verbatim(),
        ],
    },
    Step {
        method: "deepseek_api",
        title: "DeepSeek API",
        note: None,
        questions: &[
            Question::required("DEEPSEEK_API_KEY", "paste a real DeepSeek API key (sk-...)").titled("DeepSeek API Key").placeholder("sk-...").secret().verbatim(),
        ],
    },
    Step {
        method: "xai_api",
        title: "xAI API (Grok)",
        note: None,
        questions: &[
            Question::required("XAI_API_KEY", "paste a real xAI API key (xai-...)").titled("xAI API Key").placeholder("xai-...").secret().verbatim(),
        ],
    },
    Step {
        method: "mistral_api",
        title: "Mistral API",
        note: None,
        questions: &[
            Question::required("MISTRAL_API_KEY", "paste a real Mistral API key").titled("Mistral API Key").placeholder("paste your Mistral API key").secret().verbatim(),
        ],
    },
    Step {
        method: "openrouter_api",
        title: "OpenRouter API",
        note: None,
        questions: &[
            Question::required("OPENROUTER_API_KEY", "paste a real OpenRouter API key (sk-or-...)").titled("OpenRouter API Key").placeholder("sk-or-...").secret().verbatim(),
        ],
    },
    Step {
        method: "nvidia_api",
        title: "Nvidia NIM API",
        note: None,
        questions: &[
            Question::required("NVIDIA_API_KEY", "paste a real Nvidia NIM API key (nvapi-...)").titled("Nvidia NIM API Key").placeholder("nvapi-...").secret().verbatim(),
        ],
    },
    Step {
        method: "google_oauth",
        title: "Gemini Advanced",
        note: Some(("Gemini Advanced Subscription", "Open gemini.google.com → DevTools → Application →
Cookies → gemini.google.com. Copy the values of
NID, __Secure-1PSID, __Secure-1PSIDTS as a single
semicolon-joined string. Or leave blank to use
GEMINI_ACCESS_TOKEN / ~/.config/gemini/tokens.json.")),
        questions: &[
            Question::optional("GEMINI_SESSION_COOKIES", credential_or_blank).placeholder("NID=...; __Secure-1PSID=...   (leave blank to skip)").secret().verbatim(),
        ],
    },
    Step {
        method: "grok_oauth",
        title: "SuperGrok",
        note: Some(("SuperGrok Subscription", "Run `grok login` on the host so
~/.grok/auth.json exists. The launcher
mounts that file into LiteLLM.")),
        questions: &[
        ],
    },
    Step {
        method: "copilot_oauth",
        title: "Copilot Pro",
        note: Some(("GitHub Copilot Pro Subscription", "Provide a Copilot refresh token (long-lived, used
to rotate access tokens). Or leave blank to use
COPILOT_ACCESS_TOKEN / ~/.config/copilot/tokens.json.")),
        questions: &[
            Question::optional("COPILOT_REFRESH_TOKEN", credential_or_blank).placeholder("ghu_... or ghr_... (leave blank to skip)").secret().verbatim(),
        ],
    },
    Step {
        method: "perplexity_oauth",
        title: "Perplexity Pro",
        note: Some(("Perplexity Pro Subscription", "Open perplexity.ai → DevTools → Application →
Cookies → perplexity.ai → copy the value of
`next-auth.session-token`. Or leave blank to use
PERPLEXITY_ACCESS_TOKEN / ~/.config/perplexity/tokens.json.")),
        questions: &[
            Question::optional("PERPLEXITY_SESSION_TOKEN", credential_or_blank).placeholder("paste next-auth.session-token (leave blank to skip)").secret().verbatim(),
        ],
    },
    Step {
        method: "ollama_local",
        title: "Local LLM (Ollama)",
        note: Some(("Local Ollama", "Ollama must already be running on your host with
at least one tool-capable model pulled. Launch it
bound to all interfaces so the Decepticon container
can reach it:

  OLLAMA_HOST=0.0.0.0:11434 ollama serve

The default 127.0.0.1 binding only accepts host-side
connections — containers won't see it.

The default URL `host.docker.internal:11434` works
on macOS, Linux, and WSL2 (with or without Docker
Desktop). Only change it for remote / custom setups.
Note: the model list is probed against the default URL
at wizard start; if you customize OLLAMA_API_BASE,
the completion gate probes the entered endpoint
before writing .env.")),
        questions: &[
            Question::required("OLLAMA_API_BASE", "enter your Ollama URL, e.g. http://host.docker.internal:11434").placeholder("http://host.docker.internal:11434").starting_with("http://host.docker.internal:11434"),
            // The wizard offers the models that the host has instead.
            Question::required("OLLAMA_MODEL", "").starting_with("llama3.2"),
        ],
    },
    Step {
        method: "bedrock_api",
        title: "AWS Bedrock",
        note: Some(("AWS Bedrock", "Bedrock uses AWS SigV4 — provide IAM access key,
secret, and the region where Anthropic models are
enabled (us-east-1 or us-west-2 typically).")),
        questions: &[
            Question::required("AWS_ACCESS_KEY_ID", "paste a real IAM access key id (AKIA... or ASIA...)").placeholder("AKIA..."),
            Question::required("AWS_SECRET_ACCESS_KEY", "paste the real IAM secret access key").secret(),
            Question::required("AWS_REGION", "enter the region where Bedrock models are enabled, e.g. us-east-1").placeholder("us-east-1").starting_with("us-east-1"),
        ],
    },
    Step {
        method: "vertex_api",
        title: "GCP Vertex AI",
        note: Some(("GCP Vertex AI", "Vertex AI uses a Google Cloud service-account JSON.
Download one from IAM & Admin → Service Accounts and
paste the absolute file path. Project + region must
match where you enabled Anthropic + Gemini models.")),
        questions: &[
            Question::required("GOOGLE_APPLICATION_CREDENTIALS", "enter the absolute path to your service-account JSON file").placeholder("/abs/path/to/service-account.json"),
            Question::required("VERTEXAI_PROJECT", "enter your real GCP project id").placeholder("my-gcp-project-id"),
            Question::required("VERTEXAI_LOCATION", "enter the Vertex AI region, e.g. us-central1").placeholder("us-central1").starting_with("us-central1"),
        ],
    },
    Step {
        method: "azure_api",
        title: "Azure OpenAI",
        note: Some(("Azure OpenAI Service", "Endpoint is your azure-openai resource URL,
e.g. https://my-resource.openai.azure.com.
The deployment names map 1:1 to gpt-5.5/gpt-5.4/...
so the model matrix in DF resolves out of the box.")),
        questions: &[
            Question::required("AZURE_API_KEY", "paste a real Azure OpenAI API key").secret(),
            Question::required("AZURE_API_BASE", "enter your resource endpoint, e.g. https://<resource>.openai.azure.com").placeholder("https://<resource>.openai.azure.com"),
            Question::required("AZURE_API_VERSION", "enter an API version, e.g. 2024-08-01-preview").placeholder("2024-08-01-preview").starting_with("2024-08-01-preview"),
        ],
    },
    Step {
        method: "github_models_api",
        title: "GitHub Models",
        note: None,
        questions: &[
            Question::required("GITHUB_TOKEN", "paste a real GitHub PAT with the models permission (github_pat_...)").described("Fine-grained PAT with the 'models' permission scope.
Generate at github.com/settings/personal-access-tokens.").placeholder("github_pat_...").secret(),
        ],
    },
    Step {
        method: "groq_api",
        title: "Groq Cloud",
        note: None,
        questions: &[
            Question::required("GROQ_API_KEY", "paste a real Groq API key (gsk_...)").placeholder("gsk_...").secret(),
        ],
    },
    Step {
        method: "together_api",
        title: "Together AI",
        note: None,
        questions: &[
            Question::required("TOGETHER_API_KEY", "paste a real Together AI API key").placeholder("paste your Together AI API key").secret(),
        ],
    },
    Step {
        method: "fireworks_api",
        title: "Fireworks AI",
        note: None,
        questions: &[
            Question::required("FIREWORKS_API_KEY", "paste a real Fireworks AI API key (fw_...)").placeholder("fw_...").secret(),
        ],
    },
    Step {
        method: "cohere_api",
        title: "Cohere",
        note: None,
        questions: &[
            Question::required("COHERE_API_KEY", "paste a real Cohere API key").placeholder("paste your Cohere API key").secret(),
        ],
    },
    Step {
        method: "moonshot_api",
        title: "Moonshot Kimi K2",
        note: None,
        questions: &[
            Question::required("MOONSHOT_API_KEY", "paste a real Moonshot API key (sk-...)").placeholder("sk-...").secret(),
        ],
    },
    Step {
        method: "kimi_api",
        title: "Kimi for Coding",
        note: None,
        questions: &[
            Question::required("KIMI_API_KEY", "paste a real Kimi for Coding API key (sk-kimi-...)").described("Kimi for Coding platform (api.kimi.com/coding) — separate
from the legacy Moonshot API. Keys start with 'sk-kimi-'.").placeholder("sk-kimi-...").secret(),
        ],
    },
    Step {
        method: "opencode_api",
        title: "OpenCode Zen",
        note: None,
        questions: &[
            Question::required("OPENCODE_API_KEY", "paste a real OpenCode Zen API key (oc_sk_...)").described("opencode.ai/zen — pay-as-you-go credits. Keys start with 'oc_sk_'.
For the monthly Go plan choose the OpenCode Go entry instead.").placeholder("oc_sk_...").secret(),
        ],
    },
    Step {
        method: "opencode_go_api",
        title: "OpenCode Go",
        note: None,
        questions: &[
            Question::required("OPENCODE_GO_API_KEY", "paste a real OpenCode Go API key (oc_sk_...)").described("opencode.ai/inference/go — uses your Go plan allowance.
Extra Usage can bill credits after limits; check your OpenCode settings.
The same key on opencode.ai/zen uses pay-as-you-go credits.").placeholder("oc_sk_...").secret(),
        ],
    },
    Step {
        method: "zai_api",
        title: "Z.ai GLM-4.5",
        note: None,
        questions: &[
            Question::required("ZAI_API_KEY", "paste a real Z.ai API key").described("Z.ai is OpenAI-compatible — base URL is hard-wired to
https://api.z.ai/api/paas/v4. Get a key at z.ai/manage.").placeholder("paste your Z.ai API key").secret(),
        ],
    },
    Step {
        method: "dashscope_api",
        title: "DashScope (Qwen)",
        note: None,
        questions: &[
            Question::required("DASHSCOPE_API_KEY", "paste a real DashScope API key (sk-...)").placeholder("sk-...").secret(),
        ],
    },
    Step {
        method: "lmstudio_local",
        title: "LM Studio",
        note: Some(("LM Studio", "LM Studio runs a local OpenAI-compatible server.
Launch the LM Studio app, load a model, and start
the server (Developer tab → Start). The default
port is 1234. If exactly one model is loaded, the
wizard detects and selects it automatically.")),
        questions: &[
            Question::required("LMSTUDIO_API_BASE", "enter your LM Studio server URL, e.g. http://host.docker.internal:1234/v1").placeholder("http://host.docker.internal:1234/v1").starting_with("http://host.docker.internal:1234/v1"),
            Question::required("LMSTUDIO_MODEL", "enter the identifier of a model loaded in LM Studio, e.g. qwen2.5-coder-7b-instruct").described("Model identifier as shown in LM Studio (e.g.
qwen2.5-coder-7b-instruct).").placeholder("qwen2.5-coder-7b-instruct").starting_with("qwen2.5-coder-7b-instruct"),
        ],
    },
    Step {
        method: "ollama_cloud",
        title: "Ollama Cloud",
        note: Some(("Ollama Cloud", "Hosted Ollama — same /api/chat tool-calling endpoint
as local Ollama, just behind an API key.")),
        questions: &[
            Question::required("OLLAMA_CLOUD_API_BASE", "enter the Ollama Cloud endpoint, e.g. https://api.ollama.com/v1").placeholder("https://api.ollama.com/v1"),
            Question::required("OLLAMA_CLOUD_API_KEY", "paste a real Ollama Cloud API key").secret(),
            Question::required("OLLAMA_CLOUD_MODEL", "enter a model your Ollama Cloud account can run, e.g. llama3.3:70b").placeholder("llama3.3:70b"),
        ],
    },
    Step {
        method: "custom_openai_api",
        title: "Custom OpenAI Endpoint",
        note: Some(("Custom OpenAI-compatible Endpoint", "Point at any OpenAI-compatible server (gateways,
self-hosted vLLM, internal LiteLLM, etc.). The model
name is sent verbatim to the upstream — match what
your gateway exposes.")),
        questions: &[
            Question::required("CUSTOM_OPENAI_API_BASE", "enter your endpoint's real base URL (not the example host)").placeholder("https://gateway.example.com/v1"),
            Question::required("CUSTOM_OPENAI_API_KEY", "paste the real API key for your endpoint").secret(),
            Question::required("CUSTOM_OPENAI_MODEL", "enter a model id your endpoint actually serves, e.g. gpt-4o-mini").placeholder("gpt-4o-mini"),
        ],
    },
];
