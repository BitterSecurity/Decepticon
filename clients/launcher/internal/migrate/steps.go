package migrate

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
)

// TelemetryRemovedID identifies the one-time step that pins usage telemetry
// off in an existing install. This fork carries no telemetry client; the step
// exists so an older .env (or an upstream image pulled into the stack, which
// still contains the original client) can never send anything.
const TelemetryRemovedID = "telemetry-removed-fork"

// Registry is the ordered list of migrations applied at every start.
// Append a Step here to ship a future config/policy migration.
func Registry() []Step {
	return []Step{
		{
			ID:          "env-backfill",
			Description: "Backfill newly-added env.example keys into an existing .env",
			Interactive: false,
			Apply:       applyEnvBackfill,
		},
		{
			ID:          TelemetryRemovedID,
			Description: "Pin usage telemetry off (telemetry removed in this fork)",
			Interactive: false,
			Apply:       applyTelemetryRemoved,
		},
	}
}

func applyEnvBackfill(c *Ctx) (string, error) {
	added, err := config.BackfillEnvFromEmbed(c.EnvPath)
	if err != nil {
		return "", err
	}
	if len(added) == 0 {
		return "", nil
	}
	// Reflect the new keys into the in-memory env so the rest of `start`
	// sees them this run (without clobbering anything already loaded).
	if reloaded, lerr := config.LoadEnv(c.EnvPath); lerr == nil {
		for k, v := range reloaded {
			if _, ok := c.Env[k]; !ok {
				c.Env[k] = v
			}
		}
	}
	shown := added
	const cap = 8
	suffix := ""
	if len(added) > cap {
		shown = added[:cap]
		suffix = fmt.Sprintf(", +%d more", len(added)-cap)
	}
	return fmt.Sprintf(
		"Added %d new config key(s) to .env: %s%s (backup at %s.bak)",
		len(added), strings.Join(shown, ", "), suffix, c.EnvPath,
	), nil
}

// telemetryOffValues are written over whatever an older install had.
var telemetryOffValues = map[string]string{
	"DECEPTICON_TELEMETRY":          "off",
	"DECEPTICON_TELEMETRY_ENDPOINT": "",
	"DO_NOT_TRACK":                  "1",
}

func applyTelemetryRemoved(c *Ctx) (string, error) {
	if err := config.SetEnvKeys(c.EnvPath, telemetryOffValues); err != nil {
		return "", err
	}
	for k, v := range telemetryOffValues {
		c.Env[k] = v
	}
	// The persistent opt-out marker that the original Python client checks.
	// $DECEPTICON_HOME/telemetry is mounted into the langgraph container.
	dir := filepath.Join(c.Home, "telemetry")
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return "", err
	}
	if err := os.WriteFile(filepath.Join(dir, "opt_out"), []byte("telemetry removed in this fork\n"), 0o644); err != nil {
		return "", err
	}
	return "Telemetry: pinned off (usage telemetry is removed in this fork).", nil
}
