package cmd

import (
	"bytes"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/compose"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/infracontrol"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/ui"
	"github.com/spf13/cobra"
)

const legacySaltMarker = "DECEPTICON_LEGACY_LITELLM_SALT"

var legacyCredentialDefaults = map[string][]string{
	"LITELLM_MASTER_KEY": {"sk-decepticon-master"},
	"LITELLM_SALT_KEY":   {"sk-decepticon-salt-change-me", "sk-decepticon-salt"},
	"POSTGRES_PASSWORD":  {"decepticon"},
	"NEO4J_PASSWORD":     {"decepticon-graph"},
}

// bhceCredentialDefaults are the formerly published BHCE compose defaults.
// Kept separate from legacyCredentialDefaults: a BHCE-only legacy install
// must not trigger the main-database credential rotation migration.
var bhceCredentialDefaults = map[string][]string{
	"BHCE_POSTGRES_PASSWORD":      {"bhce-decepticon-local"},
	"BHCE_NEO4J_PASSWORD":         {"decepticon-bhce-graph"},
	"BHCE_DEFAULT_ADMIN_PASSWORD": {"DecepticonBhceLocal2026!"},
	"BHCE_JWT_SIGNING_KEY":        {"decepticon-bhce-jwt-signing-key-do-not-use-in-prod-do-not-use-in-prod"},
}

type credentialMigrationState struct {
	Updates map[string]string `json:"updates"`
}

type credentialDatabaseOps struct {
	up       func() error
	postgres func(string) error
	neo4j    func(map[string]string, string) error
}

func isLegacyCredential(env map[string]string, key string) bool {
	value := strings.TrimSpace(env[key])
	if value == "" {
		return true
	}
	for _, defaults := range []map[string][]string{legacyCredentialDefaults, bhceCredentialDefaults} {
		for _, fallback := range defaults[key] {
			if value == fallback {
				return true
			}
		}
	}
	return false
}

// bhceVolumePresence is the result of probing for a pre-existing database
// volume, used to decide whether changing its credential in .env is safe.
type bhceVolumePresence int

const (
	bhceVolumeAbsent bhceVolumePresence = iota
	bhceVolumePresent
	bhceVolumeUnknown
)

// Volume probes are indirected so tests can model independent database state.
var bhceNeo4jVolumePresenceFn = defaultBHCENeo4jVolumePresence
var bhcePostgresVolumePresenceFn = defaultBHCEPostgresVolumePresence

// defaultBHCENeo4jVolumePresence inspects the Compose project's
// bhce_neo4j_data volume. Only a definitive "No such volume" counts as
// absent; any other failure (daemon unreachable, ...) is unknown, and
// callers must not rotate destructively on unknown either.
func defaultBHCENeo4jVolumePresence() bhceVolumePresence {
	return bhceComposeVolumePresence("bhce_neo4j_data")
}

// BHCE stores the admin account in the shared postgres_data volume, even
// when its dedicated Neo4j volume has been removed.
func defaultBHCEPostgresVolumePresence() bhceVolumePresence {
	return bhceComposeVolumePresence("postgres_data")
}

func bhceComposeVolumePresence(suffix string) bhceVolumePresence {
	c := compose.New()
	volume := infracontrol.ComposeProjectName() + "_" + suffix
	out, err := exec.Command(c.Runtime.Bin, "volume", "inspect", volume).CombinedOutput()
	if err == nil {
		return bhceVolumePresent
	}
	if strings.Contains(string(out), "No such volume") {
		return bhceVolumeAbsent
	}
	return bhceVolumeUnknown
}

