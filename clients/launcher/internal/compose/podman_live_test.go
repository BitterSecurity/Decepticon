package compose

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strconv"
	"testing"
	"time"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/runtime"
)

// Run with PODMAN_LIVE=1 on a disposable Podman host to exercise Compose up/down.
func TestLivePodmanComposeUpDown(t *testing.T) {
	if os.Getenv("PODMAN_LIVE") != "1" {
		t.Skip("requires a disposable Podman host")
	}
	t.Setenv("DECEPTICON_CONTAINER_RUNTIME", "podman")
	t.Setenv("DECEPTICON_COMPOSE_PROJECT", "decepticon-podman-"+strconv.FormatInt(time.Now().UnixNano(), 36))
	t.Setenv("DECEPTICON_STARTUP_TIMEOUT_SECONDS", "45")
	rt, err := runtime.Detect()
	if err != nil {
		t.Fatal(err)
	}
	home := t.TempDir()
	composeFile := filepath.Join(home, "compose.yml")
	if err := os.WriteFile(composeFile, []byte("services:\n  cli:\n    image: docker.io/library/busybox:1.36\n    command: [\"sh\", \"-c\", \"sleep 60\"]\n    profiles: [\"cli\"]\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	envFile := filepath.Join(home, ".env")
	if err := os.WriteFile(envFile, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	c := &Compose{Home: home, ComposeFile: composeFile, EnvFile: envFile, Runtime: rt}
	t.Cleanup(func() {
		if err := c.Down(); err != nil {
			t.Errorf("remove disposable Podman service: %v", err)
		}
	})
	if err := c.Up("cli"); err != nil {
		t.Fatal(err)
	}
	rows, err := c.PsJSON()
	if err != nil {
		t.Fatal(err)
	}
	if len(rows) != 1 {
		t.Fatalf("Compose returned %d containers, want one running cli service", len(rows))
	}
	var service struct {
		State string `json:"State"`
	}
	if err := json.Unmarshal(rows[0], &service); err != nil {
		t.Fatal(err)
	}
	if service.State != "running" {
		t.Fatalf("cli service state = %q, want running: %s", service.State, rows[0])
	}
}
