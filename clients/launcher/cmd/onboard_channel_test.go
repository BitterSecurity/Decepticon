package cmd

import (
	"os"
	"path/filepath"
	"testing"
)

func TestOnboardingChannelPreservesInstallChoice(t *testing.T) {
	home := t.TempDir()
	marker := filepath.Join(home, installChannelMarker)
	if err := os.WriteFile(marker, []byte("stable\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if got, err := onboardingChannel(nil, home); err != nil || got != "stable" {
		t.Fatalf("first onboard channel = %q, %v", got, err)
	}
	if got, err := onboardingChannel(map[string]string{"DECEPTICON_CHANNEL": "latest"}, home); err != nil || got != "latest" {
		t.Fatalf("reset channel = %q, %v", got, err)
	}
	if err := os.WriteFile(marker, []byte("unknown\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := onboardingChannel(nil, home); err == nil {
		t.Fatal("invalid install channel was silently reset to latest")
	}
}
