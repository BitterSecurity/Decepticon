//! `decepticon serve`, which starts the agent service for the desktop app.

use super::start::{Mode, start_stack};
use crate::cobra::{Command, Failure, Flag, Invocation};
use crate::internal::platform::go::Error;

pub fn command() -> Command {
    Command::new("serve")
        .short("Start the agent service for an existing engagement without opening the CLI")
        .long(
            "Start the Decepticon agent service for an existing engagement
workspace without attaching the interactive conversation CLI.

Used by the Desktop app (and scripted setups) to drive an engagement
programmatically. Requires --engagement; interactive users should use
'decepticon start' instead.",
        )
        .example(
            "  decepticon serve --engagement my-engagement
                                   Start the agent service for an existing engagement",
        )
        .flag(Flag::string(
            "engagement",
            "",
            "Existing engagement folder name",
        ))
        .flag(Flag::string(
            "browser-descriptor",
            "",
            "Trusted host-owned per-run browser descriptor",
        ))
        .flag(Flag::string(
            "browser-registrations",
            "",
            "Private host registration directory for API-generated run IDs",
        ))
        .exclusive(&["browser-descriptor", "browser-registrations"])
        .run(run)
}

fn run(call: &Invocation<'_>) -> Result<(), Failure> {
    let slug = call.string("engagement").trim();
    if slug.is_empty() {
        let message = "choose an existing engagement with --engagement";
        return Err(Error::new(message).into());
    }
    let mode = Mode {
        engagement: slug,
        browser_descriptor: call.string("browser-descriptor"),
        browser_registrations: call.string("browser-registrations"),
        ..Mode::default()
    };
    Ok(start_stack(call, call.args(), &mode)?)
}
