package cmd

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"net/http"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"time"

	"charm.land/huh/v2"

	"github.com/BitterSecurity/Decepticon/clients/launcher/cmd/infracontrol"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/compose"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/engagement"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/health"
	opsinternal "github.com/BitterSecurity/Decepticon/clients/launcher/internal/infracontrol"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/inventory"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/migrate"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/openshell"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/platform"
	containerruntime "github.com/BitterSecurity/Decepticon/clients/launcher/internal/runtime"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/starprompt"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/ui"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/updater"
	"github.com/spf13/cobra"
)

const emptyCredentialFileName = ".empty-credential"

// credentialMountFallback returns a bind-mount source for an optional host
// credential file that is absent. POSIX can bind /dev/null directly. Windows'
// NUL device is not a path, so Compose parses it as a named volume and rejects
// the project; a zero-byte file under DECEPTICON_HOME stays a valid bind.
func credentialMountFallback(home string) (string, error) {
	return credentialMountFallbackFor(runtime.GOOS, home)
}

func credentialMountFallbackFor(goos, home string) (string, error) {
	if goos != "windows" {
		return "/dev/null", nil
	}
	path := filepath.Join(home, emptyCredentialFileName)
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err == nil {
		if err := file.Close(); err != nil {
			return "", fmt.Errorf("close empty credential mount: %w", err)
		}
		return path, nil
	}
	if !os.IsExist(err) {
		return "", fmt.Errorf("prepare empty credential mount: %w", err)
	}
	info, err := os.Lstat(path)
	if err != nil {
		return "", fmt.Errorf("inspect empty credential mount: %w", err)
	}
	if !info.Mode().IsRegular() || info.Size() != 0 {
		return "", fmt.Errorf("empty credential mount %q is not a zero-byte regular file", path)
	}
	return path, nil
}

// Indirected so tests can swap WSL detection without touching the
// real /proc/version or /etc/resolv.conf on the host they run on.
var (
	isWSLFn     = platform.IsWSL
	wslHostIPFn = platform.WSLHostIP

	promptUpdateFn = updater.PromptIfUpdateAvailable
)

func checkStartupUpdate(env map[string]string, version string, skip bool) {
	if skip {
		return
	}
	// Which release stream to track (stable | latest). Default latest.
	ch := updater.ResolveChannel(config.Get(env, "DECEPTICON_CHANNEL", ""))
	switch strings.ToLower(strings.TrimSpace(config.Get(env, "AUTO_UPDATE", ""))) {
	case "false", "0", "no", "off":
		return
	default:
		if _, err := promptUpdateFn(version, ch); err != nil {
			ui.Warning("Update check: " + err.Error())
		}
	}
}

var (
	skipUpdate     bool
	resumeThread   string
	continueThread bool
	backgroundRun  bool
)

var startCmd = &cobra.Command{
	Use: "start [thread-id]",
	Long: `Start the agent stack, verify service and assistant readiness, then launch the CLI.

The launcher checks updates, prepares the selected engagement, starts the Compose services, verifies LangGraph and opens a session. Services stay running after the CLI exits; use decepticon stop to shut them down.
Use --resume to pick a session, --resume=THREAD_ID or --resume THREAD_ID for a known session, or --continue for the latest session.`,
	Example: `  decepticon start
  decepticon start --no-update
  decepticon start --resume
  decepticon start --resume=THREAD_ID
  decepticon start --continue`,
	Short: "Start Decepticon services and launch the CLI",
	RunE:  runStart,
}

func init() {
	rootCmd.AddCommand(startCmd)

	// PersistentFlag on root → inherited by `start`, so both
	// `decepticon --no-update` (no subcommand → runStart) and
	// `decepticon start --no-update` accept the flag.
	rootCmd.PersistentFlags().BoolVar(&skipUpdate, "no-update", false,
		"Skip the self-update check for this launch (does not change AUTO_UPDATE in .env)")
	rootCmd.PersistentFlags().String("workflow", "", "Execution workflow ID (defaults to DECEPTICON_WORKFLOW_ID in environment or .env)")
	rootCmd.PersistentFlags().String("model", "", "Per-session model override (LiteLLM model id, e.g. anthropic/claude-opus-4-7); overrides DECEPTICON_MODEL_OVERRIDE in environment or .env")
	rootCmd.PersistentFlags().String("fallback-model", "", "Per-session fallback IDs (comma-separated); auto restores the configured chain, none disables fallback")
	rootCmd.PersistentFlags().String("effort", "", "Per-session requested reasoning effort: auto, low, medium, high or max (provider support required)")
	rootCmd.PersistentFlags().String("autocompact", "", "Per-session context compaction: auto or token threshold (1024–10000000)")
	rootCmd.PersistentFlags().String("workflow-version", "", "Execution workflow version (requires a workflow ID)")

	rootCmd.PersistentFlags().StringVar(&resumeThread, "resume", "", "Resume a thread by ID, or open the session picker (use --resume=ID)")
	rootCmd.PersistentFlags().Lookup("resume").NoOptDefVal = "picker"
	rootCmd.PersistentFlags().BoolVar(&continueThread, "continue", false, "Continue the latest session in the selected engagement")
	rootCmd.MarkFlagsMutuallyExclusive("resume", "continue")
	startCmd.MarkFlagsMutuallyExclusive("resume", "continue")

	startCmd.Flags().BoolVar(&backgroundRun, "background", false,
		"Start services and prepare the engagement without opening the interactive CLI; attach later with 'decepticon attach <name>'")

	rootCmd.RunE = func(cmd *cobra.Command, args []string) error {
		return runStart(cmd, args)
	}
}

