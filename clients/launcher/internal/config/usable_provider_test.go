package config

import (
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
)

const (
	realAnthropicKey = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789"
	realSecret40     = "AbCdEfGhIjKlMnOpQrSt" + "UvWxYz0123456789abcd" // 40 chars
)

func writeHomeFile(t *testing.T, home, rel, content string) {
	t.Helper()
	path := filepath.Join(home, rel)
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
		t.Fatal(err)
	}
}

// TestHasUsableProvider is the provider-judgment table shared by the
// onboard skip decision, the wizard completion gate, and ValidateAuth.
func TestHasUsableProvider(t *testing.T) {
	home := t.TempDir()
	writeHomeFile(t, home, ".claude/.credentials.json", `{"claudeAiOauth":{"accessToken":"tok"}}`)
	writeHomeFile(t, home, ".codex/auth.json", `{"tokens":{"access_token":"tok"}}`)
	writeHomeFile(t, home, ".grok/auth.json", `{"https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828":{"key":"tok"}}`)
	writeHomeFile(t, home, ".config/gemini/tokens.json", `{"access_token":"tok"}`)
	vertexCreds := filepath.Join(home, "sa.json")
	if err := os.WriteFile(vertexCreds, []byte(`{"type":"service_account"}`), 0o600); err != nil {
		t.Fatal(err)
	}
	emptyHome := t.TempDir()

	cases := []struct {
		name string
		env  map[string]string
		home string // "" = emptyHome
		want bool
	}{
		{"empty env", map[string]string{}, "", false},
		{"placeholder keys only", map[string]string{
			"ANTHROPIC_API_KEY": "your-anthropic-key-here",
			"OPENAI_API_KEY":    "sk-your-openai-key-here",
		}, "", false},
		{"real anthropic key", map[string]string{"ANTHROPIC_API_KEY": realAnthropicKey}, "", true},
		{"malformed short key", map[string]string{"ANTHROPIC_API_KEY": "sk-ant-short"}, "", false},
		{"opencode key", map[string]string{"OPENCODE_API_KEY": "oc_sk_AbCdEfGhIjKlMnOpQrSt"}, "", true},
		{"opencode go key", map[string]string{"OPENCODE_GO_API_KEY": "oc_sk_AbCdEfGhIjKlMnOpQrSt"}, "", true},
		{"cerebras only (no wizard entry)", map[string]string{"CEREBRAS_API_KEY": "csk-AbCdEfGhIjKlMnOpQrStUvWx"}, "", true},
		{"retired github models token", map[string]string{"GITHUB_TOKEN": "github_pat_AbCdEfGhIjKlMnOpQrStUv"}, "", false},

		// Local providers: real base + placeholder model is the stock trap.
		{"lmstudio base+model", map[string]string{
			"LMSTUDIO_API_BASE": "http://host.docker.internal:1234/v1",
			"LMSTUDIO_MODEL":    "qwen2.5-coder-7b-instruct",
		}, "", true},
		{"lmstudio placeholder model", map[string]string{
			"LMSTUDIO_API_BASE": "http://host.docker.internal:1234/v1",
			"LMSTUDIO_MODEL":    "your-lmstudio-model-here",
		}, "", false},
		{"ollama base only (runtime default model)", map[string]string{
			"OLLAMA_API_BASE": "http://host.docker.internal:11434",
		}, "", true},
		{"ollama placeholder model", map[string]string{
			"OLLAMA_API_BASE": "http://host.docker.internal:11434",
			"OLLAMA_MODEL":    "your-ollama-model-here",
		}, "", false},
		{"llamacpp base+model", map[string]string{
			"LLAMACPP_API_BASE": "http://host.docker.internal:8080/v1",
			"LLAMACPP_MODEL":    "qwen3-coder",
		}, "", true},
		{"ollama cloud base+key", map[string]string{
			"OLLAMA_CLOUD_API_BASE": "https://api.ollama.com/v1",
			"OLLAMA_CLOUD_API_KEY":  "AbCdEfGhIjKlMnOpQrStUvWx",
			"OLLAMA_CLOUD_MODEL":    "llama3.3:70b",
		}, "", true},
		{"ollama cloud placeholder key", map[string]string{
			"OLLAMA_CLOUD_API_BASE": "https://api.ollama.com/v1",
			"OLLAMA_CLOUD_API_KEY":  "your-ollama-cloud-key-here",
			"OLLAMA_CLOUD_MODEL":    "llama3.3:70b",
		}, "", false},
		{"custom base+key", map[string]string{
			"CUSTOM_OPENAI_API_BASE": "https://gateway.internal.corp/v1",
			"CUSTOM_OPENAI_API_KEY":  "AbCdEfGhIjKlMnOpQrStUvWx",
			"CUSTOM_OPENAI_MODEL":    "gpt-4o-mini",
		}, "", true},
		{"custom placeholder base", map[string]string{
			"CUSTOM_OPENAI_API_BASE": "your-custom-openai-base-here",
			"CUSTOM_OPENAI_API_KEY":  "AbCdEfGhIjKlMnOpQrStUvWx",
			"CUSTOM_OPENAI_MODEL":    "gpt-4o-mini",
		}, "", false},
		{"gateway base+key+model", map[string]string{
			"OPENAI_COMPAT_GATEWAY_API_BASE": "https://gw.internal.corp/v1",
			"OPENAI_COMPAT_GATEWAY_API_KEY":  "AbCdEfGhIjKlMnOpQrStUvWx",
			"OPENAI_COMPAT_GATEWAY_MODEL":    "some-model",
		}, "", true},
		{"gateway without model", map[string]string{
			"OPENAI_COMPAT_GATEWAY_API_BASE": "https://gw.internal.corp/v1",
			"OPENAI_COMPAT_GATEWAY_API_KEY":  "AbCdEfGhIjKlMnOpQrStUvWx",
		}, "", false},

		// Multi-field gateways: companion fields are checked too.
		{"azure key only", map[string]string{"AZURE_API_KEY": "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789"}, "", false},
		{"azure placeholder base", map[string]string{
			"AZURE_API_KEY":  "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789",
			"AZURE_API_BASE": "https://your-resource-here.openai.azure.com",
		}, "", false},
		{"azure embedded placeholder base", map[string]string{
			"AZURE_API_KEY":  "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789",
			"AZURE_API_BASE": "https://<resource>.openai.azure.com",
		}, "", false},
		{"azure key+base", map[string]string{
			"AZURE_API_KEY":  "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789",
			"AZURE_API_BASE": "https://my-resource.openai.azure.com",
		}, "", true},
		{"azure placeholder version", map[string]string{
			"AZURE_API_KEY":     "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789",
			"AZURE_API_BASE":    "https://my-resource.openai.azure.com",
			"AZURE_API_VERSION": "your-api-version-here",
		}, "", false},
		{"vertex placeholder project", map[string]string{
			"GOOGLE_APPLICATION_CREDENTIALS": vertexCreds,
			"VERTEXAI_PROJECT":               "your-gcp-project-here",
		}, "", false},
		{"vertex creds+project", map[string]string{
			"GOOGLE_APPLICATION_CREDENTIALS": vertexCreds,
			"VERTEXAI_PROJECT":               "my-gcp-project",
			"VERTEXAI_LOCATION":              "us-central1",
		}, "", true},
		{"vertex missing creds file", map[string]string{
			"GOOGLE_APPLICATION_CREDENTIALS": filepath.Join(home, "nope.json"),
			"VERTEXAI_PROJECT":               "my-gcp-project",
		}, "", false},
		{"cloudflare key only", map[string]string{
			"CLOUDFLARE_AI_GATEWAY_API_KEY": "AbCdEfGhIjKlMnOpQrStUvWx",
		}, "", false},
		{"cloudflare key+base", map[string]string{
			"CLOUDFLARE_AI_GATEWAY_API_KEY":  "AbCdEfGhIjKlMnOpQrStUvWx",
			"CLOUDFLARE_AI_GATEWAY_API_BASE": "https://gateway.ai.cloudflare.com/v1/acct/gw",
		}, "", true},
		{"cloudflare placeholder base", map[string]string{
			"CLOUDFLARE_AI_GATEWAY_API_KEY":  "AbCdEfGhIjKlMnOpQrStUvWx",
			"CLOUDFLARE_AI_GATEWAY_API_BASE": "your-cloudflare-gateway-base-here",
		}, "", false},

		// Bedrock: 20-char AKIA/ASIA id + 40-char secret is valid.
		{"bedrock AKIA20+secret40", map[string]string{
			"AWS_ACCESS_KEY_ID":     "AKIA" + "IOSFODNN7ABCDEFG",
			"AWS_SECRET_ACCESS_KEY": realSecret40,
		}, "", true},
		{"bedrock ASIA20+secret40", map[string]string{
			"AWS_ACCESS_KEY_ID":     "ASIA" + "IOSFODNN7ABCDEFG",
			"AWS_SECRET_ACCESS_KEY": realSecret40,
		}, "", true},
		{"bedrock short secret", map[string]string{
			"AWS_ACCESS_KEY_ID":     "AKIA" + "IOSFODNN7ABCDEFG",
			"AWS_SECRET_ACCESS_KEY": "too-short",
		}, "", false},
		{"bedrock placeholder secret", map[string]string{
			"AWS_ACCESS_KEY_ID":     "AKIA" + "IOSFODNN7ABCDEFG",
			"AWS_SECRET_ACCESS_KEY": "your-aws-secret-access-key-here-0123456789",
		}, "", false},

		// OAuth: toggle alone never counts; placeholder tokens rejected.
		{"claude toggle only", map[string]string{"DECEPTICON_AUTH_CLAUDE_CODE": "true"}, "", false},
		{"claude setup token", map[string]string{
			"DECEPTICON_AUTH_CLAUDE_CODE": "true",
			"ANTHROPIC_OAUTH_TOKEN":       "sk-ant-oat01-AbCdEfGhIjKlMnOpQrStUvWx",
		}, "", true},
		{"claude placeholder token", map[string]string{
			"DECEPTICON_AUTH_CLAUDE_CODE": "true",
			"ANTHROPIC_OAUTH_TOKEN":       "your-claude-token-here",
		}, "", false},
		{"claude credentials file", map[string]string{"DECEPTICON_AUTH_CLAUDE_CODE": "true"}, home, true},
		{"chatgpt toggle only", map[string]string{"DECEPTICON_AUTH_CHATGPT": "true"}, "", false},
		{"chatgpt auth.json", map[string]string{"DECEPTICON_AUTH_CHATGPT": "true"}, home, true},
		{"grok toggle only", map[string]string{"DECEPTICON_AUTH_GROK": "true"}, "", false},
		{"grok cli auth.json", map[string]string{"DECEPTICON_AUTH_GROK": "true"}, home, true},
		{"gemini placeholder cookie", map[string]string{
			"DECEPTICON_AUTH_GEMINI":   "true",
			"GEMINI_SESSION_COOKIES":   "your-gemini-cookies-here",
			"DECEPTICON_AUTH_PRIORITY": "google_oauth",
		}, "", false},
		{"gemini real cookie", map[string]string{
			"DECEPTICON_AUTH_GEMINI": "true",
			"GEMINI_SESSION_COOKIES": "NID=abc; __Secure-1PSID=def",
		}, "", true},
		{"gemini tokens.json", map[string]string{"DECEPTICON_AUTH_GEMINI": "true"}, home, true},
		{"gemini token without toggle", map[string]string{
			"GEMINI_SESSION_COOKIES": "NID=abc; __Secure-1PSID=def",
		}, "", false},
		{"copilot placeholder refresh token", map[string]string{
			"DECEPTICON_AUTH_COPILOT": "true",
			"COPILOT_REFRESH_TOKEN":   "your-copilot-token-here",
		}, "", false},
	}
	for _, tt := range cases {
		t.Run(tt.name, func(t *testing.T) {
			h := tt.home
			if h == "" {
				h = emptyHome
			}
			if got := HasUsableProvider(tt.env, h); got != tt.want {
				t.Errorf("HasUsableProvider(%v) = %v, want %v (usable: %v)",
					tt.env, got, tt.want, UsableProviders(tt.env, h))
			}
		})
	}
}

