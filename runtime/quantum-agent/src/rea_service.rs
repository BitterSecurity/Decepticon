//! The HTTP front of the REA reversing workload.
//!
//! Port of `containers/rea_service.py`. It keeps one REA MCP process running,
//! gives it a private copy of each binary, and stores the Evidence of every call
//! below `/workspace/.analysis/rea`.

mod evidence;
mod files;
mod http;
mod mcp;
mod session;

use std::collections::HashMap;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use quantum_agent_harness::prelude::Fail;
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use crate::click::Command;
use crate::python_object::error_line;
use crate::python_tool::{os_error, python_error};
use mcp::McpClient;
use session::Session;

const DEFAULT_ENTRY: &str = "/opt/rea/node_modules/rea-agents/scripts/rea.mjs";

const COMMAND: Command = Command {
    name: "rea-service",
    typer: false,
    values: &["--host", "--port"],
    switches: &[],
};

/// Service settings, with the environment variables of the Python service.
pub struct Settings {
    workspace: PathBuf,
    entry: OsString,
    /// Where the private copies and Evidence exports are staged.
    temporary: PathBuf,
    /// The environment of the REA process.
    env: HashMap<OsString, OsString>,
}

impl Settings {
    pub fn from_env() -> Self {
        Self::new(std::env::vars_os().collect(), std::env::temp_dir())
    }

    fn new(mut env: HashMap<OsString, OsString>, temporary: PathBuf) -> Self {
        let variable = |name: &str, default: &str| {
            let value = env.get(&OsString::from(name)).cloned();
            value.unwrap_or_else(|| default.into())
        };
        let workspace = PathBuf::from(variable("REA_WORKSPACE_ROOT", "/workspace"));
        let entry = variable("REA_ENTRY_PATH", DEFAULT_ENTRY);
        for (name, value) in [
            ("REA_ANALYSIS_PROVIDER", "ghidra"),
            ("GHIDRA_INSTALL_DIR", "/opt/ghidra"),
        ] {
            env.insert(name.into(), value.into());
        }
        Self {
            workspace: std::fs::canonicalize(&workspace).unwrap_or(workspace),
            entry,
            temporary,
            env,
        }
    }
}

/// Reads `--host` and `--port`, which the container gives to `uvicorn`.
pub fn address(args: &[String]) -> Result<SocketAddr, String> {
    let given = COMMAND.parse(args).map_err(|error| COMMAND.usage(&error))?;
    let host = given.value("--host").unwrap_or("0.0.0.0");
    let port = given.value("--port").unwrap_or("8082");
    let address = format!("{host}:{port}");
    address
        .parse()
        .map_err(|_| COMMAND.usage(&format!("invalid address: {address}")))
}

/// Why the service ended.
#[derive(Debug)]
pub enum Failure {
    Startup(String),
    Shutdown(String),
}

/// Runs the service until `shutdown` resolves, then stores the last Evidence and
/// ends the REA process.
pub async fn serve(
    settings: Settings,
    address: SocketAddr,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), Failure> {
    let startup = |error: Fail| Failure::Startup(error_line(&error));
    let listener = TcpListener::bind(address)
        .await
        .map_err(|error| startup(os_error(error)))?;
    run(settings, listener, shutdown).await
}

async fn run(
    settings: Settings,
    listener: TcpListener,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), Failure> {
    let startup = |error: Fail| Failure::Startup(error_line(&error));
    let (client, tools) = McpClient::start(&settings).await.map_err(startup)?;
    let session = Session::new(settings.workspace, settings.temporary, client, tools);
    let session = Arc::new(Mutex::new(session));
    let served = axum::serve(listener, http::router(session.clone()))
        .with_graceful_shutdown(shutdown)
        .await;
    let stopped = session.lock().await.stop().await;
    served
        .map_err(|error| python_error("OSError", error.to_string()))
        .and(stopped)
        .map_err(|error| Failure::Shutdown(error_line(&error)))
}

#[cfg(test)]
mod tests;
