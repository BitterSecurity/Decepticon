package cmd

import (
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
)

func TestQuantumAPITokenPersistsOnlyAfterPrivateEnvWrite(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("directory write permissions are not enforced by Windows chmod")
	}
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("DECEPTICON_QUANTUM_API_TOKEN", "")
	path := filepath.Join(home, ".env")
	const original = "EXISTING=keep\n"
	if err := os.WriteFile(path, []byte(original), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(home, 0o500); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chmod(home, 0o700) })
	if err := ensureQuantumAPIToken(map[string]string{"EXISTING": "keep"}); err == nil {
		t.Fatal("token generation reported success without a durable env write")
	}
	if got, err := os.ReadFile(path); err != nil || string(got) != original {
		t.Fatalf("failed write changed operator env: %q, %v", got, err)
	}
	if got := os.Getenv("DECEPTICON_QUANTUM_API_TOKEN"); got != "" {
		t.Fatal("failed write published an unpersisted process token")
	}
	if err := os.Chmod(home, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := ensureQuantumAPIToken(map[string]string{"EXISTING": "keep"}); err != nil {
		t.Fatal(err)
	}
	token := os.Getenv("DECEPTICON_QUANTUM_API_TOKEN")
	if len(token) != 64 {
		t.Fatalf("generated token length = %d, want 64", len(token))
	}
	got, err := config.LoadEnv(path)
	if err != nil || got["DECEPTICON_QUANTUM_API_TOKEN"] != token || got["EXISTING"] != "keep" {
		t.Fatalf("persisted env does not match process token: %v", err)
	}
	t.Setenv("DECEPTICON_QUANTUM_API_TOKEN", "")
	if err := ensureQuantumAPIToken(got); err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(path)
	if err != nil || strings.Count(string(data), "DECEPTICON_QUANTUM_API_TOKEN=") != 1 || os.Getenv("DECEPTICON_QUANTUM_API_TOKEN") != token {
		t.Fatalf("restart did not retain one persisted token: %v", err)
	}
}
