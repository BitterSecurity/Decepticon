package cmd

import (
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"

	containerruntime "github.com/BitterSecurity/Decepticon/clients/launcher/internal/runtime"
)

type dockerMount struct {
	Source      string `json:"Source"`
	Destination string `json:"Destination"`
}

func mountSourceMatchesWorkspace(source, expected string) bool {
	if runtime.GOOS != "windows" {
		return filepath.Clean(source) == filepath.Clean(expected)
	}
	return normalizeWindowsMountPath(source) == normalizeWindowsMountPath(expected)
}

func normalizeWindowsMountPath(value string) string {
	value = strings.ToLower(strings.ReplaceAll(value, "\\", "/"))
	for _, prefix := range []string{"/run/desktop/mnt/host", "/host_mnt"} {
		if strings.HasPrefix(value, prefix+"/") {
			value = strings.TrimPrefix(value, prefix)
		}
	}
	// Docker Desktop reports bind-mount sources either as native Windows
	// paths (C:\Users\...) or as WSL paths
	// (/run/desktop/mnt/host/c/Users/...). Strip the drive colon from
	// both shapes so the two forms normalize to the same path.
	value = strings.ReplaceAll(value, ":", "")
	return filepath.Clean(value)
}

func validateDesktopSandboxMounts(data []byte, expected string) error {
	var mounts []dockerMount
	if err := json.Unmarshal(data, &mounts); err != nil {
		return fmt.Errorf("read existing sandbox mounts: %w", err)
	}
	for _, mount := range mounts {
		if mount.Destination == "/workspace" {
			if mountSourceMatchesWorkspace(mount.Source, expected) {
				return nil
			}
			return fmt.Errorf("the OSS sandbox is attached to another engagement; stop it before opening this one in Desktop")
		}
	}
	return fmt.Errorf("the existing OSS sandbox has no engagement workspace mount")
}

func checkDesktopSandboxMount(stackName, expected string) error {
	container := "decepticon"
	if stackName != "" {
		container += "-" + stackName
	}
	container += "-sandbox"
	rt, err := containerruntime.Detect()
	if err != nil {
		return fmt.Errorf("inspect existing sandbox: %w", err)
	}
	cmd := exec.Command(rt.ContainerBin(), "inspect", "--type", "container", "--format", "{{json .Mounts}}", container)
	cmd.Env = rt.Apply(os.Environ())
	out, err := cmd.CombinedOutput()
	if err != nil {
		if strings.Contains(string(out), "No such object") || strings.Contains(string(out), "No such container") {
			return nil
		}
		return fmt.Errorf("inspect existing sandbox: %s", strings.TrimSpace(string(out)))
	}
	return validateDesktopSandboxMounts(out, expected)
}
