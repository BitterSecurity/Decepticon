package cmd

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
)

func TestCronAuthKeyPersistsAndRejectsReplacement(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("QUANTUM_CRON_AUTH_KEY_HEX", "")
	path := filepath.Join(home, ".env")
	if err := os.WriteFile(path, []byte("EXISTING=keep\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	env := map[string]string{"EXISTING": "keep"}
	if err := ensureCronAuthKey(env); err != nil {
		t.Fatal(err)
	}
	key := env["QUANTUM_CRON_AUTH_KEY_HEX"]
	if !config.ValidCronAuthKey(key) || os.Getenv("QUANTUM_CRON_AUTH_KEY_HEX") != key {
		t.Fatal("generated cron key is not installed")
	}
	stored, err := config.LoadEnv(path)
	if err != nil || stored["QUANTUM_CRON_AUTH_KEY_HEX"] != key {
		t.Fatalf("cron key was not persisted: %v", err)
	}
	t.Setenv("QUANTUM_CRON_AUTH_KEY_HEX", "")
	if err := ensureCronAuthKey(stored); err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(path)
	if err != nil || strings.Count(string(data), "QUANTUM_CRON_AUTH_KEY_HEX=") != 1 {
		t.Fatal("restart duplicated the cron key")
	}
	t.Setenv("QUANTUM_CRON_AUTH_KEY_HEX", "not-hex")
	if err := ensureCronAuthKey(stored); err == nil {
		t.Fatal("invalid cron key was accepted")
	}
}