func runStart(cmd *cobra.Command, args []string) error {
	return runStartMode(cmd, args, "", false)
}

// runStartMode boots the stack for one of three callers: plain `start`
// (existingEngagement == ""), the desktop agent service (`serve`, which
// returns once services are ready), and `attach` (attachInteractive, which
// drops the operator into the interactive CLI on an existing engagement).
func runStartMode(cmd *cobra.Command, args []string, existingEngagement string, attachInteractive bool) error {
	if cmd == rootCmd {
		if err := validateRootArgs(args); err != nil {
			return err
		}
	}
	desktopRuntime, err := parseDesktopRuntime(existingEngagement != "")
	if err != nil {
		return err
	}
	terminalOwner, err := desktopTerminalRequest()
	if err != nil {
		return err
	}
	if terminalOwner != nil && (existingEngagement == "" || attachInteractive || desktopRuntime == nil) {
		return fmt.Errorf("owned terminal registration requires Desktop service startup")
	}
	workflowEnv, err := workflowEnvironment(cmd)
	if err != nil {
		return err
	}
	controlsEnv, err := runtimeControlsEnvironment(cmd)
	if err != nil {
		return err
	}
	thread := resumeThread
	if len(args) > 0 {
		if len(args) != 1 || thread != "picker" {
			return fmt.Errorf("unexpected arguments; use --resume=THREAD_ID or --continue")
		}
		thread = args[0]
	}
	updater.CleanupOldBinary()
	ui.Info("[1/5] Configuration · checking credentials and settings")
	// 1. Check .env exists
	if !config.EnvExists() {
		if existingEngagement != "" {
			if desktopRuntime == nil {
				return fmt.Errorf("complete Decepticon CLI setup before starting the desktop service")
			}
			if err := bootstrapDesktopEnv(); err != nil {
				return err
			}
		} else {
			ui.Warning("No configuration found. Running setup wizard...")
			ui.Println()
			if err := runOnboard(cmd, nil); err != nil {
				return err
			}
			ui.Println()
		}
	}

	// 1.5. One-shot migration for v1.1.7→v1.1.8 upgraders.
	// Old .env files ship with an active "COMPOSE_PROFILES=c2-sliver"
	// line that forces every default start to bring up the Sliver C2
	// container. ADR-0006 routes specialist workloads through ops_start
	// instead; the stale line is silently rewritten to a comment (with
	// a one-line notice and a .env.bak backup) before LoadEnv reads it,
	// so the rest of the boot path sees the post-migration state.
	if rewrote, mErr := config.MigrateActiveComposeProfiles(config.EnvPath()); mErr != nil {
		ui.Warning("Could not migrate stale COMPOSE_PROFILES in .env: " + mErr.Error())
	} else if rewrote {
		ui.Info("Migrated stale COMPOSE_PROFILES in .env (specialist workloads now spawn via ops_start). Backup at " + config.EnvPath() + ".bak")
	}

	// 2. Load and validate .env
	env, err := config.LoadEnv(config.EnvPath())
	if err != nil {
		return fmt.Errorf("load config: %w", err)
	}
	if version != "" && version != "dev" {
		env["DECEPTICON_VERSION"] = strings.TrimPrefix(version, "v")
	}

	if config.Get(env, "DECEPTICON_MOUSE", "") == "0" {
		ui.DisableMouse = true
	}

	// 2.1. Apply idempotent config/policy migrations for already-onboarded
	// users. They never re-run the onboard wizard (step 1 only fires when
	// .env is absent), so this is how a new release's env keys and policy
	// changes reach them: env-key backfill (every start) + one-time
	// interactive re-consent prompts (deferred on non-TTY). New steps plug
	// into internal/migrate.Registry — no wiring needed here.
	releaseCheckpointDecision, err := migrate.PrepareStart(env)
	if err != nil {
		return err
	}
	defer releaseCheckpointDecision()

	if desktopRuntime == nil {
		if err := config.ValidateAuth(env); err != nil {
			return err
		}
	} else {
		os.Unsetenv("DECEPTICON_DESKTOP_API_KEY")
	}

	ui.Info("[2/5] Check · verifying container runtime and Compose")
	selectedRuntime, err := containerruntime.Detect()
	if err != nil {
		return fmt.Errorf("container runtime unavailable: %w", err)
	}
	composeCommand := append(append([]string{}, selectedRuntime.ComposeArgs...), "version")
	if err := checkComposeVersion(cmd.Context(), selectedRuntime.Name, func(ctx context.Context) ([]byte, error) {
		probe := exec.CommandContext(ctx, selectedRuntime.Bin, composeCommand...)
		probe.Env = selectedRuntime.Apply(os.Environ())
		return probe.CombinedOutput()
	}); errors.Is(err, errComposeProbeTimeout) {
		ui.Info("Compose version discovery is slow; checking the actual startup command.")
	} else if err != nil {
		return err
	}

	// Warn — don't block — if Ollama is selected but the URL doesn't
	// reach a running server. We translate ``host.docker.internal`` to
	// ``localhost`` for the host-side probe; from inside the litellm
	// container the original URL is what gets used at runtime.
	if desktopRuntime == nil {
		probeOllamaIfSelected(env)
	}

	// Release launches recover missing files from the exact installed tag.
	home := config.DecepticonHome()
	if version == "dev" || version == "" {
		if _, err := os.Stat(filepath.Join(home, "docker-compose.yml")); os.IsNotExist(err) {
			if err := updater.SyncConfigFiles(config.Get(env, "DECEPTICON_BRANCH", "main"), nil); err != nil {
				return fmt.Errorf("sync development config: %w", err)
			}
		}
	} else if err := updater.RecoverReleaseConfig(cmd.Context(), version); err != nil {
		return fmt.Errorf("restore release config: %w", err)
	}

	// Ensure workspace directory exists
	_ = os.MkdirAll(filepath.Join(home, "workspace"), 0o755)
	// Same for the telemetry dir the langgraph container mounts: if Docker
	// creates it first it lands root-owned, and the host-side CLI can no longer
	// write the anonymous install id.
	_ = os.MkdirAll(filepath.Join(home, "telemetry"), 0o755)
	if err := os.MkdirAll(filepath.Join(home, "langgraph"), 0o700); err != nil {
		return err
	}

	// Ensure DECEPTICON_HOME is set in .env (Docker Compose needs absolute path)
	if config.Get(env, "DECEPTICON_HOME", "") == "" {
		env["DECEPTICON_HOME"] = home
		if desktopRuntime == nil {
			if err := config.AppendEnvLine(config.EnvPath(), "DECEPTICON_HOME", home); err != nil {
				ui.Warning("Could not set DECEPTICON_HOME in .env: " + err.Error())
			}
		}
	}
	// BHCE secrets must be filled BEFORE legacy migration: migration brings
	// the databases up via Compose, and Compose interpolates the whole
	// model — the now-required BHCE variables would abort it on installs
	// that predate BHCE keys in .env.
	if err := ensureBHCECredentials(env); err != nil {
		return fmt.Errorf("ensure BHCE credentials: %w", err)
	}
	if err := ensureQuantumAPIToken(env); err != nil {
		return fmt.Errorf("ensure Quantum API token: %w", err)
	}
	if err := ensureAssistantJournalKey(env); err != nil {
		return fmt.Errorf("ensure assistant journal key: %w", err)
	}
	if err := ensureStoreJournalKey(env); err != nil {
		return fmt.Errorf("ensure Store journal key: %w", err)
	}
	if err := ensureCronAuthKey(env); err != nil {
		return fmt.Errorf("ensure cron authentication key: %w", err)
	}
	if err := migrateLegacyCredentials(env); err != nil {
		return fmt.Errorf("upgrade legacy credentials: %w", err)
	}
	// The gateway is loopback/bridge-only and this stack ships no OIDC
	// provider for the tokenless SDK client, so persist the loopback
	// opt-in on first start (respecting an explicit operator value) or
	// the default `openshell` provider can never admit out of the box.
	if err := ensureOpenShellLoopbackOptIn(env); err != nil {
		return fmt.Errorf("ensure OpenShell admission opt-in: %w", err)
	}

	// 2.6. Set CLAUDE_CREDENTIALS_VOLUME for conditional mount in docker-compose.
	// When the credentials file exists, mount it into litellm. Otherwise mount
	// a null source so docker doesn't create it as a directory.
	credentialFallback, err := credentialMountFallback(home)
	if err != nil {
		return err
	}
	litellmUser := os.Getenv("DECEPTICON_LITELLM_USER")
	if litellmUser == "" {
		litellmUser = config.Get(env, "DECEPTICON_LITELLM_USER", "")
	}
	litellmUser, err = opsinternal.LiteLLMRuntimeUserFor(runtime.GOOS, os.Getuid(), os.Getgid(), litellmUser)
	if err != nil {
		return err
	}
	if config.Get(env, "DECEPTICON_LITELLM_USER", "") != litellmUser {
		if err := config.SetEnvKey(config.EnvPath(), "DECEPTICON_LITELLM_USER", litellmUser); err != nil {
			return fmt.Errorf("persist LiteLLM runtime user: %w", err)
		}
		env["DECEPTICON_LITELLM_USER"] = litellmUser
	}
	if err := os.Setenv("DECEPTICON_LITELLM_USER", litellmUser); err != nil {
		return err
	}
	if err := persistHostOS(env); err != nil {
		return fmt.Errorf("persist host OS family: %w", err)
	}
	userHome, homeErr := os.UserHomeDir()
	if homeErr != nil {
		// A failed home-dir resolution must not fall through to a relative
		// ".claude/..." path, which os.Stat would resolve against the CWD and
		// mis-mount. Skip the optional host credential mounts; onboarding can
		// supply them later.
		ui.Warning("Could not resolve home directory; skipping host credential mounts: " + homeErr.Error())
		_ = os.Setenv("CLAUDE_CREDENTIALS_VOLUME", credentialFallback)
		_ = os.Setenv("CODEX_AUTH_VOLUME", credentialFallback)
		_ = os.Setenv("GROK_AUTH_VOLUME", credentialFallback)
	} else {
		credsPath := filepath.Join(userHome, ".claude", ".credentials.json")
		if _, statErr := os.Stat(credsPath); statErr == nil && (desktopRuntime == nil || desktopRuntime.provider == "claude_code") {
			_ = os.Setenv("CLAUDE_CREDENTIALS_VOLUME", credsPath)
		} else {
			_ = os.Setenv("CLAUDE_CREDENTIALS_VOLUME", credentialFallback)
		}

		// The Codex handler reads the selected host CLI file at mount creation.
		// A single-file bind mount cannot atomically persist container refreshes,
		// and an atomic host replacement leaves the mount pinned to the old file.
		codexAuthPath := filepath.Join(userHome, ".codex", "auth.json")
		if _, statErr := os.Stat(codexAuthPath); statErr == nil && (desktopRuntime == nil || desktopRuntime.provider == "chatgpt") {
			_ = os.Setenv("CODEX_AUTH_VOLUME", codexAuthPath)
		} else {
			_ = os.Setenv("CODEX_AUTH_VOLUME", credentialFallback)
		}

		grokAuthPath := filepath.Join(userHome, ".grok", "auth.json")
		if _, statErr := os.Stat(grokAuthPath); statErr == nil && (desktopRuntime == nil || desktopRuntime.provider == "grok") {
			_ = os.Setenv("GROK_AUTH_VOLUME", grokAuthPath)
		} else {
			_ = os.Setenv("GROK_AUTH_VOLUME", credentialFallback)
		}
	}

	// A Desktop launch uses only its selected account, so it mounts none of these.
	credentialEnv := env
	if desktopRuntime != nil {
		credentialEnv = nil
	}
	for name, path := range config.OptionalCredentialVolumes(credentialEnv, userHome) {
		if path == "" {
			path = credentialFallback
		}
		_ = os.Setenv(name, path)
	}

	checkStartupUpdate(env, version, skipUpdate || existingEngagement != "")
	// A native-selected profile overrides home discovery, including Windows
	// account files explicitly translated for a WSL launcher. Other accounts
	// stay unmounted. Ordinary CLI startup keeps its existing discovery.
	applyDesktopAccountFile(desktopRuntime, credentialFallback)
	// Reject an unreadable private-scope owner before the picker can create
	// host-owned RoE bytes or the gateway can start any services.
	runtimeOwner := os.Getenv("DECEPTICON_RUNTIME_USER")
	if configured, found := env["DECEPTICON_RUNTIME_USER"]; found {
		runtimeOwner = configured
	}
	if _, err := opsinternal.AgentRuntimeUserFor(runtime.GOOS, os.Getuid(), os.Getgid(), runtimeOwner); err != nil {
		return fmt.Errorf("prepare trusted runtime owner: %w", err)
	}

	// 2.6. One-time GitHub star ask. Idempotent across launches — the
	// ack file at $DECEPTICON_HOME/.starred suppresses the prompt
	// after the user has been through it once. Silent no-op on
	// non-interactive stdin, so CI / piped invocations are untouched.
	starprompt.PromptIfNotStarred()

	// 3. Engagement picker — must run BEFORE compose Up so the sandbox
	// container starts with /workspace bound to the chosen engagement
	// directory. Without this, the operator would briefly see the whole
	// workspace through the sandbox before any picking happens.
	ui.Println()
	ui.Info("[3/5] Engagement · select a workspace")
	var choice engagement.Choice
	if existingEngagement == "" {
		// Pass the stack-postgres DSN so the picker can reuse the asset
		// inventory (best-effort — unavailable on a first run before the
		// stack is up; the picker opens it and falls back to live discovery).
		choice, err = engagement.Select(home, inventoryDSN(env))
	} else {
		choice, err = engagement.ResolveExistingAt(home, existingEngagement, os.Getenv("DECEPTICON_DESKTOP_WORKSPACE"))
	}
	if err != nil {
		return err
	}
	ui.Info("Mode: Red · Decepticon")
	if !choice.AuthorizationConfirmed {
		ui.Info("No engagement scope: create the engagement with targets, or import plan/roe.json with /scope import <file> --confirm. Optional planning: /mode plan.")
	} else {
		ui.Info("Target scope loaded. Red enforces this scope; /mode plan is optional.")
	}
	// Export the bind path. composeEnv() forwards os.Environ(), so docker
	// compose interpolates ${DECEPTICON_ENGAGEMENT_WORKSPACE} from this var.
	if err := os.Setenv("DECEPTICON_ENGAGEMENT_WORKSPACE", choice.WorkspacePath); err != nil {
		return fmt.Errorf("set engagement workspace env: %w", err)
	}
	// Declare which engagement is bound to /workspace. Every surface (start,
	// attach, serve, Desktop) declares it the same way, so nothing downstream
	// branches on the surface.
	if err := bindRuntimeEngagement(choice.Engagement); err != nil {
		return err
	}
	if err := os.Setenv("DECEPTICON_TRUSTED_STATE_ROOT", engagement.TrustedStateRoot(home)); err != nil {
		return fmt.Errorf("set trusted state env: %w", err)
	}
	legacyDigest, err := engagement.LegacyRoeDigest(home, choice.Engagement, choice.WorkspacePath)
	if err != nil {
		return fmt.Errorf("inspect legacy engagement scope: %w", err)
	}
	if legacyDigest != "" {
		var confirmed bool
		prompt := huh.NewForm(huh.NewGroup(huh.NewConfirm().
			Title("Trust this existing workspace scope?").
			Description(fmt.Sprintf("Review %s before continuing. Its SHA-256 is %s. A sandbox may have changed this legacy file before trusted state was installed.", filepath.Join(choice.WorkspacePath, "plan", "roe.json"), legacyDigest)).
			Affirmative("Trust these bytes").Negative("Cancel").Value(&confirmed))).
			WithTheme(huh.ThemeFunc(ui.DecepticonTheme))
		if err := prompt.Run(); err != nil || !confirmed {
			return fmt.Errorf("existing workspace scope needs explicit operator approval")
		}
		if err := engagement.ApproveLegacyRoe(home, choice.Engagement, choice.WorkspacePath, legacyDigest); err != nil {
			return fmt.Errorf("approve existing workspace scope: %w", err)
		}
	}
	if err := engagement.SyncTrustedRoe(home, choice.Engagement, choice.WorkspacePath); err != nil {
		return fmt.Errorf("sync trusted engagement state: %w", err)
	}
	if err := opsinternal.RecordEngagementWorkspace(choice.Engagement, choice.WorkspacePath); err != nil {
		return fmt.Errorf("record engagement workspace for opscontrol: %w", err)
	}
	if existingEngagement != "" {
		if err := checkDesktopSandboxMount(env, strings.TrimSpace(os.Getenv("DECEPTICON_STACK_NAME")), home, existingEngagement, choice.WorkspacePath); err != nil {
			return err
		}
	}

	// 4. Spawn the infracontrol daemon BEFORE `compose up` so the
	// langgraph socket bind-mount has a real socket to attach to.
	// ADR-0006 §1' — daemon owns docker socket; agent reaches it
	// only via the langgraph-only UDS mount.
	sock, err := infracontrol.EnsureRunning()
	if err != nil {
		// Non-fatal for backwards compatibility with stacks that
		// have not yet adopted the docker-compose.opscontrol.yml
		// override: agent ops_* tools will return a "daemon
		// unreachable" diagnostic rather than crashing the boot.
		ui.Warning("infracontrol daemon not started: " + err.Error())
	} else if err := os.Setenv("DECEPTICON_OPSCONTROL_SOCK_HOST", sock); err != nil {
		ui.Warning("set DECEPTICON_OPSCONTROL_SOCK_HOST: " + err.Error())
	}

	// 4.5. Refuse to start with default credentials. The compose file
	// ships sk-decepticon-master / decepticon as fallbacks so a bare
	// `docker compose up` still works for dev, but the launcher is the
	// supported path — a default-keyed LiteLLM proxy on a reachable host
	// is a free LLM proxy for anyone who finds it. Fail loud with the fix.
	if err := checkDefaultCredentials(env); err != nil {
		return err
	}

	// 5. Start services
	c := compose.NewWithRuntime(selectedRuntime)
	if desktopRuntime != nil {
		overlay, err := writeDesktopRuntimeOverlay(home, desktopRuntime)
		if err != nil {
			return err
		}
		defer os.Remove(overlay)
		c.OverlayFile = overlay
		c.ExtraEnv = []string{"DECEPTICON_DESKTOP_MODEL=" + desktopRuntime.model}
		if version != "" && version != "dev" {
			c.ExtraEnv = append(c.ExtraEnv, "DECEPTICON_VERSION="+strings.TrimPrefix(version, "v"))
		}
		if desktopRuntime.secret != "" {
			c.ExtraEnv = append(c.ExtraEnv, "DECEPTICON_DESKTOP_API_KEY="+desktopRuntime.secret)
		}
	}

	if existingEngagement != "" && serveBrowserDescriptor != "" {
		overlay, err := writeDesktopBrowserOverlay(home, serveBrowserDescriptor, existingEngagement, c.OverlayFile)
		if err != nil {
			return err
		}
		defer os.Remove(overlay)
		c.OverlayFile = overlay
	}
	if existingEngagement != "" && serveBrowserRegistrations != "" {
		overlay, err := writeDesktopBrowserRegistrationsOverlay(home, serveBrowserRegistrations, c.OverlayFile)
		if err != nil {
			return err
		}
		defer os.Remove(overlay)
		c.OverlayFile = overlay
	}

	if terminalOwner != nil {
		overlay, err := writeDesktopTerminalOverlay(home, c.OverlayFile, terminalOwner)
		if err != nil {
			return err
		}
		defer os.Remove(overlay)
		c.OverlayFile = overlay
	}
	// Stand up the OpenShell admission gateway alongside the stack so the
	// default `openshell` sandbox provider can admit this engagement out of
	// the box. The compute engine is chosen from the detected container
	// runtime (podman → rootless, else docker); the exported OPENSHELL_* env
	// reaches compose via ComposeCommandEnv()'s os.Environ() forwarding.
	gwProfile, gwLabel, gwErr := openshell.PrepareGateway(home, c.Runtime)
	if gwErr != nil {
		return fmt.Errorf("prepare OpenShell gateway: %w; inspect with `decepticon doctor`", gwErr)
	}
	ui.Info("Sandbox boundary · OpenShell gateway: " + gwLabel)
	if strings.TrimSpace(os.Getenv(openshell.AllowUnauthenticatedEnv)) != "1" {
		ui.Warning("OpenShell admission is authenticated and this stack has no OIDC provider configured, so the default openshell provider will fail with UNAUTHENTICATED. Set " + openshell.AllowUnauthenticatedEnv + "=1 in .env only for the loopback-only local-dev opt-in.")
	}

	ui.Info("[4/5] Services · starting and waiting for readiness")
	// A running agent must never have an editable draft scope. Record the
	// host-only lock before any service can start; the workspace marker is
	// advisory because the sandbox can remove it.
	if err := engagement.MarkTrustedStarted(home, choice.Engagement); err != nil {
		return fmt.Errorf("lock trusted engagement scope before service start: %w", err)
	}
	startServices := func() error { return c.Up(compose.Profiles.CLI, gwProfile) }
	if existingEngagement != "" && !attachInteractive {
		startServices = func() error {
			if err := c.Up(gwProfile); err != nil {
				return err
			}
			return c.UpDesktop()
		}
	}
	if err := startServices(); err != nil {
		return fmt.Errorf("start services: %w; inspect with `decepticon doctor` and `decepticon logs` (services kept)", err)
	}

	c.RefreshPorts(env)

	// 5. Health checks
	if err := waitForStartupServices(cmd.Context(), c, env, existingEngagement); err != nil {
		return fmt.Errorf("service readiness: %w; inspect `decepticon doctor` and `decepticon logs` (services kept)", err)
	}
	modelFlag, _ := cmd.Flags().GetString("model")
	sessionModel := effectiveSessionModel(modelFlag, os.Getenv("DECEPTICON_MODEL_OVERRIDE"), env["DECEPTICON_MODEL_OVERRIDE"])
	if backgroundRun || (existingEngagement != "" && !attachInteractive) {
		sessionModel = "" // no interactive CLI receives a per-session model
	}
	if desktopRuntime == nil {
		if err := verifyLMStudioContainerRoute(cmd.Context(), env, sessionModel, c.ExecCapture); err != nil {
			if lmStudioIsPrimary(env, sessionModel) {
				return err
			}
			ui.Warning("LM Studio fallback is unavailable: " + err.Error())
		}
	}
	// Keep the selected history stable until the configured services are ready.
	releaseCheckpointDecision()

	// Entering the live engagement (TUI, desktop, or background) LOCKS the
	// scope: the RoE is immutable from here on, and a different scope requires
	// a new engagement. Draft engagements stay editable until this point.
	if err := engagement.MarkStarted(choice.WorkspacePath); err != nil {
		ui.Warning("could not write engagement start marker (scope lock): " + err.Error())
	}

	// The desktop agent service ends here — it serves host clients and has
	// no terminal. Attach keeps going: its whole point is the interactive
	// CLI on the existing engagement.
	if existingEngagement != "" && !attachInteractive {
		if terminalOwner != nil {
			receipt, err := terminalOwner.receipt()
			if err != nil {
				return err
			}
			encoded, err := json.Marshal(receipt)
			if err != nil {
				return err
			}
			fmt.Println("DECEPTICON_DESKTOP_TERMINAL=" + string(encoded))
		}
		ui.Success("Desktop agent service ready for " + choice.Engagement)
		fmt.Println("DECEPTICON_DESKTOP_ASSISTANT=" + choice.AssistantID)
		return nil
	}

	// 6. Launch CLI
	ui.Println()
	ui.Info("[5/5] Connect · launching the conversation")

	cliEnv := map[string]string{
		"DECEPTICON_VERSION":        version,
		"DECEPTICON_ASSISTANT_ID":   choice.AssistantID,
		"DECEPTICON_RUN_MODE":       choice.Mode,
		"DECEPTICON_ENGAGEMENT":     choice.Engagement,
		"DECEPTICON_WORKSPACE_PATH": "/workspace",
	}
	for _, key := range []string{"DECEPTICON_TUI", "DECEPTICON_MOUSE"} {
		if value := config.Get(env, key, ""); value != "" {
			cliEnv[key] = value
		}
	}
	if disabled, _ := cmd.Flags().GetBool("no-alt-screen"); disabled {
		cliEnv["DECEPTICON_TUI"] = "inline"
	}
	if disabled, _ := cmd.Flags().GetBool("no-mouse"); disabled {
		cliEnv["DECEPTICON_MOUSE"] = "0"
	}
	for key, value := range workflowEnv {
		cliEnv[key] = value
	}
	for key, value := range controlsEnv {
		cliEnv[key] = value
	}
	if sessionModel != "" {
		cliEnv["DECEPTICON_MODEL_OVERRIDE"] = sessionModel
	}
	applyResumeEnv(cliEnv, thread, continueThread)
	if choice.Target != "" {
		cliEnv["DECEPTICON_TARGET"] = choice.Target
		cliEnv["DECEPTICON_TARGET_TYPE"] = "direct_scope"
	}
	if choice.AuthorizationConfirmed {
		cliEnv["DECEPTICON_AUTHORIZATION_CONFIRMED"] = "true"
	}

	// Background mode: services are up and the engagement workspace is bound;
	// skip the interactive CLI and let the operator attach later.
	if backgroundRun {
		ui.Success("Engagement " + choice.Engagement + " ready in the background (thread: " + threadOrPickerHint(thread) + ").")
		ui.DimText("Attach with 'decepticon attach " + choice.Engagement + "'. Services kept running.")
		return nil
	}

	// Pass through terminal. Services are intentionally left running on CLI exit
	// so re-entry is fast (cold start is ~75s); use 'decepticon stop' to shut
	// the stack down.
	if err := c.RunInteractive(
		[]string{compose.Profiles.CLI},
		"cli",
		cliEnv,
	); err != nil {
		ui.Warning("CLI exited with error: " + err.Error())
		return fmt.Errorf("cli: %w", err)
	}

	ui.DimText("CLI exited. Services kept running — run 'decepticon stop' to shut down.")
	return nil
}

