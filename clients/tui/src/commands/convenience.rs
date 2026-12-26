//! `/plan`, `/shortcuts`, `/version` and `/pwd`.

use super::mode;
use super::types::Command;
use crate::js;
use crate::utils::keyboard_help::KEYBOARD_HELP;

pub const COMMANDS: [Command; 4] = [
    Command {
        name: "plan",
        description: "Enter optional Plan mode (same as /mode plan)",
        aliases: &[],
        argument_hint: None,
        is_hidden: false,
        complete: None,
        execute: |args, context| {
            if js::trim(&args).is_empty() {
                return (mode::MODE.execute)("plan".into(), context);
            }
            Box::pin(async move {
                context.add_system_event("Usage: /plan (then send your planning message)")
            })
        },
    },
    Command {
        name: "shortcuts",
        description: "Show keyboard shortcuts",
        aliases: &[],
        argument_hint: None,
        is_hidden: false,
        complete: None,
        execute: |_, context| {
            Box::pin(async move { context.add_system_event(&KEYBOARD_HELP.join("\n")) })
        },
    },
    Command {
        name: "version",
        description: "Show the running Decepticon version and CLI runtime",
        aliases: &["about"],
        argument_hint: None,
        is_hidden: false,
        complete: None,
        execute: |_, context| {
            Box::pin(async move {
                let version = context.host().version();
                context.add_system_event(&format!(
                    "Decepticon {version}\nCLI runtime: Rust · {}/{}",
                    platform(),
                    arch()
                ));
            })
        },
    },
    Command {
        name: "pwd",
        description: "Show the target workspace and CLI process directory",
        aliases: &["cwd"],
        argument_hint: None,
        is_hidden: false,
        complete: None,
        execute: |_, context| {
            Box::pin(async move {
                let workspace = context
                    .host()
                    .env
                    .non_empty("DECEPTICON_WORKSPACE_PATH")
                    .unwrap_or_else(|| "/workspace".into());
                let directory = match std::env::current_dir() {
                    Ok(directory) => directory.display().to_string(),
                    Err(error) => {
                        return context.add_system_event(
                            &crate::error::Error::io(&error, "uv_cwd", "").message,
                        );
                    }
                };
                context.add_system_event(&format!(
                    "Target workspace: {workspace}\nCLI process directory: {directory}"
                ));
            })
        },
    },
];

/// `process.platform`.
pub fn platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

/// `process.arch`.
fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "x86" => "ia32",
        "aarch64" => "arm64",
        other => other,
    }
}
