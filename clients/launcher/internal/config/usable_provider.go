package config

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"
)

// Usable-provider judgment shared by the onboard wizard gate and the
// "existing .env" skip decision.
//
// A provider counts as usable only when its complete credential set
// is present with real (non-placeholder) values:
//
//   - single-key APIs: key present, non-placeholder, and passing the
//     same format floor ValidateAPIKeys applies at startup (a key the
//     launcher would reject at `decepticon start` must not satisfy
//     onboarding either);
//   - multi-field gateways (Bedrock, Vertex, Azure): every field the
//     wizard collects, plus the Vertex service-account file on disk;
//   - local endpoints: at least one real signal (base or model) and
//     no placeholder in either — a real base next to a placeholder
//     model is the stock-template trap and never counts. (The wizard
//     is stricter: its fields require both, and the gate probes the
//     server. This judgment mirrors the runtime configured-check so
//     a working hand-configured .env is recognized as-is.)
//   - OAuth subscriptions: the toggle AND an actual credential — a token
//     env var or the on-disk token/credentials file. The toggle alone
//     is intent, not a credential. Onboarding and ValidateAuth require
//     at least one method that can answer the first prompt, so a
//     flag-only OAuth selection does not satisfy it. Users who plan
//     to log in later can cancel the wizard (Ctrl+C) — nothing is
//     written until the gate passes.
//
// Method ids match decepticon_core AuthMethod values and the onboard
// wizard's method constants. Providers the wizard does not offer
// (Cerebras, llama.cpp, …) are included so a hand-configured .env
// using only one of them is recognized instead of being forced
// through a wizard that would overwrite it.

// singleKeyProviders maps a method id to its API-key env var. Keys in
// keyFormatRules additionally get the startup format check; the rest
// (providers without a wizard entry or a known key shape) are checked
// for placeholder-ness only, so an unfamiliar real key is not
// rejected on a guessed format.
var singleKeyProviders = []struct{ method, env string }{
	{"anthropic_api", "ANTHROPIC_API_KEY"},
	{"openai_api", "OPENAI_API_KEY"},
	{"google_api", "GEMINI_API_KEY"},
	{"minimax_api", "MINIMAX_API_KEY"},
	{"deepseek_api", "DEEPSEEK_API_KEY"},
	{"xai_api", "XAI_API_KEY"},
	{"mistral_api", "MISTRAL_API_KEY"},
	{"openrouter_api", "OPENROUTER_API_KEY"},
	{"nvidia_api", "NVIDIA_API_KEY"},
	{"groq_api", "GROQ_API_KEY"},
	{"together_api", "TOGETHER_API_KEY"},
	{"fireworks_api", "FIREWORKS_API_KEY"},
	{"cohere_api", "COHERE_API_KEY"},
	{"moonshot_api", "MOONSHOT_API_KEY"},
	{"kimi_api", "KIMI_API_KEY"},
	{"opencode_api", "OPENCODE_API_KEY"},
	{"opencode_go_api", "OPENCODE_GO_API_KEY"},
	{"zai_api", "ZAI_API_KEY"},
	{"dashscope_api", "DASHSCOPE_API_KEY"},
	// Not offered by the wizard; hand-configured .env only.
	{"cerebras_api", "CEREBRAS_API_KEY"},
	{"xiaomi_mimo_api", "XIAOMI_MIMO_API_KEY"},
	{"vercel_gateway_api", "VERCEL_AI_GATEWAY_API_KEY"},
	{"huggingface_api", "HF_TOKEN"},
	{"venice_api", "VENICE_API_KEY"},
	{"nanogpt_api", "NANOGPT_API_KEY"},
	{"synthetic_api", "SYNTHETIC_API_KEY"},
	{"zenmux_api", "ZENMUX_API_KEY"},
	{"qianfan_api", "QIANFAN_API_KEY"},
	{"cheaper_inference_api", "CHEAPER_INFERENCE_API_KEY"},
}

