use super::McpError;

const DEFAULT_URL: &str = "http://localhost:2024";
const DEFAULT_ASSISTANT: &str = "decepticon";
const DEFAULT_TIMEOUT: f64 = 60.0;

#[derive(Clone, Debug)]
pub(crate) struct ServerConfig {
    pub(crate) langgraph_url: String,
    pub(crate) default_assistant: String,
    pub(crate) request_timeout_seconds: f64,
    pub(crate) auth_mode: Option<String>,
    pub(crate) auth_token: Option<String>,
    pub(crate) issuer: Option<String>,
    pub(crate) audience: Option<String>,
    pub(crate) jwks_uri: Option<String>,
    pub(crate) public_key: Option<String>,
    pub(crate) resource_url: Option<String>,
    pub(crate) required_scopes: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct Cli {
    pub(crate) transport: String,
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) langgraph_url: Option<String>,
    pub(crate) auth: Option<String>,
    pub(crate) issuer: Option<String>,
    pub(crate) audience: Option<String>,
    pub(crate) jwks_uri: Option<String>,
    pub(crate) public_key: Option<String>,
    pub(crate) resource_url: Option<String>,
    pub(crate) required_scopes: Vec<String>,
}

pub(crate) fn load_config() -> Result<ServerConfig, McpError> {
    Ok(ServerConfig {
        langgraph_url: env_or("DECEPTICON_API_URL", DEFAULT_URL),
        default_assistant: env_or("DECEPTICON_MCP_SERVER__ASSISTANT", DEFAULT_ASSISTANT),
        request_timeout_seconds: parse_timeout(
            std::env::var("DECEPTICON_MCP_SERVER__REQUEST_TIMEOUT").ok(),
        ),
        auth_mode: parse_auth_mode(std::env::var("DECEPTICON_MCP_SERVER__AUTH").ok())?,
        auth_token: nonempty_env("DECEPTICON_MCP_TOKEN"),
        issuer: nonempty_env("DECEPTICON_MCP_SERVER__ISSUER"),
        audience: nonempty_env("DECEPTICON_MCP_SERVER__AUDIENCE"),
        jwks_uri: nonempty_env("DECEPTICON_MCP_SERVER__JWKS_URI"),
        public_key: nonempty_env("DECEPTICON_MCP_SERVER__PUBLIC_KEY"),
        resource_url: nonempty_env("DECEPTICON_MCP_SERVER__RESOURCE_URL"),
        required_scopes: parse_scopes(std::env::var("DECEPTICON_MCP_SERVER__REQUIRED_SCOPES").ok()),
    })
}

pub(crate) fn parse_cli(args: &[String]) -> Result<Cli, McpError> {
    let mut cli = Cli {
        transport: "stdio".into(),
        host: "127.0.0.1".into(),
        port: 8765,
        langgraph_url: None,
        auth: None,
        issuer: None,
        audience: None,
        jwks_uri: None,
        public_key: None,
        resource_url: None,
        required_scopes: Vec::new(),
    };
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_owned())),
            _ => (arg, None),
        };
        match flag {
            "--transport" => cli.transport = take_value(args, &mut index, inline, flag)?,
            "--host" => cli.host = take_value(args, &mut index, inline, flag)?,
            "--port" => {
                let raw = take_value(args, &mut index, inline, flag)?;
                cli.port = raw
                    .parse()
                    .map_err(|_| McpError::startup(format!("invalid --port {raw:?}")))?;
            }
            "--langgraph-url" => {
                cli.langgraph_url = Some(take_value(args, &mut index, inline, flag)?)
            }
            "--auth" => cli.auth = Some(take_value(args, &mut index, inline, flag)?),
            "--issuer" => cli.issuer = Some(take_value(args, &mut index, inline, flag)?),
            "--audience" => cli.audience = Some(take_value(args, &mut index, inline, flag)?),
            "--jwks-uri" => cli.jwks_uri = Some(take_value(args, &mut index, inline, flag)?),
            "--auth-public-key" => {
                cli.public_key = Some(take_value(args, &mut index, inline, flag)?)
            }
            "--resource-url" => {
                cli.resource_url = Some(take_value(args, &mut index, inline, flag)?)
            }
            "--required-scope" => {
                cli.required_scopes
                    .push(take_value(args, &mut index, inline, flag)?);
            }
            "-h" | "--help" => {
                return Err(McpError::startup(
                    "decepticon-mcp --transport stdio|streamable-http [--host HOST] [--port PORT] [--langgraph-url URL] [--auth none|shared-secret|jwt]",
                ));
            }
            other => {
                return Err(McpError::startup(format!("unknown argument {other}")));
            }
        }
        index += 1;
    }
    if cli.transport != "stdio" && cli.transport != "streamable-http" {
        return Err(McpError::startup(format!(
            "invalid --transport {:?}; use stdio or streamable-http",
            cli.transport
        )));
    }
    if let Some(auth) = &cli.auth
        && !matches!(auth.as_str(), "none" | "shared-secret" | "jwt")
    {
        return Err(McpError::startup(format!(
            "invalid --auth {auth:?}; use none, shared-secret, or jwt"
        )));
    }
    Ok(cli)
}

