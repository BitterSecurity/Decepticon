package cmd

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"regexp"
	"runtime"
	"strings"
	"time"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/compose"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/infracontrol"
	containerruntime "github.com/BitterSecurity/Decepticon/clients/launcher/internal/runtime"
	"github.com/spf13/cobra"
)

// The share format does not include the detailed doctor's free-text fields.
// Only the fields in these types may be sent to support.
type doctorShareCheck struct {
	Name     string `json:"name"`
	Required bool   `json:"required"`
	OK       bool   `json:"ok"`
}

type doctorShareService struct {
	Service          string `json:"service"`
	State            string `json:"state"`
	Health           string `json:"health"`
	ImageID          string `json:"image_id,omitempty"`
	OOMKilled        *bool  `json:"oom_killed,omitempty"`
	ExitCode         *int   `json:"exit_code,omitempty"`
	MemoryLimitBytes *int64 `json:"memory_limit_bytes,omitempty"`
}

type doctorShareReport struct {
	SchemaVersion      int                  `json:"schema_version"`
	OK                 bool                 `json:"ok"`
	Platform           string               `json:"platform"`
	LauncherVersion    string               `json:"launcher_version"`
	Runtime            string               `json:"runtime"`
	RuntimeVersion     string               `json:"runtime_version"`
	ModelConfiguration string               `json:"model_configuration"`
	ProviderResponse   string               `json:"provider_response"`
	Checks             []doctorShareCheck   `json:"checks"`
	Services           []doctorShareService `json:"services"`
}

var doctorShareVersion = regexp.MustCompile(`^v?[0-9]{1,6}\.[0-9]{1,6}\.[0-9]{1,6}(?:-rc\.[0-9]{1,6})?$`)
var doctorShareImageID = regexp.MustCompile(`^(?:sha256:)?[0-9a-f]{64}$`)

func shareVersion(value string) string {
	if doctorShareVersion.MatchString(value) {
		return value
	}
	return "unknown"
}

func collectDoctorShare(ctx context.Context, report doctorReport, rt containerruntime.Runtime) doctorShareReport {
	result := doctorShareReport{
		SchemaVersion:      1,
		OK:                 report.OK,
		Platform:           runtime.GOOS + "/" + runtime.GOARCH,
		LauncherVersion:    shareVersion(version),
		Runtime:            "unknown",
		RuntimeVersion:     "unknown",
		ModelConfiguration: "unknown",
		ProviderResponse:   "not_tested",
		Checks:             make([]doctorShareCheck, 0, len(report.Checks)),
	}
	switch rt.Name {
	case "docker", "podman", "nerdctl":
		result.Runtime = rt.Name
		result.RuntimeVersion = shareVersion(rt.Version)
	}
	for _, check := range report.Checks {
		switch check.Name {
		case "runtime", "compose", "config", "auth", "langgraph", "opscontrol_socket", "opscontrol", "blue_sensor", "blue_monitor":
			result.Checks = append(result.Checks, doctorShareCheck{Name: check.Name, Required: check.Required, OK: check.OK})
		}
		if check.Name == "auth" {
			result.ModelConfiguration = "missing_or_invalid"
			if check.OK {
				result.ModelConfiguration = "present"
			}
		}
	}
	ctx, cancel := context.WithTimeout(ctx, 3*time.Second)
	defer cancel()
	services := [...]string{"langgraph", "litellm", "cli", "sandbox"}
	result.Services = make([]doctorShareService, 0, len(services))
	for _, service := range services {
		result.Services = append(result.Services, inspectDoctorShareService(ctx, rt, service))
	}
	return result
}

// Inspect only the known local stack containers and only the listed fields.
// Engine stderr is intentionally neither captured nor shown.
const doctorShareInspectFormat = `{"project":{{json (index .Config.Labels "com.docker.compose.project")}},` +
	`"podman_project":{{json (index .Config.Labels "io.podman.compose.project")}},` +
	`"image":{{json .Image}},"memory":{{json .HostConfig.Memory}},"state":{{json .State}}}`

type doctorShareInspectOutput struct{ data bytes.Buffer }

