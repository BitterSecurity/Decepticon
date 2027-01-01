package cmd

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/compose"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/platform"
	containerruntime "github.com/BitterSecurity/Decepticon/clients/launcher/internal/runtime"
	"github.com/spf13/cobra"
)

func TestPodmanOnlyOnboardAndStartPreflight(t *testing.T) {
	dir := t.TempDir()
	log := filepath.Join(dir, "calls")
	name := "podman"
	script := "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$PODMAN_TEST_LOG\"\ncase \"$*\" in\n  'info'*|'version'*|'compose --help'|'compose version') exit 0 ;;\n  *) exit 9 ;;\nesac\n"
	if runtime.GOOS == "windows" {
		name = "podman.cmd"
		script = "@echo off\r\necho %*>>\"%PODMAN_TEST_LOG%\"\r\nexit /b 0\r\n"
	}
	if err := os.WriteFile(filepath.Join(dir, name), []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", dir)
	t.Setenv("PODMAN_TEST_LOG", log)
	t.Setenv("DECEPTICON_CONTAINER_RUNTIME", "")

	info := platform.Detect()
	if !info.Ready() || !strings.Contains(systemCheckDescription(info), "Runtime  podman · running · compose") {
		t.Fatalf("onboard Podman status = %q, hint = %q", systemCheckDescription(info), info.RuntimeHint())
	}
	rt, err := containerruntime.Detect()
	if err != nil {
		t.Fatal(err)
	}
	if err := checkComposeVersion(context.Background(), rt.Name, func(ctx context.Context) ([]byte, error) {
		return exec.CommandContext(ctx, rt.Bin, append(rt.ComposeArgs, "version")...).CombinedOutput()
	}); err != nil {
		t.Fatal(err)
	}
	if got := compose.NewWithRuntime(rt).Runtime.Name; got != "podman" {
		t.Fatalf("startup selected %q", got)
	}
	calls, err := os.ReadFile(log)
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(string(calls), "compose version") {
		t.Fatalf("Podman Compose not probed: %s", calls)
	}

	home := t.TempDir()
	if err := os.WriteFile(filepath.Join(home, ".env"), []byte("ANTHROPIC_API_KEY=sk-ant-api03-podmanonlykeylongenough\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(home, "docker-compose.yml"), []byte("services: {}\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	t.Setenv("DECEPTICON_HOME", home)
	skipUpdate = true
	t.Cleanup(func() { skipUpdate = false })

	start := &cobra.Command{}
	start.SetContext(t.Context())
	startErr := runStartMode(start, nil, "", false)
	if startErr != nil && strings.Contains(startErr.Error(), "Docker is not installed") {
		t.Fatalf("start refused a Podman-only host: %v", startErr)
	}
	if startErr != nil && strings.Contains(startErr.Error(), "container runtime unavailable") {
		t.Fatalf("start refused a Podman-only host: %v", startErr)
	}
}