// ensureBHCECredentials fills missing (or formerly-default) BHCE secrets so
// compose's required interpolations render on installs predating generated
// BHCE credentials, and persists the generated values to .env. Existing
// custom values are kept. The BHCE Postgres role password is repaired to
// the persisted value by the bhce-postgres-init sidecar on `ad` start.
//
// Neo4j credentials survive in bhce_neo4j_data; the BHCE admin account
// survives in shared postgres_data. Volume presence cannot prove that the
// admin account exists. The ad activation path checks installations rows
// before replacing a legacy admin secret. Changing .env alone cannot
// change an already-initialized credential.
func ensureBHCECredentials(env map[string]string) error {
	return ensureBHCECredentialsAnnounce(env, true)
}

// ensureBHCECredentialsAnnounce is ensureBHCECredentials with optional
// user-facing announcements. The pre-run hook calls it quietly so
// read-only/JSON commands (doctor, status) never get extra stdout.
func ensureBHCECredentialsAnnounce(env map[string]string, announce bool) error {
	missing := false
	for key := range bhceCredentialDefaults {
		if isLegacyCredential(env, key) {
			missing = true
			break
		}
	}
	if !missing {
		return nil
	}
	secrets, err := config.NewInstallationSecrets()
	if err != nil {
		return fmt.Errorf("generate BHCE credentials: %w", err)
	}
	updates, keptExisting, generatedAny := bhceCredentialUpdates(env, secrets)
	if len(updates) > 0 {
		if err := config.SetEnvKeys(config.EnvPath(), updates); err != nil {
			return fmt.Errorf("save BHCE credentials: %w", err)
		}
		for key, value := range updates {
			env[key] = value
		}
	}
	if announce && keptExisting {
		ui.Warning("Existing BloodHound CE database data was detected (or could not be ruled out): retained legacy credentials in " + config.EnvPath() + ". Neo4j's password lives in bhce_neo4j_data; the BHCE admin account lives in postgres_data. Changing .env alone does not rotate either existing credential; rotate it in the corresponding database and update .env to match.")
	}
	if announce && generatedAny {
		ui.Success("Generated missing BloodHound (BHCE) credentials in " + config.EnvPath())
	}
	return nil
}

// bhceCredentialUpdates computes missing BHCE credential repairs in memory
// without writing .env, so onboarding can stage them until setup saves.
func bhceCredentialUpdates(env map[string]string, secrets config.InstallationSecrets) (map[string]string, bool, bool) {
	generated := map[string]string{
		"BHCE_POSTGRES_PASSWORD":      secrets.BhcePostgresPassword,
		"BHCE_NEO4J_PASSWORD":         secrets.BhceNeo4jPassword,
		"BHCE_DEFAULT_ADMIN_PASSWORD": secrets.BhceDefaultAdminPassword,
		"BHCE_JWT_SIGNING_KEY":        secrets.BhceJWTSigningKey,
	}
	updates := map[string]string{}
	keptExisting := false
	generatedAny := false
	for key := range bhceCredentialDefaults {
		if !isLegacyCredential(env, key) {
			continue
		}
		if key == "BHCE_NEO4J_PASSWORD" || key == "BHCE_DEFAULT_ADMIN_PASSWORD" {
			var presence bhceVolumePresence
			if key == "BHCE_NEO4J_PASSWORD" {
				presence = bhceNeo4jVolumePresenceFn()
			} else {
				presence = bhcePostgresVolumePresenceFn()
			}
			if presence != bhceVolumeAbsent {
				keptExisting = true
				if strings.TrimSpace(env[key]) == "" {
					updates[key] = bhceCredentialDefaults[key][0]
				}
				continue
			}
		}
		updates[key] = generated[key]
		generatedAny = true
	}
	return updates, keptExisting, generatedAny
}

// ensureBHCEForCommand is the root pre-run heal: every command that
// resolves the Compose model (stop, update's pull, logs, status, ...)
// needs the required BHCE interpolations to render on upgraded installs,
// not just `start`. Best-effort and silent by design — fresh installs
// have no .env yet (onboard owns creation), doctor must stay able to
// diagnose a broken .env, and the start path re-runs the ensure strictly
// (announced) so real failures still surface there.
func ensureBHCEForCommand(cmd *cobra.Command) {
	if cmd == onboardCmd || !config.EnvExists() {
		return
	}
	env, err := config.LoadEnv(config.EnvPath())
	if err != nil {
		return
	}
	_ = ensureBHCECredentialsAnnounce(env, false)
}

