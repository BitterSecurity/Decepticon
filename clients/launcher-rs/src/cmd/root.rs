//! The command `decepticon` itself and the list of its subcommands.

mod help_ux;

pub(super) use help_ux::validate_root_args;

use super::legacy_credentials::ensure_bhce_for_command;
use super::{
    attach, cancel, doctor, health, infracontrol, logs, mcp, migrate, onboard, remove, serve,
    skill, start, status, stop, update,
};
use crate::cobra::{self, Command, Failure, Flag};
use crate::internal::ui;

/// The release that this launcher belongs to. Release builds set it.
#[cfg(not(test))]
pub fn version() -> String {
    option_env!("DECEPTICON_LAUNCHER_VERSION")
        .unwrap_or("dev")
        .to_string()
}

/// Tests that run in processes of their own choose the version.
#[cfg(test)]
pub fn version() -> String {
    std::env::var("DECEPTICON_TEST_VERSION").unwrap_or_else(|_| "dev".to_string())
}

const LONG: &str = "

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

Run 'decepticon <command> --help' for details on a command.";

fn subcommands() -> Vec<Command> {
    vec![
        attach::command(),
        cancel::command(),
        doctor::command(),
        attach::engagements_command(),
        infracontrol::command(),
        health::command(),
        logs::command(),
        mcp::command(),
        migrate::command(),
        onboard::command(),
        remove::command(),
        serve::command(),
        skill::command(),
        start::command(),
        status::command(),
        stop::command(),
        update::command(),
    ]
}

/// The whole command line of the launcher.
pub fn command() -> Command {
    let tagline = ui::DIM.render("Autonomous Hacking Agent for Red Team");
    let mut root = Command::new("decepticon")
        .short("Decepticon — Autonomous Hacking Agent for Red Team")
        .long(format!("{}\n{tagline}{LONG}", ui::render_banner()))
        .version(format!("Decepticon {}\n", version()))
        .run(start::run_root)
        .before(|call| {
            ui::set_disable_mouse(call.bool("no-mouse"));
            ensure_bhce_for_command(call);
            Ok(())
        });
    for flag in flags() {
        root = root.persistent_flag(flag);
    }
    root = root.exclusive(&["resume", "continue"]);
    for command in subcommands() {
        root = root.subcommand(command);
    }
    root.describe(help_ux::describe);
    root
}

fn flags() -> Vec<Flag> {
    let mut flags = vec![
        Flag::bool(
            "no-alt-screen",
            "Use native terminal scrollback instead of the fullscreen conversation",
        ),
        Flag::bool("no-mouse", "Disable terminal mouse capture"),
        Flag::bool(
            "no-update",
            "Skip the self-update check for this launch (does not change AUTO_UPDATE in .env)",
        ),
        Flag::string(
            "workflow",
            "",
            "Execution workflow ID (defaults to DECEPTICON_WORKFLOW_ID in environment or .env)",
        ),
        Flag::string(
            "workflow-version",
            "",
            "Execution workflow version (requires a workflow ID)",
        ),
        Flag::string(
            "resume",
            "",
            "Resume a thread by ID, or open the session picker (use --resume=ID)",
        )
        .implied("picker"),
        Flag::bool(
            "continue",
            "Continue the latest session in the selected engagement",
        ),
    ];
    flags.extend(model_flags());
    flags
}

fn model_flags() -> [Flag; 4] {
    [
        Flag::string(
            "model",
            "",
            "Per-session model override (LiteLLM model id, e.g. anthropic/claude-opus-4-7); overrides DECEPTICON_MODEL_OVERRIDE in environment or .env",
        ),
        Flag::string(
            "fallback-model",
            "",
            "Per-session fallback IDs (comma-separated); auto restores the configured chain, none disables fallback",
        ),
        Flag::string(
            "effort",
            "",
            "Per-session requested reasoning effort: auto, low, medium, high or max (provider support required)",
        ),
        Flag::string(
            "autocompact",
            "",
            "Per-session context compaction: auto or token threshold (1024–10000000)",
        ),
    ]
}

/// Runs the command that the process was started with.
pub fn execute() {
    let args = std::env::args_os().skip(1);
    let args: Vec<String> = args.map(|arg| arg.to_string_lossy().into_owned()).collect();
    run(&args);
}

pub(super) fn run(args: &[String]) {
    let Err((path, failure)) = cobra::execute(command(), args) else {
        return;
    };
    match failure {
        Failure::Reported => {}
        // Standard output belongs to the protocol there.
        Failure::Error(err) if path == "decepticon mcp serve" => cobra::print(&format!("{err}\n")),
        Failure::Error(err) => ui::error(&err.to_string()),
    }
    std::process::exit(1);
}
