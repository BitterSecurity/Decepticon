package cmd

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"testing"

	tea "charm.land/bubbletea/v2"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
)

func TestOnboardingTelemetrySelection(t *testing.T) {
	for _, tc := range []struct {
		name, stored, input, want string
	}{
		{"fresh default", "", "\n", "basic"},
		{"existing off", "off", "\n", "off"},
		{"existing basic", "basic", "\n", "basic"},
		{"legacy research becomes basic", "research", "\n", "basic"},
		{"normalized legacy research", " RESEARCH ", "\n", "basic"},
		{"invalid consent", "unknown", "\n", "off"},
		{"explicit opt-out", "", "1\n", "off"},
		{"explicit basic", "off", "2\n", "basic"},
		{"withdraw research", "research", "1\n", "off"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			mode := onboardingTelemetryChoice(map[string]string{"DECEPTICON_TELEMETRY": tc.stored})
			field := onboardingTelemetryField(&mode)
			var output bytes.Buffer
			if err := field.RunAccessible(&output, strings.NewReader(tc.input)); err != nil {
				t.Fatal(err)
			}
			assertOnboardingTelemetryOutput(t, mode, tc.want)
		})
	}
}

func TestOnboardingTelemetryTUIDefault(t *testing.T) {
	for _, stored := range []string{"", "off", "basic", "research"} {
		t.Run("stored_"+stored, func(t *testing.T) {
			mode := onboardingTelemetryChoice(map[string]string{"DECEPTICON_TELEMETRY": stored})
			want := mode
			field := onboardingTelemetryField(&mode)
			field.Init()
			field.Focus()
			field.Update(tea.KeyPressMsg{Code: tea.KeyEnter})
			assertOnboardingTelemetryOutput(t, mode, want)
		})
	}
}

func TestOnboardingTelemetryTemplateDefault(t *testing.T) {
	path := filepath.Join(t.TempDir(), ".env")
	if err := config.WriteEnvFromEmbed(path, nil); err != nil {
		t.Fatal(err)
	}
	values, err := config.LoadEnv(path)
	if err != nil {
		t.Fatal(err)
	}
	if values["DECEPTICON_TELEMETRY"] != "basic" {
		t.Fatalf("noninteractive template consent = %q, want basic", values["DECEPTICON_TELEMETRY"])
	}
}

func TestOnboardingTelemetryPreservesKillSwitchesAndEndpoint(t *testing.T) {
	for _, endpoint := range []string{"", "https://telemetry.invalid/synthetic"} {
		t.Run(endpoint, func(t *testing.T) {
			existing := map[string]string{
				"DO_NOT_TRACK":                  "1",
				"BENCHMARK_MODE":                "true",
				"DECEPTICON_TELEMETRY_ENDPOINT": endpoint,
				"DECEPTICON_TELEMETRY":          "off",
			}
			values := map[string]string{}
			setOnboardingTelemetryValues(values, existing, "basic")
			path := filepath.Join(t.TempDir(), ".env")
			if err := config.WriteEnvFromEmbed(path, values); err != nil {
				t.Fatal(err)
			}
			written, err := config.LoadEnv(path)
			if err != nil {
				t.Fatal(err)
			}
			for _, key := range []string{"DO_NOT_TRACK", "BENCHMARK_MODE", "DECEPTICON_TELEMETRY_ENDPOINT"} {
				if written[key] != existing[key] {
					t.Fatalf("%s changed from %q to %q", key, existing[key], written[key])
				}
			}
			if written["DECEPTICON_TELEMETRY"] != "basic" || existing["DECEPTICON_TELEMETRY"] != "off" {
				t.Fatal("explicit choice not saved independently of existing configuration")
			}
		})
	}
}

func TestOnboardingTelemetryBackfillPreservesConsent(t *testing.T) {
	for _, mode := range []string{"off", "basic", "research"} {
		t.Run(mode, func(t *testing.T) {
			path := filepath.Join(t.TempDir(), ".env")
			if err := os.WriteFile(path, []byte("DECEPTICON_TELEMETRY="+mode+"\n"), 0600); err != nil {
				t.Fatal(err)
			}
			if _, err := config.BackfillEnvFromEmbed(path); err != nil {
				t.Fatal(err)
			}
			values, err := config.LoadEnv(path)
			if err != nil {
				t.Fatal(err)
			}
			if got := values["DECEPTICON_TELEMETRY"]; got != mode {
				t.Fatalf("backfill changed existing consent from %q to %q", mode, got)
			}
		})
	}
}

func assertOnboardingTelemetryOutput(t *testing.T, mode, want string) {
	t.Helper()
	path := filepath.Join(t.TempDir(), ".env")
	if err := config.WriteEnvFromEmbed(path, map[string]string{"DECEPTICON_TELEMETRY": mode}); err != nil {
		t.Fatal(err)
	}
	values, err := config.LoadEnv(path)
	if err != nil {
		t.Fatal(err)
	}
	if got := values["DECEPTICON_TELEMETRY"]; got != want {
		t.Fatalf("written telemetry = %q, want %q", got, want)
	}
}

// Run explicitly from a real terminal to exercise only the consent component,
// without provider discovery, credentials, containers, or model calls.
func TestOnboardingTelemetryManualForm(t *testing.T) {
	if os.Getenv("DECEPTICON_TEST_TELEMETRY_TUI") != "1" {
		t.Skip("manual terminal drive only")
	}
	mode := onboardingTelemetryChoice(nil)
	if err := onboardingTelemetryField(&mode).Run(); err != nil {
		t.Fatal(err)
	}
	want := os.Getenv("DECEPTICON_TEST_TELEMETRY_EXPECT")
	if want == "" {
		want = "basic"
	}
	assertOnboardingTelemetryOutput(t, mode, want)
	t.Logf("Synthetic temporary .env saved and loaded with consent %q", mode)
}
