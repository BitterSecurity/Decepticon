package cmd

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path"
	"path/filepath"
	"runtime"
	"strings"
	"time"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/engagement"
	containerruntime "github.com/BitterSecurity/Decepticon/clients/launcher/internal/runtime"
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
		return "", fmt.Errorf("read existing mounts: %w", err)
	}
	for _, mount := range mounts {
		if mount.Destination == "/workspace" {
			return mount.Source, nil
		}
	}
	return "", nil
}

type workspaceContainer struct {
	running   bool
	workspace string
}

// inspectWorkspaceContainer returns nil when the container does not exist.
func inspectWorkspaceContainer(rt containerruntime.Runtime, name string) (*workspaceContainer, error) {
	cmd := exec.Command(rt.ContainerBin(), "inspect", "--type", "container", "--format", "{{.State.Running}} {{json .Mounts}}", name)
	cmd.Env = rt.Apply(os.Environ())
	out, err := cmd.CombinedOutput()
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

// checkStackWorkspaceMount keeps one engagement from opening a stack whose
// /workspace belongs to another. A server on the shared workspace root was
// started outside the launcher (e.g. `docker compose up -d`); when no run is
// active, Compose recreates it with the engagement binding on start.
func checkStackWorkspaceMount(env map[string]string, stackName, home, engagementName, expected string) error {
	prefix := "decepticon-"
	if stackName != "" {
		prefix += stackName + "-"
	}
	rt, err := containerruntime.Detect()
	if err != nil {
		return fmt.Errorf("inspect existing stack: %w", err)
	}
	server, err := inspectWorkspaceContainer(rt, prefix+"langgraph")
	if err != nil || server == nil {
		return err
	}
	if server.workspace == "" {
		return fmt.Errorf("workspace_mount_missing: the existing OSS langgraph has no /workspace mount")
	}
	if mountSourceMatchesWorkspace(server.workspace, expected) {
		return nil
	}
	retry := "decepticon attach " + engagementName
	shared := filepath.Join(home, "workspace")
	if !mountSourceMatchesWorkspace(server.workspace, shared) {
		return fmt.Errorf("workspace_mount_mismatch: the running langgraph mounts %s at /workspace, but engagement %s needs %s. "+
			"That workspace belongs to another engagement and stays isolated, so it is not replaced automatically; "+
			"run 'decepticon stop', then '%s'", server.workspace, engagementName, expected, retry)
	}
	startedOutside := fmt.Sprintf("the running langgraph mounts the shared workspace %s because it was started outside the launcher, but engagement %s needs %s", server.workspace, engagementName, expected)

	if server.running {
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
	ui.Warning("Recreating langgraph for engagement " + engagementName + ": " + startedOutside + ".")
	return nil
}
