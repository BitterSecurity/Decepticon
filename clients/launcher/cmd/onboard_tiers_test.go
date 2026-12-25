package cmd

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
)

func TestOnboardRuntimeKeys(t *testing.T) {
	raw, err := os.ReadFile("testdata/onboard_tiers.json")
	if err != nil {
		t.Fatal(err)
	}
	var cases []struct {
		Method, Field, Prefix, Fill string
		Length                      int
		Low                         bool
	}
	if err := json.Unmarshal(raw, &cases); err != nil {
		t.Fatal(err)
	}
	for i, c := range cases {
		if c.Fill == "" {
			c.Fill = "q"
		}
		key := " " + c.Prefix + strings.Repeat(c.Fill, c.Length-len(c.Prefix)) + " "
		onlySecond := map[string]string{c.Field: key}
		coverage := collectTierCoverage(onlySecond, []string{c.Method}, config.UsableProviders(onlySecond, t.TempDir()))
		if (len(coverage) > 0) != c.Low {
			t.Errorf("case %d: unexpected runtime method detection", i)
		}
		for _, profile := range []string{"eco", "max", "test"} {
			env := map[string]string{
				"MISTRAL_API_KEY":          strings.Repeat("m", 32),
				c.Field:                    key,
				"DECEPTICON_AUTH_PRIORITY": "mistral_api," + c.Method,
				"DECEPTICON_MODEL_PROFILE": profile,
			}
			gate := evaluateOnboardGate(onboardGateInput{
				Methods: []string{methodMistralAPI, c.Method},
				Env:     env,
				HomeDir: t.TempDir(),
			})
			missing := !c.Low && profile != "max"
			if gateProblemsContain(gate, "LOW") != missing || (len(gate.Problems) > 0) != missing {
				t.Errorf("case %d profile %s: expected missing LOW=%t, got problems=%v", i, profile, missing, gate.Problems)
			}
			if strings.Contains(strings.Join(append(gate.Problems, gate.Warnings...), " "), strings.TrimSpace(key)) {
				t.Fatal("credential in diagnostic")
			}
		}
	}
}

func TestOnboardCustomOpenAIAcceptsShortKeys(t *testing.T) {
	for _, key := range []string{"sk-local", "k", "local-dev-token"} {
		for _, profile := range []string{"eco", "max", "test"} {
			env := map[string]string{
				"CUSTOM_OPENAI_API_BASE":   "http://localhost:9000/v1",
				"CUSTOM_OPENAI_API_KEY":    key,
				"CUSTOM_OPENAI_MODEL":      "gpt-4o-mini",
				"DECEPTICON_MODEL_PROFILE": profile,
			}
			gate := evaluateOnboardGate(onboardGateInput{
				Methods: []string{methodCustomOpenAIAPI},
				Env:     env,
				HomeDir: t.TempDir(),
			})
			if len(gate.Problems) != 0 {
				t.Errorf("key=%q profile=%s: custom endpoint must accept short keys, got problems=%v", key, profile, gate.Problems)
			}
		}
	}

	// Placeholders must still be rejected for custom endpoints.
	for _, placeholder := range []string{"", "none", "dummy", "your-custom-openai-key-here"} {
		env := map[string]string{
			"CUSTOM_OPENAI_API_BASE": "http://localhost:9000/v1",
			"CUSTOM_OPENAI_API_KEY":  placeholder,
			"CUSTOM_OPENAI_MODEL":    "gpt-4o-mini",
		}
		gate := evaluateOnboardGate(onboardGateInput{
			Methods: []string{methodCustomOpenAIAPI},
			Env:     env,
			HomeDir: t.TempDir(),
		})
		if len(gate.Problems) == 0 {
			t.Errorf("placeholder %q must be rejected", placeholder)
		}
	}
}

