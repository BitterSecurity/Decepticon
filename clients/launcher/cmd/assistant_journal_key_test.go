package cmd

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
)

func TestAssistantJournalKeyPersistsAndInvalidValueFailsClosed(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("QUANTUM_ASSISTANT_JOURNAL_KEY_HEX", "")
	path := filepath.Join(home, ".env")
	if err := os.WriteFile(path, []byte("EXISTING=keep\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	env := map[string]string{"EXISTING": "keep"}
	if err := ensureAssistantJournalKey(env); err != nil {
		t.Fatal(err)
	}
	key := env["QUANTUM_ASSISTANT_JOURNAL_KEY_HEX"]
	if len(key) != 64 || os.Getenv("QUANTUM_ASSISTANT_JOURNAL_KEY_HEX") != key {
		t.Fatal("generated key is not a stable 32-byte hex value")
	}
	stored, err := config.LoadEnv(path)
	if err != nil || stored["QUANTUM_ASSISTANT_JOURNAL_KEY_HEX"] != key {
		t.Fatalf("key was not persisted: %v", err)
	}
	t.Setenv("QUANTUM_ASSISTANT_JOURNAL_KEY_HEX", "")
	if err := ensureAssistantJournalKey(stored); err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(path)
	if err != nil || strings.Count(string(data), "QUANTUM_ASSISTANT_JOURNAL_KEY_HEX=") != 1 {
		t.Fatalf("restart changed the key: %v", err)
	}
	t.Setenv("QUANTUM_ASSISTANT_JOURNAL_KEY_HEX", "not-hex")
	if err := ensureAssistantJournalKey(stored); err == nil {
		t.Fatal("invalid operator key was silently accepted")
	}
	t.Setenv("QUANTUM_ASSISTANT_JOURNAL_KEY_HEX", strings.Repeat("z", 64))
	if err := ensureAssistantJournalKey(stored); err == nil {
		t.Fatal("non-hex operator key was silently accepted")
	}
	if after, err := os.ReadFile(path); err != nil || string(after) != string(data) {
		t.Fatalf("invalid key changed the persisted config: %v", err)
	}
}