// ensureQuantumAPITokenForCommand heals a missing local agent API token on
// upgraded installs for every command that renders Compose. Best-effort and
// silent, like ensureBHCEForCommand; start re-runs it strictly.
func ensureQuantumAPITokenForCommand(cmd *cobra.Command) {
	if cmd == onboardCmd || !config.EnvExists() {
		return
	}
	env, err := config.LoadEnv(config.EnvPath())
	if err != nil {
		return
	}
	_ = ensureQuantumAPIToken(env)
}

func needsLegacyCredentialMigration(env map[string]string) bool {
	for key := range legacyCredentialDefaults {
		if key == "LITELLM_SALT_KEY" && env[legacySaltMarker] == "true" && strings.TrimSpace(env[key]) != "" {
			continue
		}
		if isLegacyCredential(env, key) {
			return true
		}
	}
	return false
}

func migrateLegacyCredentials(env map[string]string) error {
	var c *compose.Compose
	return migrateLegacyCredentialsWith(env, credentialDatabaseOps{
		up: func() error {
			c = compose.New()
			err := c.UpDatabases()
			c.RefreshPorts(env)
			return err
		},
		postgres: func(password string) error { return rotatePostgresPassword(c, password) },
		neo4j:    rotateNeo4jPassword,
	})
}

func migrationCompletionPath(home string) string {
	project := sha256.Sum256([]byte(infracontrol.ComposeProjectName()))
	return filepath.Join(home, fmt.Sprintf(".credential-migration-%x.complete", project[:8]))
}

func migrateLegacyCredentialsWith(env map[string]string, db credentialDatabaseOps) error {
	home := config.DecepticonHome()
	completionPath := migrationCompletionPath(home)
	statePath := filepath.Join(home, ".credential-migration.json")
	if !needsLegacyCredentialMigration(env) {
		if _, err := os.Stat(completionPath); err == nil {
			return nil
		} else if !os.IsNotExist(err) {
			return err
		}
		previous, err := config.LoadEnv(config.EnvPath() + ".before-credential-migration")
		if errors.Is(err, os.ErrNotExist) {
			return nil
		}
		if err != nil {
			return fmt.Errorf("read previous credentials: %w", err)
		}
		if err := syncStackDatabaseCredentials(env, previous, db); err != nil {
			return err
		}
		if err := markStackMigrationComplete(completionPath); err != nil {
			return err
		}
		if err := os.Remove(statePath); err != nil && !os.IsNotExist(err) {
			ui.Warning("Could not remove completed credential migration state: " + err.Error())
		}
		return nil
	}

	state, err := loadOrCreateCredentialState(statePath, env)
	if err != nil {
		return err
	}
	if err := backupLegacyEnv(config.EnvPath()); err != nil {
		return err
	}

	_, postgres := state.Updates["POSTGRES_PASSWORD"]
	_, neo4j := state.Updates["NEO4J_PASSWORD"]
	if postgres || neo4j {
		if err := db.up(); err != nil {
			return fmt.Errorf("start databases with existing credentials: %w", err)
		}
	}
	if postgres {
		if err := db.postgres(state.Updates["POSTGRES_PASSWORD"]); err != nil {
			return fmt.Errorf("rotate PostgreSQL password: %w", err)
		}
	}
	if neo4j {
		if err := db.neo4j(env, state.Updates["NEO4J_PASSWORD"]); err != nil {
			return fmt.Errorf("rotate Neo4j password: %w", err)
		}
	}
	if err := config.SetEnvKeys(config.EnvPath(), state.Updates); err != nil {
		return fmt.Errorf("save upgraded credentials: %w", err)
	}
	for key, value := range state.Updates {
		env[key] = value
	}
	if err := markStackMigrationComplete(completionPath); err != nil {
		return err
	}
	if err := os.Remove(statePath); err != nil {
		ui.Warning("Could not remove completed credential migration state: " + err.Error())
	}
	ui.Success("Legacy installation credentials upgraded; existing databases and workspace preserved.")
	ui.DimText("Original configuration backed up at " + config.EnvPath() + ".before-credential-migration")
	if env[legacySaltMarker] == "true" {
		ui.Warning("LiteLLM encryption salt was retained to keep stored provider credentials readable. Re-enter stored provider keys on a new installation to rotate it.")
	}
	return nil
}

