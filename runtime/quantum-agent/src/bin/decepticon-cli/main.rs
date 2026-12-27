//! `decepticon-cli`: the headless commands of Decepticon.

use std::io::{self, stderr, stdout};
use std::path::Path;
use std::process::ExitCode;

use decepticon_quantum_runtime::cli::{self, Console};

#[path = "../../mcp/roe.rs"]
#[allow(dead_code, reason = "the MCP server uses the rest")]
mod roe;
mod scan;
#[path = "../../mcp/workspace.rs"]
#[allow(dead_code, reason = "the MCP server uses the rest")]
mod workspace;

/// Where an engagement stack mounts its workspaces.
const RUNTIME_ROOT: &str = "/workspace";

#[tokio::main]
async fn main() -> io::Result<ExitCode> {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let env = std::env::vars_os().filter_map(|(name, value)| {
        let name = name.into_string().ok()?;
        Some((name, value.into_string().ok()?))
    });
    let mut console = Console {
        out: &mut stdout(),
        err: &mut stderr(),
        env: env.collect(),
    };
    let code = match args.split_first() {
        Some((command, rest)) if command == "scan" => {
            scan::run(rest, &mut console, Path::new(RUNTIME_ROOT)).await?
        }
        _ => cli::run(&args, &mut console).await?,
    };
    Ok(ExitCode::from(code))
}
