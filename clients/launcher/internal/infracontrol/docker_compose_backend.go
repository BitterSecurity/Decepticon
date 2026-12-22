package infracontrol

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"
	"sync"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
	containerruntime "github.com/BitterSecurity/Decepticon/clients/launcher/internal/runtime"
)

// DockerComposeBackend shells out to `docker compose` to fulfill the
// Backend Protocol. ADR-0006 §5' chose shell-out over the docker SDK
// so profile resolution (depends_on chains, healthchecks, wait
// semantics) stays in upstream compose. This keeps a non-trivial
// resolver out of our codebase.
type DockerComposeBackend struct {
	// ComposeFile + EnvFile + (optional) extra files combine into the
	// `-f`/`--env-file` prefix every compose call uses. Defaults from
	// $DECEPTICON_HOME.
	ComposeFile string
	EnvFile     string
	ExtraFiles  []string
	// WaitTimeoutSeconds caps the `--wait` flag on `up`. ADR-0006
	// notes BHCE cold-start is ~30s; we default to 180s to absorb
	// goose migrations and dawgs index build.
	WaitTimeoutSeconds    int
	Runtime               containerruntime.Runtime
	probeBHCEInstallation func(context.Context) (bool, error)
	runBHCEQuery          func(context.Context, []string, string) ([]byte, error)
	runs                  sync.Map
}

// NewDockerComposeBackend constructs a backend with the launcher's
// standard $DECEPTICON_HOME paths.
func NewDockerComposeBackend() (*DockerComposeBackend, error) {
	rt, err := containerruntime.Detect()
	if err != nil {
		return nil, fmt.Errorf("select container runtime: %w", err)
	}
	home := config.DecepticonHome()
	return &DockerComposeBackend{
		ComposeFile:        filepath.Join(home, "docker-compose.yml"),
		EnvFile:            filepath.Join(home, ".env"),
		WaitTimeoutSeconds: 180,
		Runtime:            rt,
	}, nil
}

func (b *DockerComposeBackend) Name() string { return "docker-compose" }

// UserComposeOverrideFile returns the documented user override next to
// the base compose file ($DECEPTICON_HOME/docker-compose.override.yml)
// when it exists. Passing an explicit `-f` disables Compose's own
// override auto-discovery, so callers must list the file themselves or
// user settings (for example sandbox network isolation) are silently
// ignored. Shared by the launcher and this daemon so both merge the
// same file in the same position.
func UserComposeOverrideFile(composeFile string) (string, bool) {
	composeFile = filepath.Clean(strings.TrimSpace(composeFile))
	if composeFile == "." || filepath.Base(composeFile) == "docker-compose.override.yml" {
		return "", false
	}
	// Resolve relative paths so the override path handed to compose is
	// unambiguous for this process.
	if abs, err := filepath.Abs(composeFile); err == nil {
		composeFile = abs
	}
	override := filepath.Join(filepath.Dir(composeFile), "docker-compose.override.yml")
	if _, err := os.Lstat(override); err != nil {
		if os.IsNotExist(err) {
			return "", false
		}
		// Present but unreadable: pass it through so compose fails
		// loudly instead of silently dropping user settings.
		return override, true
	}
	// A dangling symlink, directory or other non-regular file at the
	// override path is also passed through: compose errors on it,
	// which beats silently booting without the user's override.
	return override, true
}

// baseArgs returns the shared prefix for every compose call. The
// `-p PROJECT` flag is explicit and shares the value with the
// launcher's compose.baseArgs() through ComposeProjectName(), so both
// sides own the same compose project — that guarantees the daemon
// can adopt containers the launcher already created (and vice versa)
// instead of getting a "container_name already in use" conflict from
// docker when the two project names accidentally drift apart.
func (b *DockerComposeBackend) baseArgs() []string {
	args := append(append([]string{}, b.Runtime.ComposeArgs...),
		"-p", ComposeProjectName(),
		"-f", b.ComposeFile,
		"--env-file", b.EnvFile,
	)
	// User override merges over the base file; ExtraFiles (daemon
	// overlays such as opscontrol) stay last so launcher scalar/map invariants
	// keep final precedence.
	if override, ok := UserComposeOverrideFile(b.ComposeFile); ok {
		args = append(args, "-f", override)
	}
	for _, f := range b.ExtraFiles {
		args = append(args, "-f", f)
	}
	return args
}

