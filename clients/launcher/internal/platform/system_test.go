package platform

import (
	"errors"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	containerruntime "github.com/BitterSecurity/Decepticon/clients/launcher/internal/runtime"
)

func TestComposeProbeUsesSelectedPodmanSocket(t *testing.T) {
	name := "podman-compose"
	script := "#!/bin/sh\n[ \"$DOCKER_HOST\" = 'unix:///tmp/podman-test.sock' ]\n"
	if runtime.GOOS == "windows" {
		name = "podman-compose.cmd"
		script = "@echo off\r\nif \"%DOCKER_HOST%\"==\"unix:///tmp/podman-test.sock\" (exit /b 0) else (exit /b 1)\r\n"
	}
	bin := filepath.Join(t.TempDir(), name)
	if err := os.WriteFile(bin, []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	if !composeProbe(containerruntime.Runtime{
		Name: "podman", Bin: bin, DockerHost: "unix:///tmp/podman-test.sock",
	}) {
		t.Fatal("Compose provider did not receive the selected Podman socket")
	}
}

func TestLinuxDistroParsesPrettyName(t *testing.T) {
	if runtime.GOOS != "linux" {
		t.Skip("Linux only")
	}
	path := filepath.Join(t.TempDir(), "os-release")
	if err := os.WriteFile(path, []byte("PRETTY_NAME=\"Kali GNU/Linux Rolling\"\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	old := osReleasePath
	osReleasePath = path
	defer func() { osReleasePath = old }()
	if got := LinuxDistro(); got != "Kali GNU/Linux Rolling" {
		t.Fatalf("distro = %q", got)
	}
}

func TestDetectUsesSelectedPodmanRuntime(t *testing.T) {
	oldDetect, oldCompose := detectRuntime, composeProbe
	defer func() { detectRuntime, composeProbe = oldDetect, oldCompose }()
	selected := containerruntime.Runtime{Name: "podman", Bin: "/usr/bin/podman", ComposeArgs: []string{"compose"}}
	detectRuntime = func() (containerruntime.Runtime, error) { return selected, nil }
	composeProbe = func(rt containerruntime.Runtime) bool {
		if rt.Name != selected.Name || rt.Bin != selected.Bin {
			t.Fatalf("Compose probed %q, selected %q", rt.Name, selected.Name)
		}
		return true
	}
	got := Detect()
	if !got.Ready() || got.Runtime.Name != "podman" || got.RuntimeHint() != "" {
		t.Fatalf("Podman-only host reported unavailable: %+v, hint=%q", got, got.RuntimeHint())
	}
}

func TestDetectReportsSelectedRuntimeComposeFailure(t *testing.T) {
	oldDetect, oldCompose := detectRuntime, composeProbe
	defer func() { detectRuntime, composeProbe = oldDetect, oldCompose }()
	detectRuntime = func() (containerruntime.Runtime, error) {
		return containerruntime.Runtime{Name: "podman", Bin: "/usr/bin/podman"}, nil
	}
	composeProbe = func(containerruntime.Runtime) bool { return false }
	got := Detect()
	if got.Ready() || !strings.Contains(got.RuntimeHint(), "Podman Compose") {
		t.Fatalf("missing Podman Compose not reported: %+v, hint=%q", got, got.RuntimeHint())
	}
}

func TestDetectReportsRuntimeFailure(t *testing.T) {
	t.Setenv("PATH", t.TempDir())
	old := detectRuntime
	defer func() { detectRuntime = old }()
	detectRuntime = func() (containerruntime.Runtime, error) { return containerruntime.Runtime{}, errors.New("no engine") }
	got := Detect()
	if got.Ready() || !strings.Contains(got.RuntimeHint(), "no engine") {
		t.Fatalf("missing runtime not reported: %+v, hint=%q", got, got.RuntimeHint())
	}
}

func TestOSLabel(t *testing.T) {
	cases := map[string]SystemInfo{
		"Windows":                {OS: "windows"},
		"macOS":                  {OS: "darwin"},
		"Linux":                  {OS: "linux"},
		"Kali GNU/Linux Rolling": {OS: "linux", Distro: "Kali GNU/Linux Rolling"},
	}
	for want, si := range cases {
		if got := si.OSLabel(); got != want {
			t.Errorf("label = %q, want %q", got, want)
		}
	}
}
