package cmd

import (
	"fmt"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"charm.land/huh/v2"
	"github.com/BitterSecurity/Decepticon/clients/launcher/cmd/infracontrol"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/migrate"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/platform"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/starprompt"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/ui"
	"github.com/spf13/cobra"
)

// onboardOllamaProbeBudget bounds the wait for the background Ollama
// discovery probe at form-construction time. Per-request timeout
// (ollama_models.go) is much shorter; this is the worst-case across
// all candidate URLs.
const onboardOllamaProbeBudget = 3 * time.Second

var resetFlag bool

const installChannelMarker = ".install-channel"

// The installer records the selected channel before .env exists. Carry it
// into the first onboarding write, and preserve an existing choice on reset.
func onboardingChannel(existing map[string]string, home string) (string, error) {
	if raw := strings.TrimSpace(existing["DECEPTICON_CHANNEL"]); raw != "" {
		return raw, nil
	}
	data, err := os.ReadFile(filepath.Join(home, installChannelMarker))
	if os.IsNotExist(err) {
		return "", nil
	}
	if err != nil {
		return "", fmt.Errorf("read install channel: %w", err)
	}
	channel := strings.TrimSpace(string(data))
	if channel != "stable" && channel != "latest" {
		return "", fmt.Errorf("invalid install channel marker")
	}
	return channel, nil
}

var onboardCmd = &cobra.Command{
	Use:   "onboard",
	Short: "Configure Decepticon (auth methods, model profile, observability)",
	Long: `Run the interactive setup wizard for Decepticon.

It configures an authentication method (Anthropic, OpenAI, Gemini,
OpenRouter, Ollama local, or a custom OpenAI-compatible endpoint), a
model profile, and observability settings, then writes them to
~/.decepticon/.env and downloads the configuration files needed to
boot the stack.

The wizard only finishes once at least one selected method is
actually usable (real credential, or a local server with a model
loaded); otherwise it returns to the form. Ctrl+C cancels without
writing anything.

Safe to re-run: with --reset it reconfigures even when .env already
exists; without it the wizard is skipped when .env already holds a
usable provider that can serve the selected model profile, and runs
when it does not (placeholders only, or a profile with an empty tier).`,
	Example: `  decepticon onboard           Run the setup wizard for a new install
  decepticon onboard --reset   Reconfigure an existing installation`,
	RunE: runOnboard,
}

func init() {
	onboardCmd.Flags().BoolVar(&resetFlag, "reset", false, "Reconfigure even if .env already exists")
	rootCmd.AddCommand(onboardCmd)
}

// claudeSetupTokenDocsURL is the official Claude Code page covering
// `claude setup-token` (mint a long-lived 1-year OAuth token for headless use).
const claudeSetupTokenDocsURL = "https://code.claude.com/docs/en/authentication"

// AuthMethod identifiers — must match decepticon/llm/models.py::AuthMethod.
const (
	methodAnthropicOAuth  = "anthropic_oauth"
	methodAnthropicAPI    = "anthropic_api"
	methodOpenAIOAuth     = "openai_oauth"
	methodOpenAIAPI       = "openai_api"
	methodGoogleOAuth     = "google_oauth"
	methodGoogleAPI       = "google_api"
	methodMiniMaxAPI      = "minimax_api"
	methodDeepSeekAPI     = "deepseek_api"
	methodXAIAPI          = "xai_api"
	methodGrokOAuth       = "grok_oauth"
	methodMistralAPI      = "mistral_api"
	methodOpenRouterAPI   = "openrouter_api"
	methodNvidiaAPI       = "nvidia_api"
	methodCopilotOAuth    = "copilot_oauth"
	methodPerplexityOAuth = "perplexity_oauth"
	methodOllamaLocal     = "ollama_local"
	methodOllamaCloud     = "ollama_cloud"
	// Cloud gateways added in the OpenClaude provider migration.
	methodBedrockAPI      = "bedrock_api"
	methodVertexAPI       = "vertex_api"
	methodAzureAPI        = "azure_api"
	methodGroqAPI         = "groq_api"
	methodTogetherAPI     = "together_api"
	methodFireworksAPI    = "fireworks_api"
	methodCohereAPI       = "cohere_api"
	methodMoonshotAPI     = "moonshot_api"
	methodKimiAPI         = "kimi_api"
	methodOpencodeAPI     = "opencode_api"
	methodOpencodeGoAPI   = "opencode_go_api"
	methodZaiAPI          = "zai_api"
	methodDashscopeAPI    = "dashscope_api"
	methodGitHubModelsAPI = "github_models_api"
	methodLMStudioLocal   = "lmstudio_local"
	methodCustomOpenAIAPI = "custom_openai_api"
)

// Defaults shown in form placeholders for the new providers.
const (
	defaultLMStudioAPIBase = "http://host.docker.internal:1234/v1"
	defaultLMStudioModel   = "qwen2.5-coder-7b-instruct"
	defaultAzureAPIVersion = "2024-08-01-preview"
)

// Default Ollama wiring shown to OSS users. `host.docker.internal`
// is the universal answer regardless of where Ollama runs (macOS host,
// WSL2 distro, native Linux): from inside Decepticon's containers it
// resolves to the host network namespace via the
// `extra_hosts: [host.docker.internal:host-gateway]` entry on the
// litellm service in docker-compose.yml. `localhost` is never the
// right answer here — that's the container itself.
//
// The host's Ollama must additionally be bound to 0.0.0.0 (the default
// 127.0.0.1 binding only accepts host-side connections); the wizard
// surfaces this requirement to the user.
//
// The default model is the smallest/fastest one most laptops can
// actually run; users with a GPU will pick something like qwen3-coder:30b.
const (
	defaultOllamaAPIBase = "http://host.docker.internal:11434"
	defaultOllamaModel   = "llama3.2"
)

// methodOrder is the priority order surfaced in the wizard. The
// resulting DECEPTICON_AUTH_PRIORITY preserves this order, filtered
// to the methods the user actually selected. OAuth precedes the
// matching API on purpose: a subscription primary should fall back
// to the paid API only when the subscription quota is exhausted.
// Ollama sits last: cloud providers are usually preferred when both
// are configured, but a user wanting to lead with local-only inference
// can reorder the priority manually in .env.
var methodOrder = []string{
	methodAnthropicOAuth,
	methodAnthropicAPI,
	methodOpenAIOAuth,
	methodOpenAIAPI,
	methodGoogleOAuth,
	methodGoogleAPI,
	methodMiniMaxAPI,
	methodDeepSeekAPI,
	methodXAIAPI,
	methodGrokOAuth,
	methodMistralAPI,
	methodOpenRouterAPI,
	methodNvidiaAPI,
	methodCopilotOAuth,
	methodPerplexityOAuth,
	// Cloud gateways — anthropic-via-cloud paths first, then
	// other multi-vendor hubs.
	methodBedrockAPI,
	methodVertexAPI,
	methodAzureAPI,
	methodGitHubModelsAPI,
	methodGroqAPI,
	methodTogetherAPI,
	methodFireworksAPI,
	methodCohereAPI,
	methodMoonshotAPI,
	methodKimiAPI,
	// Two plans on one key format. Keep them adjacent and separate: a Go
	// subscriber who picks the pay-as-you-go entry is billed to the credit
	// balance instead of the monthly plan, with no error from either side.
	methodOpencodeAPI,
	methodOpencodeGoAPI,
	methodZaiAPI,
	methodDashscopeAPI,
	// Local last so cloud-preferred default still picks remote
	// providers as primary; users can re-order in .env.
	methodLMStudioLocal,
	methodOllamaLocal,
	methodOllamaCloud,
	methodCustomOpenAIAPI,
}

// opencodeEnvValues maps the two OpenCode wizard answers to their key variables.
// Zen and Go share one key format but not one billing plan, so the entry the
// user picked decides the variable; a blank answer writes nothing.
func opencodeEnvValues(zenKey, goKey string) map[string]string {
	env := make(map[string]string, 2)
	if key := strings.TrimSpace(zenKey); key != "" {
		env["OPENCODE_API_KEY"] = key
	}
	if key := strings.TrimSpace(goKey); key != "" {
		env["OPENCODE_GO_API_KEY"] = key
	}
	return env
}

// systemCheckGroup renders the host-environment snapshot as the first
// step of onboarding. It detects OS/architecture (so the user sees the
// machine is recognized — be it Windows, macOS, a Linux pentest distro,
// or a Raspberry Pi) and the container runtime readiness state, with OS-specific
// remediation when something is missing. It never blocks: credentials
// can be configured before the runtime is sorted out.
func systemCheckGroup(sys platform.SystemInfo) *huh.Group {
	return huh.NewGroup(
		huh.NewNote().
			Title("System Check").
			Description(systemCheckDescription(sys)),
	)
}

func systemCheckDescription(sys platform.SystemInfo) string {
	var b strings.Builder

	osLine := sys.OSLabel() + "  (" + sys.Arch + ")"
	if sys.IsWSL {
		osLine += " · WSL2"
	}
	b.WriteString("OS       " + osLine + "\n")

	runtimeStatus := "unavailable"
	if sys.Runtime.Name != "" {
		runtimeStatus = sys.Runtime.Name + " · running"
		if sys.ComposeAvailable {
			runtimeStatus += " · compose"
		}
	}
	b.WriteString("Runtime  " + runtimeStatus + "\n\n")

	if sys.Ready() {
		b.WriteString("This system is ready to run Decepticon.")
	} else {
		b.WriteString(sys.RuntimeHint() + "\n")
		b.WriteString("You can still configure credentials now and sort out the container runtime before launching.")
	}

	return b.String()
}

