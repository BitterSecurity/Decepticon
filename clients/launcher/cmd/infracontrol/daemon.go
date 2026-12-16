package infracontrol

import (
	"context"
	"fmt"
	"log/slog"
	"os"
	"os/signal"
	"path/filepath"
	"strconv"
	"syscall"
	"time"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/credentialmirror"
	internal "github.com/BitterSecurity/Decepticon/clients/launcher/internal/infracontrol"
	"github.com/spf13/cobra"
)

var daemonCmd = &cobra.Command{
	Use:   "daemon",
	Short: "Run the infracontrol daemon in the foreground",
	Long: `Runs the infracontrol HTTP server on the Unix domain socket at
$DECEPTICON_HOME/run/ops.sock. Intended to be supervised by
` + "`decepticon start`" + ` (which spawns it detached and writes the
PID file). Operators can also invoke it directly for debugging:

    DECEPTICON_HOME=/tmp/dogfood decepticon infracontrol daemon

ADR-0006 §1' is the authoritative spec.`,
	RunE: runDaemon,
}

func runDaemon(_ *cobra.Command, _ []string) error {
	if err := internal.EnsureRunDir(); err != nil {
		return fmt.Errorf("infracontrol: ensure run dir: %w", err)
	}

	allow, err := internal.LoadAllowlist()
	if err != nil {
		return err
	}

	backend := internal.NewDockerComposeBackend()

	// Wire the launcher's compose override into the backend so
	// docker compose sees the langgraph socket bind-mount that
	// the agent needs to reach this daemon. `make dev` / `make smoke`
	// won't include this file, so they stay daemon-less by design.
	overridePath := filepath.Join(filepath.Dir(backend.ComposeFile), "docker-compose.opscontrol.yml")
	if _, err := os.Stat(overridePath); err == nil {
		backend.ExtraFiles = append(backend.ExtraFiles, overridePath)
	}

	// The overlay templates ${DECEPTICON_OPSCONTROL_SOCK_HOST} into
	// langgraph's bind mount. Export it BEFORE the first compose call
	// so the daemon's spawn of bhce / c2-sliver / … produces the same
	// langgraph mount the launcher would have produced. Without this
	// the overlay either fails to interpolate (compose errors loudly)
	// or, with the old `:-/dev/null` fallback, silently mounts
	// /dev/null and the agent-side OpsControlClient hits ECONNREFUSED
	// at runtime.
	if err := os.Setenv("DECEPTICON_OPSCONTROL_SOCK_HOST", internal.HostSocketPath()); err != nil {
		return fmt.Errorf("infracontrol: export socket path: %w", err)
	}
	if err := os.Setenv("DECEPTICON_CREDENTIAL_MIRROR_ROOT", credentialmirror.Root(config.DecepticonHome())); err != nil {
		return fmt.Errorf("infracontrol: export credential mirror root: %w", err)
	}

	logger := slog.New(slog.NewTextHandler(os.Stderr, &slog.HandlerOptions{Level: slog.LevelInfo}))
	server := internal.NewServer(backend, allow, logger)

	// Write the PID file so `decepticon stop` knows who to signal.
	// We write our own PID (not the parent shell's) so that a
	// foreground run still places a valid marker.
	pidPath := internal.PIDFilePath()
	if err := os.WriteFile(pidPath, []byte(strconv.Itoa(os.Getpid())), 0o600); err != nil {
		return fmt.Errorf("infracontrol: write pid file: %w", err)
	}
	defer os.Remove(pidPath)

	ctx, cancel := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer cancel()
	go func() {
		ticker := time.NewTicker(5 * time.Second)
		defer ticker.Stop()
		for {
			select {
			case <-ctx.Done():
				return
			case <-ticker.C:
				if err := credentialmirror.Sync(config.DecepticonHome()); err != nil && !os.IsNotExist(err) {
					logger.Warn("credential mirror heartbeat failed", "error", err)
				}
			}
		}
	}()

	socketPath := internal.HostSocketPath()

	if err := server.Listen(ctx, socketPath); err != nil && err != context.Canceled {
		return err
	}
	logger.Info("infracontrol daemon stopped")
	return nil
}
