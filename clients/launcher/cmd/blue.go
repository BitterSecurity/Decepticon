package cmd

import (
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/compose"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/runtime"
	"github.com/spf13/cobra"
)

func init() {
	var files []string
	blue := &cobra.Command{
		Use:       "blue start|status|stop --file /absolute/path/to/compose.runtime.yaml",
		Short:     "Manage a trusted local AutoBot sensor stack on the host",
		Long:      "Start, inspect or stop AutoBot sensors using reviewed host Compose files. Pass the same files in the same order every time. Never use files from an untrusted workspace.",
		Example:   "  decepticon blue status --file /opt/autobot/examples/local-sensor/compose.runtime.yaml",
		Args:      cobra.MatchAll(cobra.ExactArgs(1), cobra.OnlyValidArgs),
		ValidArgs: []string{"start", "status", "stop"},
		RunE: func(cmd *cobra.Command, args []string) error {
			rt, err := runtime.DetectContext(cmd.Context())
			if err != nil {
				return err
			}
			return compose.NewWithRuntime(rt).Blue(cmd.Context(), args[0], files)
		},
	}
	blue.Flags().StringArrayVarP(&files, "file", "f", nil, "Trusted host Compose file (absolute path, repeat for overlays)")
	_ = blue.MarkFlagRequired("file")
	rootCmd.AddCommand(blue)
}
