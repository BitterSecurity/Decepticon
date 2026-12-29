package cmd

import (
	"fmt"
	"strings"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/migrate"
	"github.com/spf13/cobra"
)

var migrateCmd = &cobra.Command{
	Use:     "migrate",
	Short:   "Move an existing Python checkpoint store to the Quantum runtime",
	Long:    "Review a one-time migration of existing Python LangGraph checkpoints into Quantum Postgres. The original store stays unchanged. Run this before starting an upgraded installation.",
	Example: "  decepticon migrate",
	Args:    cobra.NoArgs,
	RunE: func(cmd *cobra.Command, _ []string) error {
		env, err := config.LoadEnv(config.EnvPath())
		if err != nil {
			return fmt.Errorf("load config: %w", err)
		}
		env["DECEPTICON_VERSION"] = strings.TrimPrefix(version, "v")
		if err := ensureAssistantJournalKey(env); err != nil {
			return fmt.Errorf("ensure assistant journal key: %w", err)
		}
		if err := ensureStoreJournalKey(env); err != nil {
			return fmt.Errorf("ensure Store journal key: %w", err)
		}
		if err := ensureCronAuthKey(env); err != nil {
			return fmt.Errorf("ensure cron authentication key: %w", err)
		}
		note, err := migrate.RunPythonCheckpointMigration(env)
		if err != nil {
			return err
		}
		if note != "" {
			fmt.Fprintln(cmd.OutOrStdout(), note)
		}
		return nil
	},
}

func init() {
	rootCmd.AddCommand(migrateCmd)
}