pub(crate) fn apply_cli(config: &mut ServerConfig, cli: &Cli) -> Result<(), McpError> {
    if let Some(url) = &cli.langgraph_url {
        config.langgraph_url = url.clone();
    }
    if let Some(auth) = &cli.auth {
        config.auth_mode = Some(auth.clone());
    }
    if let Some(issuer) = &cli.issuer {
        config.issuer = Some(issuer.clone());
    }
    if let Some(audience) = &cli.audience {
        config.audience = Some(audience.clone());
    }
    if let Some(jwks) = &cli.jwks_uri {
        config.jwks_uri = Some(jwks.clone());
    }
    if let Some(key) = &cli.public_key {
        config.public_key = Some(key.clone());
    }
    if let Some(resource) = &cli.resource_url {
        config.resource_url = Some(resource.clone());
    }
    if !cli.required_scopes.is_empty() {
        config.required_scopes = cli.required_scopes.clone();
    }
    Ok(())
}

fn take_value(
    args: &[String],
    index: &mut usize,
    inline: Option<String>,
    flag: &str,
) -> Result<String, McpError> {
    if let Some(value) = inline {
        if value.is_empty() {
            return Err(McpError::startup(format!("{flag} requires a value")));
        }
        return Ok(value);
    }
    *index += 1;
    args.get(*index)
        .cloned()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| McpError::startup(format!("{flag} requires a value")))
}

fn env_or(name: &str, default: &str) -> String {
    nonempty_env(name).unwrap_or_else(|| default.to_owned())
}

fn nonempty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn parse_timeout(raw: Option<String>) -> f64 {
    let Some(raw) = raw.filter(|value| !value.is_empty()) else {
        return DEFAULT_TIMEOUT;
    };
    raw.parse::<f64>()
        .ok()
        .filter(|value| *value > 0.0)
        .unwrap_or(DEFAULT_TIMEOUT)
}

fn parse_auth_mode(raw: Option<String>) -> Result<Option<String>, McpError> {
    let Some(raw) = raw.filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let mode = raw.trim().to_ascii_lowercase();
    if matches!(mode.as_str(), "none" | "shared-secret" | "jwt") {
        Ok(Some(mode))
    } else {
        Err(McpError::startup(format!(
            "DECEPTICON_MCP_SERVER__AUTH must be one of [\"jwt\", \"none\", \"shared-secret\"], got {raw:?}"
        )))
    }
}

fn parse_scopes(raw: Option<String>) -> Vec<String> {
    raw.unwrap_or_default()
        .replace(',', " ")
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_transport_is_stdio() {
        let cli = parse_cli(&[]).unwrap();
        assert_eq!(cli.transport, "stdio");
        assert_eq!(cli.host, "127.0.0.1");
        assert_eq!(cli.port, 8765);
    }

    #[test]
    fn accepts_streamable_http_and_auth_flags() {
        let cli = parse_cli(&[
            "--transport".into(),
            "streamable-http".into(),
            "--auth".into(),
            "shared-secret".into(),
            "--required-scope".into(),
            "mcp".into(),
        ])
        .unwrap();
        assert_eq!(cli.transport, "streamable-http");
        assert_eq!(cli.auth.as_deref(), Some("shared-secret"));
        assert_eq!(cli.required_scopes, ["mcp"]);
    }
}
