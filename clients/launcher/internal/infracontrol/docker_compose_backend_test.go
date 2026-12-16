package infracontrol

import (
	"context"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	containerruntime "github.com/BitterSecurity/Decepticon/clients/launcher/internal/runtime"
)

func TestPodmanBackendUsesSelectedBinaryAndComposePrefix(t *testing.T) {
	dir := t.TempDir()
	name := "podman"
	script := "#!/bin/sh\nprintf '%s\\n' \"$*\"\n"
	if runtime.GOOS == "windows" {
		name = "podman.cmd"
		script = "@echo off\r\necho %*\r\n"
	}
	bin := filepath.Join(dir, name)
	if err := os.WriteFile(bin, []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	b := &DockerComposeBackend{
		ComposeFile: filepath.Join(dir, "compose.yml"),
		EnvFile:     filepath.Join(dir, ".env"),
		Runtime:     containerruntime.Runtime{Name: "podman", Bin: bin, ComposeArgs: []string{"compose"}},
	}
	cmd, err := b.command(context.Background(), append(b.baseArgs(), "config", "--services")...)
	if err != nil {
		t.Fatal(err)
	}
	out, err := cmd.Output()
	if err != nil {
		t.Fatal(err)
	}
	if !strings.HasPrefix(string(out), "compose -p ") || !strings.Contains(string(out), " config --services") {
		t.Fatalf("Podman command = %q", out)
	}
}

func TestPodmanComposeWrapperUsesEngineForDirectCommands(t *testing.T) {
	dir := t.TempDir()
	ext := ""
	if runtime.GOOS == "windows" {
		ext = ".cmd"
	}
	engine := filepath.Join(dir, "podman"+ext)
	compose := filepath.Join(dir, "podman-compose"+ext)
	for path, label := range map[string]string{engine: "engine", compose: "compose"} {
		script := "#!/bin/sh\nprintf '" + label + " %s\\n' \"$*\"\n"
		if runtime.GOOS == "windows" {
			script = "@echo off\r\necho " + label + " %*\r\n"
		}
		if err := os.WriteFile(path, []byte(script), 0o755); err != nil {
			t.Fatal(err)
		}
	}
	b := &DockerComposeBackend{Runtime: containerruntime.Runtime{Name: "podman", Bin: compose, EngineBin: engine}}
	for _, verb := range []string{"ps", "stop", "rm", "inspect"} {
		cmd, err := b.engineCommand(context.Background(), verb)
		if err != nil {
			t.Fatal(err)
		}
		out, err := cmd.Output()
		if err != nil || strings.TrimSpace(string(out)) != "engine "+verb {
			t.Fatalf("%s dispatched to %q: %v", verb, out, err)
		}
	}
	cmd, err := b.command(context.Background(), "version")
	if err != nil {
		t.Fatal(err)
	}
	out, err := cmd.Output()
	if err != nil || strings.TrimSpace(string(out)) != "compose version" {
		t.Fatalf("Compose dispatched to %q: %v", out, err)
	}
}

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