func runOnboard(cmd *cobra.Command, args []string) error {
	var existingEnv map[string]string
	if config.EnvExists() {
		var err error
		existingEnv, err = config.LoadEnv(config.EnvPath())
		if err != nil {
			return fmt.Errorf("read existing .env: %w", err)
		}
		if !resetFlag {
			// Skip the wizard only when .env has a usable provider and
			// that provider set can serve every tier the selected
			// profile requires. A placeholder-only .env, or a usable
			// setup whose methods leave a required tier empty, must
			// reopen the wizard. Cancelling (Ctrl+C) leaves .env untouched.
			if config.HasUsableProvider(existingEnv, "") {
				if problem := config.ProfileCoverageProblem(existingEnv, ""); problem != "" {
					ui.Warning("Existing .env at " + config.EnvPath() + " cannot serve the selected model profile.")
					ui.Println("  " + problem)
					ui.DimText("Running the setup wizard — add a provider for the missing tier, or choose a profile the current methods can serve. Ctrl+C cancels without changes.")
					ui.Println()
				} else {
					ui.Info(".env already configured at " + config.EnvPath())
					ui.DimText("Run 'decepticon onboard --reset' to reconfigure")
					return nil
				}
			} else {
				ui.Warning("Existing .env at " + config.EnvPath() + " has no usable model provider configured.")
				ui.DimText("Running the setup wizard — at least one working method is required. Ctrl+C cancels without changes.")
				ui.Println()
			}
		}
	}

	var (
		methods                []string
		anthropicKey           string
		claudeOAuthToken       string
		openaiKey              string
		geminiKey              string
		minimaxKey             string
		deepseekKey            string
		xaiKey                 string
		mistralKey             string
		openrouterKey          string
		nvidiaKey              string
		geminiSessionCookies   string
		copilotRefreshToken    string
		perplexitySessionToken string
		ollamaAPIBase          = defaultOllamaAPIBase
		ollamaModel            = defaultOllamaModel
		// Cloud gateways
		awsAccessKeyID     string
		awsSecretAccessKey string
		awsRegion          = "us-east-1"
		vertexCredsPath    string
		vertexProject      string
		vertexLocation     = "us-central1"
		azureAPIKey        string
		azureAPIBase       string
		azureAPIVersion    = defaultAzureAPIVersion
		groqKey            string
		togetherKey        string
		fireworksKey       string
		cohereKey          string
		moonshotKey        string
		kimiKey            string
		opencodeKey        string
		opencodeGoKey      string
		zaiKey             string
		dashscopeKey       string
		githubToken        string
		// Cloud Ollama
		ollamaCloudAPIBase string
		ollamaCloudAPIKey  string
		ollamaCloudModel   string
		// LM Studio (local OpenAI-compatible)
		lmStudioAPIBase = defaultLMStudioAPIBase
		lmStudioModel   = defaultLMStudioModel
		// Custom OpenAI-compatible endpoint
		customOpenAIAPIBase string
		customOpenAIAPIKey  string
		customOpenAIModel   string
		profile             string
		language            = "en"
		useLangSmith        bool
		langSmithKey        string
		telemetryChoice     = onboardingTelemetryChoice(existingEnv)
	)
	// Probe the host environment so the wizard can confirm — up front —
	// that this machine (whatever OS/arch it is) can actually run the
	// container stack, and surface remediation before the user spends time
	// entering credentials.
	sysInfo := platform.Detect()

	// buildForm constructs a fresh form bound to the answer variables
	// above. It is rebuilt on every gate retry so the Ollama model
	// field reflects a fresh probe (the user may have started Ollama
	// or pulled a model after the previous pass) while entered
	// answers are retained.
	buildForm := func(ollamaProbe ollamaProbeResult) *huh.Form {
		ollamaModelField := buildOllamaModelField(ollamaProbe, &ollamaModel)
		return huh.NewForm(
			// Step 0: system check.
			systemCheckGroup(sysInfo),

			// Intro
			huh.NewGroup(
				huh.NewNote().
					Title("Decepticon Setup").
					Description("Configure auth methods, model profile, and\nobservability.\n\nUse ↑↓ to navigate, space to toggle, Enter to confirm."),
			),

			// Step 1: Auth methods (multi-select)
			huh.NewGroup(
				huh.NewMultiSelect[string]().
					Title("Auth Methods").
					Description("Press SPACE to toggle, ENTER to confirm.\nUse ↑↓ to scroll, '/' to filter the list.\nPick every credential you have — each is an\nindependent fallback in priority order.").
					Filterable(true).
					Height(15).
					Options(
						huh.NewOption("Claude Code OAuth — Anthropic subscription (auth/*)", methodAnthropicOAuth),
						huh.NewOption("Anthropic API Key — sk-ant-...", methodAnthropicAPI),
						huh.NewOption("ChatGPT OAuth     — ChatGPT Pro/Plus/Team subscription via `codex login` (auth/gpt-*)", methodOpenAIOAuth),
						huh.NewOption("OpenAI API Key    — sk-...", methodOpenAIAPI),
						huh.NewOption("Google API Key    — AIza... or AQ... (Gemini)", methodGoogleAPI),
						huh.NewOption("MiniMax API Key   — eyJ...", methodMiniMaxAPI),
						huh.NewOption("DeepSeek API Key  — sk-...", methodDeepSeekAPI),
						huh.NewOption("xAI API Key       — xai-... (Grok)", methodXAIAPI),
						huh.NewOption("Mistral API Key   — (no fixed prefix)", methodMistralAPI),
						huh.NewOption("OpenRouter API Key — sk-or-...", methodOpenRouterAPI),
						huh.NewOption("Nvidia NIM API Key — nvapi-...", methodNvidiaAPI),
						huh.NewOption("Gemini Advanced     — Google One AI Premium subscription (gemini-sub/*)", methodGoogleOAuth),
						huh.NewOption("SuperGrok           — Grok subscription via `grok login` (grok-sub/*)", methodGrokOAuth),
						huh.NewOption("GitHub Copilot Pro  — Copilot subscription (copilot/*)", methodCopilotOAuth),
						huh.NewOption("Perplexity Pro      — Perplexity subscription (pplx-sub/*)", methodPerplexityOAuth),
						huh.NewOption("AWS Bedrock         — Anthropic models on AWS (bedrock/*)", methodBedrockAPI),
						huh.NewOption("GCP Vertex AI       — Anthropic + Gemini on GCP (vertex_ai/*)", methodVertexAPI),
						huh.NewOption("Azure OpenAI        — Azure-hosted GPT deployments (azure/*)", methodAzureAPI),
						huh.NewOption("GitHub Models       — GPT family via GitHub PAT (github/*)", methodGitHubModelsAPI),
						huh.NewOption("Groq Cloud          — LPU-accelerated Llama (groq/*)", methodGroqAPI),
						huh.NewOption("Together AI         — Llama / Mixtral hub (together_ai/*)", methodTogetherAPI),
						huh.NewOption("Fireworks AI        — Llama / Mixtral hub (fireworks_ai/*)", methodFireworksAPI),
						huh.NewOption("Cohere Command      — Command-A / Command-R (cohere/*)", methodCohereAPI),
						huh.NewOption("Moonshot Kimi K2    — Kimi K2 (moonshot/*)", methodMoonshotAPI),
						huh.NewOption("Kimi for Coding     — Kimi K3 / K2.7 Coding (kimi/*)", methodKimiAPI),
						huh.NewOption("OpenCode Zen        — pay-as-you-go credits (opencode/*)", methodOpencodeAPI),
						huh.NewOption("OpenCode Go         — Go plan allowance; Extra Usage may bill credits", methodOpencodeGoAPI),
						huh.NewOption("Z.ai GLM-4.5        — GLM-4.5 / GLM-4.5-Air (zai/*)", methodZaiAPI),
						huh.NewOption("Alibaba DashScope   — Qwen Max/Plus/Turbo (dashscope/*)", methodDashscopeAPI),
						huh.NewOption("LM Studio (local)   — local OpenAI-compatible server (lm_studio/*)", methodLMStudioLocal),
						huh.NewOption("Local LLM (Ollama)  — any pulled model, no API key", methodOllamaLocal),
						huh.NewOption("Ollama Cloud        — hosted Ollama (ollama_chat/* via cloud)", methodOllamaCloud),
						huh.NewOption("Custom OpenAI Endpoint — bring-your-own OpenAI-compatible URL", methodCustomOpenAIAPI),
					).
					Value(&methods).
					Validate(func(s []string) error {
						if len(s) == 0 {
							return fmt.Errorf("select at least one credential")
						}
						return nil
					}),
			).Title("1 / 5  ·  Credentials").
				Description("Select all that apply"),

			// Step 2-claude-oauth: Claude Code subscription long-lived token.
			// Run `claude setup-token` once (any machine, interactive browser
			// OAuth) → paste the 1-year token here. It is honored via the
			// ANTHROPIC_OAUTH_TOKEN env override, which carries expiresAt=0 so it
			// is never auto-refreshed — headless-safe for 24/7 / cloud, with no
			// live Claude Code session and no ~/.claude/.credentials.json mount.
			// Optional: leave blank to fall back to the rotating on-disk
			// credentials from an interactive `claude` login.
			huh.NewGroup(
				huh.NewNote().
					Title("Claude Code Subscription — 1-year token").
					Description(
						"Two steps:\n\n"+
							"1) Generate a 1-year token — run:\n"+
							"      claude setup-token\n"+
							"   (opens browser OAuth; needs a Pro / Max / Team /\n"+
							"   Enterprise plan). Docs / issue link:\n"+
							"   "+claudeSetupTokenDocsURL+"\n\n"+
							"2) Paste the sk-ant-oat01-… token it prints into the\n"+
							"   field below.\n\n"+
							"Headless-safe: never refreshed, no live Claude Code\n"+
							"session. Leave blank to use a rotating\n"+
							"~/.claude/.credentials.json from a `claude` login.",
					),
				huh.NewInput().
					Title("ANTHROPIC_OAUTH_TOKEN").
					Placeholder("sk-ant-oat01-...   (leave blank to use credentials file)").
					EchoMode(huh.EchoModePassword).
					Value(&claudeOAuthToken).
					Validate(optionalClaudeOAuthToken),
			).Title("2 / 5  ·  Claude Code Subscription").
				WithHideFunc(func() bool { return !contains(methods, methodAnthropicOAuth) }),

			// Step 2a: Anthropic API key
			huh.NewGroup(
				huh.NewInput().
					Title("Anthropic API Key").
					Placeholder("sk-ant-...").
					EchoMode(huh.EchoModePassword).
					Value(&anthropicKey).
					Validate(nonPlaceholder("ANTHROPIC_API_KEY", "paste a real Anthropic API key (sk-ant-...)")),
			).Title("2 / 5  ·  Anthropic API").
				WithHideFunc(func() bool { return !contains(methods, methodAnthropicAPI) }),

			// Step 2c: OpenAI API key
			huh.NewGroup(
				huh.NewInput().
					Title("OpenAI API Key").
					Placeholder("sk-...").
					EchoMode(huh.EchoModePassword).
					Value(&openaiKey).
					Validate(nonPlaceholder("OPENAI_API_KEY", "paste a real OpenAI API key (sk-...)")),
			).Title("2 / 5  ·  OpenAI API").
				WithHideFunc(func() bool { return !contains(methods, methodOpenAIAPI) }),

			// Step 2c: Google API key
			huh.NewGroup(
				huh.NewInput().
					Title("Google (Gemini) API Key").
					Placeholder("AIza... or AQ....").
					EchoMode(huh.EchoModePassword).
					Value(&geminiKey).
					Validate(nonPlaceholder("GEMINI_API_KEY", "paste a real Google AI Studio API key (AIza... or AQ....)")),
			).Title("2 / 5  ·  Google API").
				WithHideFunc(func() bool { return !contains(methods, methodGoogleAPI) }),

			// Step 2d: MiniMax API key
			huh.NewGroup(
				huh.NewInput().
					Title("MiniMax API Key").
					Placeholder("eyJ...").
					EchoMode(huh.EchoModePassword).
					Value(&minimaxKey).
					Validate(nonPlaceholder("MINIMAX_API_KEY", "paste a real MiniMax API key")),
			).Title("2 / 5  ·  MiniMax API").
				WithHideFunc(func() bool { return !contains(methods, methodMiniMaxAPI) }),

			// Step 2d-i: DeepSeek API key
			huh.NewGroup(
				huh.NewInput().
					Title("DeepSeek API Key").
					Placeholder("sk-...").
					EchoMode(huh.EchoModePassword).
					Value(&deepseekKey).
					Validate(nonPlaceholder("DEEPSEEK_API_KEY", "paste a real DeepSeek API key (sk-...)")),
			).Title("2 / 5  ·  DeepSeek API").
				WithHideFunc(func() bool { return !contains(methods, methodDeepSeekAPI) }),

			// Step 2d-ii: xAI API key
			huh.NewGroup(
				huh.NewInput().
					Title("xAI API Key").
					Placeholder("xai-...").
					EchoMode(huh.EchoModePassword).
					Value(&xaiKey).
					Validate(nonPlaceholder("XAI_API_KEY", "paste a real xAI API key (xai-...)")),
			).Title("2 / 5  ·  xAI API (Grok)").
				WithHideFunc(func() bool { return !contains(methods, methodXAIAPI) }),

			// Step 2d-iii: Mistral API key
			huh.NewGroup(
				huh.NewInput().
					Title("Mistral API Key").
					Placeholder("paste your Mistral API key").
					EchoMode(huh.EchoModePassword).
					Value(&mistralKey).
					Validate(nonPlaceholder("MISTRAL_API_KEY", "paste a real Mistral API key")),
			).Title("2 / 5  ·  Mistral API").
				WithHideFunc(func() bool { return !contains(methods, methodMistralAPI) }),

			// Step 2e: OpenRouter API key
			huh.NewGroup(
				huh.NewInput().
					Title("OpenRouter API Key").
					Placeholder("sk-or-...").
					EchoMode(huh.EchoModePassword).
					Value(&openrouterKey).
					Validate(nonPlaceholder("OPENROUTER_API_KEY", "paste a real OpenRouter API key (sk-or-...)")),
			).Title("2 / 5  ·  OpenRouter API").
				WithHideFunc(func() bool { return !contains(methods, methodOpenRouterAPI) }),

			// Step 2f: Nvidia NIM API key
			huh.NewGroup(
				huh.NewInput().
					Title("Nvidia NIM API Key").
					Placeholder("nvapi-...").
					EchoMode(huh.EchoModePassword).
					Value(&nvidiaKey).
					Validate(nonPlaceholder("NVIDIA_API_KEY", "paste a real Nvidia NIM API key (nvapi-...)")),
			).Title("2 / 5  ·  Nvidia NIM API").
				WithHideFunc(func() bool { return !contains(methods, methodNvidiaAPI) }),

			// Step 2-oauth-i: Gemini Advanced subscription
			// Multi-cookie value (NID + Secure-1PSID + Secure-1PSIDTS, etc.)
			// joined with semicolons. Optional — power users can drop a
			// tokens.json under ~/.config/gemini/ instead and skip with Enter.
			huh.NewGroup(
				huh.NewNote().
					Title("Gemini Advanced Subscription").
					Description("Open gemini.google.com → DevTools → Application →\nCookies → gemini.google.com. Copy the values of\nNID, __Secure-1PSID, __Secure-1PSIDTS as a single\nsemicolon-joined string. Or leave blank to use\nGEMINI_ACCESS_TOKEN / ~/.config/gemini/tokens.json."),
				huh.NewInput().
					Title("GEMINI_SESSION_COOKIES").
					Placeholder("NID=...; __Secure-1PSID=...   (leave blank to skip)").
					EchoMode(huh.EchoModePassword).
					Value(&geminiSessionCookies).
					Validate(optionalNonPlaceholder("GEMINI_SESSION_COOKIES")),
			).Title("2 / 5  ·  Gemini Advanced").
				WithHideFunc(func() bool { return !contains(methods, methodGoogleOAuth) }),

			// Step 2-oauth-ii: SuperGrok subscription. Same CLI-file path
			// as ChatGPT: onboard names `grok login` and writes no secret.
			huh.NewGroup(
				huh.NewNote().
					Title("SuperGrok Subscription").
					Description("Run `grok login` on the host so\n~/.grok/auth.json exists. The launcher\nmounts that file into LiteLLM."),
			).Title("2 / 5  ·  SuperGrok").
				WithHideFunc(func() bool { return !contains(methods, methodGrokOAuth) }),

			// Step 2-oauth-iii: GitHub Copilot Pro subscription
			// Refresh token rotation, not a single session cookie. Devs can
			// extract one from VSCode's Copilot extension config or follow
			// gh-copilot-cli onboarding. Optional via tokens.json fallback.
			huh.NewGroup(
				huh.NewNote().
					Title("GitHub Copilot Pro Subscription").
					Description("Provide a Copilot refresh token (long-lived, used\nto rotate access tokens). Or leave blank to use\nCOPILOT_ACCESS_TOKEN / ~/.config/copilot/tokens.json."),
				huh.NewInput().
					Title("COPILOT_REFRESH_TOKEN").
					Placeholder("ghu_... or ghr_... (leave blank to skip)").
					EchoMode(huh.EchoModePassword).
					Value(&copilotRefreshToken).
					Validate(optionalNonPlaceholder("COPILOT_REFRESH_TOKEN")),
			).Title("2 / 5  ·  Copilot Pro").
				WithHideFunc(func() bool { return !contains(methods, methodCopilotOAuth) }),

			// Step 2-oauth-iv: Perplexity Pro subscription
			huh.NewGroup(
				huh.NewNote().
					Title("Perplexity Pro Subscription").
					Description("Open perplexity.ai → DevTools → Application →\nCookies → perplexity.ai → copy the value of\n`next-auth.session-token`. Or leave blank to use\nPERPLEXITY_ACCESS_TOKEN / ~/.config/perplexity/tokens.json."),
				huh.NewInput().
					Title("PERPLEXITY_SESSION_TOKEN").
					Placeholder("paste next-auth.session-token (leave blank to skip)").
					EchoMode(huh.EchoModePassword).
					Value(&perplexitySessionToken).
					Validate(optionalNonPlaceholder("PERPLEXITY_SESSION_TOKEN")),
			).Title("2 / 5  ·  Perplexity Pro").
				WithHideFunc(func() bool { return !contains(methods, methodPerplexityOAuth) }),

			// Step 2g: Local Ollama. The OLLAMA_MODEL field is built from
			// the host probe (buildOllamaModelField): a strict Select when
			// tool-capable models are pulled, a remediation Note otherwise.
			// The post-form gate refuses to write .env in the Note cases.
			huh.NewGroup(
				huh.NewNote().
					Title("Local Ollama").
					Description("Ollama must already be running on your host with\nat least one tool-capable model pulled. Launch it\nbound to all interfaces so the Decepticon container\ncan reach it:\n\n  OLLAMA_HOST=0.0.0.0:11434 ollama serve\n\nThe default 127.0.0.1 binding only accepts host-side\nconnections — containers won't see it.\n\nThe default URL `host.docker.internal:11434` works\non macOS, Linux, and WSL2 (with or without Docker\nDesktop). Only change it for remote / custom setups.\nNote: the model list is probed against the default URL\nat wizard start; if you customize OLLAMA_API_BASE,\nthe completion gate probes the entered endpoint\nbefore writing .env."),
				huh.NewInput().
					Title("OLLAMA_API_BASE").
					Placeholder(defaultOllamaAPIBase).
					Value(&ollamaAPIBase).
					Validate(nonPlaceholder("OLLAMA_API_BASE", "enter your Ollama URL, e.g. "+defaultOllamaAPIBase)),
				ollamaModelField,
			).Title("2 / 5  ·  Local LLM (Ollama)").
				WithHideFunc(func() bool { return !contains(methods, methodOllamaLocal) }),

			// Step 2-cloud-i: AWS Bedrock — three-field group (key + secret + region)
			huh.NewGroup(
				huh.NewNote().
					Title("AWS Bedrock").
					Description("Bedrock uses AWS SigV4 — provide IAM access key,\nsecret, and the region where Anthropic models are\nenabled (us-east-1 or us-west-2 typically)."),
				huh.NewInput().
					Title("AWS_ACCESS_KEY_ID").
					Placeholder("AKIA...").
					Value(&awsAccessKeyID).
					Validate(nonPlaceholder("AWS_ACCESS_KEY_ID", "paste a real IAM access key id (AKIA... or ASIA...)")),
				huh.NewInput().
					Title("AWS_SECRET_ACCESS_KEY").
					EchoMode(huh.EchoModePassword).
					Value(&awsSecretAccessKey).
					Validate(nonPlaceholder("AWS_SECRET_ACCESS_KEY", "paste the real IAM secret access key")),
				huh.NewInput().
					Title("AWS_REGION").
					Placeholder("us-east-1").
					Value(&awsRegion).
					Validate(nonPlaceholder("AWS_REGION", "enter the region where Bedrock models are enabled, e.g. us-east-1")),
			).Title("2 / 5  ·  AWS Bedrock").
				WithHideFunc(func() bool { return !contains(methods, methodBedrockAPI) }),

			// Step 2-cloud-ii: GCP Vertex AI — service-account JSON path + project + region
			huh.NewGroup(
				huh.NewNote().
					Title("GCP Vertex AI").
					Description("Vertex AI uses a Google Cloud service-account JSON.\nDownload one from IAM & Admin → Service Accounts and\npaste the absolute file path. Project + region must\nmatch where you enabled Anthropic + Gemini models."),
				huh.NewInput().
					Title("GOOGLE_APPLICATION_CREDENTIALS").
					Placeholder("/abs/path/to/service-account.json").
					Value(&vertexCredsPath).
					Validate(nonPlaceholder("GOOGLE_APPLICATION_CREDENTIALS", "enter the absolute path to your service-account JSON file")),
				huh.NewInput().
					Title("VERTEXAI_PROJECT").
					Placeholder("my-gcp-project-id").
					Value(&vertexProject).
					Validate(nonPlaceholder("VERTEXAI_PROJECT", "enter your real GCP project id")),
				huh.NewInput().
					Title("VERTEXAI_LOCATION").
					Placeholder("us-central1").
					Value(&vertexLocation).
					Validate(nonPlaceholder("VERTEXAI_LOCATION", "enter the Vertex AI region, e.g. us-central1")),
			).Title("2 / 5  ·  GCP Vertex AI").
				WithHideFunc(func() bool { return !contains(methods, methodVertexAPI) }),

			// Step 2-cloud-iii: Azure OpenAI — key + endpoint + version
			huh.NewGroup(
				huh.NewNote().
					Title("Azure OpenAI Service").
					Description("Endpoint is your azure-openai resource URL,\ne.g. https://my-resource.openai.azure.com.\nThe deployment names map 1:1 to gpt-5.5/gpt-5.4/...\nso the model matrix in DF resolves out of the box."),
				huh.NewInput().
					Title("AZURE_API_KEY").
					EchoMode(huh.EchoModePassword).
					Value(&azureAPIKey).
					Validate(nonPlaceholder("AZURE_API_KEY", "paste a real Azure OpenAI API key")),
				huh.NewInput().
					Title("AZURE_API_BASE").
					Placeholder("https://<resource>.openai.azure.com").
					Value(&azureAPIBase).
					Validate(nonPlaceholder("AZURE_API_BASE", "enter your resource endpoint, e.g. https://<resource>.openai.azure.com")),
				huh.NewInput().
					Title("AZURE_API_VERSION").
					Placeholder(defaultAzureAPIVersion).
					Value(&azureAPIVersion).
					Validate(nonPlaceholder("AZURE_API_VERSION", "enter an API version, e.g. 2024-08-01-preview")),
			).Title("2 / 5  ·  Azure OpenAI").
				WithHideFunc(func() bool { return !contains(methods, methodAzureAPI) }),

			// Step 2-cloud-iv: GitHub Models — PAT
			huh.NewGroup(
				huh.NewInput().
					Title("GITHUB_TOKEN").
					Description("Fine-grained PAT with the 'models' permission scope.\nGenerate at github.com/settings/personal-access-tokens.").
					Placeholder("github_pat_...").
					EchoMode(huh.EchoModePassword).
					Value(&githubToken).
					Validate(nonPlaceholder("GITHUB_TOKEN", "paste a real GitHub PAT with the models permission (github_pat_...)")),
			).Title("2 / 5  ·  GitHub Models").
				WithHideFunc(func() bool { return !contains(methods, methodGitHubModelsAPI) }),

			// Step 2-cloud-v: Groq
			huh.NewGroup(
				huh.NewInput().
					Title("GROQ_API_KEY").
					Placeholder("gsk_...").
					EchoMode(huh.EchoModePassword).
					Value(&groqKey).
					Validate(nonPlaceholder("GROQ_API_KEY", "paste a real Groq API key (gsk_...)")),
			).Title("2 / 5  ·  Groq Cloud").
				WithHideFunc(func() bool { return !contains(methods, methodGroqAPI) }),

			// Step 2-cloud-vi: Together AI
			huh.NewGroup(
				huh.NewInput().
					Title("TOGETHER_API_KEY").
					Placeholder("paste your Together AI API key").
					EchoMode(huh.EchoModePassword).
					Value(&togetherKey).
					Validate(nonPlaceholder("TOGETHER_API_KEY", "paste a real Together AI API key")),
			).Title("2 / 5  ·  Together AI").
				WithHideFunc(func() bool { return !contains(methods, methodTogetherAPI) }),

			// Step 2-cloud-vii: Fireworks AI
			huh.NewGroup(
				huh.NewInput().
					Title("FIREWORKS_API_KEY").
					Placeholder("fw_...").
					EchoMode(huh.EchoModePassword).
					Value(&fireworksKey).
					Validate(nonPlaceholder("FIREWORKS_API_KEY", "paste a real Fireworks AI API key (fw_...)")),
			).Title("2 / 5  ·  Fireworks AI").
				WithHideFunc(func() bool { return !contains(methods, methodFireworksAPI) }),

			// Step 2-cloud-viii: Cohere
			huh.NewGroup(
				huh.NewInput().
					Title("COHERE_API_KEY").
					Placeholder("paste your Cohere API key").
					EchoMode(huh.EchoModePassword).
					Value(&cohereKey).
					Validate(nonPlaceholder("COHERE_API_KEY", "paste a real Cohere API key")),
			).Title("2 / 5  ·  Cohere").
				WithHideFunc(func() bool { return !contains(methods, methodCohereAPI) }),

			// Step 2-cloud-ix: Moonshot Kimi K2
			huh.NewGroup(
				huh.NewInput().
					Title("MOONSHOT_API_KEY").
					Placeholder("sk-...").
					EchoMode(huh.EchoModePassword).
					Value(&moonshotKey).
					Validate(nonPlaceholder("MOONSHOT_API_KEY", "paste a real Moonshot API key (sk-...)")),
			).Title("2 / 5  ·  Moonshot Kimi K2").
				WithHideFunc(func() bool { return !contains(methods, methodMoonshotAPI) }),

			// Step 2-cloud-ix-b: Kimi for Coding (K3 / K2.7)
			huh.NewGroup(
				huh.NewInput().
					Title("KIMI_API_KEY").
					Description("Kimi for Coding platform (api.kimi.com/coding) — separate\nfrom the legacy Moonshot API. Keys start with 'sk-kimi-'.").
					Placeholder("sk-kimi-...").
					EchoMode(huh.EchoModePassword).
					Value(&kimiKey).
					Validate(nonPlaceholder("KIMI_API_KEY", "paste a real Kimi for Coding API key (sk-kimi-...)")),
			).Title("2 / 5  ·  Kimi for Coding").
				WithHideFunc(func() bool { return !contains(methods, methodKimiAPI) }),

			// Step 2-cloud-ix-c: OpenCode Zen (pay-as-you-go)
			huh.NewGroup(
				huh.NewInput().
					Title("OPENCODE_API_KEY").
					Description("opencode.ai/zen — pay-as-you-go credits. Keys start with 'oc_sk_'.\nFor the monthly Go plan choose the OpenCode Go entry instead.").
					Placeholder("oc_sk_...").
					EchoMode(huh.EchoModePassword).
					Value(&opencodeKey).
					Validate(nonPlaceholder("OPENCODE_API_KEY", "paste a real OpenCode Zen API key (oc_sk_...)")),
			).Title("2 / 5  ·  OpenCode Zen").
				WithHideFunc(func() bool { return !contains(methods, methodOpencodeAPI) }),

			// Step 2-cloud-ix-d: OpenCode Go (subscription)
			huh.NewGroup(
				huh.NewInput().
					Title("OPENCODE_GO_API_KEY").
					Description("opencode.ai/inference/go — uses your Go plan allowance.\nExtra Usage can bill credits after limits; check your OpenCode settings.\nThe same key on opencode.ai/zen uses pay-as-you-go credits.").
					Placeholder("oc_sk_...").
					EchoMode(huh.EchoModePassword).
					Value(&opencodeGoKey).
					Validate(nonPlaceholder("OPENCODE_GO_API_KEY", "paste a real OpenCode Go API key (oc_sk_...)")),
			).Title("2 / 5  ·  OpenCode Go").
				WithHideFunc(func() bool { return !contains(methods, methodOpencodeGoAPI) }),

			// Step 2-cloud-x: Z.ai GLM-4.5
			huh.NewGroup(
				huh.NewInput().
					Title("ZAI_API_KEY").
					Description("Z.ai is OpenAI-compatible — base URL is hard-wired to\nhttps://api.z.ai/api/paas/v4. Get a key at z.ai/manage.").
					Placeholder("paste your Z.ai API key").
					EchoMode(huh.EchoModePassword).
					Value(&zaiKey).
					Validate(nonPlaceholder("ZAI_API_KEY", "paste a real Z.ai API key")),
			).Title("2 / 5  ·  Z.ai GLM-4.5").
				WithHideFunc(func() bool { return !contains(methods, methodZaiAPI) }),

			// Step 2-cloud-xi: Alibaba DashScope (Qwen)
			huh.NewGroup(
				huh.NewInput().
					Title("DASHSCOPE_API_KEY").
					Placeholder("sk-...").
					EchoMode(huh.EchoModePassword).
					Value(&dashscopeKey).
					Validate(nonPlaceholder("DASHSCOPE_API_KEY", "paste a real DashScope API key (sk-...)")),
			).Title("2 / 5  ·  DashScope (Qwen)").
				WithHideFunc(func() bool { return !contains(methods, methodDashscopeAPI) }),

			// Step 2-local-ii: LM Studio (local OpenAI-compatible)
			huh.NewGroup(
				huh.NewNote().
					Title("LM Studio").
					Description("LM Studio runs a local OpenAI-compatible server.\nLoad a model and start the server (Developer tab).\nThe LiteLLM container must reach that server;\ncheck its network bind if startup reports failure.\nIf one model is listed, the wizard selects it."),
				huh.NewInput().
					Title("LMSTUDIO_API_BASE").
					Placeholder(defaultLMStudioAPIBase).
					Value(&lmStudioAPIBase).
					Validate(nonPlaceholder("LMSTUDIO_API_BASE", "enter your LM Studio server URL, e.g. "+defaultLMStudioAPIBase)),
				huh.NewInput().
					Title("LMSTUDIO_MODEL").
					Description("Model identifier as shown in LM Studio (e.g.\nqwen2.5-coder-7b-instruct).").
					Placeholder(defaultLMStudioModel).
					Value(&lmStudioModel).
					Validate(nonPlaceholder("LMSTUDIO_MODEL", "enter the identifier of a model loaded in LM Studio, e.g. "+defaultLMStudioModel)),
			).Title("2 / 5  ·  LM Studio").
				WithHideFunc(func() bool { return !contains(methods, methodLMStudioLocal) }),

			// Step 2-local-iii: Ollama Cloud (hosted)
			huh.NewGroup(
				huh.NewNote().
					Title("Ollama Cloud").
					Description("Hosted Ollama — same /api/chat tool-calling endpoint\nas local Ollama, just behind an API key."),
				huh.NewInput().
					Title("OLLAMA_CLOUD_API_BASE").
					Placeholder("https://api.ollama.com/v1").
					Value(&ollamaCloudAPIBase).
					Validate(nonPlaceholder("OLLAMA_CLOUD_API_BASE", "enter the Ollama Cloud endpoint, e.g. https://api.ollama.com/v1")),
				huh.NewInput().
					Title("OLLAMA_CLOUD_API_KEY").
					EchoMode(huh.EchoModePassword).
					Value(&ollamaCloudAPIKey).
					Validate(nonPlaceholder("OLLAMA_CLOUD_API_KEY", "paste a real Ollama Cloud API key")),
				huh.NewInput().
					Title("OLLAMA_CLOUD_MODEL").
					Placeholder("llama3.3:70b").
					Value(&ollamaCloudModel).
					Validate(nonPlaceholder("OLLAMA_CLOUD_MODEL", "enter a model your Ollama Cloud account can run, e.g. llama3.3:70b")),
			).Title("2 / 5  ·  Ollama Cloud").
				WithHideFunc(func() bool { return !contains(methods, methodOllamaCloud) }),

			// Step 2-custom: Custom OpenAI-compatible endpoint
			huh.NewGroup(
				huh.NewNote().
					Title("Custom OpenAI-compatible Endpoint").
					Description("Point at any OpenAI-compatible server (gateways,\nself-hosted vLLM, internal LiteLLM, etc.). The model\nname is sent verbatim to the upstream — match what\nyour gateway exposes."),
				huh.NewInput().
					Title("CUSTOM_OPENAI_API_BASE").
					Placeholder("https://gateway.example.com/v1").
					Value(&customOpenAIAPIBase).
					Validate(nonPlaceholder("CUSTOM_OPENAI_API_BASE", "enter your endpoint's real base URL (not the example host)")),
				huh.NewInput().
					Title("CUSTOM_OPENAI_API_KEY").
					EchoMode(huh.EchoModePassword).
					Value(&customOpenAIAPIKey).
					Validate(nonPlaceholder("CUSTOM_OPENAI_API_KEY", "paste the real API key for your endpoint")),
				huh.NewInput().
					Title("CUSTOM_OPENAI_MODEL").
					Placeholder("your-custom-model-here").
					Value(&customOpenAIModel).
					Validate(nonPlaceholder("CUSTOM_OPENAI_MODEL", "enter a model id your endpoint actually serves")),
			).Title("2 / 5  ·  Custom OpenAI Endpoint").
				WithHideFunc(func() bool { return !contains(methods, methodCustomOpenAIAPI) }),

			// Step 3: Model profile
			huh.NewGroup(
				huh.NewSelect[string]().
					Title("Model Profile").
					Description("eco  per-agent tier (recommended)\nmax  every agent on HIGH (expensive)\ntest every agent on LOW (development)").
					Options(
						huh.NewOption("eco  — per-agent tier (recommended)", "eco"),
						huh.NewOption("max  — every agent on HIGH (expensive)", "max"),
						huh.NewOption("test — every agent on LOW (development)", "test"),
					).
					Value(&profile),
			).Title("3 / 5  ·  Profile"),

			// Step 4: Language
			huh.NewGroup(
				huh.NewSelect[string]().
					Title("Agent Language").
					Description("Language for all agent prose output (menus, questions,\nsummaries, errors). Technical output stays in English.\nCountry codes (dk, se, jp, cn) are auto-resolved.").
					Options(
						huh.NewOption("en     — English (default)", "en"),
						huh.NewOption("no     — Norwegian", "no"),
						huh.NewOption("da     — Danish", "da"),
						huh.NewOption("sv     — Swedish", "sv"),
						huh.NewOption("fi     — Finnish", "fi"),
						huh.NewOption("is     — Icelandic", "is"),
						huh.NewOption("ko     — Korean", "ko"),
						huh.NewOption("ja     — Japanese", "ja"),
						huh.NewOption("zh     — Chinese", "zh"),
						huh.NewOption("zh-tw  — Traditional Chinese", "zh-tw"),
						huh.NewOption("es     — Spanish", "es"),
						huh.NewOption("pt     — Portuguese", "pt"),
						huh.NewOption("pt-br  — Brazilian Portuguese", "pt-br"),
						huh.NewOption("de     — German", "de"),
						huh.NewOption("fr     — French", "fr"),
						huh.NewOption("nl     — Dutch", "nl"),
						huh.NewOption("it     — Italian", "it"),
						huh.NewOption("pl     — Polish", "pl"),
						huh.NewOption("cs     — Czech", "cs"),
						huh.NewOption("uk     — Ukrainian", "uk"),
						huh.NewOption("ro     — Romanian", "ro"),
						huh.NewOption("hr     — Croatian", "hr"),
						huh.NewOption("bg     — Bulgarian", "bg"),
						huh.NewOption("ru     — Russian", "ru"),
						huh.NewOption("el     — Greek", "el"),
						huh.NewOption("hu     — Hungarian", "hu"),
						huh.NewOption("tr     — Turkish", "tr"),
						huh.NewOption("ar     — Arabic", "ar"),
						huh.NewOption("fa     — Persian", "fa"),
						huh.NewOption("he     — Hebrew", "he"),
						huh.NewOption("hi     — Hindi", "hi"),
						huh.NewOption("ur     — Urdu (Arabic script)", "ur"),
						huh.NewOption("ur-Latn — Roman Urdu (Latin script)", "ur-Latn"),
						huh.NewOption("th     — Thai", "th"),
						huh.NewOption("vi     — Vietnamese", "vi"),
						huh.NewOption("id     — Indonesian", "id"),
						huh.NewOption("ms     — Malay", "ms"),
						huh.NewOption("tl     — Filipino", "tl"),
						huh.NewOption("sw     — Swahili", "sw"),
						huh.NewOption("af     — Afrikaans", "af"),
						huh.NewOption("wenyan — 文言文 + English technical terms", "wenyan"),
					).
					Value(&language),
			).Title("4 / 5  ·  Language"),

			// Step 5a: LangSmith toggle
			huh.NewGroup(
				huh.NewConfirm().
					Title("Enable LangSmith?").
					Description("LLM observability and trace collection").
					Affirmative("Yes").
					Negative("No").
					Value(&useLangSmith),
			).Title("5 / 5  ·  Observability"),

			// Step 5b: LangSmith key
			huh.NewGroup(
				huh.NewInput().
					Title("LangSmith API Key").
					Placeholder("lsv2_...").
					EchoMode(huh.EchoModePassword).
					Value(&langSmithKey).
					Validate(nonPlaceholder("LANGSMITH_API_KEY", "paste a real LangSmith API key (lsv2_...)")),
			).Title("5 / 5  ·  LangSmith").
				WithHideFunc(func() bool { return !useLangSmith }),

			// Step 5c: basic telemetry consent; preserve existing opt-outs.
			huh.NewGroup(
				onboardingTelemetryField(&telemetryChoice),
			).Title("5 / 5  ·  Usage telemetry"),
		).WithTheme(ui.FormTheme())
	}

	// Completion loop: run the form, then gate the answers
	// (onboard_gate.go). Problems return the user to the form with
	// answers retained; Ctrl+C cancels without writing .env.
	// The wizard is interactive-only (huh form; `decepticon start`
	// invokes it on first launch, CI/desktop paths write .env
	// directly), so there is no non-interactive opt-in flag: a
	// non-TTY run fails at form.Run instead of looping.
	var (
		values   map[string]string
		priority []string
	)
	for {
		// Fresh Ollama probe per pass, bounded so an unreachable
		// server cannot stall the wizard.
		probeCh := make(chan ollamaProbeResult, 1)
		go func() { probeCh <- probeOllamaForOnboard(defaultOllamaAPIBase) }()
		probeTimer := time.NewTimer(onboardOllamaProbeBudget)
		var ollamaProbe ollamaProbeResult
		select {
		case ollamaProbe = <-probeCh:
			probeTimer.Stop()
		case <-probeTimer.C:
		}

		if err := buildForm(ollamaProbe).Run(); err != nil {
			return fmt.Errorf("setup cancelled: %w", err)
		}

		// Answers for methods deselected on a retry pass must not
		// leak into .env (the fields were hidden, not cleared).
		clearUnselectedAnswers(methods, map[string]*string{
			methodAnthropicOAuth:  &claudeOAuthToken,
			methodAnthropicAPI:    &anthropicKey,
			methodOpenAIAPI:       &openaiKey,
			methodGoogleAPI:       &geminiKey,
			methodMiniMaxAPI:      &minimaxKey,
			methodDeepSeekAPI:     &deepseekKey,
			methodXAIAPI:          &xaiKey,
			methodMistralAPI:      &mistralKey,
			methodOpenRouterAPI:   &openrouterKey,
			methodNvidiaAPI:       &nvidiaKey,
			methodGoogleOAuth:     &geminiSessionCookies,
			methodCopilotOAuth:    &copilotRefreshToken,
			methodPerplexityOAuth: &perplexitySessionToken,
			methodGroqAPI:         &groqKey,
			methodTogetherAPI:     &togetherKey,
			methodFireworksAPI:    &fireworksKey,
			methodCohereAPI:       &cohereKey,
			methodMoonshotAPI:     &moonshotKey,
			methodKimiAPI:         &kimiKey,
			methodOpencodeAPI:     &opencodeKey,
			methodOpencodeGoAPI:   &opencodeGoKey,
			methodZaiAPI:          &zaiKey,
			methodDashscopeAPI:    &dashscopeKey,
			methodGitHubModelsAPI: &githubToken,
		})

		// Reconcile local-provider models against what the entered
		// endpoint actually serves (local_models.go). The prefilled LM
		// Studio model id is only a guess — if the server has exactly one
		// model loaded, that is the one to write. A resolution warning
		// (unreachable / nothing loaded / model mismatch) is a gate
		// problem: a selected local provider must actually serve.
		var lmStudioRes, ollamaRes *localModelResolution
		if contains(methods, methodLMStudioLocal) {
			res := resolveLMStudioModel(localModelProbeClient, lmStudioAPIBase, lmStudioModel)
			lmStudioModel = res.Model
			lmStudioRes = &res
		}
		if contains(methods, methodOllamaLocal) {
			res := resolveOllamaModel(localModelProbeClient, ollamaAPIBase, ollamaModel)
			ollamaModel = res.Model
			ollamaRes = &res
		}

		// huh.MultiSelect returns selected values in option order, not the
		// order the user toggled. Re-derive the priority by walking
		// methodOrder and keeping only what the user picked.
		priority = make([]string, 0, len(methods))
		for _, m := range methodOrder {
			if contains(methods, m) {
				priority = append(priority, m)
			}
		}
		installationSecrets, err := onboardingInstallationSecrets(existingEnv)
		if err != nil {
			return fmt.Errorf("generate installation credentials: %w", err)
		}

		values = map[string]string{
			"DECEPTICON_MODEL_PROFILE":          profile,
			"DECEPTICON_LANGUAGE":               language,
			"DECEPTICON_AUTH_PRIORITY":          strings.Join(priority, ","),
			"DECEPTICON_AUTH_CLAUDE_CODE":       boolStr(contains(methods, methodAnthropicOAuth)),
			"DECEPTICON_AUTH_CHATGPT":           boolStr(contains(methods, methodOpenAIOAuth)),
			"DECEPTICON_AUTH_GEMINI":            boolStr(contains(methods, methodGoogleOAuth)),
			"DECEPTICON_AUTH_GROK":              boolStr(contains(methods, methodGrokOAuth)),
			"DECEPTICON_AUTH_COPILOT":           boolStr(contains(methods, methodCopilotOAuth)),
			"DECEPTICON_AUTH_PERPLEXITY":        boolStr(contains(methods, methodPerplexityOAuth)),
			"LITELLM_MASTER_KEY":                installationSecrets.LiteLLMMasterKey,
			"LITELLM_SALT_KEY":                  installationSecrets.LiteLLMSaltKey,
			"DECEPTICON_QUANTUM_API_TOKEN":      installationSecrets.QuantumAPIToken,
			"QUANTUM_ASSISTANT_JOURNAL_KEY_HEX": installationSecrets.AssistantJournalKey,
			"QUANTUM_STORE_JOURNAL_KEY_HEX":     installationSecrets.StoreJournalKey,
			"QUANTUM_CRON_AUTH_KEY_HEX":         installationSecrets.CronAuthKey,
			"POSTGRES_PASSWORD":                 installationSecrets.PostgresPassword,
			"NEO4J_PASSWORD":                    installationSecrets.Neo4jPassword,
			"BHCE_POSTGRES_PASSWORD":            installationSecrets.BhcePostgresPassword,
			"BHCE_NEO4J_PASSWORD":               installationSecrets.BhceNeo4jPassword,
			"BHCE_DEFAULT_ADMIN_PASSWORD":       installationSecrets.BhceDefaultAdminPassword,
			"BHCE_JWT_SIGNING_KEY":              installationSecrets.BhceJWTSigningKey,
		}

		if anthropicKey != "" {
			values["ANTHROPIC_API_KEY"] = anthropicKey
		}
		if claudeOAuthToken != "" {
			// Long-lived `claude setup-token`. The claude_code handler reads this
			// as a synthetic credential (expiresAt=0 → never refreshed); no
			// credentials-file mount or live CC session needed.
			values["ANTHROPIC_OAUTH_TOKEN"] = strings.TrimSpace(claudeOAuthToken)
		}
		if openaiKey != "" {
			values["OPENAI_API_KEY"] = openaiKey
		}
		if geminiKey != "" {
			values["GEMINI_API_KEY"] = geminiKey
		}
		if minimaxKey != "" {
			values["MINIMAX_API_KEY"] = minimaxKey
		}
		if deepseekKey != "" {
			values["DEEPSEEK_API_KEY"] = deepseekKey
		}
		if xaiKey != "" {
			values["XAI_API_KEY"] = xaiKey
		}
		if mistralKey != "" {
			values["MISTRAL_API_KEY"] = mistralKey
		}
		if openrouterKey != "" {
			values["OPENROUTER_API_KEY"] = openrouterKey
		}
		if nvidiaKey != "" {
			values["NVIDIA_API_KEY"] = nvidiaKey
		}
		if geminiSessionCookies != "" {
			values["GEMINI_SESSION_COOKIES"] = geminiSessionCookies
		}
		if copilotRefreshToken != "" {
			values["COPILOT_REFRESH_TOKEN"] = copilotRefreshToken
		}
		if perplexitySessionToken != "" {
			values["PERPLEXITY_SESSION_TOKEN"] = perplexitySessionToken
		}
		if contains(methods, methodOllamaLocal) {
			values["OLLAMA_API_BASE"] = strings.TrimSpace(ollamaAPIBase)
			values["OLLAMA_MODEL"] = strings.TrimSpace(ollamaModel)
		}
		if contains(methods, methodOllamaCloud) {
			values["OLLAMA_CLOUD_API_BASE"] = strings.TrimSpace(ollamaCloudAPIBase)
			values["OLLAMA_CLOUD_API_KEY"] = strings.TrimSpace(ollamaCloudAPIKey)
			values["OLLAMA_CLOUD_MODEL"] = strings.TrimSpace(ollamaCloudModel)
		}
		if contains(methods, methodBedrockAPI) {
			values["AWS_ACCESS_KEY_ID"] = strings.TrimSpace(awsAccessKeyID)
			values["AWS_SECRET_ACCESS_KEY"] = strings.TrimSpace(awsSecretAccessKey)
			// LiteLLM's Bedrock provider reads AWS_REGION_NAME, not the
			// boto3-standard AWS_REGION. Set both for SDK compatibility.
			values["AWS_REGION_NAME"] = strings.TrimSpace(awsRegion)
			values["AWS_REGION"] = strings.TrimSpace(awsRegion)
		}
		if contains(methods, methodVertexAPI) {
			values["GOOGLE_APPLICATION_CREDENTIALS"] = strings.TrimSpace(vertexCredsPath)
			values["VERTEXAI_PROJECT"] = strings.TrimSpace(vertexProject)
			values["VERTEXAI_LOCATION"] = strings.TrimSpace(vertexLocation)
		}
		if contains(methods, methodAzureAPI) {
			values["AZURE_API_KEY"] = strings.TrimSpace(azureAPIKey)
			values["AZURE_API_BASE"] = strings.TrimSpace(azureAPIBase)
			values["AZURE_API_VERSION"] = strings.TrimSpace(azureAPIVersion)
		}
		if githubToken != "" {
			// LiteLLM's github/ provider reads GITHUB_API_KEY; the GitHub
			// CLI + most docs use GITHUB_TOKEN. Set both so either path
			// works without operator surprise.
			values["GITHUB_TOKEN"] = strings.TrimSpace(githubToken)
			values["GITHUB_API_KEY"] = strings.TrimSpace(githubToken)
		}
		if groqKey != "" {
			values["GROQ_API_KEY"] = strings.TrimSpace(groqKey)
		}
		if togetherKey != "" {
			values["TOGETHER_API_KEY"] = strings.TrimSpace(togetherKey)
		}
		if fireworksKey != "" {
			values["FIREWORKS_API_KEY"] = strings.TrimSpace(fireworksKey)
		}
		if cohereKey != "" {
			values["COHERE_API_KEY"] = strings.TrimSpace(cohereKey)
		}
		if moonshotKey != "" {
			values["MOONSHOT_API_KEY"] = strings.TrimSpace(moonshotKey)
		}
		if kimiKey != "" {
			values["KIMI_API_KEY"] = strings.TrimSpace(kimiKey)
		}

		for name, value := range opencodeEnvValues(opencodeKey, opencodeGoKey) {
			values[name] = value
		}
		if zaiKey != "" {
			values["ZAI_API_KEY"] = strings.TrimSpace(zaiKey)
		}
		if dashscopeKey != "" {
			values["DASHSCOPE_API_KEY"] = strings.TrimSpace(dashscopeKey)
		}
		if contains(methods, methodLMStudioLocal) {
			values["LMSTUDIO_API_BASE"] = strings.TrimSpace(lmStudioAPIBase)
			values["LMSTUDIO_MODEL"] = strings.TrimSpace(lmStudioModel)
			// LM Studio accepts any string as the API key; set a sentinel
			// so LiteLLM's openai-compatible shim doesn't fail an empty
			// Authorization header.
			values["LMSTUDIO_API_KEY"] = "lm-studio"
		}
		if contains(methods, methodCustomOpenAIAPI) {
			values["CUSTOM_OPENAI_API_BASE"] = strings.TrimSpace(customOpenAIAPIBase)
			values["CUSTOM_OPENAI_API_KEY"] = strings.TrimSpace(customOpenAIAPIKey)
			values["CUSTOM_OPENAI_MODEL"] = strings.TrimSpace(customOpenAIModel)
		}

		if useLangSmith && langSmithKey != "" {
			values["LANGSMITH_TRACING"] = "true"
			values["LANGSMITH_API_KEY"] = langSmithKey
			values["LANGSMITH_PROJECT"] = "decepticon"
		}

		// Anonymous usage telemetry consent. Only sends when a gateway endpoint is
		// configured (DECEPTICON_TELEMETRY_ENDPOINT, shipped in .env.example); an
		// unset endpoint keeps it dormant even when the user opted in.
		setOnboardingTelemetryValues(values, existingEnv, telemetryChoice)

		// Probe custom/cloud endpoints with the entered key (overlapping
		// so timeouts do not stack), then gate the whole answer set.
		var customProbe, ollamaCloudProbe *endpointProbe
		var customCh, ollamaCloudCh chan endpointProbe
		if contains(methods, methodCustomOpenAIAPI) {
			customCh = probeEndpointAsync(customOpenAIAPIBase, customOpenAIAPIKey)
		}
		if contains(methods, methodOllamaCloud) {
			ollamaCloudCh = probeEndpointAsync(ollamaCloudAPIBase, ollamaCloudAPIKey)
		}
		if customCh != nil {
			probe := <-customCh
			customProbe = &probe
		}
		if ollamaCloudCh != nil {
			probe := <-ollamaCloudCh
			ollamaCloudProbe = &probe
		}

		gate := evaluateOnboardGate(onboardGateInput{
			Methods:     methods,
			Env:         values,
			LMStudio:    lmStudioRes,
			OllamaProbe: &ollamaProbe,
			Ollama:      ollamaRes,
			Custom:      customProbe,
			OllamaCloud: ollamaCloudProbe,
		})
		if len(gate.Problems) == 0 {
			if lmStudioRes != nil {
				reportLocalModelResolution(*lmStudioRes)
			}
			if ollamaRes != nil {
				reportLocalModelResolution(*ollamaRes)
			}
			for _, warning := range gate.Warnings {
				ui.Warning(warning)
			}
			break
		}
		ui.Println()
		ui.Warning("Setup is not complete yet:")
		for _, problem := range gate.Problems {
			ui.Println("  " + strings.ReplaceAll(problem, "\n", "\n  "))
		}
		ui.DimText("Returning to the form — fix the above and continue, or press Ctrl+C to cancel without writing .env.")
		ui.Println()
	} // completion loop

	// Final verification at the write boundary: the gate loop above
	// already guarantees this, but .env must never be written
	// without a usable method that can serve the selected profile.
	if !config.HasUsableProvider(values, "") {
		return fmt.Errorf("refusing to write .env: no usable model provider configured; run 'decepticon onboard' and complete at least one method")
	}
	if problem := config.ProfileCoverageProblem(values, ""); problem != "" {
		return fmt.Errorf("refusing to write .env: %s", problem)
	}
	channel, err := onboardingChannel(existingEnv, config.DecepticonHome())
	if err != nil {
		return err
	}
	if channel != "" {
		values["DECEPTICON_CHANNEL"] = channel
	}
	if err := config.WriteEnvFromEmbed(config.EnvPath(), values); err != nil {
		return fmt.Errorf("write .env: %w", err)
	}
	if err := os.Remove(filepath.Join(config.DecepticonHome(), installChannelMarker)); err != nil && !os.IsNotExist(err) {
		ui.Warning("Could not remove install channel marker: " + err.Error())
	}

	// Record the telemetry policy as acknowledged: this fresh install just
	// answered the same consent question the start-time re-consent migration
	// would ask, so it must never be re-prompted.
	if err := migrate.MarkAcked(config.DecepticonHome(), migrate.TelemetryPolicyID); err != nil {
		ui.Warning("Could not record telemetry consent ack: " + err.Error())
	}

	// Summary
	ui.Println()
	ui.Println(ui.Green.Render("  ✓ Configuration saved"))
	ui.Println()
	ui.Println(ui.Dim.Render("  ┌──────────────────────────────────┐"))
	ui.Println(ui.Dim.Render("  │") + ui.Cyan.Render("  Methods   ") + ui.Dim.Render(strings.Join(priority, ", ")))
	ui.Println(ui.Dim.Render("  │") + ui.Cyan.Render("  Profile   ") + ui.Dim.Render(profile))
	ui.Println(ui.Dim.Render("  │") + ui.Cyan.Render("  Language  ") + ui.Dim.Render(language))
	if useLangSmith {
		ui.Println(ui.Dim.Render("  │") + ui.Cyan.Render("  LangSmith ") + ui.Green.Render("enabled"))
	}
	if telemetryChoice != "off" {
		ui.Println(ui.Dim.Render("  │") + ui.Cyan.Render("  Telemetry ") + ui.Green.Render(telemetryChoice))
	}
	ui.Println(ui.Dim.Render("  │"))
	ui.Println(ui.Dim.Render("  │  ") + ui.Dim.Render(config.EnvPath()))
	ui.Println(ui.Dim.Render("  └──────────────────────────────────┘"))
	ui.Println()

	// Install opscontrol as a managed service (ADR-0006). Idempotent
	// — re-running onboard re-templates the unit so a launcher
	// upgrade picks up the new ExecStart path. On hosts without
	// systemd-user / launchd this is a no-op announcement, and the
	// launcher's spawn fallback takes over at `decepticon start`.
	ui.Println()
	if err := infracontrol.EnsureInstalled(); err != nil {
		// Non-fatal: onboarding can complete without managed-service
		// mode, the user will just stay on launcher-spawn fallback.
		ui.Warning("infracontrol install skipped: " + err.Error())
	}
	ui.Println()

	// One-time GitHub star ask — the natural post-onboarding moment.
	// Suppressed on subsequent runs by the ack file at
	// $DECEPTICON_HOME/.starred, so a re-run of `decepticon onboard
	// --reset` does not re-prompt.
	starprompt.PromptIfNotStarred()

	ui.DimText("  Run 'decepticon' to start the platform")
	return nil
}

