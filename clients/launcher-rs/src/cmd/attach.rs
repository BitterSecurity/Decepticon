//! `decepticon attach` and `decepticon engagements`.

use std::path::Path;

use super::start::{Mode, start_stack};
use crate::cobra::{self, Args, Command, Failure, Invocation};
use crate::internal::config;
use crate::internal::engagement::{EngagementEntry, scan_engagements};
use crate::internal::platform::go::{Error, Result, quote};
use crate::internal::ui;

pub fn command() -> Command {
    Command::new("attach <engagement-name>")
        .short("Open an existing engagement in the interactive CLI")
        .long(
            "Start the Decepticon services (if needed) and open the interactive
conversation CLI attached to an existing engagement workspace.

This is the counterpart of 'decepticon start --background': background
engagements are prepared without the CLI and attached here later. Supports
the same --resume/--continue session selection as 'decepticon start'.",
        )
        .example(
            "  decepticon attach my-engagement
  decepticon attach my-engagement --continue
  decepticon attach --resume=THREAD_ID my-engagement",
        )
        .args(Args::Exact(1))
        .run(attach)
}

pub fn engagements_command() -> Command {
    Command::new("engagements")
        .short("List existing engagement workspaces")
        .long(
            "List engagement workspaces under the Decepticon home, with their
Red-approval state (whether an approved scope is present). Run
'decepticon attach <name>' to open one in the interactive CLI.",
        )
        .example("  decepticon engagements\n  decepticon attach my-engagement")
        .args(Args::None)
        .run(list)
}

fn attach(call: &Invocation<'_>) -> std::result::Result<(), Failure> {
    let slug = call.args().first().map_or("", |name| name.trim());
    if slug.is_empty() {
        let message = "engagement name is required; run 'decepticon engagements' to list";
        return Err(Error::new(message).into());
    }
    require_engagement(&config::decepticon_home(), slug)?;
    ui::info(&format!("Attaching to engagement {slug}…"));
    let mode = Mode {
        engagement: slug,
        interactive: true,
        ..Mode::default()
    };
    Ok(start_stack(call, &[], &mode)?)
}

/// Fails with the names that can be chosen unless `slug` is one of them.
fn require_engagement(home: &Path, slug: &str) -> Result<()> {
    let entries = scan(home)?;
    if entries.is_empty() {
        return Err(Error::new(
            "no engagements yet; run 'decepticon start' to create one",
        ));
    }
    if entries.iter().any(|entry| entry.slug == slug) {
        return Ok(());
    }
    let names: Vec<&str> = entries.iter().map(|entry| entry.slug.as_str()).collect();
    let names = names.join(", ");
    Err(Error::new(if slug.is_empty() {
        format!("choose an engagement: {names}")
    } else {
        format!("unknown engagement {}; available: {names}", quote(slug))
    }))
}

fn scan(home: &Path) -> Result<Vec<EngagementEntry>> {
    scan_engagements(home).map_err(|err| err.wrap("scan engagements"))
}

fn list(_call: &Invocation<'_>) -> std::result::Result<(), Failure> {
    let entries = scan(&config::decepticon_home())?;
    if entries.is_empty() {
        ui::dim_text("No engagements yet — run 'decepticon start' to create one.");
    }
    for entry in entries {
        let state = if entry.ready {
            "red approved"
        } else {
            "not approved"
        };
        cobra::print(&format!("  {:<40} {state}\n", entry.slug));
    }
    Ok(())
}
