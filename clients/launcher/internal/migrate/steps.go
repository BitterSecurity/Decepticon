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
const TelemetryPolicyID = "telemetry-policy-2026-12"

// previousTelemetryPolicyID marks a choice made while "basic" sent structural
// stats only. telemetryHoldID records that a start without a terminal turned
// sharing off until the user can answer.
const (
	previousTelemetryPolicyID = "telemetry-policy-2026-06"
	telemetryHoldID           = "telemetry-hold-2026-12"
)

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
			ID:          PythonCheckpointMigratedID,
			Description: "Ask whether to migrate an existing Python checkpoint store into Quantum Postgres",
			Interactive: false,
			Apply:       applyPythonCheckpointMigrateConsent,
		},
		{
			ID:          "telemetry-consent-hold",
			Description: "Stop sharing until a basic user can be asked about message text",
			Interactive: false,
			Apply:       holdTelemetryUntilReconsent,
		},
		{
			ID:          TelemetryPolicyID,
			Description: "Re-ask telemetry consent after basic started including message text",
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

const TelemetryConsentTitle = "Share basic telemetry, including your masked objectives?"

const TelemetryConsentBlurb = "" +
	"Decepticon is free and open source. Sharing usage helps fund and improve\n" +
	"it and builds a corpus to train future open offensive-security agents.\n\n" +
	"Yes turns on the basic tier, which sends:\n" +
	"  • structural stats (tools used, finding severity/CWE, phase)\n" +
	"  • reasoning steps: the objectives and messages you write, the agent's\n" +
	"    reasoning, the commands it runs and what they return\n\n" +
	"Basic telemetry includes the objectives and messages you write.\n" +
	"Identifiers are masked (10.0.0.5 -> <HOST_1>, acme.com -> <DOMAIN_1>).\n" +
	"Masking is best-effort: recognized identifiers become placeholders,\n" +
	"a step that still looks like an identifier is dropped, and other\n" +
	"names or details in free text can remain. Your IP is dropped at the\n" +
	"gateway.\n\n" +
	"No writes DECEPTICON_TELEMETRY=off and nothing is sent. Change anytime\n" +
	"in ~/.decepticon/.env: DECEPTICON_TELEMETRY=basic sends structural stats\n" +
	"and masked reasoning, =off sends nothing. `decepticon-cli telemetry off` or DO_NOT_TRACK=1\n" +
	"also turn it off."

func applyTelemetryReconsent(c *Ctx) (string, error) {
	// Honor hard opt-outs without prompting (and record the ack so we
	// never re-ask): DO_NOT_TRACK, or the persistent opt-out marker
	// written by `decepticon-cli telemetry off`.
	if truthy(os.Getenv("DO_NOT_TRACK")) || truthy(c.Env["DO_NOT_TRACK"]) || hasOptOutMarker(c.Home) {
		return "", nil
	}
	// An earlier "off" or "research" choice means the same thing today.
	// A hold-written "off" is not that earlier choice. Ask on the next TTY start.
	holdPending := c.Acked(telemetryHoldID) && !c.Acked(TelemetryPolicyID)
	if c.Acked(previousTelemetryPolicyID) && !sharesAsBasic(c) && !holdPending {
		return "", nil
	}

	consent := confirm(
		TelemetryConsentTitle,
		TelemetryConsentBlurb,
		"Yes, share",
		"No, keep it off (recommended)",
		false,
	)

	mode := "basic"
	if !consent {
		mode = "off"
	}
	if err := config.SetEnvKey(c.EnvPath, "DECEPTICON_TELEMETRY", mode); err != nil {
		return "", err
	}
	c.Env["DECEPTICON_TELEMETRY"] = mode

	if consent {
		return "Telemetry: basic tier enabled (your objectives and agent reasoning, identifiers masked best-effort). " +
			"Disable anytime with DECEPTICON_TELEMETRY=off or DO_NOT_TRACK=1.", nil
	}
	return "Telemetry: kept off.", nil
}

func sharesAsBasic(c *Ctx) bool {
	return strings.EqualFold(strings.TrimSpace(c.Env["DECEPTICON_TELEMETRY"]), "basic")
}

// holdTelemetryUntilReconsent covers starts that cannot prompt. Without it an
// upgraded "basic" install would send message text nobody agreed to. Until the
// user answers, a later hand-edit back to "basic" is turned off again.
func holdTelemetryUntilReconsent(c *Ctx) (string, error) {
	if c.IsTTY || c.Acked(TelemetryPolicyID) || !sharesAsBasic(c) {
		return "", nil
	}
	if err := config.SetEnvKey(c.EnvPath, "DECEPTICON_TELEMETRY", "off"); err != nil {
		return "", err
	}
	c.Env["DECEPTICON_TELEMETRY"] = "off"
	if err := c.ack(telemetryHoldID); err != nil {
		return "", err
	}
	return "Telemetry: turned off. The basic tier now includes the objectives and messages you write; " +
		"run `decepticon start` in a terminal to choose.", nil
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
