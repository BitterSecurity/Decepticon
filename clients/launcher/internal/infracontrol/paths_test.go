package infracontrol

import (
	"os"
	"path/filepath"
	"runtime"
	"testing"
)

func TestRunDirCanUseLinuxFilesystemWhenSharedHomeCannotHostSockets(t *testing.T) {
	home := t.TempDir()
	run := filepath.Join(t.TempDir(), "run")
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("DECEPTICON_STACK_NAME", "desktopqa")
	t.Setenv("DECEPTICON_OPSCONTROL_RUN_DIR", run)
	if got := HostSocketPath(); got != filepath.Join(run, "ops.desktopqa.sock") {
		t.Fatalf("socket path = %q", got)
	}
	if got := PIDFilePath(); got != filepath.Join(run, "opscontrol.desktopqa.pid") {
		t.Fatalf("PID path = %q", got)
	}
	if err := EnsureRunDir(); err != nil {
		t.Fatal(err)
	}
	if info, err := os.Stat(run); err != nil || !info.IsDir() {
		t.Fatalf("run directory was not created: %v", err)
	} else if runtime.GOOS != "windows" && info.Mode().Perm() != 0o700 {
		t.Fatalf("run directory mode = %o, want 0700", info.Mode().Perm())
	}
	t.Setenv("DECEPTICON_OPSCONTROL_RUN_DIR", "relative-path")
	if got := HostSocketPath(); got != filepath.Join(home, "run", "ops.desktopqa.sock") {
		t.Fatalf("relative override was accepted: %q", got)
	}
}

func TestEnsureRunDirTightensWorldTraversableDirectory(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX directory modes are not enforced on Windows")
	}
	home := t.TempDir()
	run := filepath.Join(home, "run")
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("DECEPTICON_OPSCONTROL_RUN_DIR", "")
	if err := os.Mkdir(run, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(run, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := EnsureRunDir(); err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(run)
	if err != nil {
		t.Fatal(err)
	}
	if info.Mode().Perm() != 0o700 {
		t.Fatalf("run directory mode = %o, want 0700", info.Mode().Perm())
	}
}
