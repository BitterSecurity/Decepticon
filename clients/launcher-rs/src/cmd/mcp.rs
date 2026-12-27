use std::path::Path;

use crate::cobra::{Args, Command, Failure, Invocation};
use crate::internal::compose::Compose;
use crate::internal::config;
use crate::internal::platform::go::{Error, join};

const LONG: &str = "Expose Decepticon's MCP tools to coding agents over the Model
Context Protocol (MCP).

Start Decepticon first ('decepticon start'), then point your coding
agent at this MCP server so it can drive a running Decepticon
instance: check status and health, read logs, and follow engagement
workflows.";

const EXAMPLE: &str = "  decepticon mcp serve             Serve Decepticon MCP tools over stdio

  # Register with Claude Code (run after 'decepticon start'):
  claude mcp add decepticon -- decepticon mcp serve";

pub fn command() -> Command {
    let serve = Command::new("serve")
        .short("Serve Decepticon MCP tools over stdio")
        .long("Serve Decepticon MCP tools over stdio for Claude Code, Codex, or another MCP client. Start Decepticon first.")
        .args(Args::None)
        .run(serve);
    Command::new("mcp")
        .short("Connect coding agents to a running Decepticon instance")
        .long(LONG)
        .example(EXAMPLE)
        .subcommand(serve)
}

fn serve(_call: &Invocation<'_>) -> Result<(), Failure> {
    let home = config::decepticon_home();
    for name in ["docker-compose.yml", ".env"] {
        let path = join(&[&home, Path::new(name)]);
        std::fs::metadata(&path).map_err(|err| {
            Error::file("stat", &path, &err).wrap(format!(
                "Decepticon is not installed at {}; run decepticon onboard first",
                home.display()
            ))
        })?;
    }
    Ok(Compose::new().run_mcp_stdio()?)
}