func syncStackDatabaseCredentials(current, previous map[string]string, db credentialDatabaseOps) error {
	postgres := current["POSTGRES_PASSWORD"] != previous["POSTGRES_PASSWORD"]
	neo4j := current["NEO4J_PASSWORD"] != previous["NEO4J_PASSWORD"]
	if !postgres && !neo4j {
		return nil
	}
	if err := db.up(); err != nil {
		return fmt.Errorf("start databases for this stack: %w", err)
	}
	if postgres {
		if err := db.postgres(current["POSTGRES_PASSWORD"]); err != nil {
			return fmt.Errorf("rotate PostgreSQL password for this stack: %w", err)
		}
	}
	if neo4j {
		oldAuth := make(map[string]string, len(current))
		for key, value := range current {
			oldAuth[key] = value
		}
		oldAuth["NEO4J_PASSWORD"] = previous["NEO4J_PASSWORD"]
		if err := db.neo4j(oldAuth, current["NEO4J_PASSWORD"]); err != nil {
			return fmt.Errorf("rotate Neo4j password for this stack: %w", err)
		}
	}
	return nil
}

func markStackMigrationComplete(path string) error {
	if err := writeExclusivePrivate(path, []byte("complete\n")); err != nil && !os.IsExist(err) {
		return fmt.Errorf("mark stack credential migration complete: %w", err)
	}
	return nil
}

func loadOrCreateCredentialState(path string, env map[string]string) (credentialMigrationState, error) {
	if data, err := os.ReadFile(path); err == nil {
		var state credentialMigrationState
		if err := json.Unmarshal(data, &state); err != nil || len(state.Updates) == 0 {
			return credentialMigrationState{}, fmt.Errorf("invalid credential migration state at %s", path)
		}
		return state, nil
	} else if !os.IsNotExist(err) {
		return credentialMigrationState{}, err
	}
	secrets, err := config.NewInstallationSecrets()
	if err != nil {
		return credentialMigrationState{}, err
	}
	generated := map[string]string{
		"LITELLM_MASTER_KEY": secrets.LiteLLMMasterKey,
		"POSTGRES_PASSWORD":  secrets.PostgresPassword,
		"NEO4J_PASSWORD":     secrets.Neo4jPassword,
	}
	state := credentialMigrationState{Updates: map[string]string{}}
	for key, value := range generated {
		if isLegacyCredential(env, key) {
			state.Updates[key] = value
		}
	}
	if isLegacyCredential(env, "LITELLM_SALT_KEY") {
		state.Updates[legacySaltMarker] = "true"
		if strings.TrimSpace(env["LITELLM_SALT_KEY"]) == "" {
			state.Updates["LITELLM_SALT_KEY"] = "sk-decepticon-salt-change-me"
		}
	}
	data, err := json.Marshal(state)
	if err != nil {
		return credentialMigrationState{}, err
	}
	if err := writeExclusivePrivate(path, data); err != nil {
		return credentialMigrationState{}, err
	}
	return state, nil
}

func backupLegacyEnv(path string) error {
	data, err := os.ReadFile(path)
	if err != nil {
		return err
	}
	backup := path + ".before-credential-migration"
	if err := writeExclusivePrivate(backup, data); err != nil && !os.IsExist(err) {
		return fmt.Errorf("back up configuration: %w", err)
	}
	return nil
}

