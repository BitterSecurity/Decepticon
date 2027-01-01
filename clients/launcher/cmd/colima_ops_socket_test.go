package cmd

import (
	"net"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
)

const darwinUnixPathMax = 103

func shortUnixSocketPath(t *testing.T) string {
	t.Helper()
	dir, err := os.MkdirTemp("", "ops-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.RemoveAll(dir); err != nil {
			t.Errorf("remove socket dir: %v", err)
		}
	})
	path := filepath.Join(dir, "ops.sock")
	if runtime.GOOS == "darwin" && len(path) > darwinUnixPathMax {
		t.Fatalf("socket path %q is %d bytes; Darwin sockaddr_un allows %d", path, len(path), darwinUnixPathMax)
	}
	return path
}

func writeFakeDocker(t *testing.T, dir, bodyPOSIX, bodyWindows string) {
	t.Helper()
	if runtime.GOOS == "windows" {
		if err := os.WriteFile(filepath.Join(dir, "docker.bat"), []byte(bodyWindows), 0o755); err != nil {
			t.Fatal(err)
		}
		return
	}
	if err := os.WriteFile(filepath.Join(dir, "docker"), []byte(bodyPOSIX), 0o755); err != nil {
		t.Fatal(err)
	}
}

func TestColimaHomeSocketStopsStart(t *testing.T) {
	err := colimaOpsSocketError(
		"darwin",
		"unix:///Users/op/.colima/default/docker.sock",
		"/Users/op/.decepticon/run/ops.sock",
		"/Users/op",
	)
	if err == nil {
		t.Fatal("Colima virtiofs home socket must stop start with a clear error")
	}
	for _, want := range []string{
		"opscontrol_socket_unmountable:",
		"/Users/op/.decepticon/run/ops.sock",
		"DECEPTICON_OPSCONTROL_RUN_DIR",
		"/var/run/decepticon-ops.sock",
	} {
		if !strings.Contains(err.Error(), want) {
			t.Fatalf("error %q does not mention %q", err, want)
		}
	}
}

func TestColimaAllowsSocketOutsideHomeShare(t *testing.T) {
	if err := colimaOpsSocketError(
		"darwin",
		"unix:///Users/op/.colima/default/docker.sock",
		"/Users/Shared/decepticon-run/ops.sock",
		"/Users/op",
	); err != nil {
		t.Fatalf("a socket outside the home share must still be bind-mounted, got %v", err)
	}
}

func TestLinuxDockerNeverStopsForColimaHomeSocket(t *testing.T) {
	if err := colimaOpsSocketError(
		"linux",
		"unix:///var/run/docker.sock",
		"/home/op/.decepticon/run/ops.sock",
		"/home/op",
	); err != nil {
		t.Fatalf("Linux Docker must keep the opscontrol bind mount, got %v", err)
	}
}

func TestBindProbeUnsupportedOnWindows(t *testing.T) {
	if bindProbeSupported("windows") {
		t.Fatal("Windows start must not run the Unix-socket bind probe")
	}
	if !bindProbeSupported("linux") || !bindProbeSupported("darwin") {
		t.Fatal("Linux and Darwin engines must keep the bind probe")
	}
}

func TestRequireBindableOpsSocketKeepsLinuxSocket(t *testing.T) {
	path := shortUnixSocketPath(t)
	ln, err := net.Listen("unix", path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := ln.Close(); err != nil {
			t.Errorf("close probe socket: %v", err)
		}
	})
	if runtime.GOOS != "linux" {
		return
	}
	if err := requireBindableOpsSocket(path); err != nil {
		t.Fatalf("this Linux Docker host must bind-mount the opscontrol socket, got %v", err)
	}
}

func TestProbeOpsSocketBindRejectsUnmountableSocket(t *testing.T) {
	if !bindProbeSupported(runtime.GOOS) {
		if err := probeOpsSocketBind("/Users/op/.decepticon/run/ops.sock"); err != nil {
			t.Fatalf("Windows start must skip the bind probe, got %v", err)
		}
		return
	}
	if os.Getenv("PATH") == "" {
		t.Fatal("PATH is required")
	}
	dir := t.TempDir()
	writeFakeDocker(t, dir, `#!/bin/sh
if [ "$1" = images ]; then
  echo localimage
  exit 0
fi
if [ "$1" = create ]; then
  echo "error while creating mount source path: mkdir: operation not supported" >&2
  exit 1
fi
if [ "$1" = rm ]; then
  echo "Error: No such container: $3" >&2
  exit 1
fi
exit 0
`, `@echo off
if "%1"=="images" (
  echo localimage
  exit /b 0
)
if "%1"=="create" (
  echo error while creating mount source path: mkdir: operation not supported 1>&2
  exit /b 1
)
if "%1"=="rm" (
  echo Error: No such container: %3 1>&2
  exit /b 1
)
exit /b 0
`)
	t.Setenv("PATH", dir+string(os.PathListSeparator)+os.Getenv("PATH"))
	err := probeOpsSocketBind("/Users/op/.decepticon/run/ops.sock")
	if err == nil {
		t.Fatal("an unmountable socket must fail the bind probe")
	}
	if !strings.Contains(err.Error(), "operation not supported") {
		t.Fatalf("probe error %q does not include the daemon failure", err)
	}
}

func TestProbeOpsSocketBindDoesNotPullAlpine(t *testing.T) {
	if !bindProbeSupported(runtime.GOOS) {
		return
	}
	dir := t.TempDir()
	writeFakeDocker(t, dir, `#!/bin/sh
if [ "$1" = images ]; then
  exit 0
fi
echo "docker should not pull or create when no local image exists: $*" >&2
exit 1
`, `@echo off
if "%1"=="images" exit /b 0
echo docker should not pull or create when no local image exists: %* 1>&2
exit /b 1
`)
	t.Setenv("PATH", dir+string(os.PathListSeparator)+os.Getenv("PATH"))
	if err := probeOpsSocketBind("/tmp/ops.sock"); err != nil {
		t.Fatalf("missing local image must skip the bind probe without pulling alpine, got %v", err)
	}
}

func TestProbeCleanupOnlyRemovesItsOwnContainer(t *testing.T) {
	if !bindProbeSupported(runtime.GOOS) {
		t.Skip("no socket probe")
	}
	id := strings.Repeat("a", 64)
	for _, tc := range []struct {
		name, output, want string
	}{
		{"failed", "", ""},
		{"malformed", "unrelated-container", ""},
		{"created", id, "rm " + id},
	} {
		t.Run(tc.name, func(t *testing.T) {
			dir := t.TempDir()
			log := filepath.Join(dir, "removed")
			t.Setenv("REMOVALS", log)
			t.Setenv("CREATED", tc.output)
			writeFakeDocker(t, dir, `#!/bin/sh
case "$1" in
  images) echo localimage ;;
  create) [ -n "$CREATED" ] || exit 1
          echo "fixture warning" >&2
          echo "$CREATED" ;;
  rm) echo "$*" >> "$REMOVALS" ;;
  *) exit 1 ;;
esac
`, "")
			t.Setenv("PATH", dir)
			err := probeOpsSocketBind("/fixture/ops.sock")
			if (err == nil) != (tc.want != "") {
				t.Fatalf("unexpected probe result: %v", err)
			}
			raw, err := os.ReadFile(log)
			if err != nil && !os.IsNotExist(err) {
				t.Fatal(err)
			}
			if got := strings.TrimSpace(string(raw)); got != tc.want {
				t.Fatalf("cleanup = %q, want %q", got, tc.want)
			}
		})
	}
}
