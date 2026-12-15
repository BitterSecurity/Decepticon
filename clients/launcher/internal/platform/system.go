package platform

import (
	"fmt"
	"os"
	"os/exec"
	"runtime"
	"strings"

	containerruntime "github.com/BitterSecurity/Decepticon/clients/launcher/internal/runtime"
)

// osReleasePath is overridable in tests. The default reads the
// freedesktop.org /etc/os-release file present on every modern Linux
// distribution (Debian, Kali, Arch, BlackArch, Parrot, Raspberry Pi OS).
var osReleasePath = "/etc/os-release"

var detectRuntime = containerruntime.Detect
var composeProbe = func(rt containerruntime.Runtime) bool {
	probe := exec.Command(rt.Bin, append(append([]string{}, rt.ComposeArgs...), "version")...)
	probe.Env = rt.Apply(os.Environ())
	return probe.Run() == nil
}

// SystemInfo is a one-shot snapshot of the host environment. `decepticon
// onboard` renders it so the user can confirm — before configuring any
// credentials — that the machine they are on is actually able to run the
// container stack, on whichever OS/architecture they happen to be using.
type SystemInfo struct {
	OS               string                   // GOOS: "windows", "darwin", "linux"
	Arch             string                   // GOARCH: "amd64", "arm64", ...
	Distro           string                   // Linux distro pretty-name; "" off Linux
	IsWSL            bool                     // running inside Windows Subsystem for Linux
	Runtime          containerruntime.Runtime // selected Docker, Podman, or nerdctl engine
	RuntimeError     error                    // why no engine was selected
	ComposeAvailable bool                     // selected engine's Compose command works
}

// LinuxDistro returns the human-readable distribution name from
// /etc/os-release (PRETTY_NAME), e.g. "Kali GNU/Linux Rolling" or
// "Debian GNU/Linux 12 (bookworm)". Returns "" on non-Linux hosts or
// when the file cannot be read/parsed.
func LinuxDistro() string {
	if runtime.GOOS != "linux" {
		return ""
	}
	data, err := os.ReadFile(osReleasePath)
	if err != nil {
		return ""
	}
	for _, line := range strings.Split(string(data), "\n") {
		if v, ok := strings.CutPrefix(strings.TrimSpace(line), "PRETTY_NAME="); ok {
			return strings.Trim(v, `"`)
		}
	}
	return ""
}

// Detect probes the host environment once. The Docker checks shell out
// to the `docker` CLI; each is independently guarded so a missing binary
// or stopped daemon degrades to a false flag rather than an error.
func Detect() SystemInfo {
	si := SystemInfo{
		OS:     runtime.GOOS,
		Arch:   runtime.GOARCH,
		Distro: LinuxDistro(),
		IsWSL:  IsWSL(),
	}
	si.Runtime, si.RuntimeError = detectRuntime()
	if si.RuntimeError == nil {
		si.ComposeAvailable = composeProbe(si.Runtime)
	}
	return si
}

// OSLabel returns a friendly OS name for display.
func (si SystemInfo) OSLabel() string {
	switch si.OS {
	case "windows":
		return "Windows"
	case "darwin":
		return "macOS"
	case "linux":
		if si.Distro != "" {
			return si.Distro
		}
		return "Linux"
	default:
		return si.OS
	}
}

// Ready reports whether the host can run the Decepticon stack right now
// (a usable engine and its Compose command are available).
func (si SystemInfo) Ready() bool {
	return si.RuntimeError == nil && si.Runtime.Bin != "" && si.ComposeAvailable
}

// RuntimeHint explains why the selected container engine cannot run Compose.
func (si SystemInfo) RuntimeHint() string {
	if si.Ready() {
		return ""
	}
	if si.RuntimeError != nil {
		if _, dockerErr := exec.LookPath("docker"); dockerErr == nil {
			if _, podmanErr := exec.LookPath("podman"); podmanErr != nil {
				if si.OS == "linux" && !si.IsWSL {
					return "Docker is installed but the daemon is not running — start it with: sudo systemctl start docker"
				}
				return "Docker is installed but not running — start Docker Desktop, then re-run onboarding."
			}
		}
		return fmt.Sprintf("Container runtime unavailable: %v. Install or start Docker, Podman, or nerdctl.", si.RuntimeError)
	}
	if si.Runtime.Bin == "" {
		switch si.OS {
		case "windows":
			return "Install Docker Desktop or Podman Desktop to run Decepticon."
		case "darwin":
			return "Install Docker Desktop or Podman Desktop to run Decepticon."
		default:
			return "Install Docker Engine, Podman, or nerdctl to run Decepticon."
		}
	}
	if !si.ComposeAvailable {
		if si.Runtime.Name == "docker" {
			return "Docker Compose v2 is missing — install the compose plugin: https://docs.docker.com/compose/install/"
		}
		if si.Runtime.Name == "podman" {
			return "Podman Compose is unavailable — install a Compose provider or podman-compose."
		}
		return fmt.Sprintf("%s Compose is unavailable — install or enable its Compose provider.", si.Runtime.Name)
	}
	return ""
}
