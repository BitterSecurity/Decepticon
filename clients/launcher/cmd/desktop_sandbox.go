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
	normalize := func(value string) string {
		value = strings.ToLower(strings.ReplaceAll(value, "\\", "/"))
		for _, prefix := range []string{"/run/desktop/mnt/host", "/host_mnt"} {
			if strings.HasPrefix(value, prefix+"/") {
				value = strings.TrimPrefix(value, prefix)
			}
		}
		if len(value) >= 2 && value[1] == ':' {
			value = "/" + value[:1] + value[2:]
		}
		return filepath.Clean(value)
	}
	return normalize(source) == normalize(expected)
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
			return fmt.Errorf("workspace_mount_mismatch: the existing OSS sandbox mount does not match the selected engagement; inspect the selected stack before attaching")
		}
	}
	return fmt.Errorf("workspace_mount_missing: the existing OSS sandbox has no /workspace mount")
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