// oauthProviderPaths mirrors the runtime credential resolution
// (factory.py _OAUTH_CREDENTIAL_PATHS / _OAUTH_ENV_CREDENTIALS):
// token env vars first, then the on-disk file, whose location a
// path env var can override.
var oauthProviders = []struct {
	method    string
	toggle    string
	tokenEnvs []string
	pathEnv   string // env var overriding the credential file path
	relPath   string // default credential file, relative to home
}{
	{"anthropic_oauth", "DECEPTICON_AUTH_CLAUDE_CODE",
		[]string{"ANTHROPIC_OAUTH_TOKEN"},
		"CLAUDE_CODE_CREDENTIALS_PATH", ".claude/.credentials.json"},
	{"openai_oauth", "DECEPTICON_AUTH_CHATGPT",
		nil, // Codex has no env-token override; the file is the credential.
		"CODEX_AUTH_PATH", ".codex/auth.json"},
	{"google_oauth", "DECEPTICON_AUTH_GEMINI",
		[]string{"GEMINI_ACCESS_TOKEN", "GEMINI_SESSION_COOKIES"},
		"GEMINI_TOKENS_PATH", ".config/gemini/tokens.json"},
	{"copilot_oauth", "DECEPTICON_AUTH_COPILOT",
		[]string{"COPILOT_ACCESS_TOKEN", "COPILOT_REFRESH_TOKEN"},
		"COPILOT_TOKENS_PATH", ".config/copilot/tokens.json"},
	{"grok_oauth", "DECEPTICON_AUTH_GROK",
		[]string{"GROK_ACCESS_TOKEN", "GROK_SESSION_TOKEN"},
		"GROK_AUTH_PATH", ".grok/auth.json"},
	{"perplexity_oauth", "DECEPTICON_AUTH_PERPLEXITY",
		[]string{"PERPLEXITY_ACCESS_TOKEN", "PERPLEXITY_SESSION_TOKEN"},
		"PERPLEXITY_TOKENS_PATH", ".config/perplexity/tokens.json"},
}

// allProviderMethods is the deterministic order UsableProviders
// reports in (wizard priority order, then hand-configured extras).
var allProviderMethods = func() []string {
	methods := []string{
		"anthropic_oauth", "anthropic_api", "openai_oauth", "openai_api",
		"google_oauth", "google_api", "minimax_api", "deepseek_api",
		"xai_api", "grok_oauth", "mistral_api", "openrouter_api",
		"nvidia_api", "copilot_oauth", "perplexity_oauth",
		"bedrock_api", "vertex_api", "azure_api",
		"groq_api", "together_api", "fireworks_api", "cohere_api",
		"moonshot_api", "kimi_api", "opencode_api", "opencode_go_api",
		"zai_api", "dashscope_api",
		"lmstudio_local", "ollama_local", "ollama_cloud", "custom_openai_api",
		"cloudflare_gateway_api", "openai_compat_gateway_api",
	}
	for _, p := range singleKeyProviders {
		seen := false
		for _, m := range methods {
			if m == p.method {
				seen = true
				break
			}
		}
		if !seen {
			methods = append(methods, p.method)
		}
	}
	return append(methods, "llamacpp_local")
}()

// UsableProviders returns the method ids whose complete credential
// set is present and non-placeholder in env. homeDir locates OAuth
// credential files; "" resolves the user's home directory.
func UsableProviders(env map[string]string, homeDir string) []string {
	var usable []string
	for _, method := range allProviderMethods {
		if ProviderProblem(env, homeDir, method) == "" {
			usable = append(usable, method)
		}
	}
	return usable
}

// HasUsableProvider reports whether env configures at least one
// usable model provider (see UsableProviders).
func HasUsableProvider(env map[string]string, homeDir string) bool {
	return len(UsableProviders(env, homeDir)) > 0
}

