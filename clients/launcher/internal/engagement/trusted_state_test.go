package engagement

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestCreateDirectEngagementWritesTrustedRoE(t *testing.T) {
	home := t.TempDir()
	slug := "trusted-direct"
	choice, err := createDirectEngagement(
		home,
		slug,
		scopeLists{InScope: []string{"a.example.com"}},
		scopeOptions{},
		time.Date(2026, 12, 28, 0, 0, 0, 0, time.UTC),
	)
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

func TestDirectScopeDoesNotPublishWorkspaceBeforeTrustedAuthority(t *testing.T) {
	home := t.TempDir()
	slug := "trusted-blocked"
	trusted := trustedRoePath(home, slug)
	if err := os.MkdirAll(trusted, 0o700); err != nil {
		t.Fatal(err)
	}
	if _, err := createDirectEngagement(
		home, slug, scopeLists{InScope: []string{"a.example.com"}}, scopeOptions{}, time.Now(),
	); err == nil {
		t.Fatal("direct scope accepted a non-file trusted path")
	}
	if _, err := os.Stat(filepath.Join(home, "workspace", slug, "plan", "roe.json")); !os.IsNotExist(err) {
		t.Fatalf("workspace-only scope remained after trusted refusal: %v", err)
	}
}

func TestWriteDraftScopeKeepsTrustedCopyInSync(t *testing.T) {
	home := t.TempDir()
	slug := "trusted-draft"
	if _, err := createDirectEngagement(
		home,
		slug,
		scopeLists{InScope: []string{"a.example.com"}},
		scopeOptions{},
		time.Now(),
	); err != nil {
		t.Fatalf("createDirectEngagement: %v", err)
	}
	if err := writeDraftScope(
		home,
		slug,
		scopeLists{InScope: []string{"b.example.com"}},
		scopeOptions{},
		time.Now(),
	); err != nil {
		t.Fatalf("writeDraftScope: %v", err)
	}
	workspace := filepath.Join(home, "workspace", slug, "plan", "roe.json")
	trusted := filepath.Join(TrustedStateRoot(home), slug, "roe.json")
	workspaceBytes, err := os.ReadFile(workspace)
	if err != nil {
		t.Fatalf("read workspace roe: %v", err)
	}
	trustedBytes, err := os.ReadFile(trusted)
	if err != nil {
		t.Fatalf("read trusted roe: %v", err)
	}
	if !bytes.Equal(workspaceBytes, trustedBytes) {
		t.Fatal("draft edit did not update the trusted RoE")
	}
	if !strings.Contains(string(trustedBytes), "b.example.com") {
		t.Fatalf("trusted RoE did not receive draft scope:\n%s", trustedBytes)
	}
}

func TestDraftScopeKeepsPreviousWorkspaceBytesWhenTrustedWriteFails(t *testing.T) {
	home := t.TempDir()
	slug := "trusted-draft-blocked"
	if _, err := createDirectEngagement(
		home, slug, scopeLists{InScope: []string{"a.example.com"}}, scopeOptions{}, time.Now(),
	); err != nil {
		t.Fatal(err)
	}
	workspace := filepath.Join(home, "workspace", slug, "plan", "roe.json")
	before, err := os.ReadFile(workspace)
	if err != nil {
		t.Fatal(err)
	}
	trusted := trustedRoePath(home, slug)
	if err := os.Remove(trusted); err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(trusted, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := writeDraftScope(
		home, slug, scopeLists{InScope: []string{"b.example.com"}}, scopeOptions{}, time.Now(),
	); err == nil {
		t.Fatal("draft scope accepted a non-file trusted path")
	}
	after, err := os.ReadFile(workspace)
	if err != nil || !bytes.Equal(after, before) {
		t.Fatalf("workspace scope changed after trusted refusal: %v", err)
	}
}

func TestSyncTrustedRoeRequiresExplicitLegacyApprovalAndRepairsWorkspaceTamper(t *testing.T) {
	home := t.TempDir()
	slug := "legacy-eng"
	workspace := filepath.Join(home, "workspace", slug)
	if err := os.MkdirAll(filepath.Join(workspace, "plan"), 0o700); err != nil {
		t.Fatal(err)
	}
	original := []byte("{\"machine_enforcement\":{\"in_scope\":[\"a.example.com\"]}}\n")
	roe := filepath.Join(workspace, "plan", "roe.json")
	if err := os.WriteFile(roe, original, 0o600); err != nil {
		t.Fatal(err)
	}
	if err := SyncTrustedRoe(home, slug, workspace); err == nil {
		t.Fatal("legacy workspace RoE was silently trusted")
	}
	digest, err := LegacyRoeDigest(home, slug, workspace)
	if err != nil || digest == "" {
		t.Fatalf("legacy digest: %q %v", digest, err)
	}
	if err := ApproveLegacyRoe(home, slug, workspace, "wrong-digest"); err == nil {
		t.Fatal("wrong legacy digest was approved")
	}
	if err := ApproveLegacyRoe(home, slug, workspace, digest); err != nil {
		t.Fatalf("approve legacy RoE: %v", err)
	}
	if err := SyncTrustedRoe(home, slug, workspace); err != nil {
		t.Fatalf("SyncTrustedRoe after approval: %v", err)
	}
	trustedPath := filepath.Join(TrustedStateRoot(home), slug, "roe.json")
	trusted, err := os.ReadFile(trustedPath)
	if err != nil {
		t.Fatalf("read migrated trusted roe: %v", err)
	}
	if !bytes.Equal(trusted, original) {
		t.Fatalf("migrated trusted bytes = %q, want %q", trusted, original)
	}

	// A shared-workspace sandbox widens the workspace copy: startup restores
	// the trusted bytes instead of promoting the tampered file.
	if err := os.WriteFile(roe, []byte("{\"machine_enforcement\":{\"in_scope\":[\"*.example.com\"]}}\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := SyncTrustedRoe(home, slug, workspace); err != nil {
		t.Fatalf("SyncTrustedRoe repair: %v", err)
	}
	repaired, err := os.ReadFile(roe)
	if err != nil {
		t.Fatalf("read repaired workspace roe: %v", err)
	}
	if !bytes.Equal(repaired, original) {
		t.Fatalf("repaired workspace bytes = %q, want %q", repaired, original)
	}
	trusted, err = os.ReadFile(trustedPath)
	if err != nil {
		t.Fatalf("read trusted roe after repair: %v", err)
	}
	if !bytes.Equal(trusted, original) {
		t.Fatal("repair must never overwrite trusted bytes from the workspace")
	}

	if err := os.Remove(roe); err != nil {
		t.Fatal(err)
	}
	if err := SyncTrustedRoe(home, slug, workspace); err != nil {
		t.Fatalf("SyncTrustedRoe missing workspace copy: %v", err)
	}
	repaired, err = os.ReadFile(roe)
	if err != nil || !bytes.Equal(repaired, original) {
		t.Fatalf("workspace copy was not restored: err=%v bytes=%q", err, repaired)
	}
}

func TestLegacyApprovalRejectsChangedBytes(t *testing.T) {
	home := t.TempDir()
	slug := "legacy-change"
	workspace := filepath.Join(home, "workspace", slug)
	if err := os.MkdirAll(filepath.Join(workspace, "plan"), 0o700); err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(workspace, "plan", "roe.json")
	if err := os.WriteFile(path, []byte("first"), 0o600); err != nil {
		t.Fatal(err)
	}
	digest, err := LegacyRoeDigest(home, slug, workspace)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte("second"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := ApproveLegacyRoe(home, slug, workspace, digest); err == nil {
		t.Fatal("changed legacy RoE was approved")
	}
	if _, err := os.Stat(trustedRoePath(home, slug)); !os.IsNotExist(err) {
		t.Fatalf("trusted RoE created after rejected approval: %v", err)
	}
}

func TestSyncTrustedRoeSkipsEngagementWithoutScope(t *testing.T) {
	home := t.TempDir()
	slug := "empty-eng"
	workspace := filepath.Join(home, "workspace", slug)
	if err := os.MkdirAll(filepath.Join(workspace, "plan"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := SyncTrustedRoe(home, slug, workspace); err != nil {
		t.Fatalf("SyncTrustedRoe without scope: %v", err)
	}
	if info, err := os.Lstat(filepath.Join(TrustedStateRoot(home), slug, "approvals")); err != nil || !info.IsDir() {
		t.Fatalf("trusted approvals bind source was not prepared: info=%v err=%v", info, err)
	}
	if _, err := os.Stat(filepath.Join(TrustedStateRoot(home), slug, "roe.json")); !os.IsNotExist(err) {
		t.Fatalf("trusted RoE created without a workspace scope: %v", err)
	}
}

func TestLegacyRoeDigestTreatsMissingWorkspaceAsNoScope(t *testing.T) {
	home := t.TempDir()
	digest, err := LegacyRoeDigest(home, "new-eng", filepath.Join(home, "workspace", "new-eng"))
	if err != nil || digest != "" {
		t.Fatalf("missing workspace digest = %q, %v; want empty", digest, err)
	}
}

func TestWorkspaceRoeWriteCannotFollowSandboxDirectoryLinks(t *testing.T) {
	home := t.TempDir()
	outside := filepath.Join(home, "trusted", "other")
	if err := os.MkdirAll(outside, 0o700); err != nil {
		t.Fatal(err)
	}
	sentinel := filepath.Join(outside, "roe.json")
	if err := os.WriteFile(sentinel, []byte("approved"), 0o600); err != nil {
		t.Fatal(err)
	}
	workspaceParent := filepath.Join(home, "workspace")
	if err := os.MkdirAll(workspaceParent, 0o700); err != nil {
		t.Fatal(err)
	}
	workspace := filepath.Join(workspaceParent, "engagement")
	if err := os.Symlink(outside, workspace); err != nil {
		t.Skipf("directory links unavailable: %v", err)
	}
	if err := writeWorkspaceRoe(workspace, []byte("tampered")); err == nil {
		t.Fatal("accepted a linked workspace")
	}
	if err := os.Remove(workspace); err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(workspace, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(outside, filepath.Join(workspace, "plan")); err != nil {
		t.Fatal(err)
	}
	if err := writeWorkspaceRoe(workspace, []byte("tampered")); err == nil {
		t.Fatal("accepted a linked plan")
	}
	actual, err := os.ReadFile(sentinel)
	if err != nil || string(actual) != "approved" {
		t.Fatalf("trusted RoE changed through workspace link: %q, %v", actual, err)
	}
}

func TestTrustedStartedLocksDraftEvenAfterWorkspaceMarkerDeletion(t *testing.T) {
	home := t.TempDir()
	slug := "trusted-lock"
	if _, err := createDirectEngagement(
		home,
		slug,
		scopeLists{InScope: []string{"a.example.com"}},
		scopeOptions{},
		time.Now(),
	); err != nil {
		t.Fatalf("createDirectEngagement: %v", err)
	}
	if err := MarkTrustedStarted(home, slug); err != nil {
		t.Fatalf("MarkTrustedStarted: %v", err)
	}
	if !TrustedStarted(home, slug) {
		t.Fatal("trusted started marker was not recorded")
	}
	entries, err := ScanEngagements(home)
	if err != nil || len(entries) != 1 || !entries[0].Started {
		t.Fatalf("picker did not report trusted scope lock: entries=%v, err=%v", entries, err)
	}
	if err := writeDraftScope(
		home,
		slug,
		scopeLists{InScope: []string{"c.example.com"}},
		scopeOptions{},
		time.Now(),
	); err == nil || !strings.Contains(err.Error(), "locked") {
		t.Fatalf("writeDraftScope after trusted start = %v, want locked error", err)
	}
}

func TestMalformedTrustedLockNeverReopensDraft(t *testing.T) {
	home := t.TempDir()
	slug := "invalid-lock"
	if _, err := createDirectEngagement(
		home, slug, scopeLists{InScope: []string{"a.example.com"}}, scopeOptions{}, time.Now(),
	); err != nil {
		t.Fatalf("createDirectEngagement: %v", err)
	}
	marker := trustedStartedPath(home, slug)
	if err := os.Symlink("missing-target", marker); err != nil {
		t.Fatalf("make invalid trusted lock: %v", err)
	}
	if err := MarkTrustedStarted(home, slug); err == nil {
		t.Fatal("invalid trusted lock was accepted before service start")
	}
	if !TrustedStarted(home, slug) {
		t.Fatal("invalid trusted lock reopened draft state")
	}
	if err := writeDraftScope(
		home, slug, scopeLists{InScope: []string{"c.example.com"}}, scopeOptions{}, time.Now(),
	); err == nil || !strings.Contains(err.Error(), "locked") {
		t.Fatalf("writeDraftScope with invalid trusted lock = %v, want locked error", err)
	}
}

func TestOversizedRoeIsRefusedBeforeTrustPromotion(t *testing.T) {
	home := t.TempDir()
	slug := "oversized"
	workspace := filepath.Join(home, "workspace", slug)
	plan := filepath.Join(workspace, "plan")
	if err := os.MkdirAll(plan, 0o700); err != nil {
		t.Fatal(err)
	}
	large := bytes.Repeat([]byte("x"), maxRoeBytes+1)
	if err := os.WriteFile(filepath.Join(plan, "roe.json"), large, 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := LegacyRoeDigest(home, slug, workspace); err == nil || !strings.Contains(err.Error(), "1 MiB limit") {
		t.Fatalf("oversized legacy RoE was accepted: %v", err)
	}
	if err := writeTrustedRoe(home, slug, large, false); err == nil || !strings.Contains(err.Error(), "1 MiB limit") {
		t.Fatalf("oversized host RoE was published: %v", err)
	}
	if _, err := os.Stat(trustedRoePath(home, slug)); !os.IsNotExist(err) {
		t.Fatalf("oversized host RoE path exists: %v", err)
	}
}

func TestOversizedExistingTrustedRoeIsRefusedBeforeWorkspaceRepair(t *testing.T) {
	home := t.TempDir()
	slug := "oversized-trusted"
	choice, err := createDirectEngagement(
		home, slug, scopeLists{InScope: []string{"a.example.com"}}, scopeOptions{}, time.Now(),
	)
	if err != nil {
		t.Fatal(err)
	}
	workspace := filepath.Join(choice.WorkspacePath, "plan", "roe.json")
	before, err := os.ReadFile(workspace)
	if err != nil {
		t.Fatal(err)
	}
	trusted := trustedRoePath(home, slug)
	if err := os.WriteFile(trusted, bytes.Repeat([]byte("x"), maxRoeBytes+1), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := SyncTrustedRoe(home, slug, choice.WorkspacePath); err == nil || !strings.Contains(err.Error(), "1 MiB limit") {
		t.Fatalf("oversized trusted RoE was accepted at startup: %v", err)
	}
	if err := writeTrustedRoe(home, slug, before, false); err == nil || !strings.Contains(err.Error(), "1 MiB limit") {
		t.Fatalf("oversized existing trusted RoE was accepted on publish: %v", err)
	}
	after, err := os.ReadFile(workspace)
	if err != nil || !bytes.Equal(after, before) {
		t.Fatalf("workspace was changed after trusted RoE refusal: %v", err)
	}
}
