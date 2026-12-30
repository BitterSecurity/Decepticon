package cmd

import (
	"fmt"

	"github.com/spf13/cobra"
)

var versionCmd = &cobra.Command{
	Use:   "version",
	Short: "Print the launcher version",
	Long: `Print the Decepticon launcher version.

Equivalent to the --version flag. The launcher version is separate from
the stack image versions; use 'decepticon status' to see what is running.`,
	Example: "  decepticon version",
	Args:    cobra.NoArgs,
	RunE: func(cmd *cobra.Command, _ []string) error {
		_, err := fmt.Fprint(cmd.OutOrStdout(), versionLine())
		return err
	},
}

func init() {
	rootCmd.AddCommand(versionCmd)
}