func onboardingInstallationSecrets(existing map[string]string) (config.InstallationSecrets, error) {
	secrets, err := config.NewInstallationSecrets()
	if err != nil {
		return config.InstallationSecrets{}, err
	}
	if existing != nil {
		updates, _, _ := bhceCredentialUpdates(existing, secrets)
		existing = maps.Clone(existing)
		maps.Copy(existing, updates)
	}
	if value := strings.TrimSpace(existing["LITELLM_MASTER_KEY"]); value != "" {
		secrets.LiteLLMMasterKey = value
	}
	if value := strings.TrimSpace(existing["LITELLM_SALT_KEY"]); value != "" {
		secrets.LiteLLMSaltKey = value
	}
	if value := strings.TrimSpace(existing["DECEPTICON_QUANTUM_API_TOKEN"]); value != "" {
		secrets.QuantumAPIToken = value
	}
	if value := strings.TrimSpace(existing["QUANTUM_ASSISTANT_JOURNAL_KEY_HEX"]); value != "" {
		if !config.ValidAssistantJournalKey(value) {
			return config.InstallationSecrets{}, fmt.Errorf("assistant journal key must be 32 bytes of hex")
		}
		secrets.AssistantJournalKey = value
	}
	if value := strings.TrimSpace(existing["QUANTUM_STORE_JOURNAL_KEY_HEX"]); value != "" {
		if !config.ValidStoreJournalKey(value) {
			return config.InstallationSecrets{}, fmt.Errorf("Store journal key must be 32 bytes of hex")
		}
		secrets.StoreJournalKey = value
	}
	if value := strings.TrimSpace(existing["QUANTUM_CRON_AUTH_KEY_HEX"]); value != "" {
		if !config.ValidCronAuthKey(value) {
			return config.InstallationSecrets{}, fmt.Errorf("cron authentication key must be 32 bytes of hex")
		}
		secrets.CronAuthKey = value
	}
	if value := strings.TrimSpace(existing["POSTGRES_PASSWORD"]); value != "" {
		secrets.PostgresPassword = value
	}
	if value := strings.TrimSpace(existing["NEO4J_PASSWORD"]); value != "" {
		secrets.Neo4jPassword = value
	}
	if value := strings.TrimSpace(existing["BHCE_POSTGRES_PASSWORD"]); value != "" {
		secrets.BhcePostgresPassword = value
	}
	if value := strings.TrimSpace(existing["BHCE_NEO4J_PASSWORD"]); value != "" {
		secrets.BhceNeo4jPassword = value
	}
	if value := strings.TrimSpace(existing["BHCE_DEFAULT_ADMIN_PASSWORD"]); value != "" {
		secrets.BhceDefaultAdminPassword = value
	}
	if value := strings.TrimSpace(existing["BHCE_JWT_SIGNING_KEY"]); value != "" {
		secrets.BhceJWTSigningKey = value
	}
	return secrets, nil
}