// runtimeEngagementEnv names the launcher-owned process binding the runtime and
// the engagement tools read to learn which engagement /workspace holds.
const runtimeEngagementEnv = "DECEPTICON_RUNTIME_ENGAGEMENT"

// bindRuntimeEngagement is the one place the launcher declares the engagement
// bound to /workspace. It takes only the engagement name, so no surface can
// opt out: a service namespace is bound independently of the host workspace
// view (a Desktop document root is still mounted at /workspace and still
// belongs to this engagement). Compose forwards the value to the langgraph and
// cli services, where the runtime guard and the workspace resolver read it.
func bindRuntimeEngagement(engagementName string) error {
	if err := os.Setenv(runtimeEngagementEnv, engagementName); err != nil {
		return fmt.Errorf("set runtime engagement: %w", err)
	}
	return nil
}

// Interactive sessions consume the API from the CLI container. Service-only
// launches serve host clients and must continue to verify the published route.
// inventoryDSN builds the stack-postgres connection string for the asset
// inventory from the engagement env. Postgres is published on 127.0.0.1 by the
// compose `postgres` service (user decepticon, db litellm).
func inventoryDSN(env map[string]string) string {
	port := 5432
	if p := strings.TrimSpace(config.Get(env, "POSTGRES_PORT", "")); p != "" {
		if n, err := strconv.Atoi(p); err == nil && n > 0 {
			port = n
		}
	}
	pass := config.Get(env, "POSTGRES_PASSWORD", "decepticon")
	return inventory.DSN("127.0.0.1", port, "decepticon", pass, "litellm")
}

