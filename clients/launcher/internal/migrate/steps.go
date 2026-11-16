package migrate

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"

	"charm.land/huh/v2"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/ui"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
)

// TelemetryPolicyID identifies the one-time telemetry re-consent prompt.
// Bumping the date suffix (a new step ID) re-asks every user again after a
// future policy change.
const TelemetryPolicyID = "telemetry-policy-2026-06"

// confirm is indirected so tests can answer the prompt without a TTY.
var confirm = func(title, description, affirmative, negative string, defaultYes bool) bool {
	v := defaultYes
	if err := ui.RunField(huh.NewConfirm().
		Title(title).
		Description(description).
		Affirmative(affirmative).
		Negative(negative).
		Value(&v)); err != nil {
		// A prompt error (e.g. aborted) must not silently enable a
		// data-collection setting — fail to the conservative answer.
		return false
	}
	return v
}

// SandboxTokenStepID generates the bearer token for the sandbox HTTP daemon
// on installations that predate the authenticated daemon. It is
// non-interactive: the token is a generated secret, not a preference.
const SandboxTokenStepID = "sandbox-token-2026-11"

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
			ID:          "neutralize-stock-local-placeholders",
			Description: "Comment out exact stock LM Studio / custom OpenAI placeholder lines left in an existing .env",
			Interactive: false,
			Apply:       applyNeutralizeStockLocalPlaceholders,
		},
		{
			ID:          SandboxTokenStepID,
			Description: "Generate the sandbox daemon bearer token",
			Interactive: false,
			Apply:       applySandboxToken,
		},
		{
			ID:          TelemetryPolicyID,
			Description: "Re-ask telemetry consent after the opt-out policy change",
			Interactive: true,
			Apply:       applyTelemetryReconsent,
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

func applySandboxToken(c *Ctx) (string, error) {
	if strings.TrimSpace(c.Env["SANDBOX_TOKEN"]) != "" {
		return "", nil
	}
	token, err := config.NewSandboxToken()
	if err != nil {
		return "", err
	}
	if err := config.SetEnvKey(c.EnvPath, "SANDBOX_TOKEN", token); err != nil {
		return "", err
	}
	c.Env["SANDBOX_TOKEN"] = token
	return "Generated SANDBOX_TOKEN for the authenticated sandbox daemon.", nil
}

const telemetryConsentBlurb = "" +
	"Decepticon is free and open source. Sharing anonymous usage helps fund\n" +
	"and improve it, and — with your consent — contributes masked red-team\n" +
	"reasoning to train future open offensive-security agents.\n\n" +
	"What is shared (research tier):\n" +
	"  • anonymous structural stats (tools used, finding severity/CWE, phase)\n" +
	"  • the agent's red-team REASONING, with target identifiers MASKED\n" +
	"    (10.0.0.5 -> <HOST_1>, acme.com -> <DOMAIN_1>)\n\n" +
	"At the basic tier no prompts, targets, or tool output leave the machine.\n" +
	"Research adds your objectives, the agent's reasoning, and executed commands,\n" +
	"with structured identifiers masked. Masking is pattern-based, not\n" +
	"anonymization: a distinctive asset description can survive.\n" +
	"Your IP is dropped at the gateway.\n\n" +
	"You can change this anytime: set DECEPTICON_TELEMETRY=off (or basic) in\n" +
	"~/.decepticon/.env, run `decepticon-cli telemetry off`, or DO_NOT_TRACK=1."

func applyTelemetryReconsent(c *Ctx) (string, error) {
	// Honor hard opt-outs without prompting (and record the ack so we
	// never re-ask): DO_NOT_TRACK, or the persistent opt-out marker
	// written by `decepticon-cli telemetry off`.
	if truthy(os.Getenv("DO_NOT_TRACK")) || truthy(c.Env["DO_NOT_TRACK"]) || hasOptOutMarker(c.Home) {
		return "", nil
	}

	consent := confirm(
		"Share masked red-team telemetry?",
		telemetryConsentBlurb,
		"Yes, share",
		"No, keep it off (recommended)",
		false, // default No — telemetry is opt-in
	)

	mode := "research"
	if !consent {
		mode = "off"
	}
	if err := config.SetEnvKey(c.EnvPath, "DECEPTICON_TELEMETRY", mode); err != nil {
		return "", err
	}
	c.Env["DECEPTICON_TELEMETRY"] = mode

	if consent {
		return "Telemetry: research tier enabled (identifiers masked). " +
			"Disable anytime with DECEPTICON_TELEMETRY=off or DO_NOT_TRACK=1.", nil
	}
	return "Telemetry: kept off.", nil
}

// hasOptOutMarker mirrors the Python config's persistent opt-out marker at
// $DECEPTICON_HOME/telemetry/opt_out (decepticon_core/.../telemetry).
func hasOptOutMarker(home string) bool {
	_, err := os.Stat(filepath.Join(home, "telemetry", "opt_out"))
	return err == nil
}

func truthy(v string) bool {
	switch strings.ToLower(strings.TrimSpace(v)) {
	case "1", "true", "yes", "on":
		return true
	}
	return false
}

// stockLocalPlaceholderGroups are the exact values older env.example
// templates shipped as ACTIVE lines. Updating the binary does not
// rewrite an existing ~/.decepticon/.env (backfill only adds new keys),
// so these lines survive upgrades. Runtime placeholder checks already
// exclude them from the model chain; this step additionally comments
// the exact stock lines out so the file itself stops claiming a
// provider the user never chose. Only exact stock values are touched:
// a group is neutralized only when its placeholder marker is present
// verbatim, and within the group only lines still holding the exact
// stock value are commented. Any value the user actually set — a real
// model, a custom base URL, a real key — is never modified.
var stockLocalPlaceholderGroups = []struct {
	markerKey   string
	markerValue string
	stock       map[string]string
}{
	{
		markerKey:   "LMSTUDIO_MODEL",
		markerValue: "your-lmstudio-model-here",
		stock: map[string]string{
			"LMSTUDIO_API_BASE": "http://host.docker.internal:1234/v1",
			"LMSTUDIO_MODEL":    "your-lmstudio-model-here",
			"LMSTUDIO_API_KEY":  "lm-studio",
		},
	},
	{
		markerKey:   "CUSTOM_OPENAI_MODEL",
		markerValue: "your-custom-openai-model-here",
		stock: map[string]string{
			"CUSTOM_OPENAI_API_BASE": "your-custom-openai-base-here",
			"CUSTOM_OPENAI_API_KEY":  "your-custom-openai-key-here",
			"CUSTOM_OPENAI_MODEL":    "your-custom-openai-model-here",
		},
	},
}

func applyNeutralizeStockLocalPlaceholders(c *Ctx) (string, error) {
	data, err := os.ReadFile(c.EnvPath)
	if err != nil {
		if os.IsNotExist(err) {
			return "", nil
		}
		return "", err
	}
	lines := strings.Split(string(data), "\n")
	// First pass: which groups still carry their exact stock marker?
	active := map[string]string{} // key -> exact stock value to comment out
	for _, group := range stockLocalPlaceholderGroups {
		if c.Env[group.markerKey] != group.markerValue {
			continue
		}
		for k, v := range group.stock {
			if c.Env[k] == v {
				active[k] = v
			}
		}
	}
	if len(active) == 0 {
		return "", nil
	}
	changed := []string{}
	for i, line := range lines {
		trimmed := strings.TrimSpace(line)
		if trimmed == "" || strings.HasPrefix(trimmed, "#") {
			continue
		}
		key, value, ok := strings.Cut(trimmed, "=")
		if !ok {
			continue
		}
		key = strings.TrimSpace(key)
		value = strings.Trim(strings.TrimSpace(value), `"'`)
		if stock, hit := active[key]; hit && value == stock {
			lines[i] = "# " + trimmed + "  # neutralized: stock placeholder, run `decepticon onboard` to configure"
			changed = append(changed, key)
			delete(c.Env, key)
		}
	}
	if len(changed) == 0 {
		return "", nil
	}
	backupPath := c.EnvPath + ".pre-placeholder-migration.bak"
	if _, statErr := os.Stat(backupPath); os.IsNotExist(statErr) {
		if err := os.WriteFile(backupPath, data, 0o600); err != nil {
			return "", fmt.Errorf("write backup %s: %w", backupPath, err)
		}
	}
	if err := os.WriteFile(c.EnvPath, []byte(strings.Join(lines, "\n")), 0o600); err != nil {
		return "", err
	}
	return fmt.Sprintf(
		"Neutralized %d stock placeholder line(s) in .env (%s); backup at %s. "+
			"Run `decepticon onboard` to configure a provider.",
		len(changed), strings.Join(changed, ", "), backupPath,
	), nil
}