// TestValidateAuth_AlignedProviders covers the start gate recognizing
// the same providers as onboarding (previously LM Studio / Ollama
// Cloud / Custom / llama.cpp / gateway / newer keys alone failed).
func TestValidateAuth_AlignedProviders(t *testing.T) {
	home := t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("USERPROFILE", home)

	pass := map[string]map[string]string{
		"lmstudio only": {
			"LMSTUDIO_API_BASE": "http://host.docker.internal:1234/v1",
			"LMSTUDIO_MODEL":    "qwen2.5-coder-7b-instruct",
		},
		"ollama cloud only": {
			"OLLAMA_CLOUD_API_BASE": "https://api.ollama.com/v1",
			"OLLAMA_CLOUD_API_KEY":  "AbCdEfGhIjKlMnOpQrStUvWx",
			"OLLAMA_CLOUD_MODEL":    "llama3.3:70b",
		},
		"custom only": {
			"CUSTOM_OPENAI_API_BASE": "https://gateway.internal.corp/v1",
			"CUSTOM_OPENAI_API_KEY":  "AbCdEfGhIjKlMnOpQrStUvWx",
			"CUSTOM_OPENAI_MODEL":    "gpt-4o-mini",
		},
		"llamacpp only": {
			"LLAMACPP_API_BASE": "http://host.docker.internal:8080/v1",
			"LLAMACPP_MODEL":    "qwen3-coder",
		},
		"gateway only": {
			"OPENAI_COMPAT_GATEWAY_API_BASE": "https://gw.internal.corp/v1",
			"OPENAI_COMPAT_GATEWAY_API_KEY":  "AbCdEfGhIjKlMnOpQrStUvWx",
			"OPENAI_COMPAT_GATEWAY_MODEL":    "some-model",
		},
		"cerebras only":  {"CEREBRAS_API_KEY": "csk-AbCdEfGhIjKlMnOpQrStUvWx"},
		"bedrock AKIA20": {"AWS_ACCESS_KEY_ID": "AKIA" + "IOSFODNN7ABCDEFG", "AWS_SECRET_ACCESS_KEY": realSecret40},
	}
	for name, env := range pass {
		t.Run(name, func(t *testing.T) {
			if err := ValidateAuth(env); err != nil {
				t.Errorf("expected pass, got %v", err)
			}
		})
	}

	fail := map[string]map[string]string{
		"azure key only": {"AZURE_API_KEY": "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789"},
		"oauth placeholder token": {
			"DECEPTICON_AUTH_GROK": "true",
			"GROK_SESSION_TOKEN":   "your-grok-token-here",
		},
		"lmstudio placeholder model": {
			"LMSTUDIO_API_BASE": "http://host.docker.internal:1234/v1",
			"LMSTUDIO_MODEL":    "your-lmstudio-model-here",
		},
	}
	for name, env := range fail {
		t.Run(name, func(t *testing.T) {
			if err := ValidateAuth(env); err == nil {
				t.Error("expected failure")
			}
		})
	}

	// Explicit-choice error surfaces the selected method's problem.
	err := ValidateAuth(map[string]string{
		"DECEPTICON_AUTH_PRIORITY": "azure_api",
		"AZURE_API_KEY":            "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789",
	})
	if err == nil || !strings.Contains(err.Error(), "AZURE_API_BASE") {
		t.Errorf("expected AZURE_API_BASE problem, got %v", err)
	}

	// Placeholder-only existing .env: the start error must tell the user
	// exactly what to enter, with the local-model branch spelled out.
	err = ValidateAuth(map[string]string{
		"LMSTUDIO_API_BASE": "http://host.docker.internal:1234/v1",
		"LMSTUDIO_MODEL":    "your-lmstudio-model-here",
	})
	if err == nil || !strings.Contains(err.Error(), "at least one model API key") ||
		!strings.Contains(err.Error(), "actually loaded") {
		t.Errorf("expected actionable placeholder guidance, got %v", err)
	}
	// Nothing configured at all: same minimum-one guidance.
	err = ValidateAuth(map[string]string{})
	if err == nil || !strings.Contains(err.Error(), "at least one model API key") {
		t.Errorf("expected minimum-one API key guidance, got %v", err)
	}
}

