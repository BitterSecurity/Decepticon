//! `/clear`, `/quit` and `/resume`.

use super::types::{Command, LocalCommand};
use crate::js;

pub const CLEAR: Command = Command {
    name: "clear",
    description: "Start a fresh conversation; preserve saved sessions",
    aliases: &["new"],
    argument_hint: None,
    is_hidden: false,
    complete: None,
    execute: |args, context| {
        Box::pin(async move {
            if js::trim(&args).is_empty() {
                context.clear_events();
            } else {
                context.add_system_event("Usage: /clear or /new (no arguments)");
            }
        })
    },
};

pub const QUIT: Command = Command {
    name: "quit",
    description: "Exit Decepticon CLI",
    aliases: &["exit"],
    argument_hint: None,
    is_hidden: false,
    complete: None,
    execute: |_, context| Box::pin(async move { context.exit() }),
};

pub const RESUME: Command = Command {
    name: "resume",
    description: "Choose a saved session and continue its conversation",
    aliases: &["r", "continue"],
    argument_hint: Some("[thread-id]"),
    is_hidden: false,
    complete: None,
    execute: |args, context| {
        Box::pin(async move {
            match js::trim(&args) {
                "" => {
                    context
                        .run_local_command(LocalCommand::Sessions, "current".into())
                        .await
                }
                thread => context.restore_session(thread),
            }
        })
    },
};
