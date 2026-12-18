package cmd

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"strings"
	"time"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/compose"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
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
	ImageRelease     string `json:"image_release,omitempty"`
	ReleaseMatch     string `json:"image_release_match,omitempty"`
	ImageDigest      string `json:"image_digest,omitempty"`
	Architecture     string `json:"architecture,omitempty"`
	WorkspaceMount   string `json:"workspace_mount,omitempty"`
	OOMKilled        *bool  `json:"oom_killed,omitempty"`
	ExitCode         *int   `json:"exit_code,omitempty"`
	MemoryLimitBytes *int64 `json:"memory_limit_bytes,omitempty"`
}

type doctorShareConfig struct {
	Name   string `json:"name"`
	Status string `json:"status"`
	SHA256 string `json:"sha256,omitempty"`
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
	Config             []doctorShareConfig  `json:"config_fingerprints"`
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
	home := config.DecepticonHome()
	result.Config = []doctorShareConfig{
		fingerprintDoctorConfig(home, "docker-compose.yml"),
		fingerprintDoctorConfig(home, "config/litellm.yaml"),
	}
	ctx, cancel := context.WithTimeout(ctx, 3*time.Second)
	defer cancel()
	services := [...]string{"langgraph", "litellm", "cli", "sandbox", "time-window-resumer"}
	result.Services = make([]doctorShareService, 0, len(services))
	for _, service := range services {
		result.Services = append(result.Services, inspectDoctorShareService(ctx, rt, service))
	}
	return result
}

func fingerprintDoctorConfig(home, name string) doctorShareConfig {
	const limit = 4 << 20
	result := doctorShareConfig{Name: name, Status: "unavailable"}
	path := filepath.Join(home, name)
	info, err := os.Lstat(path)
	switch {
	case errors.Is(err, os.ErrNotExist):
		result.Status = "missing"
	case err != nil || !info.Mode().IsRegular():
		return result
	case info.Size() > limit:
		result.Status = "too_large"
	default:
		file, err := os.Open(path)
		if err != nil {
			return result
		}
		defer file.Close()
		digest := sha256.New()
		count, err := io.Copy(digest, io.LimitReader(file, limit+1))
		if err == nil && count == info.Size() {
			if after, err := os.Stat(path); err == nil && os.SameFile(info, after) &&
				after.Size() == count && after.ModTime() == info.ModTime() {
				result.Status = "observed"
				result.SHA256 = fmt.Sprintf("%x", digest.Sum(nil))
			}
		}
	}
	return result
}

// Inspect only the known local stack containers and only the listed fields.
// Engine stderr is intentionally neither captured nor shown.
const doctorShareInspectFormat = `{"project":{{json (index .Config.Labels "com.docker.compose.project")}},` +
	`"podman_project":{{json (index .Config.Labels "io.podman.compose.project")}},` +
	`"image":{{json .Image}},"image_ref":{{json .Config.Image}},` +
	`"workspace_mount":{{$mounted := false}}{{range .Mounts}}{{if eq .Destination "/workspace"}}{{$mounted = true}}{{end}}{{end}}{{json $mounted}},` +
	`"memory":{{json .HostConfig.Memory}},"state":{{json .State}}}`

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
		Project        string `json:"project"`
		PodmanProject  string `json:"podman_project"`
		Image          string `json:"image"`
		ImageRef       string `json:"image_ref"`
		WorkspaceMount *bool  `json:"workspace_mount"`
		Memory         *int64 `json:"memory"`
		State          struct {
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
	repoService := service
	if service == "time-window-resumer" {
		repoService = "langgraph"
	}
	repository := "ghcr.io/bittersecurity/decepticon-" + repoService
	if tag, ok := strings.CutPrefix(inspected.ImageRef, repository+":"); ok && shareVersion(tag) != "unknown" {
		result.ImageRelease = tag
		if installed := shareVersion(version); installed != "unknown" {
			result.ReleaseMatch = "mismatch"
			if strings.TrimPrefix(installed, "v") == strings.TrimPrefix(tag, "v") {
				result.ReleaseMatch = "match"
			}
		}
	}
	if service == "sandbox" && inspected.WorkspaceMount != nil {
		result.WorkspaceMount = "missing"
		if *inspected.WorkspaceMount {
			result.WorkspaceMount = "present_owner_not_tested"
		}
	}
	if doctorShareImageID.MatchString(inspected.Image) {
		result.ImageID = "sha256:" + strings.TrimPrefix(inspected.Image, "sha256:")
		result.Architecture, result.ImageDigest = inspectDoctorShareImage(ctx, rt, result.ImageID, repository)
	}
	result.OOMKilled = inspected.State.OOMKilled
	if memory := inspected.Memory; memory != nil && *memory >= 0 {
		result.MemoryLimitBytes = memory
	}
	return result
}

func inspectDoctorShareImage(ctx context.Context, rt containerruntime.Runtime, id, repository string) (string, string) {
	command := exec.CommandContext(ctx, rt.ContainerBin(), "inspect", "--type", "image", "--format",
		`{"architecture":{{json .Architecture}},"digests":{{json .RepoDigests}}}`, id)
	command.Env = rt.Apply(os.Environ())
	var output doctorShareInspectOutput
	command.Stdout = &output
	command.WaitDelay = time.Second
	if err := command.Run(); err != nil {
		return "", ""
	}
	var result struct {
		Architecture string   `json:"architecture"`
		Digests      []string `json:"digests"`
	}
	if json.Unmarshal(output.data.Bytes(), &result) != nil {
		return "", ""
	}
	arch := ""
	switch result.Architecture {
	case "amd64", "arm64":
		arch = result.Architecture
	}
	for _, ref := range result.Digests {
		if digest, found := strings.CutPrefix(ref, repository+"@sha256:"); found && len(digest) == 64 && doctorShareImageID.MatchString(digest) {
			return arch, "sha256:" + digest
		}
	}
	return arch, ""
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
	for _, config := range share.Config {
		fmt.Fprintf(&preview, "%s: %s", config.Name, config.Status)
		if config.SHA256 != "" {
			fmt.Fprintf(&preview, "; SHA-256: %s", config.SHA256)
		}
		preview.WriteByte('\n')
	}
	for _, service := range share.Services {
		fmt.Fprintf(&preview, "%s container: %s; health: %s", service.Service, service.State, service.Health)
		if service.ImageID != "" {
			fmt.Fprintf(&preview, "; image ID: %s", service.ImageID)
		}
		if service.ImageRelease != "" {
			fmt.Fprintf(&preview, "; image release: %s", service.ImageRelease)
			if service.ReleaseMatch != "" {
				fmt.Fprintf(&preview, " (%s with launcher)", service.ReleaseMatch)
			}
		}
		if service.ImageDigest != "" {
			fmt.Fprintf(&preview, "; registry digest: %s", service.ImageDigest)
		}
		if service.Architecture != "" {
			fmt.Fprintf(&preview, "; architecture: %s", service.Architecture)
		}
		if service.WorkspaceMount != "" {
			fmt.Fprintf(&preview, "; workspace mount: %s", service.WorkspaceMount)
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
