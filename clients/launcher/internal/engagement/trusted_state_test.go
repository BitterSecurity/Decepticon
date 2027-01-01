package engagement

import (
	"bytes"
	"os"
	"path/filepath"
	"testing"
	"time"
)

func TestCreateDirectEngagementWritesTrustedRoE(t *testing.T) {
	home := t.TempDir()
	slug := "trusted-direct"
	lists, err := buildScopeLists([]string{"a.example.com"}, nil)
	if err != nil {
		t.Fatal(err)
	}
	choice, err := createDirectEngagement(home, slug, lists, time.Date(2026, 12, 28, 0, 0, 0, 0, time.UTC))
	if err != nil {
		t.Fatalf("createDirectEngagement: %v", err)
	}
	workspaceBytes, err := os.ReadFile(filepath.Join(choice.WorkspacePath, "plan", "roe.json"))
	if err != nil {
		t.Fatalf("read workspace roe: %v", err)
	}
	trustedBytes, err := os.ReadFile(filepath.Join(TrustedStateRoot(home), slug, "roe.json"))
	if err != nil {
		t.Fatalf("read trusted roe: %v", err)
	}
	if !bytes.Equal(workspaceBytes, trustedBytes) {
		t.Fatal("trusted RoE does not match the workspace copy")
	}
}

func TestSyncTrustedRoeRestoresTamperedWorkspaceCopy(t *testing.T) {
	home := t.TempDir()
	slug := "trusted-sync"
	lists, err := buildScopeLists([]string{"a.example.com"}, nil)
	if err != nil {
		t.Fatal(err)
	}
	choice, err := createDirectEngagement(home, slug, lists, time.Now())
	if err != nil {
		t.Fatal(err)
	}
	workspaceRoe := filepath.Join(choice.WorkspacePath, "plan", "roe.json")
	if err := os.WriteFile(workspaceRoe, []byte(`{"machine_enforcement":{"in_scope":["evil.test"]}}`), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := SyncTrustedRoe(home, slug, choice.WorkspacePath); err != nil {
		t.Fatalf("SyncTrustedRoe: %v", err)
	}
	got, err := os.ReadFile(workspaceRoe)
	if err != nil {
		t.Fatal(err)
	}
	want, err := os.ReadFile(filepath.Join(TrustedStateRoot(home), slug, "roe.json"))
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(got, want) {
		t.Fatal("workspace RoE was not restored from trusted bytes")
	}
}

func TestLegacyWorkspaceRoeRequiresApproval(t *testing.T) {
	home := t.TempDir()
	slug := "legacy-scope"
	workspace := filepath.Join(home, "workspace", slug)
	if err := os.MkdirAll(filepath.Join(workspace, "plan"), 0o700); err != nil {
		t.Fatal(err)
	}
	raw := []byte(`{"machine_enforcement":{"in_scope":["legacy.test"]}}`)
	if err := os.WriteFile(filepath.Join(workspace, "plan", "roe.json"), raw, 0o600); err != nil {
		t.Fatal(err)
	}
	digest, err := LegacyRoeDigest(home, slug, workspace)
	if err != nil {
		t.Fatal(err)
	}
	if digest == "" {
		t.Fatal("legacy digest missing")
	}
	if err := SyncTrustedRoe(home, slug, workspace); err == nil {
		t.Fatal("legacy workspace RoE was promoted without approval")
	}
	if err := ApproveLegacyRoe(home, slug, workspace, digest); err != nil {
		t.Fatal(err)
	}
	if err := SyncTrustedRoe(home, slug, workspace); err != nil {
		t.Fatal(err)
	}
}
