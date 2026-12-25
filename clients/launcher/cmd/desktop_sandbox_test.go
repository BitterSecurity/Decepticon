package cmd

import (
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
)

func TestValidateDesktopSandboxMounts(t *testing.T) {
	good := []byte(`[{"Source":"/home/user/.decepticon/workspace/first","Destination":"/workspace"}]`)
	if err := validateDesktopSandboxMounts(good, "/home/user/.decepticon/workspace/first"); err != nil {
		t.Fatal(err)
	}
	for _, test := range []struct{ mounts, reason string }{
		{`[{"Source":"/home/user/.decepticon/workspace/second","Destination":"/workspace"}]`, "workspace_mount_mismatch"},
		{`[{"Source":"/home/user/.decepticon/workspace/first","Destination":"/other"}]`, "workspace_mount_missing"},
		{`not-json`, "read existing sandbox mounts"},
	} {
		err := validateDesktopSandboxMounts([]byte(test.mounts), "/home/user/.decepticon/workspace/first")
		if err == nil || !strings.HasPrefix(err.Error(), test.reason+":") {
			t.Fatalf("expected %s for %s, got %v", test.reason, test.mounts, err)
		}
	}
}

type fakeContainer struct {
	workspace string
	running   bool
}

// fakeDocker puts a docker stub on PATH that answers `info` and serves
// `inspect` from the given containers; any other name is reported missing.
func fakeDocker(t *testing.T, containers map[string]fakeContainer) {
	t.Helper()
	if runtime.GOOS == "windows" {
		t.Skip("the docker stub is a POSIX shell script")
	}
	dir := t.TempDir()
	for name, container := range containers {
		mounts := fmt.Sprintf(`[{"Source":%q,"Destination":"/workspace"}]`, container.workspace)
		if err := os.WriteFile(filepath.Join(dir, name+".mounts"), []byte(mounts), 0o600); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(dir, name+".running"), []byte(fmt.Sprint(container.running)), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	script := `#!/bin/sh
[ "$1" = inspect ] || exit 0
format=""
prev=""
for arg; do
  [ "$prev" = --format ] && format=$arg
  prev=$arg
done
name=$prev
if [ ! -f '` + dir + `'/"$name.mounts" ]; then
  echo "Error response from daemon: No such container: $name" >&2
  exit 1
fi
case "$format" in
  '{{.State.Running}}'*) printf '%s ' "$(cat '` + dir + `'/"$name.running")" ;;
esac
cat '` + dir + `'/"$name.mounts"
`
	if err := os.WriteFile(filepath.Join(dir, "docker"), []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", dir+string(os.PathListSeparator)+os.Getenv("PATH"))
	t.Setenv("DECEPTICON_CONTAINER_RUNTIME", "docker")
}

func TestAttachRecoversSandboxMountingSharedWorkspace(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	expected := filepath.Join(home, "workspace", "decep0")
	fakeDocker(t, map[string]fakeContainer{
		"decepticon-sandbox": {workspace: filepath.Join(home, "workspace"), running: true},
	})

	if err := checkDesktopSandboxMount("", expected); err != nil {
		t.Fatalf("a sandbox started outside the launcher must be recreated for the engagement, got %v", err)
	}
}

func TestAttachRefusesSandboxOfAnotherEngagement(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	expected := filepath.Join(home, "workspace", "decep0")
	other := filepath.Join(home, "workspace", "other")
	fakeDocker(t, map[string]fakeContainer{
		"decepticon-sandbox": {workspace: other, running: true},
	})

	err := checkDesktopSandboxMount("", expected)
	if err == nil || !strings.HasPrefix(err.Error(), "workspace_mount_mismatch:") {
		t.Fatalf("expected workspace_mount_mismatch, got %v", err)
	}
	for _, want := range []string{other, expected, "decepticon stop", "decepticon attach decep0"} {
		if !strings.Contains(err.Error(), want) {
			t.Fatalf("error %q does not mention %q", err, want)
		}
	}
}
