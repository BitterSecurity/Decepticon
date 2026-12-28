package migrate

import (
	"os"
	"path/filepath"
	"reflect"
	"testing"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/infracontrol"
)

func TestPostgresComposeUpArgsPreserveUserOverride(t *testing.T) {
	home := t.TempDir()
	base := filepath.Join(home, "docker-compose.yml")
	env := filepath.Join(home, ".env")
	override := filepath.Join(home, "docker-compose.override.yml")
	want := []string{"compose", "-p", infracontrol.ComposeProjectName(), "-f", base, "--env-file", env, "up", "-d", "postgres"}
	if got := postgresComposeUpArgs(base, env); !reflect.DeepEqual(got, want) {
		t.Fatalf("absent override: got %q, want %q", got, want)
	}
	if err := os.WriteFile(override, []byte("services: {}\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	want = []string{"compose", "-p", infracontrol.ComposeProjectName(), "-f", base, "--env-file", env, "-f", override, "up", "-d", "postgres"}
	if got := postgresComposeUpArgs(base, env); !reflect.DeepEqual(got, want) {
		t.Fatalf("present override: got %q, want %q", got, want)
	}
	if err := os.WriteFile(override, []byte("services: [broken\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if got := postgresComposeUpArgs(base, env); !reflect.DeepEqual(got, want) {
		t.Fatalf("malformed override must reach Compose: got %q, want %q", got, want)
	}
}
