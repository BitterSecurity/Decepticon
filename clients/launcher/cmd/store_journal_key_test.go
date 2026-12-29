package cmd

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
)

func TestStoreJournalKeyPersistsAndRejectsReplacement(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("QUANTUM_STORE_JOURNAL_KEY_HEX", "")
	path := filepath.Join(home, ".env")
	if err := os.WriteFile(path, []byte("EXISTING=keep\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	env := map[string]string{"EXISTING": "keep"}
	if err := ensureStoreJournalKey(env); err != nil {
		t.Fatal(err)
	}
	key := env["QUANTUM_STORE_JOURNAL_KEY_HEX"]
	if !config.ValidStoreJournalKey(key) || os.Getenv("QUANTUM_STORE_JOURNAL_KEY_HEX") != key {
		t.Fatal("generated Store key is not installed")
	}
	stored, err := config.LoadEnv(path)
	if err != nil || stored["QUANTUM_STORE_JOURNAL_KEY_HEX"] != key {
		t.Fatalf("Store key was not persisted: %v", err)
	}
	t.Setenv("QUANTUM_STORE_JOURNAL_KEY_HEX", "")
	if err := ensureStoreJournalKey(stored); err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(path)
	if err != nil || strings.Count(string(data), "QUANTUM_STORE_JOURNAL_KEY_HEX=") != 1 {
		t.Fatal("restart duplicated the Store key")
	}
	t.Setenv("QUANTUM_STORE_JOURNAL_KEY_HEX", "not-hex")
	if err := ensureStoreJournalKey(stored); err == nil {
		t.Fatal("invalid Store key was accepted")
	}
}
