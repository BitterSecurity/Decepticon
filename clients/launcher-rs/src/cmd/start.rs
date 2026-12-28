//! `decepticon start`, and the start of the stack that `attach` and `serve`
//! share with it.

mod credentials;
mod launch;
mod request;
mod services;
mod settings;
#[cfg(all(test, unix))]
mod tests;
mod updates;

use super::root::validate_root_args;
use crate::cobra::{Command, Failure, Flag, Invocation};
use crate::internal::engagement::mark_started;
use crate::internal::platform::go::{Context, Result};
use crate::internal::updater;
use crate::internal::{engagement, ui};
use request::Request;

/// Who starts the stack. The default is a plain start.
#[derive(Debug, Clone, Copy, Default)]
pub struct Mode<'a> {
    /// The engagement to open. Without one the user chooses.
    pub engagement: &'a str,
    /// Opens the conversation on that engagement. Otherwise the start ends as
    /// soon as the services are ready for the desktop app.
    pub interactive: bool,
    /// Ends the start before the conversation.
    pub background: bool,
    pub browser_descriptor: &'a str,
    pub browser_registrations: &'a str,
}

impl Mode<'_> {
    fn is_existing(&self) -> bool {
        !self.engagement.is_empty()
    }

    /// Only the services, for a client on the host.
    fn is_service(&self) -> bool {
        self.is_existing() && !self.interactive
    }
}

pub fn command() -> Command {
    Command::new("start [thread-id]")
        .short("Start Decepticon services and launch the CLI")
        .long(
            "Start the agent stack, verify service and assistant readiness, then launch the CLI.

The launcher checks updates, prepares the selected engagement, starts the Compose services, verifies LangGraph and opens a session. Services stay running after the CLI exits; use decepticon stop to shut them down.
Use --resume to pick a session, --resume=THREAD_ID or --resume THREAD_ID for a known session, or --continue for the latest session.",
        )
        .example(
            "  decepticon start
  decepticon start --no-update
  decepticon start --resume
  decepticon start --resume=THREAD_ID
  decepticon start --continue",
        )
        .flag(Flag::bool(
            "background",
            "Start services and prepare the engagement without opening the interactive CLI; attach later with 'decepticon attach <name>'",
        ))
        .exclusive(&["resume", "continue"])
        .run(run)
}

fn run(call: &Invocation<'_>) -> std::result::Result<(), Failure> {
    let mode = Mode {
        background: call.bool("background"),
        ..Mode::default()
    };
    Ok(start_stack(call, call.args(), &mode)?)
}

/// The command `decepticon` alone.
pub fn run_root(call: &Invocation<'_>) -> std::result::Result<(), Failure> {
    validate_root_args(call)?;
    run(call)
}

/// Starts the services for one engagement and, except for the desktop app,
/// opens the conversation. `args` may hold the thread to resume.
pub fn start_stack(call: &Invocation<'_>, args: &[String], mode: &Mode<'_>) -> Result<()> {
    let request = Request::read(call, args, mode)?;
    updater::cleanup_old_binary();

    ui::info("[1/5] Configuration · checking credentials and settings");
    let (mut env, decision) = settings::load(&request)?;

    ui::info("[2/5] Check · verifying container runtime and Compose");
    let runtime = services::select_runtime()?;
    let home = settings::prepare(&request, &mut env)?;
    let fallback = credentials::mount(&request, &mut env, &home)?;
    updates::check(&env, request.skip_update);
    super::desktop_runtime::apply_desktop_account_file(request.desktop.as_ref(), &fallback);
    crate::internal::starprompt::prompt_if_not_starred();

    // Before the services: the sandbox starts with this engagement's directory
    // as its workspace.
    ui::println("");
    ui::info("[3/5] Engagement · select a workspace");
    let choice = launch::select_engagement(&request, &env, &home)?;
    launch::bind_engagement(&request, &env, &home, &choice)?;
    settings::check_default_credentials(&env)?;

    let mut stack = services::Stack::new(&request, runtime, &home)?;
    ui::info("[4/5] Services · starting and waiting for readiness");
    stack.start(&Context::background(), &request, &mut env)?;
    // The services now run on the history that was chosen.
    drop(decision);
    lock_scope(&choice);

    if mode.is_service() {
        return launch::announce_service(&request, &choice);
    }
    ui::println("");
    ui::info("[5/5] Connect · launching the conversation");
    launch::open_conversation(&request, &env, &choice, &stack.compose)
}

/// From its first start on, an engagement keeps its scope.
fn lock_scope(choice: &engagement::Choice) {
    if let Err(err) = mark_started(&choice.workspace_path) {
        ui::warning(&format!(
            "could not write engagement start marker (scope lock): {err}"
        ));
    }
}