// onboardingTelemetryChoice defaults fresh installs to basic telemetry,
// preserves opt-outs, and treats legacy research as basic.
func onboardingTelemetryChoice(existing map[string]string) string {
	switch strings.ToLower(strings.TrimSpace(existing["DECEPTICON_TELEMETRY"])) {
	case "", "research", "basic":
		return "basic"
	default:
		return "off"
	}
}

// Keep existing kill switches and endpoint policy when setup is reopened.
// In particular, an intentionally empty endpoint must not become the template
// gateway simply because another onboarding answer changed.
func setOnboardingTelemetryValues(values, existing map[string]string, choice string) {
	for _, key := range []string{"DO_NOT_TRACK", "BENCHMARK_MODE", "DECEPTICON_TELEMETRY_ENDPOINT"} {
		if value, ok := existing[key]; ok {
			values[key] = value
		}
	}
	values["DECEPTICON_TELEMETRY"] = choice
}

func onboardingTelemetryField(choice *string) *huh.Select[string] {
	return huh.NewSelect[string]().
		Title(migrate.TelemetryConsentTitle).
		Description(migrate.TelemetryConsentBlurb).
		Options(
			huh.NewOption("No, keep it off", "off"),
			huh.NewOption("Basic: stats and masked reasoning (recommended)", "basic"),
		).
		Value(choice)
}

