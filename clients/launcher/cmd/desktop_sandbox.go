package cmd

import (
	"context"
	"encoding/json"
	"fmt"
	"os/exec"
	"path"
	"path/filepath"
	"runtime"
	"strings"
	"time"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/engagement"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/ui"
)

type dockerMount struct {
	Source      string `json:"Source"`
	Destination string `json:"Destination"`
}

func mountSourceMatchesWorkspace(source, expected string) bool {
	return mountSourceMatchesWorkspaceFor(runtime.GOOS, source, expected)
}

func mountSourceMatchesWorkspaceFor(goos, source, expected string) bool {
	if goos != "windows" {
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
		return path.Clean(value)
	}
	return normalize(source) == normalize(expected)
}

// workspaceMountSource returns the host source bound at /workspace, or ""
// when the container has no such mount.
func workspaceMountSource(data []byte) (string, error) {
	var mounts []dockerMount
	if err := json.Unmarshal(data, &mounts); err != nil {
		return "", fmt.Errorf("read existing sandbox mounts: %w", err)
	}
	for _, mount := range mounts {
		if mount.Destination == "/workspace" {
			return mount.Source, nil
		}
	}
	return "", nil
}

func validateDesktopSandboxMounts(data []byte, expected string) error {
	source, err := workspaceMountSource(data)
	if err != nil {
		return err
	}
	if source == "" {
		return fmt.Errorf("the existing OSS sandbox has no engagement workspace mount")
	}
	if mountSourceMatchesWorkspace(source, expected) {
		return nil
	}
	return fmt.Errorf("the OSS sandbox is attached to another engagement; stop it before opening this one in Desktop")
}

type workspaceContainer struct {
	running   bool
	workspace string
}

// inspectWorkspaceContainer returns nil when the container does not exist.
// 2.2.x attach already inspected with docker; this tree has no ContainerBin.
func inspectWorkspaceContainer(name string) (*workspaceContainer, error) {
	out, err := exec.Command("docker", "inspect", "--type", "container", "--format", "{{.State.Running}} {{json .Mounts}}", name).CombinedOutput()
	if err != nil {
		if strings.Contains(string(out), "No such object") || strings.Contains(string(out), "No such container") {
			return nil, nil
		}
		return nil, fmt.Errorf("inspect %s: %s", name, strings.TrimSpace(string(out)))
	}
	running, mounts, _ := strings.Cut(strings.TrimSpace(string(out)), " ")
	workspace, err := workspaceMountSource([]byte(mounts))
	if err != nil {
		return nil, err
	}
	return &workspaceContainer{running: running == "true", workspace: workspace}, nil
}

// checkDesktopSandboxMount keeps one engagement from opening a stack whose
// /workspace belongs to another. A sandbox on the shared workspace root was
// started outside the launcher (e.g. `docker compose up -d sandbox`); when no
// run is active, Compose recreates it with the engagement binding on start.
func checkDesktopSandboxMount(env map[string]string, stackName, home, engagementName, expected string) error {
	prefix := "decepticon-"
	if stackName != "" {
		prefix += stackName + "-"
	}
	sandbox, err := inspectWorkspaceContainer(prefix + "sandbox")
	if err != nil || sandbox == nil {
		return err
	}
	if sandbox.workspace == "" {
		return fmt.Errorf("workspace_mount_missing: the existing OSS sandbox has no /workspace mount")
	}
	if mountSourceMatchesWorkspace(sandbox.workspace, expected) {
		return nil
	}
	retry := "decepticon attach " + engagementName
	isolated := func(service, source string) error {
		return fmt.Errorf("workspace_mount_mismatch: the running %s mounts %s at /workspace, but engagement %s needs %s. "+
			"That workspace belongs to another engagement and stays isolated, so it is not replaced automatically; "+
			"run 'decepticon stop', then '%s'", service, source, engagementName, expected, retry)
	}
	shared := filepath.Join(home, "workspace")
	if !mountSourceMatchesWorkspace(sandbox.workspace, shared) {
		return isolated("sandbox", sandbox.workspace)
	}
	startedOutside := fmt.Sprintf("the running sandbox mounts the shared workspace %s because it was started outside the launcher, but engagement %s needs %s", sandbox.workspace, engagementName, expected)

	langgraph, err := inspectWorkspaceContainer(prefix + "langgraph")
	if err != nil {
		return err
	}
	if langgraph != nil {
		if langgraph.workspace != "" && !mountSourceMatchesWorkspace(langgraph.workspace, shared) && !mountSourceMatchesWorkspace(langgraph.workspace, expected) {
			return isolated("langgraph", langgraph.workspace)
		}
		if langgraph.running {
			ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
			defer cancel()
			thread, err := engagement.FindBusyThread(ctx, engagement.DefaultLogsClient(), langgraphBaseURL(env))
			if err != nil {
				return fmt.Errorf("workspace_mount_mismatch: %s. Recreating it could interrupt a run, and LangGraph could not confirm that none is active (%v); run 'decepticon stop', then '%s'", startedOutside, err, retry)
			}
			if thread != "" {
				return fmt.Errorf("workspace_mount_mismatch: %s. Recreating it now would interrupt the active run on thread %s; let it finish or run 'decepticon cancel %s', then '%s'", startedOutside, thread, thread, retry)
			}
		}
	}
	ui.Warning("Recreating the sandbox for engagement " + engagementName + ": " + startedOutside + ".")
	return nil
}
