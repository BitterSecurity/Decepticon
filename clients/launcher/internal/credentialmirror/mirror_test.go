package credentialmirror

import (
	"encoding/json"
	"os"
	"path/filepath"
	"testing"
	"time"
)

func TestHostAtomicReplacementIsPublishedAndUnselectedPathsStayPrivate(t *testing.T) {
	home := t.TempDir()
	cliDir := t.TempDir()
	selected := filepath.Join(cliDir, "auth.json")
	other := filepath.Join(cliDir, "unselected.json")
	if err := os.WriteFile(selected, []byte(`{"tokens":{"access_token":"one"}}`), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(other, []byte(`{"secret":"unselected"}`), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := Prepare(home, "", selected); err != nil {
		t.Fatal(err)
	}
	first := readEnvelope(t, filepath.Join(SourceDir(home, "codex"), "current.json"))
	if first.Missing || first.Digest == "" || string(first.Payload) != `{"tokens":{"access_token":"one"}}` {
		t.Fatalf("unexpected first publication: missing=%t digest=%q", first.Missing, first.Digest)
	}
	replacement := filepath.Join(cliDir, "next.json")
	if err := os.WriteFile(replacement, []byte(`{"tokens":{"access_token":"two"}}`), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Rename(replacement, selected); err != nil {
		t.Fatal(err)
	}
	if err := Sync(home); err != nil {
		t.Fatal(err)
	}
	second := readEnvelope(t, filepath.Join(SourceDir(home, "codex"), "current.json"))
	if second.Digest == first.Digest || string(second.Payload) != `{"tokens":{"access_token":"two"}}` {
		t.Fatal("atomic replacement was not published")
	}
	entries, err := os.ReadDir(SourceDir(home, "codex"))
	if err != nil || len(entries) != 1 || entries[0].Name() != "current.json" {
		t.Fatalf("source directory contains unexpected files: %v, %v", entries, err)
	}
	if err := os.Remove(selected); err != nil {
		t.Fatal(err)
	}
	if err := Sync(home); err != nil {
		t.Fatal(err)
	}
	missing := readEnvelope(t, filepath.Join(SourceDir(home, "codex"), "current.json"))
	if !missing.Missing || len(missing.Payload) != 0 {
		t.Fatal("deleted host source must invalidate published token")
	}
	if err := os.Symlink(other, selected); err == nil {
		if err := Sync(home); err == nil {
			t.Fatal("host symlink replacement was published")
		}
		if current := readEnvelope(t, filepath.Join(SourceDir(home, "codex"), "current.json")); !current.Missing {
			t.Fatal("rejected host replacement kept a usable old token")
		}
	}
}

func TestRejectsNonRegularSelectedSource(t *testing.T) {
	home := t.TempDir()
	if err := Prepare(home, home, ""); err == nil {
		t.Fatal("directory was accepted as a selected credential")
	}
	target := filepath.Join(t.TempDir(), "target.json")
	if err := os.WriteFile(target, []byte(`{}`), 0o600); err != nil {
		t.Fatal(err)
	}
	link := filepath.Join(t.TempDir(), "auth.json")
	if err := os.Symlink(target, link); err != nil {
		t.Skipf("symlinks unavailable: %v", err)
	}
	if err := Prepare(home, "", link); err == nil {
		t.Fatal("symlink was accepted as a selected credential")
	}
}

func TestWaitForHeartbeatRequiresRunningPublisher(t *testing.T) {
	home := t.TempDir()
	if err := Prepare(home, "", ""); err != nil {
		t.Fatal(err)
	}
	if err := WaitForHeartbeat(home, "codex", 250*time.Millisecond); err == nil {
		t.Fatal("initial snapshot was mistaken for a running publisher")
	}
	done := make(chan error, 1)
	go func() {
		time.Sleep(100 * time.Millisecond)
		done <- Sync(home)
	}()
	if err := WaitForHeartbeat(home, "codex", time.Second); err != nil {
		t.Fatal(err)
	}
	if err := <-done; err != nil {
		t.Fatal(err)
	}
}

func TestDifferentStacksHaveSeparateCredentialState(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_STACK_NAME", "alpha")
	first := Root(home)
	t.Setenv("DECEPTICON_STACK_NAME", "beta")
	second := Root(home)
	if first == second || filepath.Dir(first) != filepath.Dir(second) {
		t.Fatalf("stack state collided: %q, %q", first, second)
	}
}

func readEnvelope(t *testing.T, path string) envelope {
	t.Helper()
	body, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	var value envelope
	if err := json.Unmarshal(body, &value); err != nil {
		t.Fatal(err)
	}
	return value
}