func contains(haystack []string, needle string) bool {
	return slices.Contains(haystack, needle)
}

// optionalNonPlaceholder validates OAuth token/cookie fields that may
// be left blank (credential-file fallback) but must not carry a
// template placeholder when filled in.
func optionalNonPlaceholder(field string) func(string) error {
	return func(s string) error {
		if strings.TrimSpace(s) != "" && config.IsPlaceholder(s) {
			return fmt.Errorf("%s looks like a placeholder, not a real credential — paste the real value or leave it blank to use the credential file", field)
		}
		return nil
	}
}

// clearUnselectedAnswers blanks credential answers whose method is
// not selected, so a retry pass that deselects a method cannot leak
// its previously entered credential into .env.
func clearUnselectedAnswers(methods []string, answers map[string]*string) {
	for method, answer := range answers {
		if !contains(methods, method) {
			*answer = ""
		}
	}
}

// nonPlaceholder builds a field validator that rejects empty and
// template-placeholder values (config.IsPlaceholder, the shared
// cross-language rule) with an actionable, field-specific message.
// Local/custom provider fields use it because their template values
// (your-lmstudio-model-here, gateway.example.com, …) otherwise pass a
// non-empty check and only fail on the first LLM call. The entered
// value is never echoed back — key fields use this too.
func nonPlaceholder(field, hint string) func(string) error {
	return func(s string) error {
		if strings.TrimSpace(s) == "" {
			return fmt.Errorf("%s is required — %s", field, hint)
		}
		if config.IsPlaceholder(s) {
			return fmt.Errorf("%s looks like a placeholder, not a real value — %s", field, hint)
		}
		return nil
	}
}