// ProviderProblem returns "" when method is usable in env, otherwise
// a human-readable reason naming the missing/placeholder fields or
// credential file. Entered values are never echoed.
func ProviderProblem(env map[string]string, homeDir, method string) string {
	for _, p := range singleKeyProviders {
		if p.method == method {
			return keyProblem(env, p.env)
		}
	}
	for _, p := range oauthProviders {
		if p.method == method {
			return oauthProblem(env, homeDir, p.method, p.toggle, p.tokenEnvs, p.pathEnv, p.relPath)
		}
	}
	switch method {
	case "github_models_api":
		return "GitHub retired GitHub Models on 2026-07-30; choose another provider"
	case "bedrock_api":
		// Mirror the runtime shape check: access key ids are
		// exactly 20 chars (AKIA…/ASIA…), below generic key-length
		// floors, and the secret is 40+ chars. Region is optional
		// (SDK default) but an explicit placeholder disqualifies.
		access := strings.TrimSpace(env["AWS_ACCESS_KEY_ID"])
		if !validAWSAccessKeyID(access) {
			return "AWS_ACCESS_KEY_ID is missing, a placeholder, or not a 20-character AKIA/ASIA id"
		}
		secret := strings.TrimSpace(env["AWS_SECRET_ACCESS_KEY"])
		if IsPlaceholder(secret) || len(secret) < 40 {
			return "AWS_SECRET_ACCESS_KEY is missing, a placeholder, or shorter than a real 40-character secret"
		}
		return optionalFieldsProblem(env, "AWS_REGION_NAME", "AWS_REGION")
	case "vertex_api":
		if problem := fieldsProblem(env, "GOOGLE_APPLICATION_CREDENTIALS", "VERTEXAI_PROJECT"); problem != "" {
			return problem
		}
		if !regularFile(env["GOOGLE_APPLICATION_CREDENTIALS"]) {
			return "GOOGLE_APPLICATION_CREDENTIALS does not point at an existing file"
		}
		return optionalFieldsProblem(env, "VERTEXAI_LOCATION")
	case "azure_api":
		if problem := fieldsProblem(env, "AZURE_API_KEY", "AZURE_API_BASE"); problem != "" {
			return problem
		}
		return optionalFieldsProblem(env, "AZURE_API_VERSION")
	case "cloudflare_gateway_api":
		// Per-account gateway: the key alone cannot route anywhere.
		return fieldsProblem(env, "CLOUDFLARE_AI_GATEWAY_API_KEY", "CLOUDFLARE_AI_GATEWAY_API_BASE")
	case "lmstudio_local":
		return localProblem(env, "LMSTUDIO_API_BASE", "LMSTUDIO_MODEL")
	case "ollama_local":
		return localProblem(env, "OLLAMA_API_BASE", "OLLAMA_MODEL")
	case "llamacpp_local":
		return localProblem(env, "LLAMACPP_API_BASE", "LLAMACPP_MODEL")
	case "ollama_cloud":
		return localProblem(env, "OLLAMA_CLOUD_API_BASE", "OLLAMA_CLOUD_MODEL",
			"OLLAMA_CLOUD_API_KEY", "OLLAMA_API_KEY")
	case "custom_openai_api":
		if problem := fieldsProblem(env, "CUSTOM_OPENAI_API_BASE", "CUSTOM_OPENAI_API_KEY"); problem != "" {
			return problem
		}
		return optionalFieldsProblem(env, "CUSTOM_OPENAI_MODEL")
	case "openai_compat_gateway_api":
		if problem := fieldsProblem(env, "OPENAI_COMPAT_GATEWAY_API_BASE", "OPENAI_COMPAT_GATEWAY_API_KEY"); problem != "" {
			return problem
		}
		for _, name := range []string{
			"OPENAI_COMPAT_GATEWAY_MODEL", "OPENAI_COMPAT_GATEWAY_MODEL_HIGH",
			"OPENAI_COMPAT_GATEWAY_MODEL_MID", "OPENAI_COMPAT_GATEWAY_MODEL_LOW",
		} {
			if realValue(env, name) {
				return ""
			}
		}
		return "OPENAI_COMPAT_GATEWAY_MODEL (or a per-tier _HIGH/_MID/_LOW variant) is missing or a placeholder"
	}
	return fmt.Sprintf("unknown auth method %q", method)
}

