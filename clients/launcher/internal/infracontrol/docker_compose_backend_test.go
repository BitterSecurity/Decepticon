package infracontrol

import (
	"os"
	"path/filepath"
	"testing"
)

func TestDockerComposeBackendBaseArgs_UserOverride(t *testing.T) {
	home := t.TempDir()
	extra := filepath.Join(home, "docker-compose.opscontrol.yml")
	b := &DockerComposeBackend{
		ComposeFile: filepath.Join(home, "docker-compose.yml"),
		EnvFile:     filepath.Join(home, ".env"),
		ExtraFiles:  []string{extra},
	}
	userOverride := filepath.Join(home, "docker-compose.override.yml")

	for _, arg := range b.baseArgs() {
		if arg == userOverride {
			t.Fatalf("baseArgs included absent user override: %v", b.baseArgs())
		}
	}

	if err := os.WriteFile(userOverride, []byte("services: {}\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	args := b.baseArgs()
	index := func(path string) int {
		for i, arg := range args {
			if arg == path {
				return i
			}
		}
		return -1
	}
	base, user, extraIdx := index(b.ComposeFile), index(userOverride), index(extra)
	if user < 0 {
		t.Fatalf("baseArgs omitted existing user override %q: %v", userOverride, args)
	}
	if !(base < user && user < extraIdx) {
		t.Fatalf("merge order = base %d, user %d, extra %d; want base < user < extra in %v", base, user, extraIdx, args)
	}
	if args[user-1] != "-f" {
		t.Fatalf("user override not passed with -f: %v", args)
	}
}
