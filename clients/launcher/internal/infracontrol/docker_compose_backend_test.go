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

func TestUserComposeOverrideFile(t *testing.T) {
	home := t.TempDir()
	base := filepath.Join(home, "docker-compose.yml")
	override := filepath.Join(home, "docker-compose.override.yml")

	if got, ok := UserComposeOverrideFile(""); ok || got != "" {
		t.Errorf("empty compose file = %q, %v; want omitted", got, ok)
	}
	if got, ok := UserComposeOverrideFile(override); ok || got != "" {
		t.Errorf("override as base = %q, %v; want omitted (no self-duplication)", got, ok)
	}
	if got, ok := UserComposeOverrideFile(override + "/."); ok || got != "" {
		t.Errorf("uncleaned override as base = %q, %v; want omitted (no self-duplication)", got, ok)
	}
	if got, ok := UserComposeOverrideFile(base); ok || got != "" {
		t.Errorf("absent override = %q, %v; want omitted", got, ok)
	}

	// Dangling symlink: present but broken must fail loud via compose,
	// not silently drop the user's override.
	if err := os.Symlink(filepath.Join(home, "missing.yml"), override); err != nil {
		t.Fatal(err)
	}
	if got, ok := UserComposeOverrideFile(base); !ok || got != override {
		t.Errorf("dangling symlink = %q, %v; want %q, true", got, ok, override)
	}
	if err := os.Remove(override); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(override, []byte("services: {}\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if got, ok := UserComposeOverrideFile(base); !ok || got != override {
		t.Errorf("regular override = %q, %v; want %q, true", got, ok, override)
	}

	// Invalid content: the helper must not parse-and-drop it. It is
	// passed to compose, which errors loudly on the bad YAML instead
	// of booting without the user's settings.
	if err := os.WriteFile(override, []byte("services: [unclosed\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if got, ok := UserComposeOverrideFile(base); !ok || got != override {
		t.Errorf("invalid-content override = %q, %v; want %q, true (compose must see and reject it)", got, ok, override)
	}
	if err := os.Remove(override); err != nil {
		t.Fatal(err)
	}

	// Directory at the override path: same fail-loud pass-through.
	if err := os.Mkdir(override, 0o700); err != nil {
		t.Fatal(err)
	}
	if got, ok := UserComposeOverrideFile(base); !ok || got != override {
		t.Errorf("directory override = %q, %v; want %q, true", got, ok, override)
	}
}
