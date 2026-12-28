#[cfg(all(test, unix))]
mod tests;

use super::version;
use crate::cobra::{Command, Failure, Flag, Invocation};
use crate::internal::config::{self, Env};
use crate::internal::platform::go::Error;
use crate::internal::ui;
use crate::internal::updater;

const LONG: &str = "Check GitHub for a newer Decepticon release and apply it.

Applies the new launcher binary, re-syncs configuration files
(docker-compose.yml, litellm config, etc.) and pulls updated Docker
images. With --force it refreshes configuration files and Docker
images even when the version is unchanged.

The channel defaults to DECEPTICON_CHANNEL in .env (falling back to
latest); --channel overrides it for this run only. Set AUTO_UPDATE in
~/.decepticon/.env or use --no-update to control the launch-time
update check.";

const EXAMPLE: &str = "  decepticon update                Check for updates and apply them
  decepticon update --force        Re-sync config files and Docker images
  decepticon update --channel stable
                                   Track the stable (soaked) channel for this run";

pub fn command() -> Command {
    Command::new("update")
        .short("Check for updates and apply them")
        .long(LONG)
        .example(EXAMPLE)
        .flag(
            Flag::bool(
                "force",
                "Refresh config files and Docker images even if version unchanged",
            )
            .short('f'),
        )
        .flag(Flag::string(
            "channel",
            "",
            "Update channel for this run: stable (soaked final) or latest (newest final). Default: DECEPTICON_CHANNEL in .env, else latest",
        ))
        .run(run)
}

fn run(call: &Invocation<'_>) -> Result<(), Failure> {
    // A file that cannot be read must not prevent the update that may fix it.
    let env = config::load_env(config::env_path()).unwrap_or_default();
    let channel = match call.string("channel") {
        "" => config::get(&env, "DECEPTICON_CHANNEL", ""),
        channel => channel.to_string(),
    };
    let channel = updater::resolve_channel(&channel);
    ui::info(&format!("Checking for updates ({channel} channel)..."));
    let release = updater::fetch_release(channel).map_err(|err| err.wrap("check updates"))?;

    let current = version();
    let has_update = updater::compare_versions(&current, &release.tag_name);
    let is_release = !matches!(current.as_str(), "" | "dev");
    if call.bool("force") && is_release && updater::compare_versions(&release.tag_name, &current) {
        return Err(Error::new(format!(
            "selected release {} is older than installed launcher {current}; --force only refreshes the same version",
            release.tag_name
        ))
        .into());
    }
    if !has_update && !call.bool("force") {
        ui::success(&format!("Already up to date ({current})"));
        return Ok(());
    }
    let reference = reference(&env, &release.tag_name);
    if has_update {
        let latest = &release.tag_name;
        ui::info(&format!("Update available: {current} → {latest}"));
        updater::apply_update(&release, &reference).map_err(|err| err.wrap("update incomplete"))?;
        ui::success("Update complete");
        ui::dim_text("Restart Decepticon to use the new version");
    } else {
        ui::info("Refreshing configuration files and Docker images...");
        updater::refresh_config_and_images(&release, &reference)
            .map_err(|err| err.wrap("refresh incomplete"))?;
        ui::success("Update complete");
        ui::dim_text("Restart Decepticon to use the refreshed configuration and images");
    }
    Ok(())
}

/// Where the configuration files come from: the release, or a branch that the
/// user follows.
fn reference(env: &Env, tag: &str) -> String {
    match env.get("DECEPTICON_BRANCH").map(|branch| branch.trim()) {
        None | Some("") => tag.to_string(),
        Some(branch) => branch.to_string(),
    }
}
