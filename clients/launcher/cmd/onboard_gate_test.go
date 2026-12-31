package cmd

import (
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

const gateRealKey = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789"

func gateProblemsContain(res onboardGateResult, substr string) bool {
	for _, p := range res.Problems {
		if strings.Contains(p, substr) {
			return true
		}
	}
	return false
}

func TestEvaluateOnboardGate_OAuthBlankOnlyBlocks(t *testing.T) {
	res := evaluateOnboardGate(onboardGateInput{
		Methods: []string{methodAnthropicOAuth},
		Env:     map[string]string{"DECEPTICON_AUTH_CLAUDE_CODE": "true"},
		HomeDir: t.TempDir(),
	})
	if !gateProblemsContain(res, "no usable model provider") {
		t.Errorf("expected minimum-one problem, got %+v", res)
	}
	if !gateProblemsContain(res, "anthropic_oauth") {
		t.Errorf("expected per-method reason, got %+v", res.Problems)
	}
}

func TestEvaluateOnboardGate_OAuthBlankWithAPIKeyWarnsOnly(t *testing.T) {
	res := evaluateOnboardGate(onboardGateInput{
		Methods: []string{methodAnthropicOAuth, methodAnthropicAPI},
		Env: map[string]string{
			"DECEPTICON_AUTH_CLAUDE_CODE": "true",
			"ANTHROPIC_API_KEY":           gateRealKey,
		},
		HomeDir: t.TempDir(),
	})
	if len(res.Problems) != 0 {
		t.Errorf("expected no problems, got %+v", res.Problems)
	}
	if len(res.Warnings) != 1 || !strings.Contains(res.Warnings[0], "anthropic_oauth") {
		t.Errorf("expected one anthropic_oauth warning, got %+v", res.Warnings)
	}
}

func TestEvaluateOnboardGate_MiniMaxEcoPasses(t *testing.T) {
	env := map[string]string{
		"MINIMAX_API_KEY":          "eyJ-shaped-or-not-just-long-enough",
		"DECEPTICON_AUTH_PRIORITY": "minimax_api",
		"DECEPTICON_MODEL_PROFILE": "eco",
	}
	res := evaluateOnboardGate(onboardGateInput{
		Methods: []string{"minimax_api"},
		Env:     env,
		HomeDir: t.TempDir(),
	})
	if len(res.Problems) != 0 {
		t.Errorf("minimax + eco must pass, got %+v", res.Problems)
	}
	env["DECEPTICON_MODEL_PROFILE"] = "max"
	res = evaluateOnboardGate(onboardGateInput{
		Methods: []string{"minimax_api"},
		Env:     env,
		HomeDir: t.TempDir(),
	})
	if len(res.Problems) != 0 {
		t.Errorf("minimax + max must pass, got %+v", res.Problems)
	}
}

func TestEvaluateOnboardGate_PlaceholderKeyBlocks(t *testing.T) {
	res := evaluateOnboardGate(onboardGateInput{
		Methods: []string{methodAnthropicAPI},
		Env:     map[string]string{"ANTHROPIC_API_KEY": "your-anthropic-key-here"},
		HomeDir: t.TempDir(),
	})
	if len(res.Problems) == 0 {
		t.Error("placeholder key must block")
	}
	for _, p := range res.Problems {
		if strings.Contains(p, "your-anthropic-key-here") {
			t.Errorf("problem must not echo the entered value: %q", p)
		}
	}
}

func lmStudioEnv() map[string]string {
	return map[string]string{
		"LMSTUDIO_API_BASE": "http://host.docker.internal:1234/v1",
		"LMSTUDIO_MODEL":    "qwen2.5-coder-7b-instruct",
	}
}

func TestEvaluateOnboardGate_LMStudioBrokenBlocks(t *testing.T) {
	broken := &localModelResolution{
		Model:   "qwen2.5-coder-7b-instruct",
		Warning: "could not reach LM Studio at http://host.docker.internal:1234/v1",
	}
	// Sole provider.
	res := evaluateOnboardGate(onboardGateInput{
		Methods: []string{methodLMStudioLocal}, Env: lmStudioEnv(),
		HomeDir: t.TempDir(), LMStudio: broken,
	})
	if !gateProblemsContain(res, "could not reach LM Studio") {
		t.Errorf("broken sole LM Studio must block, got %+v", res)
	}
	// Broken local blocks even with a usable cloud provider selected.
	env := lmStudioEnv()
	env["ANTHROPIC_API_KEY"] = gateRealKey
	res = evaluateOnboardGate(onboardGateInput{
		Methods: []string{methodAnthropicAPI, methodLMStudioLocal}, Env: env,
		HomeDir: t.TempDir(), LMStudio: broken,
	})
	if !gateProblemsContain(res, "could not reach LM Studio") {
		t.Errorf("broken selected LM Studio must block alongside API key, got %+v", res)
	}
}

func TestEvaluateOnboardGate_LMStudioAutoSelectPasses(t *testing.T) {
	auto := &localModelResolution{
		Model:   "llama-3.1-8b-instruct",
		Changed: true,
		Notice:  "auto-selected the only loaded model",
	}
	env := lmStudioEnv()
	env["LMSTUDIO_MODEL"] = auto.Model
	res := evaluateOnboardGate(onboardGateInput{
		Methods: []string{methodLMStudioLocal}, Env: env,
		HomeDir: t.TempDir(), LMStudio: auto,
	})
	if len(res.Problems) != 0 {
		t.Errorf("auto-selected sole model must pass, got %+v", res.Problems)
	}
}

func TestEvaluateOnboardGate_OllamaStrictGate(t *testing.T) {
	env := map[string]string{
		"OLLAMA_API_BASE": "http://host.docker.internal:11434",
		"OLLAMA_MODEL":    "llama3.2",
	}
	res := evaluateOnboardGate(onboardGateInput{
		Methods: []string{methodOllamaLocal}, Env: env, HomeDir: t.TempDir(),
		OllamaProbe: &ollamaProbeResult{Reachable: false},
	})
	if !gateProblemsContain(res, "Ollama selected but") {
		t.Errorf("unreachable Ollama must block, got %+v", res)
	}
	res = evaluateOnboardGate(onboardGateInput{
		Methods: []string{methodOllamaLocal}, Env: env, HomeDir: t.TempDir(),
		OllamaProbe: &ollamaProbeResult{Reachable: true, ToolCapableModels: []string{"llama3.2"}},
		Ollama:      &localModelResolution{Model: "llama3.2"},
	})
	if len(res.Problems) != 0 {
		t.Errorf("tool-capable Ollama must pass, got %+v", res.Problems)
	}
}

func customEnv() map[string]string {
	return map[string]string{
		"CUSTOM_OPENAI_API_BASE": "https://gateway.internal.corp/v1",
		"CUSTOM_OPENAI_API_KEY":  "AbCdEfGhIjKlMnOpQrStUvWx",
		"CUSTOM_OPENAI_MODEL":    "gpt-4o-mini",
	}
}

func TestEvaluateOnboardGate_CustomEndpointProbe(t *testing.T) {
	// Auth rejection blocks.
	res := evaluateOnboardGate(onboardGateInput{
		Methods: []string{methodCustomOpenAIAPI}, Env: customEnv(), HomeDir: t.TempDir(),
		Custom: &endpointProbe{Reachable: true, Status: http.StatusUnauthorized},
	})
	if !gateProblemsContain(res, "CUSTOM_OPENAI_API_KEY") {
		t.Errorf("401 must block naming the key field, got %+v", res)
	}
	// Unreachable only warns (container-network/VPN endpoints).
	res = evaluateOnboardGate(onboardGateInput{
		Methods: []string{methodCustomOpenAIAPI}, Env: customEnv(), HomeDir: t.TempDir(),
		Custom: &endpointProbe{Err: errors.New("dial tcp: connection refused")},
	})
	if len(res.Problems) != 0 || len(res.Warnings) != 1 {
		t.Errorf("unreachable custom endpoint must warn only, got %+v", res)
	}
	// Model absent from list only warns (unlisted aliases).
	res = evaluateOnboardGate(onboardGateInput{
		Methods: []string{methodCustomOpenAIAPI}, Env: customEnv(), HomeDir: t.TempDir(),
		Custom: &endpointProbe{Reachable: true, Status: 200, Models: []string{"other-model"}},
	})
	if len(res.Problems) != 0 || len(res.Warnings) != 1 {
		t.Errorf("unlisted model must warn only, got %+v", res)
	}
	// Listed model passes cleanly.
	res = evaluateOnboardGate(onboardGateInput{
		Methods: []string{methodCustomOpenAIAPI}, Env: customEnv(), HomeDir: t.TempDir(),
		Custom: &endpointProbe{Reachable: true, Status: 200, Models: []string{"gpt-4o-mini"}},
	})
	if len(res.Problems) != 0 || len(res.Warnings) != 0 {
		t.Errorf("listed model must pass cleanly, got %+v", res)
	}
}

type customProbeTransport func(*http.Request) (*http.Response, error)

func (f customProbeTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	return f(req)
}

func TestEvaluateOnboardGate_CustomDiscoveryKeepsEndpointAndShortKeyPrivate(t *testing.T) {
	const base = "https://ops:super-secret-pass@private-gpu-10-42.internal:8443/v1"
	const key = "sk-short-secret-99"
	env := customEnv()
	env["CUSTOM_OPENAI_API_BASE"] = base
	env["CUSTOM_OPENAI_API_KEY"] = key
	for _, tc := range []struct {
		name   string
		status int
		want   string
	}{
		{"dial failure", 0, "connection failed"},
		{"unauthorized", http.StatusUnauthorized, "HTTP 401"},
		{"server error", http.StatusInternalServerError, "HTTP 500"},
		{"unlisted model", http.StatusOK, "does not match"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			client := &http.Client{Transport: customProbeTransport(func(req *http.Request) (*http.Response, error) {
				if req.URL.Path != "/v1/models" || req.Header.Get("Authorization") != "Bearer "+key {
					t.Fatal("expected authenticated model discovery")
				}
				if tc.status == 0 {
					return nil, errors.New("dial tcp: lookup private-gpu-10-42.internal: no such host " + key)
				}
				// Even a gateway that echoes credentials in its response must be safe.
				body := `{"data":[{"id":"` + base + `"},{"id":"` + key + `"}]}`
				return &http.Response{StatusCode: tc.status, Body: io.NopCloser(strings.NewReader(body))}, nil
			})}
			probe := probeOpenAIEndpoint(client, base, key)
			res := evaluateOnboardGate(onboardGateInput{
				Methods: []string{methodCustomOpenAIAPI}, Env: env, HomeDir: t.TempDir(), Custom: &probe,
			})
			if tc.status == http.StatusUnauthorized {
				if len(res.Problems) != 1 || len(res.Warnings) != 0 {
					t.Fatal("authentication failure should block onboarding")
				}
			} else if len(res.Problems) != 0 || len(res.Warnings) != 1 {
				t.Fatal("discovery failure should only warn")
			}
			output := strings.Join(res.Problems, "\n") + "\n" + strings.Join(res.Warnings, "\n")
			if !strings.Contains(output, tc.want) {
				t.Errorf("missing discovery diagnostic %q", tc.want)
			}
			for _, secret := range []string{"private-gpu-10-42.internal", "super-secret-pass", "ops:", "8443", key} {
				if strings.Contains(output, secret) {
					t.Error("custom discovery exposed private endpoint or credential data")
				}
			}
		})
	}
}

