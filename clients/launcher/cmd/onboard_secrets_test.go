package cmd

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestOnboardingInstallationSecretsPreservesExistingValues(t *testing.T) {
	existing := map[string]string{
		"LITELLM_MASTER_KEY":                "existing-master",
		"LITELLM_SALT_KEY":                  "existing-salt",
		"POSTGRES_PASSWORD":                 "existing-postgres",
		"NEO4J_PASSWORD":                    "existing-neo4j",
		"BHCE_POSTGRES_PASSWORD":            "existing-bhce-postgres",
		"BHCE_NEO4J_PASSWORD":               "existing-bhce-neo4j",
		"BHCE_DEFAULT_ADMIN_PASSWORD":       "existing-bhce-admin",
		"BHCE_JWT_SIGNING_KEY":              "existing-bhce-jwt",
		"QUANTUM_STORE_JOURNAL_KEY_HEX":     strings.Repeat("1", 64),
		"QUANTUM_ASSISTANT_JOURNAL_KEY_HEX": strings.Repeat("2", 64),
		"QUANTUM_CRON_AUTH_KEY_HEX":         strings.Repeat("3", 64),
	}

	// Given credentials already bound to persistent database volumes, when the
	// wizard is reset, then every installation credential remains unchanged.
	secrets, err := onboardingInstallationSecrets(existing)
	if err != nil {
		t.Fatalf("onboardingInstallationSecrets() error: %v", err)
	}
	if secrets.LiteLLMMasterKey != existing["LITELLM_MASTER_KEY"] ||
		secrets.LiteLLMSaltKey != existing["LITELLM_SALT_KEY"] ||
		secrets.PostgresPassword != existing["POSTGRES_PASSWORD"] ||
		secrets.Neo4jPassword != existing["NEO4J_PASSWORD"] ||
		secrets.BhcePostgresPassword != existing["BHCE_POSTGRES_PASSWORD"] ||
		secrets.BhceNeo4jPassword != existing["BHCE_NEO4J_PASSWORD"] ||
		secrets.BhceDefaultAdminPassword != existing["BHCE_DEFAULT_ADMIN_PASSWORD"] ||
		secrets.BhceJWTSigningKey != existing["BHCE_JWT_SIGNING_KEY"] ||
		secrets.StoreJournalKey != existing["QUANTUM_STORE_JOURNAL_KEY_HEX"] ||
		secrets.AssistantJournalKey != existing["QUANTUM_ASSISTANT_JOURNAL_KEY_HEX"] ||
		secrets.CronAuthKey != existing["QUANTUM_CRON_AUTH_KEY_HEX"] {
		t.Fatalf("reset rotated credentials: %#v", secrets)
	}
}

func TestOnboardingInstallationSecretsFillsMissingValues(t *testing.T) {
	// Given a partial configuration, when installation secrets are resolved,
	// then the existing value is preserved and every missing value is generated.
	secrets, err := onboardingInstallationSecrets(map[string]string{
		"POSTGRES_PASSWORD": "existing-postgres",
	})
	if err != nil {
		t.Fatalf("onboardingInstallationSecrets() error: %v", err)
	}
	if secrets.PostgresPassword != "existing-postgres" {
		t.Fatalf("PostgresPassword = %q, want preserved value", secrets.PostgresPassword)
	}
	if secrets.LiteLLMMasterKey == "" || secrets.LiteLLMSaltKey == "" || secrets.Neo4jPassword == "" {
		t.Fatal("missing installation credentials were not generated")
	}
	if secrets.BhcePostgresPassword == "" || secrets.BhceNeo4jPassword == "" ||
		secrets.BhceDefaultAdminPassword == "" || secrets.BhceJWTSigningKey == "" {
		t.Fatal("missing BHCE credentials were not generated")
	}
}

func TestOnboardingRejectsInvalidStoreJournalKey(t *testing.T) {
	_, err := onboardingInstallationSecrets(map[string]string{
		"QUANTUM_STORE_JOURNAL_KEY_HEX": strings.Repeat("z", 64),
	})
	if err == nil || !strings.Contains(err.Error(), "Store journal key") {
		t.Fatalf("invalid Store journal key = %v", err)
	}
}

func TestOnboardingRejectsInvalidAssistantJournalKey(t *testing.T) {
	_, err := onboardingInstallationSecrets(map[string]string{
		"QUANTUM_ASSISTANT_JOURNAL_KEY_HEX": strings.Repeat("z", 64),
	})
	if err == nil || !strings.Contains(err.Error(), "assistant journal key") {
		t.Fatalf("invalid assistant journal key = %v", err)
	}
}

func TestOnboardingRejectsInvalidCronAuthKey(t *testing.T) {
	_, err := onboardingInstallationSecrets(map[string]string{
		"QUANTUM_CRON_AUTH_KEY_HEX": strings.Repeat("z", 64),
	})
	if err == nil || !strings.Contains(err.Error(), "cron authentication key") {
		t.Fatalf("invalid cron authentication key = %v", err)
	}
}

func TestOnboardPreRunPreservesLegacyFile(t *testing.T) {
	stubBHCEVolumePresence(t, bhceVolumePresent)
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	path := filepath.Join(home, ".env")
	original := "MINIMAX_API_KEY=" + strings.Repeat("m", 32) + "\n"
	if err := os.WriteFile(path, []byte(original), 0600); err != nil {
		t.Fatal(err)
	}
	if err := rootCmd.PersistentPreRunE(onboardCmd, nil); err != nil {
		t.Fatal(err)
	}
	if after, err := os.ReadFile(path); err != nil || string(after) != original {
		t.Fatal("onboard pre-run mutated existing .env before save")
	}
}

func TestOnboardResetStagesBoundCredentials(t *testing.T) {
	stubBHCEVolumePresence(t, bhceVolumePresent)
	existing := map[string]string{"LITELLM_SALT_KEY": "existing-salt"}
	secrets, err := onboardingInstallationSecrets(existing)
	if err != nil {
		t.Fatal(err)
	}
	if secrets.BhceNeo4jPassword != bhceCredentialDefaults["BHCE_NEO4J_PASSWORD"][0] ||
		secrets.BhceDefaultAdminPassword != bhceCredentialDefaults["BHCE_DEFAULT_ADMIN_PASSWORD"][0] {
		t.Fatal("reset replaced credentials bound to an existing database")
	}
	if len(existing) != 1 {
		t.Fatal("onboardingInstallationSecrets mutated caller map")
	}
}
