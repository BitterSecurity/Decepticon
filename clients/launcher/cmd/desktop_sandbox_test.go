package cmd

import (
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"testing"
)

func TestValidateDesktopSandboxMounts(t *testing.T) {
	good := []byte(`[{"Source":"/home/user/.decepticon/workspace/first","Destination":"/workspace"}]`)
	if err := validateDesktopSandboxMounts(good, "/home/user/.decepticon/workspace/first"); err != nil {
		t.Fatal(err)
	}
	for _, data := range [][]byte{
		[]byte(`[{"Source":"/home/user/.decepticon/workspace/second","Destination":"/workspace"}]`),
		[]byte(`[{"Source":"/home/user/.decepticon/workspace/first","Destination":"/other"}]`),
		[]byte(`not-json`),
	} {
		if err := validateDesktopSandboxMounts(data, "/home/user/.decepticon/workspace/first"); err == nil {
			t.Fatalf("accepted unsafe sandbox mounts: %s", data)
		}
	}
}

func fakeDockerInspect(t *testing.T, container, mounts string) {
	t.Helper()
	if runtime.GOOS == "windows" {
		t.Skip("the docker stub is a POSIX shell script")
	}
	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, container+".mounts"), []byte(mounts), 0o600); err != nil {
		t.Fatal(err)
	}
	script := `#!/bin/sh
[ "$1" = inspect ] || exit 0
name=""
prev=""
for arg; do
  [ "$prev" = --format ] && name=$arg
  prev=$arg
done
name=$prev
if [ ! -f '` + dir + `'/"$name.mounts" ]; then
  echo "Error response from daemon: No such container: $name" >&2
  exit 1
fi
cat '` + dir + `'/"$name.mounts"
`
	if err := os.WriteFile(filepath.Join(dir, "docker"), []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", dir+string(os.PathListSeparator)+os.Getenv("PATH"))
}

func TestAttachRecoversSandboxMountingSharedWorkspace(t *testing.T) {
	home := t.TempDir()
	shared := filepath.Join(home, "workspace")
	expected := filepath.Join(shared, "decep0")
	fakeDockerInspect(t, "decepticon-sandbox", fmt.Sprintf(`[{"Source":%q,"Destination":"/workspace"}]`, shared))

	if err := checkDesktopSandboxMount("", expected); err != nil {
		t.Fatalf("sandbox started outside the launcher on the shared workspace must be recovered, got %v", err)
	}
}