func TestOptionalCredentialVolumes(t *testing.T) {
	home := t.TempDir()
	write := func(rel, body string) string {
		path := filepath.Join(home, rel)
		if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, []byte(body), 0o600); err != nil {
			t.Fatal(err)
		}
		return path
	}
	token := `{"access_token":"t"}`
	gemini := write(".config/gemini/tokens.json", token)
	perplexity := write("elsewhere/pplx.json", token)
	key := write("keys/sa.json", `{"type":"service_account"}`)
	write(".config/grok/tokens.json", token) // present, but not enabled
	write(".config/copilot/tokens.json", "not json")
	env := map[string]string{
		"DECEPTICON_AUTH_GEMINI":         "true",
		"DECEPTICON_AUTH_COPILOT":        "true",
		"DECEPTICON_AUTH_PERPLEXITY":     "true",
		"PERPLEXITY_TOKENS_PATH":         perplexity,
		"GOOGLE_APPLICATION_CREDENTIALS": key,
		"VERTEXAI_PROJECT":               "my-project",
	}
	want := map[string]string{
		"GEMINI_TOKENS_VOLUME":      gemini,
		"COPILOT_TOKENS_VOLUME":     "",
		"GROK_TOKENS_VOLUME":        "",
		"PERPLEXITY_TOKENS_VOLUME":  perplexity,
		"VERTEX_CREDENTIALS_VOLUME": key,
	}
	if got := OptionalCredentialVolumes(env, home); !reflect.DeepEqual(got, want) {
		t.Errorf("OptionalCredentialVolumes = %v, want %v", got, want)
	}
	for name, path := range OptionalCredentialVolumes(nil, home) {
		if path != "" {
			t.Errorf("Desktop launch mounts %s from %s", name, path)
		}
	}
}