func (output *doctorShareInspectOutput) Write(p []byte) (int, error) {
	if len(p) > 32*1024-output.data.Len() {
		return 0, errors.New("container inspection exceeded its output limit")
	}
	return output.data.Write(p)
}

func inspectDoctorShareService(ctx context.Context, rt containerruntime.Runtime, service string) doctorShareService {
	result := doctorShareService{Service: service, State: "unknown", Health: "unknown"}
	bin := rt.ContainerBin()
	if bin == "" || ctx.Err() != nil {
		return result
	}
	var output doctorShareInspectOutput
	command := exec.CommandContext(ctx, bin, "inspect", "--type", "container", "--format", doctorShareInspectFormat, compose.ContainerName(service))
	command.Env = rt.Apply(os.Environ())
	command.Stdout = &output
	command.WaitDelay = time.Second
	if err := command.Run(); err != nil {
		return result
	}
	var inspected struct {
		Project       string `json:"project"`
		PodmanProject string `json:"podman_project"`
		Image         string `json:"image"`
		Memory        *int64 `json:"memory"`
		State         struct {
			Status    string
			OOMKilled *bool
			ExitCode  *int
			Health    struct{ Status string }
		}
	}
	if json.Unmarshal(output.data.Bytes(), &inspected) != nil {
		return result
	}
	project := inspected.Project
	if project == "" && rt.Name == "podman" {
		project = inspected.PodmanProject
	}
	if project == "" || project != infracontrol.ComposeProjectName() {
		return result
	}
	switch inspected.State.Status {
	case "created", "configured", "initialized", "running", "paused", "restarting", "removing", "stopping":
		result.State = inspected.State.Status
	case "exited", "stopped", "dead":
		result.State = inspected.State.Status
		if code := inspected.State.ExitCode; code != nil && *code >= 0 && *code <= 255 {
			result.ExitCode = code
		}
	}
	switch inspected.State.Health.Status {
	case "starting", "healthy", "unhealthy":
		result.Health = inspected.State.Health.Status
	}
	if doctorShareImageID.MatchString(inspected.Image) {
		result.ImageID = "sha256:" + strings.TrimPrefix(inspected.Image, "sha256:")
	}
	result.OOMKilled = inspected.State.OOMKilled
	if memory := inspected.Memory; memory != nil && *memory >= 0 {
		result.MemoryLimitBytes = memory
	}
	return result
}

func printDoctorShare(cmd *cobra.Command, report doctorReport, rt containerruntime.Runtime, asJSON bool) error {
	share := collectDoctorShare(cmd.Context(), report, rt)
	if asJSON {
		return json.NewEncoder(cmd.OutOrStdout()).Encode(share)
	}
	var preview strings.Builder
	fmt.Fprintf(&preview, "Decepticon support report (preview; nothing saved or uploaded)\nPlatform: %s\nLauncher: %s\nRuntime: %s (%s)\n", share.Platform, share.LauncherVersion, share.Runtime, share.RuntimeVersion)
	fmt.Fprintf(&preview, "Model configuration: %s; provider response: %s\n", share.ModelConfiguration, share.ProviderResponse)
	for _, check := range share.Checks {
		status := "ok"
		if !check.OK {
			status = "unavailable (optional)"
			if check.Required {
				status = "failed (required)"
			}
		}
		fmt.Fprintf(&preview, "%s: %s\n", check.Name, status)
	}
	for _, service := range share.Services {
		fmt.Fprintf(&preview, "%s container: %s; health: %s", service.Service, service.State, service.Health)
		if service.ImageID != "" {
			fmt.Fprintf(&preview, "; image ID: %s", service.ImageID)
		}
		if service.OOMKilled != nil {
			fmt.Fprintf(&preview, "; OOM killed: %t", *service.OOMKilled)
		}
		if service.ExitCode != nil {
			fmt.Fprintf(&preview, "; exit code: %d", *service.ExitCode)
		}
		if service.MemoryLimitBytes != nil {
			fmt.Fprintf(&preview, "; configured memory limit (bytes; 0 = unset): %d", *service.MemoryLimitBytes)
		}
		preview.WriteByte('\n')
	}
	_, err := io.WriteString(cmd.OutOrStdout(), preview.String())
	return err
}
