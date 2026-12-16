package cmd

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestRejectManagedWork(t *testing.T) {
	home := t.TempDir()
	slug := "work-123"
	workspace := filepath.Join(home, "workspace", slug)
	if err := os.MkdirAll(workspace, 0700); err != nil {
		t.Fatal(err)
	}
	if err := rejectManagedWork(home, slug, workspace); err != nil {
		t.Fatal(err)
	}
	state := filepath.Join(home, "state", "engagements", slug)
	if err := os.MkdirAll(state, 0700); err != nil {
		t.Fatal(err)
	}
	if err := rejectManagedWork(home, slug, workspace); err == nil || !strings.Contains(err.Error(), "desktop app") {
		t.Fatalf("managed state should block launcher: %v", err)
	}
	if err := os.RemoveAll(state); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(workspace, ".decepticon-work.json"), []byte("{}"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := rejectManagedWork(home, slug, workspace); err == nil {
		t.Fatal("workspace marker should block launcher")
	}
}