func waitForStartupServices(ctx context.Context, c *compose.Compose, env map[string]string, existingEngagement string) error {
	probe := c.ProbeCLI
	if existingEngagement != "" {
		probe = func(ctx context.Context) error { return health.ProbeLangGraph(ctx, env) }
	}
	return health.WaitForServices(ctx, probe)
}

// probeOllamaIfSelected does a best-effort GET on /api/tags to verify the
// user's Ollama server is reachable when `ollama_local` is configured.
// Failures don't block startup — the user might be about to launch
// Ollama, or running on an unusual setup we can't introspect. We just
// surface a hint so they aren't surprised by a 'model not found' on the
// first agent prompt.
//
// On WSL2 the probe walks several candidate hosts because there's no
// single "the host" address: Docker Desktop installs may have
// host.docker.internal in /etc/hosts; native-WSL Docker installs need
// the Windows host IP from /etc/resolv.conf; an Ollama running inside
// the WSL distro itself sits on 127.0.0.1. Whichever returns 2xx wins.
// ensureOpenShellLoopbackOptIn makes the default `openshell` provider
// work out of the box on this stack's topology. The gateway publishes
// loopback-only host ports and otherwise lives on the internal bridge
// network, and the stack ships no OIDC provider — while the SDK
// SandboxClient sends no bearer token — so authenticated-by-default
// admission can only fail with UNAUTHENTICATED. When the operator has
// not set the opt-in at all, persist the loopback-scoped opt-in (=1) to
// .env once (with a warning) instead of requiring a manual env edit;
// an explicit value in .env or the process environment (including 0,
// which fails closed) is always respected.
func ensureOpenShellLoopbackOptIn(env map[string]string) error {
	key := openshell.AllowUnauthenticatedEnv
	if v := strings.TrimSpace(os.Getenv(key)); v != "" {
		env[key] = v
		return nil
	}
	if v := strings.TrimSpace(env[key]); v != "" {
		return os.Setenv(key, v)
	}
	if err := config.SetEnvKeys(config.EnvPath(), map[string]string{key: "1"}); err != nil {
		return err
	}
	env[key] = "1"
	if err := os.Setenv(key, "1"); err != nil {
		return err
	}
	ui.Warning("Persisted " + key + "=1 in " + config.EnvPath() + ": the OpenShell gateway is reachable only via the internal bridge network and loopback-published ports, and this stack has no OIDC provider for the tokenless SDK client. Set it to 0 in .env to enforce authenticated admission (which fails closed until an OIDC provider is configured).")
	return nil
}

