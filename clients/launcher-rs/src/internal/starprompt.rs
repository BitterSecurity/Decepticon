//! Asks once for a GitHub star, after onboarding or at the first start in a
//! terminal. Any answer is final: a file in the Decepticon home records it.
//!
//! With a signed-in `gh` the star is set in place, otherwise a browser opens.
//! Nothing happens without the user's "yes".

mod browser;
mod gh;
#[cfg(all(test, unix))]
mod tests;

use std::io::IsTerminal;
use std::path::Path;

use super::config;
use super::platform::go::{self, Result};
use super::ui::{self, Question};
use gh::StarStatus;

/// Its presence alone counts, so an operator can create or remove it.
pub const ACK_FILE_NAME: &str = ".starred";

pub const REPO_SLUG: &str = "BitterSecurity/Decepticon";
pub const REPO_URL: &str = "https://github.com/BitterSecurity/Decepticon";

const TITLE: &str = "★ Star Decepticon on GitHub?";

/// What the prompt needs from outside, so that tests can replace it.
trait Host {
    fn is_interactive(&self) -> bool;
    fn confirm(&self, question: &Question<'_>) -> bool;
    fn gh_ready(&self) -> bool;
    fn star_status(&self) -> StarStatus;
    fn star_via_gh(&self) -> Result<()>;
    fn open_browser(&self) -> Result<()>;
}

struct System;

impl Host for System {
    fn is_interactive(&self) -> bool {
        std::io::stdin().is_terminal()
    }

    fn confirm(&self, question: &Question<'_>) -> bool {
        question.ask()
    }

    fn gh_ready(&self) -> bool {
        gh::ready()
    }

    fn star_status(&self) -> StarStatus {
        gh::star_status()
    }

    fn star_via_gh(&self) -> Result<()> {
        gh::star()
    }

    fn open_browser(&self) -> Result<()> {
        browser::open_repo()
    }
}

/// Does nothing once the user has answered, or without a terminal.
pub fn prompt_if_not_starred() {
    prompt(&System);
}

fn prompt(host: &dyn Host) {
    let ack = go::join(&[&config::decepticon_home(), Path::new(ACK_FILE_NAME)]);
    // Without a terminal nothing is recorded: a later start asks.
    if go::exists(&ack) || !host.is_interactive() {
        return;
    }
    let status = match host.gh_ready() {
        true => host.star_status(),
        false => StarStatus::Unknown,
    };
    match status {
        StarStatus::Starred => {}
        StarStatus::NotStarred => ask_with_gh(host),
        StarStatus::Unknown => ask_with_browser(host),
    }
    touch_ack(&ack);
}

fn ask_with_gh(host: &dyn Host) {
    let confirmed = host.confirm(&Question {
        title: TITLE,
        description: &format!("Detected gh CLI — we can star the repo in-place.\n{REPO_URL}"),
        affirmative: "Yes, star now",
        negative: "Skip",
    });
    if !confirmed {
        return;
    }
    if host.star_via_gh().is_ok() {
        ui::success("★ Starred. Thank you!");
        return;
    }
    // The user said yes, so the other way is still what they want.
    ui::warning("gh API call failed — opening browser instead.");
    open_browser(host);
}

fn ask_with_browser(host: &dyn Host) {
    let confirmed = host.confirm(&Question {
        title: TITLE,
        description: &format!("Opens {REPO_URL} in your browser."),
        affirmative: "Yes, open",
        negative: "Skip",
    });
    if confirmed {
        open_browser(host);
    }
}

fn open_browser(host: &dyn Host) {
    if host.open_browser().is_err() {
        ui::info(&format!("Please open: {REPO_URL}"));
    }
}

/// If this fails, the next start in a terminal asks again.
fn touch_ack(path: &Path) {
    let dir = path.parent().unwrap_or(path);
    if let Err(err) = go::mkdir_all(dir, 0o755) {
        ui::warning(&format!("Could not create {}: {err}", dir.display()));
    } else if let Err(err) = go::write_file(path, b"", 0o644) {
        ui::warning(&format!("Could not write star-prompt ack: {err}"));
    }
}
