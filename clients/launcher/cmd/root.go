package cmd

import (
	"bytes"
	"errors"
	"fmt"
	"os"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/ui"
	"github.com/spf13/cobra"
)

// "dev" is a load-bearing sentinel in the source launcher's start and update
// paths. GoReleaser replaces version with the immutable tag through -X.
var version = "dev"

// scripts/maintenance/dev_versions.py synchronizes this display value with
// VERSION. It must not change the source launcher's development-mode paths.
const devVersion = "3.0.0-dev"

var rootCmd = &cobra.Command{
	Use:  "decepticon",
	Args: cobra.ArbitraryArgs,
	// Heal missing BHCE secrets on upgraded installs before ANY command
	// resolves the Compose model (stop, update's pull, logs, doctor...),
	// not just on `start`. Quiet and best-effort; see ensureBHCEForCommand.
	PersistentPreRunE: func(cmd *cobra.Command, args []string) error {
		ensureBHCEForCommand(cmd)
		return nil
	},
	Short: "Decepticon — Autonomous Hacking Agent for Red Team",
	Long: ui.RenderBanner() + "\n" + ui.Dim.Render("Autonomous Hacking Agent for Red Team") + `

Start an authorized red-team session:
  decepticon                        Boot services and open the conversation
                                    (first launch runs the onboard wizard)
  decepticon --continue             Continue the latest session
  decepticon --resume               Open the interactive session picker
  decepticon --resume=<thread-id>   Resume a specific thread

Manage the stack and installation:
  decepticon status                 Show running services (--json for scripts)
  decepticon logs langgraph         Follow the agent service logs
  decepticon doctor                 Diagnose the installation (--json for CI)
  decepticon update                 Check for updates and apply them
  decepticon migrate                Move existing Python checkpoints to Quantum
  decepticon stop                   Stop all services (a CLI exit keeps them
                                    running so the next start is fast)
  decepticon version                Print the launcher version

Run 'decepticon <command> --help' for details on a command.`,
	CompletionOptions: cobra.CompletionOptions{
		HiddenDefaultCmd: true,
	},
	SilenceUsage:  true,
	SilenceErrors: true,
}

// prepareRoot refreshes state derived from `version` at run time. The version
// template is a snapshot, so it is rebuilt here rather than in init to keep
// the --version flag in step with a value changed after package init.
func prepareRoot() {
	rootCmd.SetVersionTemplate(versionLine())
}

func Execute() {
	decorateLauncherHelp()
	prepareRoot()
	defaultHelp := rootCmd.HelpFunc()
	rootCmd.SetHelpFunc(func(cmd *cobra.Command, args []string) {
		out := cmd.OutOrStdout()
		var text bytes.Buffer
		cmd.SetOut(&text)
		defer cmd.SetOut(out)
		defaultHelp(cmd, args)
		_, _ = (ui.NeutralWriter{Writer: out}).Write(text.Bytes())
	})
	command, err := rootCmd.ExecuteC()
	if err != nil {
		if errors.Is(err, errDoctorFailed) {
			os.Exit(1)
		}
		// A failed diagnostic must not put human-readable errors on the
		// same stream as a JSON report. A completed negative report has
		// already been handled above via errDoctorFailed.
		if command == mcpServeCmd || command == statusCmd || command.Name() == "doctor" {
			fmt.Fprintln(os.Stderr, err)
		} else {
			ui.Error(err.Error())
		}
		os.Exit(1)
	}
}

// versionLine is the one source of the version text, shared by the --version
// flag and the version subcommand so the two outputs cannot drift apart.
func versionLine() string {
	displayed := version
	if displayed == "dev" {
		displayed = devVersion
	}
	return fmt.Sprintf("Decepticon %s\n", displayed)
}

func init() {
	rootCmd.PersistentFlags().Bool("no-alt-screen", false, "Use native terminal scrollback instead of the fullscreen conversation")
	rootCmd.PersistentFlags().BoolVar(&ui.DisableMouse, "no-mouse", false, "Disable terminal mouse capture")
	rootCmd.Version = version
}
