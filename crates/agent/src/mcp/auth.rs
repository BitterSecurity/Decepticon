use std::path::Path;

use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde::Deserialize;
use subtle::ConstantTimeEq;

use super::McpError;
use super::config::ServerConfig;

const JWT_ALGORITHMS: [Algorithm; 5] = [
    Algorithm::RS256,
    Algorithm::RS384,
    Algorithm::RS512,
    Algorithm::ES256,
    Algorithm::ES384,
];

#[derive(Clone)]
pub(crate) enum AuthVerifier {
    None,
    SharedSecret {
        token: String,
    },
    Jwt {
        issuer: String,
        audience: String,
        required_scopes: Vec<String>,
        keys: JwtKeys,
    },
}

#[derive(Clone)]
pub(crate) enum JwtKeys {
    Static(DecodingKey),
    Jwks(String),
}

#[derive(Debug, Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}

#[derive(Debug, Deserialize)]
struct Jwk {
    kid: Option<String>,
    kty: String,
    n: Option<String>,
    e: Option<String>,
    x: Option<String>,
    y: Option<String>,
}

pub(crate) fn resolve_auth_mode(config: &ServerConfig) -> Result<String, McpError> {
    if let Some(mode) = &config.auth_mode {
        return Ok(mode.clone());
    }
    if config.auth_token.is_some() {
        return Ok("shared-secret".into());
    }
    if config.issuer.is_some() && (config.jwks_uri.is_some() || config.public_key.is_some()) {
        return Ok("jwt".into());
    }
    Ok("none".into())
}

pub(crate) fn is_loopback_host(host: &str) -> bool {
    matches!(
        host.trim().to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1" | "0:0:0:0:0:0:0:1"
    )
}

pub(crate) fn open_bind_error(mode: &str, transport: &str, host: &str) -> Option<String> {
    if transport != "streamable-http" || is_loopback_host(host) || mode != "none" {
        return None;
    }
    Some(format!(
        "Refusing to start: --host {host} binds a non-loopback interface with no authentication. Set DECEPTICON_MCP_TOKEN (shared-secret), or --issuer + --jwks-uri/--auth-public-key + --audience (JWT), or bind --host 127.0.0.1 for local-only access."
    ))
}

pub(crate) async fn build_auth(
    config: &ServerConfig,
    _host: &str,
    _port: u16,
) -> Result<AuthVerifier, McpError> {
    match resolve_auth_mode(config)?.as_str() {
        "none" => Ok(AuthVerifier::None),
        "shared-secret" => {
            let token = config.auth_token.clone().ok_or_else(|| {
                McpError::startup("shared-secret auth selected but DECEPTICON_MCP_TOKEN is empty")
            })?;
            Ok(AuthVerifier::SharedSecret { token })
        }
        "jwt" => {
            let issuer = config
                .issuer
                .clone()
                .ok_or_else(|| McpError::startup("jwt auth selected but issuer is unset"))?;
            let audience = config
                .audience
                .clone()
                .ok_or_else(|| McpError::startup("jwt auth selected but audience is unset"))?;
            let keys = if let Some(uri) = &config.jwks_uri {
                JwtKeys::Jwks(uri.clone())
            } else if let Some(pem) = load_pem(config.public_key.as_deref()) {
                JwtKeys::Static(decoding_key_from_pem(&pem)?)
            } else {
                return Err(McpError::startup(
                    "jwt auth selected but neither jwks_uri nor public_key is set",
                ));
            };
            Ok(AuthVerifier::Jwt {
                issuer,
                audience,
                required_scopes: config.required_scopes.clone(),
                keys,
            })
        }
        other => Err(McpError::startup(format!("unknown auth mode: {other:?}"))),
    }
}

impl AuthVerifier {
    pub(crate) async fn authorize(&self, header: Option<&str>) -> bool {
        match self {
            Self::None => true,
            Self::SharedSecret { token } => bearer(header)
                .is_some_and(|provided| provided.as_bytes().ct_eq(token.as_bytes()).into()),
            Self::Jwt {
                issuer,
                audience,
                required_scopes,
                keys,
            } => {
                let Some(token) = bearer(header) else {
                    return false;
                };
                verify_jwt(token, issuer, audience, required_scopes, keys)
                    .await
                    .unwrap_or(false)
            }
        }
    }
}

fn bearer(header: Option<&str>) -> Option<&str> {
    let value = header?.trim();
    value
        .strip_prefix("Bearer ")
        .or_else(|| value.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|token| !token.is_empty())
}