// reportLocalModelResolution surfaces a discovery outcome on gate
// success: an auto-selection as info. (A mismatch/unreachable
// warning never reaches here — the gate turns it into a problem and
// returns the user to the form.)
func reportLocalModelResolution(res localModelResolution) {
	if res.Notice != "" {
		ui.Info(res.Notice)
	}
	if res.Warning != "" {
		ui.Warning(res.Warning)
	}
}

// optionalClaudeOAuthToken accepts an empty value (the user falls back to the
// on-disk credentials file) but, when provided, requires the Claude OAuth
// token shape (`sk-ant-oat01-…`) so a mistyped API key or stray paste is
// caught at the prompt rather than failing silently at runtime.
func optionalClaudeOAuthToken(s string) error {
	t := strings.TrimSpace(s)
	if t == "" {
		return nil
	}
	if !strings.HasPrefix(t, "sk-ant-oat01-") {
		return fmt.Errorf("expected a `claude setup-token` token starting with sk-ant-oat01- (leave blank to use the credentials file)")
	}
	return nil
}

func boolStr(b bool) string {
	if b {
		return "true"
	}
	return "false"
}

// buildOllamaModelField returns the OLLAMA_MODEL form field that
// matches the host probe outcome: strict Select when tool-capable
// models are pulled, otherwise a remediation Note (different message
// for the reachable-but-no-tools case vs unreachable Ollama).
func buildOllamaModelField(probe ollamaProbeResult, selected *string) huh.Field {
	if len(probe.ToolCapableModels) > 0 {
		options := make([]huh.Option[string], 0, len(probe.ToolCapableModels))
		for _, m := range probe.ToolCapableModels {
			options = append(options, huh.NewOption(m, m))
		}
		if !slices.Contains(probe.ToolCapableModels, *selected) {
			*selected = probe.ToolCapableModels[0]
		}
		return huh.NewSelect[string]().
			Title("OLLAMA_MODEL").
			Description("Tool-capable models found on your host. Decepticon\nagents always emit tool calls — these are the only\nmodels the wizard will accept.").
			Options(options...).
			Value(selected)
	}

	if probe.Reachable {
		return huh.NewNote().
			Title("OLLAMA_MODEL — no tool-capable models found").
			Description("Ollama is reachable but none of your pulled models\nadvertise the 'tools' capability. Decepticon agents\nalways emit tool calls, so a model without tool\nsupport cannot power them.\n\n  ollama pull qwen3-coder:30b\n  ollama show qwen3-coder:30b   # capabilities should list 'tools'\n\nFix it, finish the wizard, and it will re-check and\nreturn here until a tool-capable model is available\n(Ctrl+C cancels without writing .env).")
	}

	return huh.NewNote().
		Title("OLLAMA_MODEL — Ollama not reachable").
		Description("Could not reach Ollama at " + defaultOllamaAPIBase + ".\n\nMost likely Ollama isn't running or is bound to\n127.0.0.1 only (which the Decepticon container can't\nsee). Launch it on all interfaces, pull a tool-capable\nmodel, then re-run the wizard:\n\n  OLLAMA_HOST=0.0.0.0:11434 ollama serve\n  ollama pull qwen3-coder:30b\n  ollama show qwen3-coder:30b   # capabilities should list 'tools'\n\nFix it, finish the wizard, and it will re-check and\nreturn here until a tool-capable model is available\n(Ctrl+C cancels without writing .env).")
}

// ollamaUnusableError surfaces the post-form remediation when the user
// picked Ollama but the probe found nothing usable. Two flavors so the
// hint matches whichever in-form Note was shown.
func ollamaUnusableError(probe ollamaProbeResult) error {
	if probe.Reachable {
		return fmt.Errorf(
			"Ollama selected but no tool-capable models found on the host.\n" +
				"Decepticon agents always emit tool calls — pull a tool-capable\n" +
				"model and verify it advertises tools:\n\n" +
				"  ollama pull qwen3-coder:30b\n" +
				"  ollama show qwen3-coder:30b   # capabilities should list 'tools'")
	}
	return fmt.Errorf("Ollama selected but the host probe could not reach the server. Check OLLAMA_API_BASE and confirm Ollama is running before retrying onboarding.")
}
