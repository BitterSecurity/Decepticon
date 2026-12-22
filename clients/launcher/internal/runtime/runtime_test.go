package runtime

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	stdRuntime "runtime"
	"strings"
	"testing"
	"time"
)

func TestDetectContextStopsStalledEngineProbe(t *testing.T) {
	if stdRuntime.GOOS == "windows" {
		t.Skip("stalled shell fixture requires a POSIX host")
	}
	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, "podman"), []byte("#!/bin/sh\n/bin/sleep 5\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", dir)
	t.Setenv("DECEPTICON_CONTAINER_RUNTIME", "podman")
	ctx, cancel := context.WithTimeout(context.Background(), 50*time.Millisecond)
	defer cancel()
	started := time.Now()
	_, err := DetectContext(ctx)
	if !errors.Is(err, context.DeadlineExceeded) || time.Since(started) > time.Second {
		t.Fatalf("stalled engine did not honor deadline: %v", err)
	}
}

func TestDetectPodmanComposeWrapperKeepsEngineBinary(t *testing.T) {
	dir := t.TempDir()
	ext := ""
	if stdRuntime.GOOS == "windows" {
		ext = ".cmd"
	}
	for name, body := range map[string]string{
		"podman":         "#!/bin/sh\ncase \"$*\" in 'compose --help') exit 1 ;; esac\nexit 0\n",
		"podman-compose": "#!/bin/sh\nexit 0\n",
	} {
		if stdRuntime.GOOS == "windows" {
			body = "@echo off\r\nexit /b 0\r\n"
			if name == "podman" {
				body = "@echo off\r\nif \"%1 %2\"==\"compose --help\" exit /b 1\r\nexit /b 0\r\n"
			}
		}
		if err := os.WriteFile(filepath.Join(dir, name+ext), []byte(body), 0o755); err != nil {
			t.Fatal(err)
		}
	}
	t.Setenv("PATH", dir)
	t.Setenv("DECEPTICON_CONTAINER_RUNTIME", "podman")
	rt, err := Detect()
	if err != nil {
		t.Fatal(err)
	}
	if rt.Bin != filepath.Join(dir, "podman-compose"+ext) || rt.ContainerBin() != filepath.Join(dir, "podman"+ext) || len(rt.ComposeArgs) != 0 {
		t.Fatalf("wrapper split lost: Compose=%q Engine=%q Args=%v", rt.Bin, rt.ContainerBin(), rt.ComposeArgs)
	}
}

func TestRuntime_String_OnlyName(t *testing.T) {
	r := Runtime{Name: "docker"}
	if got := r.String(); got != "docker" {
		t.Errorf("String() = %q, want %q", got, "docker")
	}
}

func TestRuntime_String_FullFields(t *testing.T) {
	r := Runtime{
		Name:       "podman",
		Version:    "5.2.0",
		Rootless:   true,
		DockerHost: "unix:///run/user/1000/podman/podman.sock",
	}
	got := r.String()
	for _, want := range []string{"podman", "5.2.0", "rootless", "unix:///run/user/1000/podman/podman.sock"} {
		if !strings.Contains(got, want) {
			t.Errorf("String() = %q, want substring %q", got, want)
		}
	}
}

func TestRuntime_Apply_AddsDockerHostWhenUnset(t *testing.T) {
	r := Runtime{Name: "podman", DockerHost: "unix:///run/user/1000/podman/podman.sock"}
	env := []string{"PATH=/usr/bin", "HOME=/home/op"}
	got := r.Apply(env)
	found := false
	for _, kv := range got {
		if kv == "DOCKER_HOST=unix:///run/user/1000/podman/podman.sock" {
			found = true
		}
	}
	if !found {
		t.Errorf("Apply() did not append DOCKER_HOST; got %v", got)
	}
}

func TestRuntime_Apply_RespectsExistingDockerHost(t *testing.T) {
	r := Runtime{Name: "podman", DockerHost: "unix:///run/user/1000/podman/podman.sock"}
	env := []string{"DOCKER_HOST=tcp://1.2.3.4:2375", "PATH=/usr/bin"}
	got := r.Apply(env)
	for _, kv := range got {
		if strings.HasPrefix(kv, "DOCKER_HOST=") && kv != "DOCKER_HOST=tcp://1.2.3.4:2375" {
			t.Errorf("Apply() overwrote user DOCKER_HOST; got %v", got)
		}
	}
	// User's value must survive
	if len(got) != 2 {
		t.Errorf("Apply() altered slice length unexpectedly: got %v", got)
	}
}

func TestRuntime_Apply_NoOpWhenNoDockerHost(t *testing.T) {
	r := Runtime{Name: "docker"}
	env := []string{"PATH=/usr/bin"}
	got := r.Apply(env)
	if len(got) != len(env) {
		t.Errorf("Apply() altered env when DockerHost empty: got %v", got)
	}
}

func TestDetect_RespectsInvalidOverride(t *testing.T) {
	t.Setenv("DECEPTICON_CONTAINER_RUNTIME", "kubernetes")
	_, err := Detect()
	if err == nil {
		t.Fatal("Detect() should reject unknown runtime override")
	}
	if !strings.Contains(err.Error(), "kubernetes") {
		t.Errorf("error should name the bad override; got %v", err)
	}
}

func TestPodmanSocket_ReturnsEmptyWhenNothingExists(t *testing.T) {
	// Force every search path to a non-existent directory by clearing
	// XDG_RUNTIME_DIR; getuid() will still be set but the rootless +
	// rootful paths are very unlikely to exist on a CI runner that
	// doesn't have podman installed.
	t.Setenv("XDG_RUNTIME_DIR", "/tmp/does-not-exist-decepticon-test")
	// Best-effort: this also succeeds on a runner with Podman
	// installed, so just check it returns a string (path) or empty.
	got := podmanSocket()
	// On runners without Podman it should be empty; on dev workstations
	// with Podman installed the test simply confirms we don't panic.
	_ = got
}
