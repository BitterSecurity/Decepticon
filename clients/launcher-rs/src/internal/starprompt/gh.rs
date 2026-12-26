//! Calls of the GitHub CLI. Each has a deadline, because a start must not hang
//! on it.

use std::time::Duration;

use super::REPO_SLUG;
use crate::internal::platform::go::{Command, Context, Result, look_path};

const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StarStatus {
    Unknown,
    Starred,
    NotStarred,
}

fn gh(args: &[&str]) -> Result<()> {
    Command::new("gh", args).run(&Context::background().with_timeout(TIMEOUT))
}

fn star_path() -> String {
    format!("/user/starred/{REPO_SLUG}")
}

/// Whether `gh` is signed in to github.com itself, where the repository is.
pub(super) fn ready() -> bool {
    look_path("gh").is_ok() && gh(&["auth", "status", "--hostname", "github.com"]).is_ok()
}

/// `gh` exits with 1 when GitHub answers that there is no star.
pub(super) fn star_status() -> StarStatus {
    match gh(&["api", &star_path(), "--silent"]) {
        Ok(()) => StarStatus::Starred,
        Err(err) if err.exit_code() == Some(1) => StarStatus::NotStarred,
        Err(_) => StarStatus::Unknown,
    }
}

pub(super) fn star() -> Result<()> {
    gh(&["api", "-X", "PUT", &star_path(), "--silent"])
}