func realValue(env map[string]string, name string) bool {
	return !IsPlaceholder(env[name])
}

// keyProblem checks one API key env var: present, non-placeholder,
// and — for providers with a known key shape — passing the startup
// format floor.
func keyProblem(env map[string]string, name string) string {
	if !realValue(env, name) {
		return name + " is missing or a placeholder"
	}
	if _, known := keyFormatRules[name]; known {
		if reason := validateKeyFormat(name, strings.TrimSpace(env[name])); reason != "" {
			return name + " looks malformed (" + reason + ")"
		}
	}
	return ""
}

// fieldsProblem requires every named field to carry a real value.
// Non-key fields (base URLs, project ids) additionally reject an
// embedded your-…-here template fragment, e.g. a docs hostname like
// https://your-resource.openai.azure.com, which the shared
// whole-value placeholder rule does not catch.
func fieldsProblem(env map[string]string, names ...string) string {
	var missing []string
	for _, name := range names {
		if !realValue(env, name) || embeddedPlaceholder(name, env[name]) {
			missing = append(missing, name)
		}
	}
	if len(missing) > 0 {
		return strings.Join(missing, ", ") + " missing or placeholder"
	}
	return ""
}

// localProblem mirrors the runtime local-provider configured-check:
// at least one real signal among the watched fields, and an explicit
// placeholder in any of them disqualifies the provider.
func embeddedPlaceholder(name, value string) bool {
	if strings.HasSuffix(name, "_KEY") || strings.HasSuffix(name, "_TOKEN") {
		return false // real keys can contain these substrings by chance
	}
	lower := strings.ToLower(value)
	return strings.Contains(lower, "your-") || strings.Contains(lower, "-here")
}

func localProblem(env map[string]string, names ...string) string {
	real := false
	for _, name := range names {
		value := strings.TrimSpace(env[name])
		if value == "" {
			continue
		}
		if IsPlaceholder(value) || embeddedPlaceholder(name, value) {
			return name + " is a placeholder"
		}
		real = true
	}
	if !real {
		return strings.Join(names, ", ") + " are all unset"
	}
	return ""
}

func validAWSAccessKeyID(access string) bool {
	if len(access) != 20 || IsPlaceholder(access) {
		return false
	}
	if !strings.HasPrefix(access, "AKIA") && !strings.HasPrefix(access, "ASIA") {
		return false
	}
	for _, c := range access {
		if (c < 'A' || c > 'Z') && (c < '0' || c > '9') {
			return false
		}
	}
	return true
}

// optionalFieldsProblem rejects fields that are set to a placeholder
// even when the provider could default them when absent: an explicit
// template value would be sent verbatim at runtime.
func optionalFieldsProblem(env map[string]string, names ...string) string {
	for _, name := range names {
		if strings.TrimSpace(env[name]) != "" && IsPlaceholder(env[name]) {
			return name + " is a placeholder"
		}
	}
	return ""
}

