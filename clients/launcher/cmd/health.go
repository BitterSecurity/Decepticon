package cmd

import (
	"context"
	"encoding/json"
	"fmt"
	"time"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/health"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/ui"
	"github.com/spf13/cobra"
)

var healthCmd = &cobra.Command{
	Use:     "kg-health",
	Aliases: []string{"graph-health"},
	Short:   "Diagnose the running Quantum runtime and knowledge graph",
	Long: `Run read-only host diagnostics against the running Quantum Agent
runtime and the published Neo4j HTTP endpoint, then print a JSON
report. Exit code 0 when both are healthy, 1 otherwise.

The stack must be running: start it with 'decepticon start' first,
and inspect service logs with 'decepticon logs langgraph' when a
check fails.`,
	Example: `  decepticon kg-health       Run diagnostics (also: decepticon graph-health)
  decepticon graph-health    Same diagnostics as kg-health`,
	RunE: func(cmd *cobra.Command, args []string) error {
		ui.Info("Running Quantum runtime and knowledge graph diagnostics...")
		env, err := config.LoadEnv(config.EnvPath())
		if err != nil {
			return err
		}
		parent := cmd.Context()
		if parent == nil {
			parent = context.Background()
		}
		ctx, cancel := context.WithTimeout(parent, 15*time.Second)
		defer cancel()
		report := health.DiagnoseQuantumAndKG(ctx, env)
		encoded, err := json.MarshalIndent(report, "", "  ")
		if err != nil {
			return fmt.Errorf("encode health report: %w", err)
		}
		fmt.Fprintln(cmd.OutOrStdout(), string(encoded))
		if !report.OK {
			return fmt.Errorf("Quantum runtime or knowledge graph is unhealthy")
		}
		return nil
	},
}

func init() {
	rootCmd.AddCommand(healthCmd)
}
