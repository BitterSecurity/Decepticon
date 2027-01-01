//go:build linux || darwin

package engagement

import (
	"os"
	"path/filepath"
	"testing"
)

func TestTrustedApprovalParentsStayPrivate(t *testing.T) {
	home := t.TempDir()
	if err := os.Mkdir(TrustedStateRoot(home), 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(TrustedStateRoot(home), 0755); err != nil {
		t.Fatal(err)
	}
	if err := ensureTrustedApprovalsDir(home, "demo"); err != nil {
		t.Fatal(err)
	}
	for _, dir := range []string{TrustedStateRoot(home), filepath.Join(TrustedStateRoot(home), "demo")} {
		info, err := os.Stat(dir)
		if err != nil {
			t.Fatal(err)
		}
		if info.Mode().Perm() != 0700 {
			t.Fatalf("expected private parent, got %o", info.Mode().Perm())
		}
	}
}

func TestTrustedApprovalLinkPreservesTargetMode(t *testing.T) {
	home, other := t.TempDir(), t.TempDir()
	parent := filepath.Join(TrustedStateRoot(home), "demo")
	if err := os.MkdirAll(parent, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(other, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(other, filepath.Join(parent, "approvals")); err != nil {
		t.Fatal(err)
	}
	if err := ensureTrustedApprovalsDir(home, "demo"); err == nil {
		t.Fatal("expected link rejection")
	}
	info, err := os.Stat(other)
	if err != nil {
		t.Fatal(err)
	}
	if info.Mode().Perm() != 0700 {
		t.Fatal("changed unrelated directory permissions")
	}
}