// ensureQuantumAPIToken persists a bearer token for the local Quantum agent
// API on upgraded installs that predate DECEPTICON_QUANTUM_API_TOKEN. The
// server refuses an unauthenticated non-loopback bind, and Compose starts it
// on 0.0.0.0; an explicit operator value is preserved.
func ensureQuantumAPIToken(env map[string]string) error {
	key := "DECEPTICON_QUANTUM_API_TOKEN"
	if v := strings.TrimSpace(os.Getenv(key)); v != "" {
		env[key] = v
		return nil
	}
	if v := strings.TrimSpace(env[key]); v != "" {
		return os.Setenv(key, v)
	}
	token, err := config.NewQuantumAPIToken()
	if err != nil {
		return err
	}
	if err := config.SetEnvKey(config.EnvPath(), key, token); err != nil {
		return err
	}
	env[key] = token
	return os.Setenv(key, token)
}

// Keep this key outside PostgreSQL and stable across restarts. A replacement
// key cannot authenticate a previously signed database and must fail closed.
func ensureAssistantJournalKey(env map[string]string) error {
	const key = "QUANTUM_ASSISTANT_JOURNAL_KEY_HEX"
	value := strings.TrimSpace(os.Getenv(key))
	if value == "" {
		value = strings.TrimSpace(env[key])
	}
	if value == "" {
		generated, err := config.NewAssistantJournalKey()
		if err != nil {
			return err
		}
		if err := config.SetEnvKey(config.EnvPath(), key, generated); err != nil {
			return err
		}
		value = generated
	}
	if !config.ValidAssistantJournalKey(value) {
		return fmt.Errorf("assistant journal key must be 32 bytes of hex")
	}
	env[key] = value
	return os.Setenv(key, value)
}