func (b *DockerComposeBackend) command(ctx context.Context, args ...string) (*exec.Cmd, error) {
	env, err := ComposeCommandEnv()
	if err != nil {
		return nil, err
	}
	cmd := exec.CommandContext(ctx, b.Runtime.Bin, args...)
	cmd.Env = b.Runtime.Apply(env)
	return cmd, nil
}

func (b *DockerComposeBackend) engineCommand(ctx context.Context, args ...string) (*exec.Cmd, error) {
	env, err := ComposeCommandEnv()
	if err != nil {
		return nil, err
	}
	cmd := exec.CommandContext(ctx, b.Runtime.ContainerBin(), args...)
	cmd.Env = b.Runtime.Apply(env)
	return cmd, nil
}

type workloadRun struct {
	engagement string
	runID      string
}

func newRunID() (string, error) {
	var bytes [12]byte
	if _, err := rand.Read(bytes[:]); err != nil {
		return "", fmt.Errorf("generate workload run id: %w", err)
	}
	return hex.EncodeToString(bytes[:]), nil
}

var engagementSlug = regexp.MustCompile(`^[a-z0-9][a-z0-9-]{1,62}[a-z0-9]$`)

// RecordEngagementWorkspace passes the launcher's validated choice to the
// managed daemon. The agent container can access the socket, but cannot
// alter this host-only map or select a different host bind path.
func RecordEngagementWorkspace(slug, workspace string) error {
	if !engagementSlug.MatchString(slug) {
		return fmt.Errorf("invalid engagement slug %q", slug)
	}
	resolved, err := validateEngagementWorkspace(slug, workspace, true)
	if err != nil {
		return err
	}
	dir := filepath.Join(runDir(), "engagement-workspaces")
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return err
	}
	temp, err := os.CreateTemp(dir, ".workspace-*")
	if err != nil {
		return err
	}
	defer os.Remove(temp.Name())
	if err := temp.Chmod(0o600); err != nil {
		_ = temp.Close()
		return err
	}
	if _, err := temp.WriteString(resolved); err != nil {
		_ = temp.Close()
		return err
	}
	if err := temp.Close(); err != nil {
		return err
	}
	return os.Rename(temp.Name(), filepath.Join(dir, slug))
}

func engagementWorkspace(slug string) (string, error) {
	if !engagementSlug.MatchString(slug) {
		return "", fmt.Errorf("invalid engagement slug %q", slug)
	}
	choiceFile := filepath.Join(runDir(), "engagement-workspaces", slug)
	if body, err := os.ReadFile(choiceFile); err == nil {
		return validateEngagementWorkspace(slug, string(body), true)
	} else if !os.IsNotExist(err) {
		return "", fmt.Errorf("read engagement workspace choice: %w", err)
	}
	return validateEngagementWorkspace(slug, filepath.Join(config.DecepticonHome(), "workspace", slug), false)
}

func validateEngagementWorkspace(slug, workspace string, recordedChoice bool) (string, error) {
	if !filepath.IsAbs(workspace) {
		return "", fmt.Errorf("engagement workspace must be absolute")
	}
	root, err := filepath.EvalSymlinks(config.DecepticonHome())
	if err != nil {
		return "", fmt.Errorf("resolve engagement home: %w", err)
	}
	path, err := filepath.EvalSymlinks(workspace)
	if err != nil {
		return "", fmt.Errorf("resolve engagement workspace: %w", err)
	}
	relative, err := filepath.Rel(root, path)
	parts := strings.Split(relative, string(os.PathSeparator))
	if err != nil || len(parts) != 2 || relative == "." || strings.HasPrefix(relative, "..") {
		return "", fmt.Errorf("engagement workspace escaped engagement home")
	}
	if !recordedChoice && relative != filepath.Join("workspace", slug) {
		return "", fmt.Errorf("legacy engagement workspace does not match engagement slug")
	}
	for _, candidate := range []string{filepath.Dir(workspace), workspace} {
		info, err := os.Lstat(candidate)
		if err != nil || info.Mode()&os.ModeSymlink != 0 || !info.IsDir() {
			return "", fmt.Errorf("engagement workspace parent is not a regular directory")
		}
	}
	info, err := os.Stat(path)
	if err != nil || !info.IsDir() {
		return "", fmt.Errorf("engagement workspace is unavailable")
	}
	return path, nil
}