async fn verify_jwt(
    token: &str,
    issuer: &str,
    audience: &str,
    required_scopes: &[String],
    keys: &JwtKeys,
) -> Result<bool, McpError> {
    let header = decode_header(token).map_err(|_| McpError::runtime("invalid jwt"))?;
    if !JWT_ALGORITHMS.contains(&header.alg) {
        return Ok(false);
    }
    let key = match keys {
        JwtKeys::Static(key) => key.clone(),
        JwtKeys::Jwks(uri) => fetch_jwk(uri, header.kid.as_deref()).await?,
    };
    let mut validation = Validation::new(header.alg);
    validation.set_issuer(&[issuer]);
    validation.set_audience(&[audience]);
    let data = match decode::<serde_json::Value>(token, &key, &validation) {
        Ok(data) => data,
        Err(_) => return Ok(false),
    };
    if required_scopes.is_empty() {
        return Ok(true);
    }
    let granted = claim_scopes(&data.claims);
    Ok(required_scopes
        .iter()
        .all(|scope| granted.iter().any(|item| item == scope)))
}

async fn fetch_jwk(uri: &str, kid: Option<&str>) -> Result<DecodingKey, McpError> {
    let body = reqwest::get(uri)
        .await
        .map_err(|error| McpError::runtime(format!("jwks fetch failed: {error}")))?
        .error_for_status()
        .map_err(|error| McpError::runtime(format!("jwks fetch failed: {error}")))?
        .json::<Jwks>()
        .await
        .map_err(|error| McpError::runtime(format!("jwks parse failed: {error}")))?;
    let jwk = body
        .keys
        .iter()
        .find(|key| kid.is_none() || key.kid.as_deref() == kid)
        .or_else(|| body.keys.first())
        .ok_or_else(|| McpError::runtime("jwks contained no keys"))?;
    match jwk.kty.as_str() {
        "RSA" => DecodingKey::from_rsa_components(
            jwk.n.as_deref().unwrap_or(""),
            jwk.e.as_deref().unwrap_or(""),
        )
        .map_err(|error| McpError::runtime(format!("invalid rsa jwk: {error}"))),
        "EC" => DecodingKey::from_ec_components(
            jwk.x.as_deref().unwrap_or(""),
            jwk.y.as_deref().unwrap_or(""),
        )
        .map_err(|error| McpError::runtime(format!("invalid ec jwk: {error}"))),
        other => Err(McpError::runtime(format!("unsupported jwk kty {other}"))),
    }
}

fn decoding_key_from_pem(pem: &str) -> Result<DecodingKey, McpError> {
    DecodingKey::from_rsa_pem(pem.as_bytes())
        .or_else(|_| DecodingKey::from_ec_pem(pem.as_bytes()))
        .map_err(|error| McpError::startup(format!("invalid jwt public key: {error}")))
}

fn load_pem(value: Option<&str>) -> Option<String> {
    let value = value?;
    if value.starts_with("-----BEGIN ") && value.contains('\n') {
        return Some(value.to_owned());
    }
    let path = Path::new(value);
    if path.is_file() {
        return std::fs::read_to_string(path).ok();
    }
    Some(value.to_owned())
}

fn claim_scopes(claims: &serde_json::Value) -> Vec<String> {
    if let Some(scope) = claims.get("scope").and_then(|value| value.as_str()) {
        return scope.split_whitespace().map(str::to_owned).collect();
    }
    claims
        .get("scopes")
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::config::ServerConfig;

    fn cfg() -> ServerConfig {
        ServerConfig {
            langgraph_url: "http://localhost:2024".into(),
            default_assistant: "decepticon".into(),
            request_timeout_seconds: 60.0,
            auth_mode: None,
            auth_token: None,
            issuer: None,
            audience: None,
            jwks_uri: None,
            public_key: None,
            resource_url: None,
            required_scopes: Vec::new(),
        }
    }

    #[test]
    fn infers_shared_secret_from_token() {
        let mut config = cfg();
        config.auth_token = Some("secret".into());
        assert_eq!(resolve_auth_mode(&config).unwrap(), "shared-secret");
    }

    #[test]
    fn public_http_without_auth_is_refused() {
        assert!(open_bind_error("none", "streamable-http", "0.0.0.0").is_some());
        assert!(open_bind_error("none", "streamable-http", "127.0.0.1").is_none());
        assert!(open_bind_error("none", "stdio", "0.0.0.0").is_none());
    }
}
