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

func TestPolicyRejectsLinkedParents(t *testing.T) {
	for _, action := range []string{"approvals", "lock", "policy"} {
		for _, level := range []string{"trusted", "demo"} {
			t.Run(action+"/"+level, func(t *testing.T) {
				home, other := t.TempDir(), t.TempDir()
				base := home
				if level == "demo" {
					base = TrustedStateRoot(home)
					if err := os.Mkdir(base, 0700); err != nil {
						t.Fatal(err)
					}
				}
				if err := os.Symlink(other, filepath.Join(base, level)); err != nil {
					t.Fatal(err)
				}
				var err error
				switch action {
				case "approvals":
					err = ensureTrustedApprovalsDir(home, "demo")
				case "lock":
					err = MarkTrustedStarted(home, "demo")
				case "policy":
					err = writeTrustedRoe(home, "demo", []byte("{}"), false)
				}
				if err == nil {
					t.Error("accepted a linked parent")
				}
				files, err := os.ReadDir(other)
				if err != nil || len(files) != 0 {
					t.Fatal("unexpected write outside policy directory", files, err)
				}
			})
		}
	}
}