func labeledComposeOverride(services []string, workload, engagement, runID string) (string, error) {
	override := map[string]map[string]map[string]map[string]string{"services": {}}
	for _, service := range services {
		override["services"][service] = map[string]map[string]string{
			"labels": {
				"decepticon.engagement": engagement,
				"decepticon.run":        runID,
				"decepticon.workload":   workload,
			},
		}
	}
	contents, err := json.Marshal(override)
	if err != nil {
		return "", fmt.Errorf("encode workload labels: %w", err)
	}
	file, err := os.CreateTemp("", "decepticon-ops-labels-*.json")
	if err != nil {
		return "", fmt.Errorf("create workload label override: %w", err)
	}
	if _, err := file.Write(contents); err != nil {
		_ = file.Close()
		_ = os.Remove(file.Name())
		return "", fmt.Errorf("write workload label override: %w", err)
	}
	if err := file.Close(); err != nil {
		_ = os.Remove(file.Name())
		return "", fmt.Errorf("close workload label override: %w", err)
	}
	return file.Name(), nil
}

// Start runs `docker compose --profile <workload> up -d --wait`. The
// caller (server.go) has already taken the per-workload mutex, so
// concurrent calls on the same workload are serialized.
//
// `--no-recreate` is load-bearing for the agent-driven flow. Without
// it, compose's incremental model rebuilds the merged config every
// time the daemon adds a profile on top of what the launcher already
// activated -- the resulting per-service config-hash differs from
// what the launcher wrote, and compose tags every live container
// "Recreate" mid-engagement. Workload spawn is purely ADDITIVE
// (langgraph / litellm / sandbox were correctly running BEFORE
// ops_start; they must keep running AFTER). `--no-recreate` tells
// compose to skip the hash diff and only create services the
// requested profile activates that are not already running.
func (b *DockerComposeBackend) Start(ctx context.Context, workload, engagementID string) (Handle, error) {
	if engagementID == "" {
		return Handle{}, fmt.Errorf("workload %s requires an engagement id", workload)
	}
	adminSecret := ""
	if workload == "ad" {
		var err error
		if err = b.rejectPersistedBHCERecreate(ctx); err != nil {
			return Handle{}, err
		}
		adminSecret, err = b.prepareBHCEAdminForActivation(ctx)
		if err != nil {
			return Handle{}, err
		}
	}
	workspace := ""
	if workload == "reversing" {
		var err error
		workspace, err = engagementWorkspace(engagementID)
		if err != nil {
			return Handle{}, err
		}
	}
	services, err := b.profileExclusiveServices(ctx, workload)
	if err != nil {
		return Handle{}, err
	}
	runID, err := newRunID()
	if err != nil {
		return Handle{}, err
	}
	override, err := labeledComposeOverride(services, workload, engagementID, runID)
	if err != nil {
		return Handle{}, err
	}
	defer os.Remove(override)
	args := append(b.baseArgs(), "-f", override)
	args = append(args,
		"--profile", workload,
		"up", "-d", "--no-build", "--no-recreate", "--wait",
		"--wait-timeout", fmt.Sprintf("%d", b.WaitTimeoutSeconds),
	)
	cmd, err := b.command(ctx, args...)
	if err != nil {
		return Handle{}, err
	}
	if adminSecret != "" {
		cmd.Env = append(cmd.Env, "BHCE_DEFAULT_ADMIN_PASSWORD="+adminSecret)
	}
	if workspace != "" {
		cmd.Env = append(cmd.Env, "DECEPTICON_ENGAGEMENT_WORKSPACE="+workspace)
	}
	out, err := cmd.CombinedOutput()
	if err != nil {
		return Handle{}, fmt.Errorf("compose up --profile %s: %w: %s", workload, err, strings.TrimSpace(string(out)))
	}
	b.runs.Store(workload, workloadRun{engagement: engagementID, runID: runID})
	return Handle{Workload: workload, State: StateRunning, EngagementID: engagementID}, nil
}

