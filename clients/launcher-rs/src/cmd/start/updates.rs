//! The offer of a newer release at the start.

use crate::cmd::version;
use crate::internal::config::{self, Env};
use crate::internal::platform::go::Result;
use crate::internal::ui;
use crate::internal::updater::{Channel, prompt_if_update_available, resolve_channel};

pub fn check(env: &Env, skip: bool) {
    check_with(env, skip, |channel| {
        prompt_if_update_available(&version(), channel)
    });
}

/// Every value of `AUTO_UPDATE` but a clear no asks first. An earlier release
/// updated without asking for some of them.
pub(super) fn check_with(env: &Env, skip: bool, prompt: impl FnOnce(Channel) -> Result<bool>) {
    let auto_update = config::get(env, "AUTO_UPDATE", "").trim().to_lowercase();
    if skip || matches!(auto_update.as_str(), "false" | "0" | "no" | "off") {
        return;
    }
    let channel = resolve_channel(&config::get(env, "DECEPTICON_CHANNEL", ""));
    if let Err(err) = prompt(channel) {
        ui::warning(&format!("Update check: {err}"));
    }
}
