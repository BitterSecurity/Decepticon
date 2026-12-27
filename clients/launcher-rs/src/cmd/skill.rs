use std::io::Write as _;

use crate::cobra::{Args, Command, Failure, Flag, Invocation};
use crate::internal::agentskill::{self, Options};
use crate::internal::platform::go::{self, Context};

const LONG: &str = "Install the Decepticon Agent Skill for coding agents such as
Claude Code or Codex, so they know how to drive a running Decepticon
instance through the installed CLI (status, health, logs, interactive sessions).";

const INSTALL_LONG: &str = "Install the Decepticon Agent Skill for Claude Code, Codex, OpenCode, or
both (Codex and Claude Code).

The skill teaches a coding agent how to connect to a running
Decepticon instance: check status and health, read logs, and operate
interactive engagement sessions. MCP is an optional integration.";

const INSTALL_EXAMPLE: &str =
    "  decepticon skill install                    Install for Claude Code and Codex
  decepticon skill install --client claude    Install for Claude Code only
  decepticon skill install --client codex     Install for Codex only
  decepticon skill install --client opencode  Install for OpenCode only
  decepticon skill install --force            Back up and replace a modified skill";

pub fn command() -> Command {
    let install = Command::new("install")
        .short("Install the Decepticon Agent Skill for Claude Code, Codex, or OpenCode")
        .long(INSTALL_LONG)
        .example(INSTALL_EXAMPLE)
        .args(Args::None)
        .flag(Flag::string(
            "client",
            "both",
            "Coding agent: codex, claude, opencode, or both (codex and claude)",
        ))
        .flag(Flag::string(
            "from",
            "",
            "Install from a local Decepticon Skill directory",
        ))
        .flag(Flag::bool(
            "force",
            "Back up and replace a modified Decepticon Skill",
        ))
        .run(install);
    Command::new("skill")
        .short("Install Decepticon guidance for coding agents")
        .long(LONG)
        .subcommand(install)
}

fn install(call: &Invocation<'_>) -> Result<(), Failure> {
    let options = Options {
        client: call.string("client").to_owned(),
        source: call.string("from").to_owned(),
        version: super::version(),
        force: call.bool("force"),
    };
    let mut stdout = go::stdout();
    let report = |path: &std::path::Path| {
        // The installation stands even if nobody reads about it, as in Go.
        drop(writeln!(
            stdout,
            "Installed Decepticon Skill at {}",
            path.display()
        ));
    };
    Ok(agentskill::install(
        &Context::background(),
        &options,
        report,
    )?)
}