// Stop terminates and removes only the services exclusive to the
// workload's compose profile, leaving the always-on management plane
// (litellm, postgres, neo4j, sandbox, skillogy, langgraph) untouched.
//
// The dynamic-spawn contract (ADR-0006) implies a full lifecycle:
// `ops_start("ad")` materializes the BHCE sidecars, `ops_stop("ad")`
// should leave the operator's `docker ps` exactly as it was before
// the spawn — otherwise `Exited (0)` BHCE / Neo4j / postgres-init
// containers accumulate across an engagement and the operator has to
// clean them by hand. Named volumes survive `rm` (compose only
// removes volumes when `down -v` is passed), so BHCE's Neo4j and
// Postgres data is preserved across stop/start cycles.
//
// Subtle: `docker compose --profile X stop` and `--profile X rm` do
// NOT operate on profile X exclusively. Per compose docs, "service
// without profile is always selected" — so the profile flag is
// additive (default + X) and naive `--profile X stop` would halt the
// always-on management plane too. We resolve the profile's
// exclusive service list once via set-difference and then issue
// `stop` / `rm -fs` with explicit service names so default services
// are never targeted.
//
// We also deliberately don't use `compose down`: it always targets
// the whole project regardless of `--profile`, so a single
// `ops_stop("ad")` would nuke the entire stack.
func (b *DockerComposeBackend) Stop(ctx context.Context, workload string) error {
	value, ok := b.runs.Load(workload)
	if !ok {
		return fmt.Errorf("workload %s has no run label; refusing unscoped teardown", workload)
	}
	run := value.(workloadRun)
	filterArgs := []string{
		"ps", "-aq",
		"--filter", "label=decepticon.engagement=" + run.engagement,
		"--filter", "label=decepticon.run=" + run.runID,
		"--filter", "label=decepticon.workload=" + workload,
	}
	psCmd, err := b.engineCommand(ctx, filterArgs...)
	if err != nil {
		return err
	}
	out, err := psCmd.Output()
	if err != nil {
		return fmt.Errorf("list workload containers: %w", err)
	}
	containers := strings.Fields(string(out))
	if len(containers) == 0 {
		b.runs.Delete(workload)
		return nil
	}
	stopCmd, err := b.engineCommand(ctx, append([]string{"stop"}, containers...)...)
	if err != nil {
		return err
	}
	if out, err := stopCmd.CombinedOutput(); err != nil {
		return fmt.Errorf("stop workload containers: %w: %s", err, strings.TrimSpace(string(out)))
	}
	rmCmd, err := b.engineCommand(ctx, append([]string{"rm", "-f"}, containers...)...)
	if err != nil {
		return err
	}
	if out, err := rmCmd.CombinedOutput(); err != nil {
		return fmt.Errorf("remove workload containers: %w: %s", err, strings.TrimSpace(string(out)))
	}
	b.runs.Delete(workload)
	return nil
}
func (b *DockerComposeBackend) profileExclusiveServices(ctx context.Context, workload string) ([]string, error) {
	withProfile, err := b.listServices(ctx, workload)
	if err != nil {
		return nil, fmt.Errorf("list services for profile %s: %w", workload, err)
	}
	defaults, err := b.listServices(ctx, "")
	if err != nil {
		return nil, fmt.Errorf("list default services: %w", err)
	}
	defaultSet := make(map[string]struct{}, len(defaults))
	for _, s := range defaults {
		defaultSet[s] = struct{}{}
	}
	var exclusive []string
	for _, s := range withProfile {
		if _, isDefault := defaultSet[s]; !isDefault {
			exclusive = append(exclusive, s)
		}
	}
	return exclusive, nil
}

// listServices runs `docker compose config --services [--profile X]`
// and returns the parsed service-name list.
func (b *DockerComposeBackend) listServices(ctx context.Context, profile string) ([]string, error) {
	args := b.baseArgs()
	if profile != "" {
		args = append(args, "--profile", profile)
	}
	args = append(args, "config", "--services")
	cmd, err := b.command(ctx, args...)
	if err != nil {
		return nil, err
	}
	out, err := cmd.Output()
	if err != nil {
		// Include compose stderr: with an invalid user override this
		// is the first compose call, and its diagnostic names the file.
		if exitErr, ok := err.(*exec.ExitError); ok && len(exitErr.Stderr) > 0 {
			return nil, fmt.Errorf("compose config --services profile=%q: %w: %s", profile, err, strings.TrimSpace(string(exitErr.Stderr)))
		}
		return nil, fmt.Errorf("compose config --services profile=%q: %w", profile, err)
	}
	var names []string
	for _, line := range strings.Split(strings.TrimSpace(string(out)), "\n") {
		if s := strings.TrimSpace(line); s != "" {
			names = append(names, s)
		}
	}
	return names, nil
}

// List delegates to the in-memory registry. ADR-0006 §5' allows the
// backend to be the source of truth, but a `docker compose ps` round
// trip for every `ops_status()` call is wasteful when the daemon
// already owns the lifecycle transitions that mutate state. The
// registry is the source of truth; backend.List exists so future
// non-daemon-driven backends (Kubernetes pod watch) can override it.
func (b *DockerComposeBackend) List(_ context.Context) ([]WorkloadStatus, error) {
	// The server passes its own registry snapshot in; this backend
	// returns nil to mean "use the registry".
	return nil, nil
}
