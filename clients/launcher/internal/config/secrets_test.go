package config

import (
	"strings"
	"testing"
)

func TestNewInstallationSecrets_generates_nondefault_credentials(t *testing.T) {
	// Given
	const defaultMasterKey = "sk-decepticon-master"
	const defaultDatabasePassword = "decepticon"

	// When
	secrets, err := NewInstallationSecrets()

	// Then
	if err != nil {
		t.Fatalf("NewInstallationSecrets() error = %v", err)
	}
	if secrets.LiteLLMMasterKey == defaultMasterKey {
		t.Fatal("LiteLLM master key must not use the public default")
	}
	if secrets.PostgresPassword == defaultDatabasePassword {
		t.Fatal("Postgres password must not use the public default")
	}
	for name, value := range map[string]string{
		"BhcePostgresPassword":     secrets.BhcePostgresPassword,
		"BhceNeo4jPassword":        secrets.BhceNeo4jPassword,
		"BhceDefaultAdminPassword": secrets.BhceDefaultAdminPassword,
		"BhceJWTSigningKey":        secrets.BhceJWTSigningKey,
		"StoreJournalKey":          secrets.StoreJournalKey,
		"AssistantJournalKey":      secrets.AssistantJournalKey,
		"CronAuthKey":              secrets.CronAuthKey,
	} {
		if value == "" {
			t.Fatalf("%s must be generated", name)
		}
	}
	if secrets.BhceDefaultAdminPassword == "DecepticonBhceLocal2026!" {
		t.Fatal("BHCE default admin password must not use the public default")
	}
	if !strings.HasPrefix(secrets.LiteLLMMasterKey, "sk-") {
		t.Fatalf("LiteLLM master key = %q, want sk- prefix", secrets.LiteLLMMasterKey)
	}
	wantLengths := map[string]int{
		secrets.LiteLLMMasterKey:         67,
		secrets.LiteLLMSaltKey:           67,
		secrets.PostgresPassword:         48,
		secrets.Neo4jPassword:            64,
		secrets.BhcePostgresPassword:     48,
		secrets.BhceNeo4jPassword:        64,
		secrets.BhceDefaultAdminPassword: 40,
		secrets.BhceJWTSigningKey:        64,
		secrets.StoreJournalKey:          64,
		secrets.AssistantJournalKey:      64,
		secrets.CronAuthKey:              64,
	}
	for value, want := range wantLengths {
		if len(value) != want {
			t.Fatalf("generated credential length = %d, want %d", len(value), want)
		}
	}
}

func TestNewInstallationSecrets_generates_independent_values(t *testing.T) {
	// Given
	const generatedSecretCount = 11

	// When
	secrets, err := NewInstallationSecrets()

	// Then
	if err != nil {
		t.Fatalf("NewInstallationSecrets() error = %v", err)
	}
	values := map[string]struct{}{
		secrets.LiteLLMMasterKey:         {},
		secrets.LiteLLMSaltKey:           {},
		secrets.PostgresPassword:         {},
		secrets.Neo4jPassword:            {},
		secrets.BhcePostgresPassword:     {},
		secrets.BhceNeo4jPassword:        {},
		secrets.BhceDefaultAdminPassword: {},
		secrets.BhceJWTSigningKey:        {},
		secrets.StoreJournalKey:          {},
		secrets.AssistantJournalKey:      {},
		secrets.CronAuthKey:              {},
	}
	if len(values) != generatedSecretCount {
		t.Fatalf("generated %d unique values, want %d", len(values), generatedSecretCount)
	}
}
