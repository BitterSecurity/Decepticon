package config

import (
	"crypto/rand"
	"encoding/hex"
	"fmt"
)

// InstallationSecrets contains the service credentials generated for a new
// launcher-managed installation.
type InstallationSecrets struct {
	LiteLLMMasterKey string
	LiteLLMSaltKey   string
	// QuantumAPIToken authenticates the local Quantum agent API (:2024).
	QuantumAPIToken     string
	AssistantJournalKey string
	StoreJournalKey     string
	CronAuthKey         string
	PostgresPassword    string
	Neo4jPassword       string
	// BHCE (BloodHound CE, compose profile `ad`) credentials. Generated
	// alongside the main four so no install ever falls back to the public
	// compose defaults; compose requires all four via ${VAR:?…}.
	BhcePostgresPassword     string
	BhceNeo4jPassword        string
	BhceDefaultAdminPassword string
	BhceJWTSigningKey        string
}

// NewInstallationSecrets generates independent credentials for every service
// that otherwise inherits a public development default from .env.example.
func NewInstallationSecrets() (InstallationSecrets, error) {
	masterKey, err := randomHex(32)
	if err != nil {
		return InstallationSecrets{}, fmt.Errorf("generate LiteLLM master key: %w", err)
	}
	saltKey, err := randomHex(32)
	if err != nil {
		return InstallationSecrets{}, fmt.Errorf("generate LiteLLM salt key: %w", err)
	}
	apiToken, err := randomHex(32)
	if err != nil {
		return InstallationSecrets{}, fmt.Errorf("generate Quantum API token: %w", err)
	}
	assistantJournalKey, err := NewAssistantJournalKey()
	if err != nil {
		return InstallationSecrets{}, fmt.Errorf("generate assistant journal key: %w", err)
	}
	storeJournalKey, err := NewStoreJournalKey()
	if err != nil {
		return InstallationSecrets{}, fmt.Errorf("generate Store journal key: %w", err)
	}
	cronAuthKey, err := NewCronAuthKey()
	if err != nil {
		return InstallationSecrets{}, fmt.Errorf("generate cron authentication key: %w", err)
	}
	postgresPassword, err := randomHex(24)
	if err != nil {
		return InstallationSecrets{}, fmt.Errorf("generate Postgres password: %w", err)
	}
	neo4jPassword, err := randomHex(32)
	if err != nil {
		return InstallationSecrets{}, fmt.Errorf("generate Neo4j password: %w", err)
	}
	bhcePostgresPassword, err := randomHex(24)
	if err != nil {
		return InstallationSecrets{}, fmt.Errorf("generate BHCE Postgres password: %w", err)
	}
	bhceNeo4jPassword, err := randomHex(32)
	if err != nil {
		return InstallationSecrets{}, fmt.Errorf("generate BHCE Neo4j password: %w", err)
	}
	bhceAdminSecret, err := randomHex(16)
	if err != nil {
		return InstallationSecrets{}, fmt.Errorf("generate BHCE default admin password: %w", err)
	}
	bhceJWTKey, err := randomHex(32)
	if err != nil {
		return InstallationSecrets{}, fmt.Errorf("generate BHCE JWT signing key: %w", err)
	}

	return InstallationSecrets{
		LiteLLMMasterKey:     "sk-" + masterKey,
		LiteLLMSaltKey:       "sk-" + saltKey,
		QuantumAPIToken:      apiToken,
		AssistantJournalKey:  assistantJournalKey,
		StoreJournalKey:      storeJournalKey,
		CronAuthKey:          cronAuthKey,
		PostgresPassword:     postgresPassword,
		Neo4jPassword:        neo4jPassword,
		BhcePostgresPassword: bhcePostgresPassword,
		BhceNeo4jPassword:    bhceNeo4jPassword,
		// Mixed classes + symbol so the value satisfies BHCE's admin
		// password complexity policy on first-boot admin creation.
		BhceDefaultAdminPassword: "Bhce-" + bhceAdminSecret + "-9!",
		BhceJWTSigningKey:        bhceJWTKey,
	}, nil
}

// NewQuantumAPIToken returns one fresh bearer token for the local Quantum API.
func NewQuantumAPIToken() (string, error) {
	return randomHex(32)
}

// NewAssistantJournalKey is independent of the database password and API token.
func NewAssistantJournalKey() (string, error) {
	return randomHex(32)
}

func ValidAssistantJournalKey(value string) bool {
	if len(value) != 64 {
		return false
	}
	_, err := hex.DecodeString(value)
	return err == nil
}

// NewStoreJournalKey is independent of the database password and API token.
func NewStoreJournalKey() (string, error) {
	return randomHex(32)
}

func ValidStoreJournalKey(value string) bool {
	if len(value) != 64 {
		return false
	}
	_, err := hex.DecodeString(value)
	return err == nil
}

// NewCronAuthKey keeps cron provenance independent of database credentials.
func NewCronAuthKey() (string, error) {
	return randomHex(32)
}

func ValidCronAuthKey(value string) bool {
	if len(value) != 64 {
		return false
	}
	_, err := hex.DecodeString(value)
	return err == nil
}

func randomHex(byteLength int) (string, error) {
	value := make([]byte, byteLength)
	if _, err := rand.Read(value); err != nil {
		return "", fmt.Errorf("read operating-system randomness: %w", err)
	}
	return hex.EncodeToString(value), nil
}
