package cmd

import (
	"encoding/json"
	"errors"
	"maps"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"path/filepath"
	"reflect"
	"runtime"
	"strings"
	"testing"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
)

func TestMigrateLegacyCredentialsPreservesConfiguredDatabasePasswords(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	path := filepath.Join(home, ".env")
	seed := "LITELLM_MASTER_KEY=sk-decepticon-master\nLITELLM_SALT_KEY=sk-decepticon-salt-change-me\nPOSTGRES_PASSWORD=custom-postgres\nNEO4J_PASSWORD=custom-neo4j\nDECEPTICON_AUTH_PRIORITY=openai_oauth\n"
	if err := os.WriteFile(path, []byte(seed), 0o600); err != nil {
		t.Fatal(err)
	}
	env, err := config.LoadEnv(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := migrateLegacyCredentials(env); err != nil {
		t.Fatal(err)
	}
	if err := migrateLegacyCredentials(env); err != nil {
		t.Fatalf("second start should not repeat migration: %v", err)
	}
	if env["LITELLM_MASTER_KEY"] == "sk-decepticon-master" || env[legacySaltMarker] != "true" {
		t.Fatal("master key was not rotated or legacy salt was not marked")
	}
	if env["POSTGRES_PASSWORD"] != "custom-postgres" || env["NEO4J_PASSWORD"] != "custom-neo4j" {
		t.Fatal("working database passwords were changed")
	}
	if err := checkDefaultCredentials(env); err != nil {
		t.Fatal(err)
	}
	saved, err := config.LoadEnv(path)
	if err != nil || !reflect.DeepEqual(env, saved) {
		t.Fatal("on-disk configuration differs from running configuration")
	}
}

func stubBHCEVolumePresence(t *testing.T, presence bhceVolumePresence) {
	t.Helper()
	orig := bhceNeo4jVolumePresenceFn
	bhceNeo4jVolumePresenceFn = func() bhceVolumePresence { return presence }
	t.Cleanup(func() { bhceNeo4jVolumePresenceFn = orig })
	stubBHCEPostgresVolumePresence(t, presence)
}

func stubBHCEPostgresVolumePresence(t *testing.T, presence bhceVolumePresence) {
	t.Helper()
	orig := bhcePostgresVolumePresenceFn
	bhcePostgresVolumePresenceFn = func() bhceVolumePresence { return presence }
	t.Cleanup(func() { bhcePostgresVolumePresenceFn = orig })
}

func TestEnsureBHCECredentialsFillsMissingAndRotatesDefaults(t *testing.T) {
	stubBHCEVolumePresence(t, bhceVolumeAbsent)
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	path := filepath.Join(home, ".env")
	seed := "BHCE_POSTGRES_PASSWORD=custom-bhce-postgres\nBHCE_NEO4J_PASSWORD=decepticon-bhce-graph\n"
	if err := os.WriteFile(path, []byte(seed), 0o600); err != nil {
		t.Fatal(err)
	}
	env, err := config.LoadEnv(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := ensureBHCECredentials(env); err != nil {
		t.Fatal(err)
	}
	if env["BHCE_POSTGRES_PASSWORD"] != "custom-bhce-postgres" {
		t.Fatal("custom BHCE Postgres password was changed")
	}
	if env["BHCE_NEO4J_PASSWORD"] == "" || env["BHCE_NEO4J_PASSWORD"] == "decepticon-bhce-graph" {
		t.Fatal("former BHCE Neo4j default was not rotated")
	}
	for _, key := range []string{"BHCE_DEFAULT_ADMIN_PASSWORD", "BHCE_JWT_SIGNING_KEY"} {
		if env[key] == "" {
			t.Fatalf("missing %s was not generated", key)
		}
	}
	saved, err := config.LoadEnv(path)
	if err != nil || !reflect.DeepEqual(env, saved) {
		t.Fatal("on-disk BHCE credentials differ from running configuration")
	}
	// Second call is a no-op: generated values stay stable.
	before := maps.Clone(env)
	if err := ensureBHCECredentials(env); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(env, before) {
		t.Fatal("second ensure rotated BHCE credentials again")
	}
}

// Regression: start() runs ensureBHCECredentials BEFORE
// migrateLegacyCredentials, because migration brings the databases up via
// Compose and the whole-model interpolation requires BHCE variables.
// ensure must therefore heal a pre-BHCE .env (legacy main defaults, no BHCE
// keys at all) without touching the main credentials migration will rotate.
func TestEnsureBHCECredentialsHealsLegacyEnvWithoutBHCEKeys(t *testing.T) {
	stubBHCEVolumePresence(t, bhceVolumeAbsent)
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	path := filepath.Join(home, ".env")
	seed := "LITELLM_MASTER_KEY=sk-decepticon-master\nPOSTGRES_PASSWORD=decepticon\nNEO4J_PASSWORD=decepticon-graph\n"
	if err := os.WriteFile(path, []byte(seed), 0o600); err != nil {
		t.Fatal(err)
	}
	env, err := config.LoadEnv(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := ensureBHCECredentials(env); err != nil {
		t.Fatal(err)
	}
	for _, key := range []string{"BHCE_POSTGRES_PASSWORD", "BHCE_NEO4J_PASSWORD", "BHCE_DEFAULT_ADMIN_PASSWORD", "BHCE_JWT_SIGNING_KEY"} {
		if env[key] == "" {
			t.Fatalf("missing %s was not generated before migration", key)
		}
	}
	if env["POSTGRES_PASSWORD"] != "decepticon" || env["NEO4J_PASSWORD"] != "decepticon-graph" || env["LITELLM_MASTER_KEY"] != "sk-decepticon-master" {
		t.Fatal("ensure changed main credentials that migration owns")
	}
}

func TestFreshCredentialsStartWithoutLegacyBackup(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	path := filepath.Join(home, ".env")
	seed := "LITELLM_MASTER_KEY=fresh-master\nLITELLM_SALT_KEY=fresh-salt\nPOSTGRES_PASSWORD=fresh-postgres\nNEO4J_PASSWORD=fresh-neo4j\n"
	if err := os.WriteFile(path, []byte(seed), 0o600); err != nil {
		t.Fatal(err)
	}
	env, err := config.LoadEnv(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := migrateLegacyCredentials(env); err != nil {
		t.Fatalf("fresh installation requires no migration backup: %v", err)
	}
	saved, err := os.ReadFile(path)
	if err != nil || string(saved) != seed {
		t.Fatal("fresh installation credentials were changed")
	}
}

func TestFreshCredentialsRejectUnreadableLegacyBackup(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	if err := os.Mkdir(filepath.Join(home, ".env.before-credential-migration"), 0o700); err != nil {
		t.Fatal(err)
	}
	env := map[string]string{
		"LITELLM_MASTER_KEY": "fresh-master",
		"LITELLM_SALT_KEY":   "fresh-salt",
		"POSTGRES_PASSWORD":  "fresh-postgres",
		"NEO4J_PASSWORD":     "fresh-neo4j",
	}
	if err := migrateLegacyCredentials(env); err == nil || !strings.Contains(err.Error(), "read previous credentials") {
		t.Fatalf("unreadable backup was not reported: %v", err)
	}
}

func TestLegacyCredentialsUpgradeEveryStackSharingOneHome(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("DECEPTICON_COMPOSE_PROJECT", "")
	t.Setenv("DECEPTICON_STACK_NAME", "first")
	path := filepath.Join(home, ".env")
	seed := "LITELLM_MASTER_KEY=sk-decepticon-master\nLITELLM_SALT_KEY=sk-decepticon-salt-change-me\nPOSTGRES_PASSWORD=decepticon\nNEO4J_PASSWORD=decepticon-graph\n"
	if err := os.WriteFile(path, []byte(seed), 0o600); err != nil {
		t.Fatal(err)
	}
	env, err := config.LoadEnv(path)
	if err != nil {
		t.Fatal(err)
	}
	var calls []string
	oldPassword := "decepticon-graph"
	db := credentialDatabaseOps{
		up: func() error { calls = append(calls, "up"); return nil },
		postgres: func(password string) error {
			if password == "" || password == "decepticon" {
				t.Errorf("PostgreSQL password was not upgraded")
			}
			calls = append(calls, "postgres")
			return nil
		},
		neo4j: func(auth map[string]string, password string) error {
			if auth["NEO4J_PASSWORD"] != oldPassword || password == "" || password == oldPassword {
				t.Errorf("Neo4j received incorrect old or new credentials")
			}
			calls = append(calls, "neo4j")
			return nil
		},
	}
	if err := migrateLegacyCredentialsWith(env, db); err != nil {
		t.Fatal(err)
	}
	firstMarker := migrationCompletionPath(home)
	if _, err := os.Stat(firstMarker); err != nil {
		t.Fatalf("first stack completion marker missing: %v", err)
	}
	if !reflect.DeepEqual(calls, []string{"up", "postgres", "neo4j"}) {
		t.Fatalf("first stack database migration: %v", calls)
	}

	t.Setenv("DECEPTICON_STACK_NAME", "second")
	env, err = config.LoadEnv(path)
	if err != nil {
		t.Fatal(err)
	}
	secondMarker := migrationCompletionPath(home)
	if secondMarker == firstMarker {
		t.Fatal("distinct stacks share one completion marker")
	}
	calls = nil
	if err := migrateLegacyCredentialsWith(env, db); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(calls, []string{"up", "postgres", "neo4j"}) {
		t.Fatalf("second stack did not upgrade its existing volumes: %v", calls)
	}
	if _, err := os.Stat(secondMarker); err != nil {
		t.Fatalf("second stack completion marker missing: %v", err)
	}
	calls = nil
	if err := migrateLegacyCredentialsWith(env, db); err != nil || len(calls) != 0 {
		t.Fatalf("completed stack repeated migration: calls=%v err=%v", calls, err)
	}
}

func TestStackCredentialMigrationRetriesAfterDatabaseFailure(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("DECEPTICON_COMPOSE_PROJECT", "")
	t.Setenv("DECEPTICON_STACK_NAME", "retry")
	path := filepath.Join(home, ".env")
	if err := os.WriteFile(path, []byte("POSTGRES_PASSWORD=new-postgres\nNEO4J_PASSWORD=new-neo4j\nLITELLM_MASTER_KEY=new-master\nLITELLM_SALT_KEY=old-salt\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path+".before-credential-migration", []byte("POSTGRES_PASSWORD=decepticon\nNEO4J_PASSWORD=decepticon-graph\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	env, err := config.LoadEnv(path)
	if err != nil {
		t.Fatal(err)
	}
	failed := true
	db := credentialDatabaseOps{
		up:       func() error { return nil },
		postgres: func(string) error { return nil },
		neo4j: func(map[string]string, string) error {
			if failed {
				failed = false
				return errors.New("database unavailable")
			}
			return nil
		},
	}
	if err := migrateLegacyCredentialsWith(env, db); err == nil {
		t.Fatal("failed database rotation was accepted")
	}
	if _, err := os.Stat(migrationCompletionPath(home)); !os.IsNotExist(err) {
		t.Fatalf("failed stack was marked complete: %v", err)
	}
	if err := migrateLegacyCredentialsWith(env, db); err != nil {
		t.Fatalf("database migration did not retry: %v", err)
	}
}

func TestLegacyCredentialStateSurvivesInterruptedUpgrade(t *testing.T) {
	path := filepath.Join(t.TempDir(), ".credential-migration.json")
	env := map[string]string{
		"LITELLM_MASTER_KEY": "sk-decepticon-master",
		"LITELLM_SALT_KEY":   "sk-decepticon-salt-change-me",
		"POSTGRES_PASSWORD":  "decepticon",
		"NEO4J_PASSWORD":     "decepticon-graph",
	}
	first, err := loadOrCreateCredentialState(path, env)
	if err != nil {
		t.Fatal(err)
	}
	second, err := loadOrCreateCredentialState(path, env)
	if err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(first, second) {
		t.Fatal("restart generated different passwords after a partial upgrade")
	}
	for _, key := range []string{"LITELLM_MASTER_KEY", "POSTGRES_PASSWORD", "NEO4J_PASSWORD"} {
		if first.Updates[key] == "" || first.Updates[key] == env[key] {
			t.Fatalf("%s was not rotated", key)
		}
	}
	if first.Updates[legacySaltMarker] != "true" || first.Updates["LITELLM_SALT_KEY"] != "" {
		t.Fatal("legacy salt must remain available to decrypt stored provider credentials")
	}
	info, err := os.Stat(path)
	if err != nil || runtime.GOOS != "windows" && info.Mode().Perm() != 0o600 {
		t.Fatalf("migration state must be private: %v", err)
	}
}

func TestLegacyCredentialStateMaterializesMissingSaltFallback(t *testing.T) {
	env := map[string]string{
		"LITELLM_MASTER_KEY": "sk-custom-master",
		"POSTGRES_PASSWORD":  "custom-postgres",
		"NEO4J_PASSWORD":     "custom-neo4j",
	}
	state, err := loadOrCreateCredentialState(filepath.Join(t.TempDir(), ".credential-migration.json"), env)
	if err != nil {
		t.Fatal(err)
	}
	if state.Updates["LITELLM_SALT_KEY"] != "sk-decepticon-salt-change-me" || state.Updates[legacySaltMarker] != "true" {
		t.Fatal("missing salt must be materialized before the credential gate")
	}
}

func TestLegacySaltMarkerAllowsRestartAfterUpgrade(t *testing.T) {
	env := map[string]string{
		"LITELLM_MASTER_KEY": "sk-custom-master",
		"LITELLM_SALT_KEY":   "sk-decepticon-salt-change-me",
		"POSTGRES_PASSWORD":  "custom-postgres",
		"NEO4J_PASSWORD":     "custom-neo4j",
		legacySaltMarker:     "true",
	}
	if needsLegacyCredentialMigration(env) {
		t.Fatal("completed upgrade should not run again")
	}
	if err := checkDefaultCredentials(env); err != nil {
		t.Fatalf("migrated installation must start: %v", err)
	}
	delete(env, legacySaltMarker)
	if err := checkDefaultCredentials(env); err == nil {
		t.Fatal("unmarked public salt must still be refused")
	}
	env[legacySaltMarker] = "true"
	env["LITELLM_SALT_KEY"] = ""
	if err := checkDefaultCredentials(env); err == nil {
		t.Fatal("missing salt must never be accepted")
	}
}

func TestRotateNeo4jPasswordChecksResultAndResumes(t *testing.T) {
	oldPassword, newPassword := "decepticon-graph", "new-secret"
	currentPassword := oldPassword
	rotations := 0
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		username, password, ok := r.BasicAuth()
		if !ok || username != "neo4j" || password != currentPassword {
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		var request struct {
			Statements []struct {
				Statement  string            `json:"statement"`
				Parameters map[string]string `json:"parameters"`
			} `json:"statements"`
		}
		if err := json.NewDecoder(r.Body).Decode(&request); err != nil || len(request.Statements) != 1 {
			t.Errorf("invalid Neo4j transaction request: %v", err)
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		statement := request.Statements[0]
		switch statement.Statement {
		case "SHOW CURRENT USER":
		case "ALTER CURRENT USER SET PASSWORD FROM $old TO $new":
			if statement.Parameters["old"] != oldPassword || statement.Parameters["new"] != newPassword {
				t.Error("password rotation parameters were incorrect")
			}
			currentPassword = newPassword
			rotations++
		default:
			t.Errorf("unexpected Neo4j command: %s", statement.Statement)
		}
		_, _ = w.Write([]byte(`{"results":[{}],"errors":[]}`))
	}))
	defer server.Close()
	parsed, err := url.Parse(server.URL)
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("NEO4J_HTTP_PORT", parsed.Port())
	env := map[string]string{"NEO4J_HTTP_PORT": "1", "NEO4J_PASSWORD": oldPassword}
	for i := 0; i < 2; i++ {
		if err := rotateNeo4jPassword(env, newPassword); err != nil {
			t.Fatalf("migration attempt %d: %v", i+1, err)
		}
	}
	if rotations != 1 {
		t.Fatalf("rotated Neo4j %d times, want once", rotations)
	}
}

func TestNeo4jStatementRejectsSuccessHTTPWithCypherError(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = w.Write([]byte(`{"results":[],"errors":[{"code":"Neo.ClientError.Statement.SemanticError"}]}`))
	}))
	defer server.Close()
	_, err := neo4jStatement(server.Client(), server.URL, "password", "SHOW CURRENT USER", nil)
	if err == nil || !strings.Contains(err.Error(), "SemanticError") {
		t.Fatalf("HTTP 200 with a Cypher error must fail, got %v", err)
	}
}

func TestBackupLegacyEnvKeepsFirstCopyPrivate(t *testing.T) {
	path := filepath.Join(t.TempDir(), ".env")
	if err := os.WriteFile(path, []byte("POSTGRES_PASSWORD=decepticon\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := backupLegacyEnv(path); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte("POSTGRES_PASSWORD=custom\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := backupLegacyEnv(path); err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(path + ".before-credential-migration")
	if err != nil || !strings.Contains(string(data), "decepticon") {
		t.Fatal("backup was overwritten during retry")
	}
	info, err := os.Stat(path + ".before-credential-migration")
	if err != nil || runtime.GOOS != "windows" && info.Mode().Perm() != 0o600 {
		t.Fatal("backup must be private")
	}
}

// Existing Neo4j and shared Postgres volumes preserve their own credentials.
// Repair keeps the legacy values until ad activation checks whether BHCE
// actually initialized its admin account.
func TestEnsureBHCECredentialsExistingVolumeKeepsFormerDefaults(t *testing.T) {
	stubBHCEVolumePresence(t, bhceVolumePresent)
	stubBHCEPostgresVolumePresence(t, bhceVolumePresent)
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	path := filepath.Join(home, ".env")
	seed := "BHCE_POSTGRES_PASSWORD=bhce-decepticon-local\nBHCE_NEO4J_PASSWORD=decepticon-bhce-graph\nBHCE_DEFAULT_ADMIN_PASSWORD=DecepticonBhceLocal2026!\n"
	if err := os.WriteFile(path, []byte(seed), 0o600); err != nil {
		t.Fatal(err)
	}
	env, err := config.LoadEnv(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := ensureBHCECredentials(env); err != nil {
		t.Fatal(err)
	}
	if env["BHCE_NEO4J_PASSWORD"] != "decepticon-bhce-graph" {
		t.Fatalf("existing Neo4j volume password was rotated in .env alone: %q", env["BHCE_NEO4J_PASSWORD"])
	}
	if env["BHCE_DEFAULT_ADMIN_PASSWORD"] != "DecepticonBhceLocal2026!" {
		t.Fatalf("existing BHCE admin password was rotated in .env alone: %q", env["BHCE_DEFAULT_ADMIN_PASSWORD"])
	}
	if env["BHCE_POSTGRES_PASSWORD"] == "" || env["BHCE_POSTGRES_PASSWORD"] == "bhce-decepticon-local" {
		t.Fatal("self-repairing BHCE Postgres password was not rotated")
	}
	if env["BHCE_JWT_SIGNING_KEY"] == "" {
		t.Fatal("missing JWT signing key was not generated")
	}
}

func TestEnsureBHCECredentialsPostgresPresentNeo4jAbsentPreservesAdmin(t *testing.T) {
	stubBHCEVolumePresence(t, bhceVolumeAbsent)
	stubBHCEPostgresVolumePresence(t, bhceVolumePresent)
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	path := filepath.Join(home, ".env")
	if err := os.WriteFile(path, []byte("BHCE_DEFAULT_ADMIN_PASSWORD=DecepticonBhceLocal2026!\nBHCE_NEO4J_PASSWORD=decepticon-bhce-graph\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	env, err := config.LoadEnv(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := ensureBHCECredentials(env); err != nil {
		t.Fatal(err)
	}
	if got := env["BHCE_DEFAULT_ADMIN_PASSWORD"]; got != "DecepticonBhceLocal2026!" {
		t.Fatalf("Postgres-backed admin credential rotated to %q", got)
	}
	if got := env["BHCE_NEO4J_PASSWORD"]; got == "decepticon-bhce-graph" {
		t.Fatal("absent Neo4j volume retained the former Neo4j password")
	}
}

// Same guard for an upgraded .env that never had the BHCE keys: the
// pre-existing volume holds the former default, so ensure must write
// that default explicitly instead of generating a random password the
// volume has never seen.
func TestEnsureBHCECredentialsExistingVolumeMissingNeo4jUsesFormerDefault(t *testing.T) {
	stubBHCEVolumePresence(t, bhceVolumePresent)
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	path := filepath.Join(home, ".env")
	if err := os.WriteFile(path, []byte("LITELLM_MASTER_KEY=custom-master\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	env, err := config.LoadEnv(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := ensureBHCECredentials(env); err != nil {
		t.Fatal(err)
	}
	if env["BHCE_NEO4J_PASSWORD"] != "decepticon-bhce-graph" {
		t.Fatalf("missing Neo4j password with existing volume = %q, want former default", env["BHCE_NEO4J_PASSWORD"])
	}
	if env["BHCE_DEFAULT_ADMIN_PASSWORD"] != "DecepticonBhceLocal2026!" {
		t.Fatalf("missing admin password with existing BHCE data = %q, want former default", env["BHCE_DEFAULT_ADMIN_PASSWORD"])
	}
}

// Non-start commands (stop, update's pull, logs, ...) resolve the whole
// Compose model too, so the pre-run heal must fill BHCE secrets on an
// upgraded .env before those commands run — without the start path.
func TestEnsureBHCEForCommandHealsUpgradedEnv(t *testing.T) {
	stubBHCEVolumePresence(t, bhceVolumeAbsent)
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	path := filepath.Join(home, ".env")
	if err := os.WriteFile(path, []byte("LITELLM_MASTER_KEY=custom-master\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	ensureBHCEForCommand(rootCmd)
	env, err := config.LoadEnv(path)
	if err != nil {
		t.Fatal(err)
	}
	for _, key := range []string{"BHCE_POSTGRES_PASSWORD", "BHCE_NEO4J_PASSWORD", "BHCE_DEFAULT_ADMIN_PASSWORD", "BHCE_JWT_SIGNING_KEY"} {
		if env[key] == "" {
			t.Fatalf("pre-run heal did not fill %s", key)
		}
	}
}

// `version` prints an identifier and nothing else, so it must not rewrite an
// upgraded .env on the way through the pre-run hook.
func TestEnsureBHCEForCommandSkipsVersion(t *testing.T) {
	stubBHCEVolumePresence(t, bhceVolumeAbsent)
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	path := filepath.Join(home, ".env")
	const original = "LITELLM_MASTER_KEY=custom-master\n"
	if err := os.WriteFile(path, []byte(original), 0o600); err != nil {
		t.Fatal(err)
	}
	ensureBHCEForCommand(versionCmd)
	after, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if string(after) != original {
		t.Fatalf("version rewrote .env:\n%s", after)
	}
}