func oauthProblem(env map[string]string, homeDir, method, toggle string, tokenEnvs []string, pathEnv, relPath string) string {
	if !isTruthy(env[toggle]) {
		return toggle + " is not enabled"
	}
	for _, name := range tokenEnvs {
		if !realValue(env, name) {
			continue
		}
		// The Claude setup-token has a fixed shape; a mistyped API
		// key in this slot would fail at runtime, so it does not
		// count as the credential.
		if name == "ANTHROPIC_OAUTH_TOKEN" &&
			!strings.HasPrefix(strings.TrimSpace(env[name]), "sk-ant-oat01-") {
			continue
		}
		return ""
	}
	path := credentialFilePath(env, homeDir, pathEnv, relPath)
	if method == "anthropic_oauth" {
		// Same parse/token check the startup gate applies, so a
		// stale or empty credentials file does not count.
		if err := validateClaudeCredentialsAt(path); err == nil {
			return ""
		}
	} else if jsonCredentialFile(path) {
		return ""
	}
	if method == "grok_oauth" {
		legacy := credentialFilePath(env, homeDir, "GROK_TOKENS_PATH", ".config/grok/tokens.json")
		if jsonCredentialFile(legacy) {
			return ""
		}
	}
	hint := "no credential found"
	if len(tokenEnvs) > 0 {
		hint += " — set " + strings.Join(tokenEnvs, " or ") + ", or create " + path
	} else {
		hint += " — log in so " + path + " exists"
	}
	return hint
}

// OptionalCredentialVolumes maps each compose mount variable to the host file
// an enabled provider needs, or to "" when there is nothing to mount. The
// Claude, Codex and Grok CLI stores are mounted separately by start.go.
func OptionalCredentialVolumes(env map[string]string, homeDir string) map[string]string {
	volumes := map[string]string{"VERTEX_CREDENTIALS_VOLUME": ""}
	if ProviderProblem(env, homeDir, "vertex_api") == "" {
		if path, err := filepath.Abs(strings.TrimSpace(env["GOOGLE_APPLICATION_CREDENTIALS"])); err == nil {
			volumes["VERTEX_CREDENTIALS_VOLUME"] = path
		}
	}
	for _, p := range []struct{ name, toggle string }{
		{"gemini", "DECEPTICON_AUTH_GEMINI"},
		{"copilot", "DECEPTICON_AUTH_COPILOT"},
		{"grok", "DECEPTICON_AUTH_GROK"},
		{"perplexity", "DECEPTICON_AUTH_PERPLEXITY"},
	} {
		prefix := strings.ToUpper(p.name) + "_TOKENS_"
		volumes[prefix+"VOLUME"] = ""
		if !isTruthy(env[p.toggle]) {
			continue
		}
		path := credentialFilePath(env, homeDir, prefix+"PATH", filepath.Join(".config", p.name, "tokens.json"))
		if abs, err := filepath.Abs(path); err == nil && jsonCredentialFile(abs) {
			volumes[prefix+"VOLUME"] = abs
		}
	}
	return volumes
}

// credentialFilePath resolves an OAuth credential file: the path env
// override wins (with ~ expansion), else relPath under homeDir.
func credentialFilePath(env map[string]string, homeDir, pathEnv, relPath string) string {
	if override := strings.TrimSpace(env[pathEnv]); pathEnv != "" && override != "" {
		if override == "~" || strings.HasPrefix(override, "~/") {
			if home := resolveHome(homeDir); home != "" {
				return filepath.Join(home, strings.TrimPrefix(override, "~/"))
			}
		}
		return override
	}
	return filepath.Join(resolveHome(homeDir), relPath)
}

func resolveHome(homeDir string) string {
	if homeDir != "" {
		return homeDir
	}
	home, err := os.UserHomeDir()
	if err != nil {
		return ""
	}
	return home
}

func regularFile(path string) bool {
	info, err := os.Stat(strings.TrimSpace(path))
	return err == nil && !info.IsDir()
}

// jsonCredentialFile reports whether path is a non-empty file holding
// a JSON object — the shape every OAuth token store uses. Contents
// are not inspected beyond that; token validity is the provider's
// call at runtime.
func jsonCredentialFile(path string) bool {
	raw, err := os.ReadFile(path)
	if err != nil || len(strings.TrimSpace(string(raw))) == 0 {
		return false
	}
	var obj map[string]any
	return json.Unmarshal(raw, &obj) == nil && len(obj) > 0
}
