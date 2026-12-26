mod auth;
mod blue;
mod client;
mod config;
mod conversation;
mod findings;
mod protocol;
mod roe;
mod tools;
mod workspace;

use std::sync::Arc;

#[derive(Debug)]
pub(crate) struct McpError {
    message: String,
    exit_code: i32,
}

impl McpError {
    pub(crate) fn startup(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            exit_code: 2,
        }
    }

    pub(crate) fn runtime(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            exit_code: 1,
        }
    }

    pub(crate) fn exit_code(&self) -> i32 {
        self.exit_code
    }
}

impl std::fmt::Display for McpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<String> for McpError {
    fn from(message: String) -> Self {
        Self::runtime(message)
    }
}

pub(crate) async fn run(args: Vec<String>) -> Result<(), McpError> {
    let cli = config::parse_cli(&args)?;
    let mut cfg = config::load_config()?;
    config::apply_cli(&mut cfg, &cli)?;
    let mode = auth::resolve_auth_mode(&cfg)?;
    if let Some(error) = auth::open_bind_error(&mode, &cli.transport, &cli.host) {
        return Err(McpError::startup(error));
    }
    let verifier = auth::build_auth(&cfg, &cli.host, cli.port).await?;
    let server = Arc::new(tools::McpServer::new(cfg)?);
    match cli.transport.as_str() {
        "stdio" => protocol::serve_stdio(server).await,
        "streamable-http" => protocol::serve_http(server, verifier, &cli.host, cli.port).await,
        other => Err(McpError::startup(format!(
            "unknown transport {other:?}; use stdio or streamable-http"
        ))),
    }
}