func TestProbeOpenAIEndpoint_SendsKeyAndParsesModels(t *testing.T) {
	var gotAuth, gotPath string
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		gotAuth = r.Header.Get("Authorization")
		gotPath = r.URL.Path
		_ = json.NewEncoder(w).Encode(map[string]any{
			"data": []map[string]string{{"id": "gpt-4o-mini"}},
		})
	}))
	defer srv.Close()

	probe := probeOpenAIEndpoint(srv.Client(), srv.URL+"/v1", "secret-key-value")
	if !probe.Reachable || probe.Status != 200 || len(probe.Models) != 1 || probe.Models[0] != "gpt-4o-mini" {
		t.Errorf("unexpected probe: %+v", probe)
	}
	if gotAuth != "Bearer secret-key-value" || gotPath != "/v1/models" {
		t.Errorf("auth/path = %q %q", gotAuth, gotPath)
	}
}

func TestProbeOpenAIEndpoint_AuthRejection(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusUnauthorized)
	}))
	defer srv.Close()
	probe := probeOpenAIEndpoint(srv.Client(), srv.URL+"/v1", "bad-key")
	if !probe.Reachable || probe.Status != http.StatusUnauthorized {
		t.Errorf("unexpected probe: %+v", probe)
	}
}

func TestFieldValidators(t *testing.T) {
	v := nonPlaceholder("ANTHROPIC_API_KEY", "paste a real key")
	if err := v("your-anthropic-key-here"); err == nil {
		t.Error("placeholder must be rejected")
	} else if strings.Contains(err.Error(), "your-anthropic-key-here") {
		t.Errorf("error must not echo value: %v", err)
	}
	if err := v(""); err == nil {
		t.Error("empty must be rejected")
	}
	if err := v(gateRealKey); err != nil {
		t.Errorf("real key must pass: %v", err)
	}

	opt := optionalNonPlaceholder("GROK_SESSION_TOKEN")
	if err := opt(""); err != nil {
		t.Errorf("blank optional must pass: %v", err)
	}
	if err := opt("your-grok-token-here"); err == nil {
		t.Error("placeholder optional must be rejected")
	}
	if err := opt("real-session-token-value"); err != nil {
		t.Errorf("real optional must pass: %v", err)
	}
}

func TestClearUnselectedAnswers(t *testing.T) {
	anthropic, openai := "key-a", "key-b"
	clearUnselectedAnswers([]string{methodOpenAIAPI}, map[string]*string{
		methodAnthropicAPI: &anthropic,
		methodOpenAIAPI:    &openai,
	})
	if anthropic != "" || openai != "key-b" {
		t.Errorf("anthropic=%q openai=%q", anthropic, openai)
	}
}
