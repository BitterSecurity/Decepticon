use std::io::IsTerminal;

use super::reexec::reexec_self;
use super::version::{compare_versions, display_version};
use super::{Channel, Release, apply_update, fetch_release};
use crate::internal::config;
use crate::internal::platform::go::Result;
use crate::internal::ui::form::{Choice, Select, Value};
use crate::internal::ui::{self, run_field};

/// A newer release than the running one. Without an answer from GitHub there
/// is none, because a start must not depend on it.
fn newer_release(current: &str, channel: Channel) -> Option<Release> {
    let release = fetch_release(channel).ok()?;
    compare_versions(current, &release.tag_name).then_some(release)
}

/// Tells the user about a newer release and changes nothing.
pub fn notify_if_update_available(current: &str, channel: Channel) -> bool {
    let Some(release) = newer_release(current, channel) else {
        return false;
    };
    ui::info(&format!(
        "Update available ({channel} channel): {} -> {}",
        display_version(current),
        release.tag_name
    ));
    ui::dim_text("Run `decepticon update` to upgrade.");
    true
}

/// Offers a newer release and, after a yes, installs it and continues in the
/// new launcher. A build for development is left alone, and without a terminal
/// there is only a notice.
///
/// Returns whether the update was applied; the new launcher takes over before
/// that could be `true`.
pub fn prompt_if_update_available(current: &str, channel: Channel) -> Result<bool> {
    if current.is_empty() || current == "dev" {
        return Ok(false);
    }
    if !std::io::stdin().is_terminal() {
        notify_if_update_available(current, channel);
        return Ok(false);
    }
    let Some(release) = newer_release(current, channel) else {
        return Ok(false);
    };
    ui::info(&format!(
        "Update available ({channel} channel): {} → {}",
        display_version(current),
        release.tag_name
    ));
    ui::dim_text(
        "Update now installs the launcher, configuration, and matching Docker images, then restarts.",
    );
    if !confirm(&release, current) {
        return Ok(false);
    }
    apply_and_reexec(&release, current)
}

fn confirm(release: &Release, current: &str) -> bool {
    let answer = Value::new(false);
    let field = Select::new()
        .title(&format!("Install {} now?", release.tag_name))
        .options(vec![
            Choice::new("Update now", true),
            Choice::new("Skip", false),
        ])
        .value(&answer);
    if let Err(err) = run_field(field) {
        ui::warning(&format!("Update prompt failed: {err}"));
        return false;
    }
    if !answer.get() {
        ui::dim_text(&format!(
            "Continuing with {}. Run `decepticon update` later to upgrade.",
            display_version(current)
        ));
    }
    answer.get()
}

/// The branch from `.env`, or the release's tag.
pub(super) fn resolve_update_ref(release: &Release) -> String {
    let env = config::load_env(config::env_path()).unwrap_or_default();
    match env.get("DECEPTICON_BRANCH").map(|branch| branch.trim()) {
        Some(branch) if !branch.is_empty() => branch.to_string(),
        _ => release.tag_name.clone(),
    }
}

pub(super) fn apply_and_reexec(release: &Release, current: &str) -> Result<bool> {
    apply_update(release, &resolve_update_ref(release)).map_err(|err| {
        let current = display_version(current);
        err.wrap(format!(
            "update incomplete; running launcher is still {current}"
        ))
    })?;
    ui::success(&format!(
        "Update complete — restarting with {}...",
        release.tag_name
    ));
    match reexec_self() {
        Ok(never) => match never {},
        Err(err) => {
            // The launcher in memory is the old one, so it must not go on.
            ui::warning(&format!("Re-exec failed: {err}"));
            ui::dim_text("Run `decepticon` again to use the new version.");
            std::process::exit(0)
        }
    }
}
