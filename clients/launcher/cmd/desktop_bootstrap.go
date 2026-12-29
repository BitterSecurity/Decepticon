package cmd

import (
	"fmt"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/migrate"
)

func bootstrapDesktopEnv() error {
	if config.EnvExists() {
		return nil
	}
	secrets, err := config.NewInstallationSecrets()
	if err != nil {
		return fmt.Errorf("generate service credentials: %w", err)
	}
	values := map[string]string{
		"DECEPTICON_MODEL_PROFILE":          "eco",
		"DECEPTICON_TELEMETRY":              "off",
		"LANGSMITH_TRACING":                 "false",
		"LITELLM_MASTER_KEY":                secrets.LiteLLMMasterKey,
		"LITELLM_SALT_KEY":                  secrets.LiteLLMSaltKey,
		"DECEPTICON_QUANTUM_API_TOKEN":      secrets.QuantumAPIToken,
		"QUANTUM_ASSISTANT_JOURNAL_KEY_HEX": secrets.AssistantJournalKey,
		"QUANTUM_STORE_JOURNAL_KEY_HEX":     secrets.StoreJournalKey,
		"QUANTUM_CRON_AUTH_KEY_HEX":         secrets.CronAuthKey,
		"POSTGRES_PASSWORD":                 secrets.PostgresPassword,
		"NEO4J_PASSWORD":                    secrets.Neo4jPassword,
		"BHCE_POSTGRES_PASSWORD":            secrets.BhcePostgresPassword,
		"BHCE_NEO4J_PASSWORD":               secrets.BhceNeo4jPassword,
		"BHCE_DEFAULT_ADMIN_PASSWORD":       secrets.BhceDefaultAdminPassword,
		"BHCE_JWT_SIGNING_KEY":              secrets.BhceJWTSigningKey,
	}
	if err := config.WriteEnvFromEmbed(config.EnvPath(), values); err != nil {
		return fmt.Errorf("write private service config: %w", err)
	}
	if err := migrate.MarkAcked(config.DecepticonHome(), migrate.TelemetryPolicyID); err != nil {
		return fmt.Errorf("record telemetry setting: %w", err)
	}
	return nil
}
