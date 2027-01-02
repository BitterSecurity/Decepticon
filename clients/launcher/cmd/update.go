package cmd

import (
	"encoding/json"
	"errors"
	"fmt"
	"strings"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/ui"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/updater"
	"github.com/spf13/cobra"
)

var (
	forceUpdate     bool
	checkUpdateOnly bool
	updateJSON      bool
	updateChannel   string
)

// updateCheck is the `decepticon update --check --json` document.
type updateCheck struct {
	Channel         string `json:"channel"`
	Current         string `json:"current"`
	UpdateAvailable bool   `json:"update_available"`
	// Latest is the newest release that can be installed over Current.
	Latest string `json:"latest,omitempty"`
	// NewerMajor is a later major version that needs a separate installation.
	NewerMajor string `json:"newer_major,omitempty"`
}

var updateCmd = &cobra.Command{
	Use:   "update",
	Short: "Check for updates and apply them",
	Long: `Check GitHub for a newer Decepticon release and apply it.

Applies the new launcher binary, re-syncs configuration files
(docker-compose.yml, litellm config, etc.) and pulls updated Docker
images. With --force it refreshes configuration files and Docker
images even when the version is unchanged. --check only reports what is
available and changes nothing.

Updates stay within the installed major version. A newer major version is
announced with a link to its release notes and is never installed over an
existing installation.

The channel defaults to DECEPTICON_CHANNEL in .env (falling back to
latest); --channel overrides it for this run only. Set AUTO_UPDATE in
~/.decepticon/.env to prompt (default), auto or false, or use --no-update,
to control the launch-time update check.`,
	Example: `  decepticon update                Check for updates and apply them
  decepticon update --check        Only show whether an update is available
  decepticon update --check --json Print the check result for scripts
  decepticon update --force        Re-sync config files and Docker images
  decepticon update --channel stable
                                   Track the stable (soaked) channel for this run`,
	RunE: runUpdate,
}

func init() {
	updateCmd.Flags().BoolVarP(&forceUpdate, "force", "f", false, "Refresh config files and Docker images even if version unchanged")
	updateCmd.Flags().BoolVar(&checkUpdateOnly, "check", false, "Only report whether an update is available; change nothing")
	updateCmd.Flags().BoolVar(&updateJSON, "json", false, "With --check, print the result as JSON")
	updateCmd.MarkFlagsMutuallyExclusive("check", "force")
	updateCmd.Flags().StringVar(&updateChannel, "channel", "", "Update channel for this run: stable (soaked final) or latest (newest final). Default: DECEPTICON_CHANNEL in .env, else latest")
	rootCmd.AddCommand(updateCmd)
}

func runUpdate(cmd *cobra.Command, args []string) error {
	if updateJSON && !checkUpdateOnly {
		return errors.New("--json requires --check")
	}
	// Load env first so the channel (and branch override) are known
	// before the release fetch.
	env := make(map[string]string)
	if config.EnvExists() {
		env, _ = config.LoadEnv(config.EnvPath())
	}
	// --channel overrides .env for this invocation only.
	rawChannel := updateChannel
	if rawChannel == "" {
		rawChannel = config.Get(env, "DECEPTICON_CHANNEL", "")
	}
	ch := updater.ResolveChannel(rawChannel)

	if !updateJSON {
		ui.Info(fmt.Sprintf("Checking for updates (%s channel)...", ch))
	}

	available, err := updater.FindUpdate(version, ch)
	if err != nil {
		return fmt.Errorf("check updates: %w", err)
	}
	release, hasUpdate := available.Release, available.HasUpdate(version)

	if updateJSON {
		result := updateCheck{Channel: string(ch), Current: version, UpdateAvailable: hasUpdate}
		if release != nil {
			result.Latest = release.TagName
		}
		if available.NewerMajor != nil {
			result.NewerMajor = available.NewerMajor.TagName
		}
		return json.NewEncoder(cmd.OutOrStdout()).Encode(result)
	}
	if available.NewerMajor != nil {
		updater.AnnounceNewerMajor(available.NewerMajor)
	}
	if checkUpdateOnly {
		switch {
		case hasUpdate:
			ui.Info(fmt.Sprintf("Update available: %s → %s", version, release.TagName))
			ui.DimText("What changed: " + updater.ReleaseNotesURL(release.TagName))
			ui.DimText("Run `decepticon update` to install it.")
		case version == "" || version == "dev":
			ui.Info("This is a local development build. It does not track published releases.")
		default:
			ui.Success(fmt.Sprintf("Already up to date (%s)", version))
		}
		return nil
	}
	if release == nil {
		if forceUpdate {
			return fmt.Errorf("no published release matches installed launcher %s on the %s channel", version, ch)
		}
		ui.Success(fmt.Sprintf("Already up to date (%s)", version))
		return nil
	}
	if forceUpdate && version != "dev" && version != "" && updater.CompareVersions(release.TagName, version) {
		return fmt.Errorf("selected release %s is older than installed launcher %s; --force only refreshes the same version", release.TagName, version)
	}
	if !hasUpdate && !forceUpdate {
		ui.Success(fmt.Sprintf("Already up to date (%s)", version))
		return nil
	}

	if hasUpdate {
		ui.Info(fmt.Sprintf("Update available: %s → %s", version, release.TagName))
	} else {
		ui.Info("Refreshing configuration files and Docker images...")
	}

	ref := release.TagName
	if branch := strings.TrimSpace(env["DECEPTICON_BRANCH"]); branch != "" {
		ref = branch
	}

	if hasUpdate {
		// Full upgrade flow — shared with the launch-time interactive
		// prompt so behavior stays consistent between the two paths.
		if err := updater.ApplyUpdate(release, ref); err != nil {
			return fmt.Errorf("update incomplete: %w", err)
		}
	} else {
		// --force: re-sync config + re-pull images without bumping the
		// binary (already on release.TagName).
		if err := updater.RefreshConfigAndImages(release, ref); err != nil {
			return fmt.Errorf("refresh incomplete: %w", err)
		}
	}

	ui.Success("Update complete")
	if hasUpdate {
		ui.DimText("Restart Decepticon to use the new version")
	} else {
		ui.DimText("Restart Decepticon to use the refreshed configuration and images")
	}
	return nil
}
