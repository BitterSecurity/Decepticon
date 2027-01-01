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
	out, err := b.command(context.Background(), append(b.baseArgs(), "config", "--services")...).Output()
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
		out, err := b.engineCommand(context.Background(), verb).Output()
		if err != nil || strings.TrimSpace(string(out)) != "engine "+verb {
			t.Fatalf("%s dispatched to %q: %v", verb, out, err)
		}
	}
	out, err := b.command(context.Background(), "version").Output()
	if err != nil || strings.TrimSpace(string(out)) != "compose version" {
		t.Fatalf("Compose dispatched to %q: %v", out, err)
	}
}
