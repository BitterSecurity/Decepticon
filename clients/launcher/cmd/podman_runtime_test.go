package cmd

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/platform"
	"github.com/spf13/cobra"
)

func TestPodmanOnlyHostOnboardAndStartDoNotRequireDocker(t *testing.T) {
	dir := t.TempDir()
	log := filepath.Join(dir, "calls")
	script := "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$PODMAN_TEST_LOG\"\ncase \"$*\" in\n  info*|version*|compose\\ --help|compose\\ version) exit 0 ;;\n  *) exit 9 ;;\nesac\n"
	if err := os.WriteFile(filepath.Join(dir, "podman"), []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", dir)
	t.Setenv("PODMAN_TEST_LOG", log)
	t.Setenv("DECEPTICON_CONTAINER_RUNTIME", "")

	info := platform.Detect()
	if !info.Ready() {
		t.Fatalf("Podman-only host reported not ready: %+v hint=%q", info, info.DockerHint())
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
	err := runStartMode(start, nil, "", false)
	if err != nil && strings.Contains(err.Error(), "Docker is not installed") {
		t.Fatalf("start refused a Podman-only host: %v", err)
	}
}