// Persist the signing key outside PostgreSQL. A replacement key cannot
// authenticate an existing Store journal and must fail closed.
func ensureStoreJournalKey(env map[string]string) error {
	const name = "QUANTUM_STORE_JOURNAL_KEY_HEX"
	value := strings.TrimSpace(os.Getenv(name))
	if value == "" {
		value = strings.TrimSpace(env[name])
	}
	if value == "" {
		generated, err := config.NewStoreJournalKey()
		if err != nil {
			return err
		}
		if err := config.SetEnvKey(config.EnvPath(), name, generated); err != nil {
			return err
		}
		value = generated
	}
	if !config.ValidStoreJournalKey(value) {
		return fmt.Errorf("Store journal key must be 32 bytes of hex")
	}
	env[name] = value
	return os.Setenv(name, value)
}

// Persist the cron signing key outside PostgreSQL across start and upgrade.
func ensureCronAuthKey(env map[string]string) error {
	const name = "QUANTUM_CRON_AUTH_KEY_HEX"
	value := strings.TrimSpace(os.Getenv(name))
	if value == "" {
		value = strings.TrimSpace(env[name])
	}
	if value == "" {
		generated, err := config.NewCronAuthKey()
		if err != nil {
			return err
		}
		if err := config.SetEnvKey(config.EnvPath(), name, generated); err != nil {
			return err
		}
		value = generated
	}
	if !config.ValidCronAuthKey(value) {
		return fmt.Errorf("cron authentication key must be 32 bytes of hex")
	}
	env[name] = value
	return os.Setenv(name, value)
}

