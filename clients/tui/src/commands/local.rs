//! Commands answered from the screen's own state.

use super::types::{Command, LocalCommand, first_token};

pub const COMMANDS: [Command; 6] = [
    Command {
        name: "status",
        description: "Show mode, session, connection and Blue monitoring state",
        aliases: &[],
        argument_hint: None,
        is_hidden: false,
        complete: None,
        execute: |args, context| context.run_local_command(LocalCommand::Status, args),
    },
    Command {
        name: "doctor",
        description: "Inspect this session's scope, ROE, workflow pins, model and budget (read-only)",
        aliases: &[],
        argument_hint: None,
        is_hidden: false,
        complete: None,
        execute: |args, context| context.run_local_command(LocalCommand::Doctor, args),
    },
    Command {
        name: "sessions",
        description: "Find conversations in this engagement",
        aliases: &[],
        argument_hint: Some("[all | legacy]"),
        is_hidden: false,
        complete: Some(|_, args| first_token(&["all", "legacy"], args)),
        execute: |args, context| context.run_local_command(LocalCommand::Sessions, args),
    },
    Command {
        name: "queue",
        description: "Edit or remove waiting messages",
        aliases: &[],
        argument_hint: Some("[clear]"),
        is_hidden: false,
        complete: Some(|_, args| first_token(&["clear"], args)),
        execute: |args, context| context.run_local_command(LocalCommand::Queue, args),
    },
    Command {
        name: "alerts",
        description: "Open the grouped Blue incident inbox",
        aliases: &[],
        argument_hint: Some("[incident-id]"),
        is_hidden: false,
        complete: None,
        execute: |args, context| context.run_local_command(LocalCommand::Alerts, args),
    },
    Command {
        name: "export",
        description: "Export the current conversation without overwriting files",
        aliases: &[],
        argument_hint: Some("[markdown | json] [path]"),
        is_hidden: false,
        complete: Some(|_, args| first_token(&["markdown", "json"], args)),
        execute: |args, context| context.run_local_command(LocalCommand::Export, args),
    },
];