func TestOnboardProfileCoverage(t *testing.T) {
	t.Setenv("DECEPTICON_FORCED_MODEL", "mistral/mistral-large-latest")
	for _, c := range []struct {
		name    string
		extra   map[string]string
		problem string
	}{
		{"minimax eco", map[string]string{"MINIMAX_API_KEY": strings.Repeat("m", 32)}, ""},
		{"eco", nil, "LOW"},
		{"max", map[string]string{"DECEPTICON_MODEL_PROFILE": "max"}, ""},
		{"test", map[string]string{"DECEPTICON_MODEL_PROFILE": "test"}, "LOW"},
		{"unselected", map[string]string{"OPENAI_API_KEY": "sk-" + strings.Repeat("q", 30)}, "LOW"},
		{"excluded", map[string]string{"OPENAI_API_KEY": "sk-" + strings.Repeat("q", 30), "DECEPTICON_AUTH_PRIORITY": "mistral_api"}, "LOW"},
		{"no runtime key", map[string]string{"MISTRAL_API_KEY": strings.Repeat("m", 21)}, "too short"},
		{"ignored override", map[string]string{"DECEPTICON_MODEL": "mistral/mistral-large-latest"}, "LOW"},
		{"blank", map[string]string{"DECEPTICON_DESKTOP_MODEL": "  "}, "LOW"},
	} {
		env := map[string]string{"MISTRAL_API_KEY": strings.Repeat("m", 32)}
		for k, v := range c.extra {
			env[k] = v
		}
		methods := []string{methodMistralAPI}
		if c.name == "minimax eco" {
			methods = []string{methodMiniMaxAPI}
		}
		if c.name == "excluded" {
			methods = append(methods, methodOpenAIAPI)
		}
		gate := evaluateOnboardGate(onboardGateInput{Methods: methods, Env: env, HomeDir: t.TempDir()})
		if (c.problem == "" && len(gate.Problems) > 0) || (c.problem != "" && !gateProblemsContain(gate, c.problem)) {
			t.Errorf("%s: want %q, got %v", c.name, c.problem, gate.Problems)
		}
	}
}

func TestOnboardExistingProfileIsReadOnly(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("HOME", home)
	path := filepath.Join(home, ".env")
	for _, c := range []struct{ extra, problem string }{
		{"", ""},
		{"DECEPTICON_FORCED_MODEL=minimax/MiniMax-M3", ""},
		{"DECEPTICON_DESKTOP_MODEL=minimax/MiniMax-M3", ""},
		{"DECEPTICON_FORCED_MODEL=minimax/your-model-here", "model"},
		{"DECEPTICON_FORCED_MODEL=openai/gpt-5", "credential"},
		{"DECEPTICON_FORCED_MODEL=auth/gpt-5", "credential"},
		{"DECEPTICON_FORCED_MODEL=minimax_plan/MiniMax-M3", ""},
		{"DECEPTICON_FORCED_MODEL=  \nDECEPTICON_DESKTOP_MODEL=minimax/MiniMax-M3", ""},
		{"DECEPTICON_FORCED_MODEL=minimax/MiniMax-M3\nDECEPTICON_DESKTOP_MODEL=openai/gpt-5", ""},
	} {
		original := "MINIMAX_API_KEY=" + strings.Repeat("m", 32) + "\n" + c.extra + "\n"
		if err := os.WriteFile(path, []byte(original), 0600); err != nil {
			t.Fatal(err)
		}
		err := runOnboard(nil, nil)
		if (err == nil) != (c.problem == "") || (err != nil && !strings.Contains(err.Error(), c.problem)) {
			t.Errorf("extra=%q: expected diagnostic %q, got %v", c.extra, c.problem, err)
		}
		if after, err := os.ReadFile(path); err != nil || string(after) != original {
			t.Fatal("existing configuration changed")
		}
	}

	mistralOnly := "MISTRAL_API_KEY=" + strings.Repeat("m", 32) + "\n"
	if err := os.WriteFile(path, []byte(mistralOnly), 0600); err != nil {
		t.Fatal(err)
	}
	if err := runOnboard(nil, nil); err == nil || !strings.Contains(err.Error(), "LOW") {
		t.Errorf("mistral-only eco must stay read-only and report missing LOW, got %v", err)
	}
	if after, err := os.ReadFile(path); err != nil || string(after) != mistralOnly {
		t.Fatal("existing mistral configuration changed")
	}

	// An existing custom OpenAI setup with a short local key must pass without rewriting.
	shortCustom := "CUSTOM_OPENAI_API_BASE=http://localhost:9000/v1\nCUSTOM_OPENAI_API_KEY=sk-local\nCUSTOM_OPENAI_MODEL=gpt-4o-mini\n"
	if err := os.WriteFile(path, []byte(shortCustom), 0600); err != nil {
		t.Fatal(err)
	}
	if err := runOnboard(nil, nil); err != nil {
		t.Errorf("existing custom OpenAI short key failed: %v", err)
	}
}