// checkDefaultCredentials refuses to start when compose fallback credentials
// are still in effect. A bare docker compose up remains available for dev,
// while the supported launcher path cannot expose a default-keyed service.
func checkDefaultCredentials(env map[string]string) error {
	insecure := make([]string, 0, len(legacyCredentialDefaults))
	// BHCE has separate credential repair and an ad activation guard.
	for name := range legacyCredentialDefaults {
		if name == "LITELLM_SALT_KEY" && isLegacyCredential(env, name) && env[legacySaltMarker] == "true" && strings.TrimSpace(env[name]) != "" {
			continue
		}
		if isLegacyCredential(env, name) {
			insecure = append(insecure, name)
		}
	}
	if len(insecure) == 0 {
		return nil
	}
	slices.Sort(insecure)
	return fmt.Errorf(
		"refusing to start with missing or default credentials in %s: %s.\n"+
			"For a new install, delete %s and run `decepticon onboard`.\n"+
			"For an initialized install, do not change database passwords in .env alone; "+
			"back up the engagement, run `decepticon remove`, then onboard again so credentials and volumes are recreated together.",
		config.EnvPath(), strings.Join(insecure, ", "), config.EnvPath())
}

func probeOllamaIfSelected(env map[string]string) {
	priority := strings.ToLower(env["DECEPTICON_AUTH_PRIORITY"])
	hasOllama := strings.Contains(","+priority+",", ",ollama_local,")
	base := strings.TrimSpace(env["OLLAMA_API_BASE"])
	if !hasOllama && base == "" {
		return
	}
	if base == "" {
		ui.Warning("ollama_local selected but OLLAMA_API_BASE is empty — skipping reachability probe.")
		return
	}

	candidates := candidateProbeURLs(base)
	client := &http.Client{Timeout: 2 * time.Second}
	var lastStatus int
	for _, candidate := range candidates {
		resp, err := client.Get(candidate + "/api/tags")
		if err != nil {
			continue
		}
		status := resp.StatusCode
		resp.Body.Close()
		if status < 400 {
			ui.DimText(fmt.Sprintf("Ollama reachable at %s.", base))
			return
		}
		lastStatus = status
	}

	if lastStatus != 0 {
		ui.Warning(fmt.Sprintf(
			"Ollama responded with %d at %s — verify the URL is correct.",
			lastStatus, base,
		))
		return
	}
	ui.Warning(fmt.Sprintf(
		"Ollama not reachable at %s (host-side probe). "+
			"Start it with 'ollama serve' or check OLLAMA_API_BASE.",
		base,
	))
}

