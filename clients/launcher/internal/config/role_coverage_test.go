package config

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestRoleModelCatalogMatchesRuntimeCatalog(t *testing.T) {
	embedded, err := roleModelCatalogFS.ReadFile("role_model_catalog.json")
	if err != nil {
		t.Fatal(err)
	}
	runtimePath := filepath.Join("..", "..", "..", "..", "runtime", "quantum-agent", "role_model_catalog.json")
	runtime, err := os.ReadFile(runtimePath)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(embedded, runtime) {
		t.Fatal("launcher role_model_catalog.json drifted from runtime/quantum-agent/role_model_catalog.json")
	}
}

func TestProfileCoverageProblem_MiniMax(t *testing.T) {
	key := "eyJ-shaped-or-not-just-long-enough"
	cases := []struct {
		name    string
		env     map[string]string
		wantHit string
	}{
		{
			name: "eco accepts minimax only",
			env: map[string]string{
				"MINIMAX_API_KEY":          key,
				"DECEPTICON_AUTH_PRIORITY": "minimax_api",
				"DECEPTICON_MODEL_PROFILE": "eco",
			},
		},
		{
			name: "test accepts minimax only",
			env: map[string]string{
				"MINIMAX_API_KEY":          key,
				"DECEPTICON_AUTH_PRIORITY": "minimax_api",
				"DECEPTICON_MODEL_PROFILE": "test",
			},
		},
		{
			name: "max accepts minimax only",
			env: map[string]string{
				"MINIMAX_API_KEY":          key,
				"DECEPTICON_AUTH_PRIORITY": "minimax_api",
				"DECEPTICON_MODEL_PROFILE": "max",
			},
		},
		{
			name: "eco accepts minimax with a low provider",
			env: map[string]string{
				"MINIMAX_API_KEY":          key,
				"OPENAI_API_KEY":           "sk-realkeythatislongenough",
				"DECEPTICON_AUTH_PRIORITY": "minimax_api,openai_api",
				"DECEPTICON_MODEL_PROFILE": "eco",
			},
		},
		{
			name: "unused openai key does not cover a mistral priority",
			env: map[string]string{
				"MISTRAL_API_KEY":          "mistral-key-long-enough-24",
				"OPENAI_API_KEY":           "sk-realkeythatislongenough",
				"DECEPTICON_AUTH_PRIORITY": "mistral_api",
				"DECEPTICON_MODEL_PROFILE": "eco",
			},
			wantHit: "low",
		},
	}
	for _, tt := range cases {
		t.Run(tt.name, func(t *testing.T) {
			got := ProfileCoverageProblem(tt.env, t.TempDir())
			if tt.wantHit == "" {
				if got != "" {
					t.Fatalf("expected coverage, got %q", got)
				}
				return
			}
			if !strings.Contains(got, tt.wantHit) {
				t.Fatalf("expected problem mentioning %q, got %q", tt.wantHit, got)
			}
			if strings.Contains(got, key) {
				t.Fatalf("problem echoed the key: %q", got)
			}
		})
	}
}

func TestProfileCoverageProblem_CompatGatewayTierModels(t *testing.T) {
	env := map[string]string{
		"OPENAI_COMPAT_GATEWAY_API_BASE":   "https://gw.internal.corp/v1",
		"OPENAI_COMPAT_GATEWAY_API_KEY":    "AbCdEfGhIjKlMnOpQrStUvWx",
		"OPENAI_COMPAT_GATEWAY_MODEL_HIGH": "high-only",
		"DECEPTICON_AUTH_PRIORITY":         "openai_compat_gateway_api",
		"DECEPTICON_MODEL_PROFILE":         "eco",
	}
	got := ProfileCoverageProblem(env, t.TempDir())
	if !strings.Contains(got, "low") {
		t.Fatalf("high-only gateway must leave eco uncovered, got %q", got)
	}
	env["OPENAI_COMPAT_GATEWAY_MODEL"] = "shared-model"
	if got := ProfileCoverageProblem(env, t.TempDir()); got != "" {
		t.Fatalf("shared gateway model must cover eco, got %q", got)
	}
}

func TestValidateAuth_MiniMaxProfileCoverage(t *testing.T) {
	home := t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("USERPROFILE", home)
	env := map[string]string{
		"MINIMAX_API_KEY":          "eyJ-shaped-or-not-just-long-enough",
		"DECEPTICON_AUTH_PRIORITY": "minimax_api",
		"DECEPTICON_MODEL_PROFILE": "eco",
	}
	if err := ValidateAuth(env); err != nil {
		t.Fatalf("minimax + eco must pass: %v", err)
	}
	env["DECEPTICON_MODEL_PROFILE"] = "max"
	if err := ValidateAuth(env); err != nil {
		t.Fatalf("minimax + max must pass: %v", err)
	}
	env["DECEPTICON_MODEL_PROFILE"] = "test"
	if err := ValidateAuth(env); err != nil {
		t.Fatalf("minimax + test must pass: %v", err)
	}
}