func writeExclusivePrivate(path string, data []byte) (retErr error) {
	f, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		return err
	}
	defer func() {
		_ = f.Close()
		if retErr != nil {
			_ = os.Remove(path)
		}
	}()
	if _, err := f.Write(data); err != nil {
		return err
	}
	return f.Sync()
}

func rotatePostgresPassword(c *compose.Compose, password string) error {
	cmd := exec.Command(c.Runtime.ContainerBin(), "exec", "-i", compose.ContainerName("postgres"),
		"psql", "-U", "decepticon", "-d", "postgres", "-v", "ON_ERROR_STOP=1")
	cmd.Stdin = strings.NewReader("ALTER ROLE decepticon WITH PASSWORD '" + password + "';\n")
	_, err := cmd.CombinedOutput()
	if err != nil {
		return fmt.Errorf("psql failed: %w", err)
	}
	return nil
}

func rotateNeo4jPassword(env map[string]string, newPassword string) error {
	port := config.Get(env, "NEO4J_HTTP_PORT", "7474")
	if override := os.Getenv("NEO4J_HTTP_PORT"); override != "" {
		port = override
	}
	portNumber, err := strconv.Atoi(port)
	if err != nil || portNumber < 1 || portNumber > 65535 {
		return fmt.Errorf("invalid NEO4J_HTTP_PORT")
	}
	endpoint := "http://127.0.0.1:" + port + "/db/system/tx/commit"
	oldPassword := config.Get(env, "NEO4J_PASSWORD", "decepticon-graph")
	client := &http.Client{Timeout: 20 * time.Second}
	if ok, err := neo4jStatement(client, endpoint, newPassword, "SHOW CURRENT USER", nil); err != nil {
		return err
	} else if ok {
		return nil
	}
	if ok, err := neo4jStatement(client, endpoint, oldPassword, "SHOW CURRENT USER", nil); err != nil {
		return err
	} else if !ok {
		return fmt.Errorf("neither existing nor pending Neo4j password authenticates; migration state retained")
	}
	parameters := map[string]string{"old": oldPassword, "new": newPassword}
	if ok, err := neo4jStatement(client, endpoint, oldPassword,
		"ALTER CURRENT USER SET PASSWORD FROM $old TO $new", parameters); err != nil {
		return err
	} else if !ok {
		return fmt.Errorf("Neo4j rejected the existing password")
	}
	if ok, err := neo4jStatement(client, endpoint, newPassword, "SHOW CURRENT USER", nil); err != nil {
		return err
	} else if !ok {
		return fmt.Errorf("Neo4j did not accept the upgraded password")
	}
	return nil
}

func neo4jStatement(client *http.Client, endpoint, password, statement string, parameters map[string]string) (bool, error) {
	body, err := json.Marshal(map[string]any{
		"statements": []any{map[string]any{"statement": statement, "parameters": parameters}},
	})
	if err != nil {
		return false, err
	}
	req, err := http.NewRequest(http.MethodPost, endpoint, bytes.NewReader(body))
	if err != nil {
		return false, err
	}
	req.SetBasicAuth("neo4j", password)
	req.Header.Set("Content-Type", "application/json")
	resp, err := client.Do(req)
	if err != nil {
		return false, err
	}
	defer resp.Body.Close()
	if resp.StatusCode == http.StatusUnauthorized {
		return false, nil
	}
	if resp.StatusCode != http.StatusOK {
		return false, fmt.Errorf("Neo4j returned HTTP %d", resp.StatusCode)
	}
	var result struct {
		Errors []struct {
			Code string `json:"code"`
		} `json:"errors"`
	}
	if err := json.NewDecoder(io.LimitReader(resp.Body, 1<<20)).Decode(&result); err != nil {
		return false, err
	}
	if len(result.Errors) > 0 {
		return false, fmt.Errorf("Neo4j returned %s", result.Errors[0].Code)
	}
	return true, nil
}
