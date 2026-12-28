//! `/tui`, `/mouse` and `/answer`.

use super::types::{Command, TerminalCommand};
use crate::js;

pub const COMMANDS: [Command; 3] = [
    Command {
        name: "tui",
        description: "Choose fullscreen controls or native scrollback",
        aliases: &[],
        argument_hint: Some("[fullscreen | inline]"),
        is_hidden: false,
        complete: None,
        execute: |args, context| {
            Box::pin(async move { context.terminal_command(TerminalCommand::Tui, js::trim(&args)) })
        },
    },
    Command {
        name: "mouse",
        description: "Enable mouse controls or preserve native selection",
        aliases: &[],
        argument_hint: Some("[on | off]"),
        is_hidden: false,
        complete: None,
        execute: |args, context| {
            Box::pin(
                async move { context.terminal_command(TerminalCommand::Mouse, js::trim(&args)) },
            )
        },
    },
    Command {
        name: "answer",
        description: "Return to the pending question",
        aliases: &[],
        argument_hint: None,
        is_hidden: false,
        complete: None,
        execute: |_, context| {
            Box::pin(async move {
                context.add_system_event(
                    "No pending question. Send a message to continue, or /resume to choose a saved session.",
                );
            })
        },
    },
];