func TestOnboardGatewayCoverage(t *testing.T) {
	for _, c := range []struct {
		field, model string
		missing      bool
	}{
		{"OPENAI_COMPAT_GATEWAY_MODEL_HIGH", "large", true},
		{"OPENAI_COMPAT_GATEWAY_MODEL_LOW", "small", false},
		{"OPENAI_COMPAT_GATEWAY_MODEL_LOW", "compat/your-model-here", true},
		{"OPENAI_COMPAT_GATEWAY_MODEL", "shared", false},
	} {
		env := map[string]string{
			"MISTRAL_API_KEY":                strings.Repeat("m", 32),
			"OPENAI_COMPAT_GATEWAY_API_BASE": "https://gateway.invalid/v1",
			"OPENAI_COMPAT_GATEWAY_API_KEY":  strings.Repeat("k", 32),
			c.field:                          c.model,
		}
		gate := evaluateOnboardGate(onboardGateInput{
			Methods: []string{methodMistralAPI, "openai_compat_gateway_api"},
			Env:     env,
			HomeDir: t.TempDir(),
		})
		if gateProblemsContain(gate, "LOW") != c.missing || (len(gate.Problems) > 0) != c.missing {
			t.Errorf("%s: expected missing LOW=%t, got %v", c.field, c.missing, gate.Problems)
		}
	}
}

func TestOnboardUncertainAndInvalidCoverage(t *testing.T) {
	home := t.TempDir()
	env := map[string]string{
		"MISTRAL_API_KEY":                strings.Repeat("m", 32),
		"GOOGLE_APPLICATION_CREDENTIALS": "/gcp/sa.json",
		"VERTEXAI_PROJECT":               "project",
	}
	in := onboardGateInput{Methods: []string{methodMistralAPI, methodVertexAPI}, Env: env, HomeDir: home}
	gate := evaluateOnboardGate(in)
	if len(gate.Problems) != 0 || !strings.Contains(strings.Join(gate.Warnings, " "), "LOW") {
		t.Fatalf("missing warning for unconfirmed LOW coverage: problems=%v warnings=%v", gate.Problems, gate.Warnings)
	}
	env["DECEPTICON_AUTH_PRIORITY"] = " MISTRAL_API "
	if !gateProblemsContain(evaluateOnboardGate(in), "LOW") {
		t.Fatal("excluded Vertex cannot cover LOW")
	}
	env["DECEPTICON_MODEL_PROFILE"] = "unknown"
	if !gateProblemsContain(evaluateOnboardGate(in), "DECEPTICON_MODEL_PROFILE") {
		t.Fatal("invalid profile accepted")
	}
	env["DECEPTICON_FORCED_MODEL"] = "openai/mimo-vl"
	env["OPENAI_API_KEY"] = "sk-" + strings.Repeat("q", 30)
	if !gateProblemsContain(evaluateOnboardGate(in), "credential") {
		t.Fatal("OpenAI cannot supply a Xiaomi credential")
	}
}
