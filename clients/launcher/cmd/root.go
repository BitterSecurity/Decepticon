package cmd

import (
	"bytes"
	"errors"
	"fmt"
	"os"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/ui"
	"github.com/spf13/cobra"
)

var version = "dev"

var rootCmd = &cobra.Command{
	Use:  "decepticon",
	Args: cobra.ArbitraryArgs,
	// Heal missing BHCE secrets on upgraded installs before ANY command
	// resolves the Compose model (stop, update's pull, logs, doctor...),
	// not just on `start`. Quiet and best-effort; see ensureBHCEForCommand.
	PersistentPreRunE: func(cmd *cobra.Command, args []string) error {
		ensureBHCEForCommand(cmd)
		ensureQuantumAPITokenForCommand(cmd)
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

Run 'decepticon <command> --help' for details on a command.`,
	CompletionOptions: cobra.CompletionOptions{
		HiddenDefaultCmd: true,
	},
	SilenceUsage:  true,
	SilenceErrors: true,
}

func Execute() {
	decorateLauncherHelp()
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
		if command == mcpServeCmd {
			fmt.Fprintln(os.Stderr, err)
		} else {
			ui.Error(err.Error())
		}
		os.Exit(1)
	}
}

func init() {
	rootCmd.PersistentFlags().Bool("no-alt-screen", false, "Use native terminal scrollback instead of the fullscreen conversation")
	rootCmd.PersistentFlags().BoolVar(&ui.DisableMouse, "no-mouse", false, "Disable terminal mouse capture")
	rootCmd.Version = version
	rootCmd.SetVersionTemplate(fmt.Sprintf("Decepticon %s\n", version))
}