// candidateProbeURLs returns the URLs the launcher should probe to
// verify host-side Ollama reachability. The returned list is ordered
// best-first so the loop short-circuits on the most likely candidate.
//
// For URLs that don't reference `host.docker.internal` the list is
// just the URL itself — the user wired up an explicit address (real
// IP, DNS name) and we trust it.
//
// For `host.docker.internal` the resolution depends on platform:
//
//   - Always try the URL verbatim first. Docker Desktop on macOS,
//     Windows, and WSL2 typically populates /etc/hosts with this name.
//   - On WSL, also try the Windows host IP found in /etc/resolv.conf.
//     Native-WSL Docker installs (no Docker Desktop) don't get the
//     hosts entry, but the Windows host is always the WSL2 default
//     nameserver, so this catches the "Ollama on Windows" case.
//   - Always fall back to 127.0.0.1. Native Linux Docker reaches the
//     host loopback via the `extra_hosts: host-gateway` mapping,
//     which on the host is just localhost. On WSL this also catches
//     the "Ollama running inside the WSL distro" case.
func candidateProbeURLs(raw string) []string {
	u, err := url.Parse(raw)
	if err != nil {
		return []string{raw}
	}
	host, port, splitErr := net.SplitHostPort(u.Host)
	if splitErr != nil {
		host = u.Host
		port = ""
	}
	if host != "host.docker.internal" {
		return []string{raw}
	}

	candidates := []string{raw}
	seen := map[string]struct{}{raw: {}}
	add := func(replacement string) {
		v := *u
		if port == "" {
			v.Host = replacement
		} else {
			v.Host = net.JoinHostPort(replacement, port)
		}
		s := v.String()
		if _, dup := seen[s]; dup {
			return
		}
		seen[s] = struct{}{}
		candidates = append(candidates, s)
	}

	if isWSLFn() {
		if hostIP := wslHostIPFn(); hostIP != "" {
			add(hostIP)
		}
	}
	add("127.0.0.1")
	return candidates
}

func threadOrPickerHint(thread string) string {
	if thread != "" && thread != "picker" {
		return thread
	}
	return "created on first attach"
}

// persistHostOS records the launcher's OS family so telemetry inside the
// Linux langgraph container can report the real host (linux/darwin/windows)
// instead of platform.system() from the container. Only the family token is
// stored — no version or other host details.
func persistHostOS(env map[string]string) error {
	family := platform.HostOSFamily()
	if family == "" {
		return nil
	}
	if config.Get(env, "DECEPTICON_HOST_OS", "") != family {
		if err := config.SetEnvKey(config.EnvPath(), "DECEPTICON_HOST_OS", family); err != nil {
			ui.Warning("Could not set DECEPTICON_HOST_OS in .env: " + err.Error())
		}
	}
	env["DECEPTICON_HOST_OS"] = family
	return os.Setenv("DECEPTICON_HOST_OS", family)
}
