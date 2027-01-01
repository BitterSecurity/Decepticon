package cmd

import (
	"net"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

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

func TestRequireBindableOpsSocketKeepsLinuxSocket(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "ops.sock")
	ln, err := net.Listen("unix", path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := ln.Close(); err != nil {
			t.Errorf("close probe socket: %v", err)
		}
	})
	if err := requireBindableOpsSocket(path); err != nil {
		t.Fatalf("this Linux Docker host must bind-mount the opscontrol socket, got %v", err)
	}
}

func TestProbeOpsSocketBindRejectsUnmountableSocket(t *testing.T) {
	if os.Getenv("PATH") == "" {
		t.Fatal("PATH is required")
	}
	dir := t.TempDir()
	script := `#!/bin/sh
if [ "$1" = images ]; then
  echo alpine:3.20
  exit 0
fi
if [ "$1" = create ]; then
  echo "error while creating mount source path '$4': mkdir: operation not supported" >&2
  exit 1
fi
if [ "$1" = rm ]; then
  echo "Error: No such container: $3" >&2
  exit 1
fi
exit 0
`
	if err := os.WriteFile(filepath.Join(dir, "docker"), []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", dir+string(os.PathListSeparator)+os.Getenv("PATH"))
	err := probeOpsSocketBind("/Users/op/.decepticon/run/ops.sock")
	if err == nil {
		t.Fatal("an unmountable socket must fail the bind probe")
	}
	if !strings.Contains(err.Error(), "operation not supported") {
		t.Fatalf("probe error %q does not include the daemon failure", err)
	}
}
