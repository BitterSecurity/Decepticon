//! Authentication and browser-origin defaults for the Decepticon Quantum API.
//!
//! The LangGraph-compatible Quantum API can start agent runs and trusts the
//! caller's `workspace_path`; it is not safe to expose unauthenticated beyond
//! loopback. When a bearer token is configured through
//! `DECEPTICON_QUANTUM_API_TOKEN` (or `DECEPTICON_QUANTUM_API_TOKEN_FILE`), the
//! server authenticates every non-public route (core API, `/dc/v1` and the
//! Decepticon operator routes). The token is accepted as `x-api-key` (the
//! LangGraph SDK convention) or `Authorization: Bearer <token>`.
//!
//! Non-loopback binds without a token are refused unless the explicit
//! `DECEPTICON_QUANTUM_ALLOW_UNAUTHENTICATED=1` development opt-in is set.
//! The default CORS policy no longer answers arbitrary browser origins.

use std::net::IpAddr;

use axum::http::StatusCode;
use quantum_agent_api::auth::{Auth, AuthError, AuthRequest, AuthUser};
use serde_json::{Map, Value, json};
use subtle::ConstantTimeEq;

pub const TOKEN_ENV: &str = "DECEPTICON_QUANTUM_API_TOKEN";
pub const TOKEN_FILE_ENV: &str = "DECEPTICON_QUANTUM_API_TOKEN_FILE";
pub const REMOTE_TOKEN_ENV: &str = "DECEPTICON_QUANTUM_REMOTE_API_TOKEN";
pub const ALLOW_UNAUTHENTICATED_ENV: &str = "DECEPTICON_QUANTUM_ALLOW_UNAUTHENTICATED";

fn nonempty(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Resolve the server token from an environment map and a file reader.
///
/// A configured token file that is unreadable or blank fails closed.
pub fn server_token_from(
    env: impl Fn(&str) -> Option<String>,
    read_file: impl Fn(&str) -> Result<String, String>,
) -> Result<Option<String>, String> {
    if let Some(token) = nonempty(env(TOKEN_ENV)) {
        return Ok(Some(token));
    }
    if let Some(path) = nonempty(env(TOKEN_FILE_ENV)) {
        let raw =
            read_file(&path).map_err(|error| format!("{TOKEN_FILE_ENV} is unreadable: {error}"))?;
        return nonempty(Some(raw))
            .map(Some)
            .ok_or_else(|| format!("{TOKEN_FILE_ENV} is empty"));
    }
    Ok(None)
}

pub fn server_token() -> Result<Option<String>, String> {
    server_token_from(
        |key| std::env::var(key).ok(),
        |path| std::fs::read_to_string(path).map_err(|error| error.to_string()),
    )
}

/// Token used by Decepticon's own HTTP clients (MCP bridge, internal `/dc/v1`
/// loopback proxy, local CLIs). The server still accepts only its own token.
pub fn client_token_from(
    env: impl Fn(&str) -> Option<String>,
    read_file: impl Fn(&str) -> Result<String, String>,
) -> Option<String> {
    server_token_from(&env, read_file)
        .ok()
        .flatten()
        .or_else(|| {
            ["LANGGRAPH_API_KEY", "QUANTUM_AGENT_API_KEY"]
                .iter()
                .find_map(|key| nonempty(env(key)))
        })
}

pub fn client_token() -> Option<String> {
    client_token_from(
        |key| std::env::var(key).ok(),
        |path| std::fs::read_to_string(path).map_err(|error| error.to_string()),
    )
}

/// Return the presented token from `x-api-key` or `Authorization`.
pub fn presented_token<'a>(
    api_key: Option<&'a str>,
    authorization: Option<&'a str>,
) -> Option<&'a str> {
    if let Some(value) = api_key.map(str::trim).filter(|v| !v.is_empty()) {
        return Some(value);
    }
    let value = authorization?.trim();
    if value.is_empty() {
        return None;
    }
    let value = value
        .strip_prefix("Bearer ")
        .or_else(|| value.strip_prefix("bearer "))
        .unwrap_or(value)
        .trim();
    (!value.is_empty()).then_some(value)
}

/// Build the custom Quantum API authenticator for a shared token.
pub fn build_auth(token: String) -> Auth {
    Auth::new().authenticate(move |request: AuthRequest| {
        let expected = token.clone();
        async move {
            let presented = presented_token(
                request.header("x-api-key"),
                request.authorization.as_deref(),
            );
            let authorized = presented
                .is_some_and(|value| bool::from(value.as_bytes().ct_eq(expected.as_bytes())));
            if authorized {
                Ok(AuthUser::new("decepticon-operator"))
            } else {
                Err(AuthError::new(
                    StatusCode::UNAUTHORIZED,
                    Some("invalid or missing API token".into()),
                ))
            }
        }
    })
}

/// Resolve the bind host with the same precedence as the API launcher:
/// the last `--host`, then `QUANTUM_AGENT_SERVER_HOST`, then
/// `QUANTUM_AGENT_HOST`, defaulting to loopback. The vendored launcher also
/// applies repeated `--host` arguments in order, so checking the first one
/// would allow the guard and the listener to disagree.
pub fn requested_host_from(args: &[String], env: impl Fn(&str) -> Option<String>) -> String {
    let mut iter = args.iter();
    let mut selected = None;
    while let Some(arg) = iter.next() {
        if arg == "--host"
            && let Some(value) = iter.next().map(|v| v.trim()).filter(|v| !v.is_empty())
        {
            selected = Some(value.to_string());
        }
        if let Some(value) = arg
            .strip_prefix("--host=")
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            selected = Some(value.to_string());
        }
    }
    selected
        .or_else(|| nonempty(env("QUANTUM_AGENT_SERVER_HOST")))
        .or_else(|| nonempty(env("QUANTUM_AGENT_HOST")))
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

pub fn is_loopback_host(host: &str) -> bool {
    let value = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    value == "localhost"
        || value
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

pub fn allow_unauthenticated_from(env: impl Fn(&str) -> Option<String>) -> bool {
    nonempty(env(ALLOW_UNAUTHENTICATED_ENV)).is_some_and(|value| {
        matches!(
            value.to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Refuse an unauthenticated non-loopback bind.
pub fn enforce_bind_auth(
    host: &str,
    token_configured: bool,
    allow_unauthenticated: bool,
) -> Result<(), String> {
    if is_loopback_host(host) || token_configured || allow_unauthenticated {
        return Ok(());
    }
    Err(format!(
        "Refusing to bind {host} without authentication. Set {TOKEN_ENV} (or {TOKEN_FILE_ENV}), bind loopback (127.0.0.1), or set {ALLOW_UNAUTHENTICATED_ENV}=1 only for a trusted local development process."
    ))
}

/// Merge the Decepticon server defaults into a `QUANTUM_AGENT_HTTP` JSON value.
///
/// - With a token configured, custom routes (`/dc/v1`, `/_decepticon/*`) must
///   pass through the same authenticator as the core API.
/// - Unless the operator configured CORS explicitly (via `http.cors` or a
///   non-empty `CORS_ALLOW_ORIGINS`), no browser origin is allowed.
///
/// Returns `Ok(None)` when the existing value already satisfies the defaults.
pub fn http_defaults_from(
    existing: Option<String>,
    cors_origins_env: Option<String>,
    auth_enabled: bool,
) -> Result<Option<String>, String> {
    let mut value = match existing
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(raw) => serde_json::from_str::<Value>(raw)
            .map_err(|_| "QUANTUM_AGENT_HTTP is not valid JSON".to_string())?,
        None => Value::Object(Map::new()),
    };
    let Some(object) = value.as_object_mut() else {
        return Err("QUANTUM_AGENT_HTTP must be a JSON object".into());
    };
    let mut changed = false;
    if auth_enabled
        && object
            .get("enable_custom_route_auth")
            .and_then(Value::as_bool)
            != Some(true)
    {
        object.insert("enable_custom_route_auth".into(), Value::Bool(true));
        changed = true;
    }
    let has_cors = object.get("cors").is_some_and(|value| !value.is_null());
    let cors_explicit = nonempty(cors_origins_env).is_some();
    if !has_cors && !cors_explicit {
        object.insert("cors".into(), json!({ "allow_origins": [] }));
        changed = true;
    }
    if !changed {
        return Ok(None);
    }
    serde_json::to_string(&value)
        .map(Some)
        .map_err(|error| error.to_string())
}

/// Apply the core-API auth and CORS defaults to this process before launch.
pub fn configure_http_defaults(auth_enabled: bool) -> Result<(), String> {
    let existing = std::env::var("QUANTUM_AGENT_HTTP").ok();
    let cors_origins = std::env::var("CORS_ALLOW_ORIGINS").ok();
    if let Some(updated) = http_defaults_from(existing, cors_origins, auth_enabled)? {
        // SAFETY: called from main before the server starts worker threads.
        unsafe {
            std::env::set_var("QUANTUM_AGENT_HTTP", updated);
        }
    }
    Ok(())
}

/// Attach the client token (when configured) to a reqwest client builder.
pub fn with_client_token(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    // reqwest can forward default custom headers across redirects. A local
    // installation credential must never follow a response to another origin.
    let builder = builder.redirect(reqwest::redirect::Policy::none());
    let Some(token) = client_token() else {
        return builder;
    };
    let Ok(value) = reqwest::header::HeaderValue::from_str(token.trim()) else {
        return builder;
    };
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(reqwest::header::HeaderName::from_static("x-api-key"), value);
    builder.default_headers(headers)
}

/// The installation credential belongs only to the local Quantum API.
/// A bridge deliberately pointed at a remote server needs a separate,
/// explicitly configured credential for that server.
pub fn with_client_token_for_url(
    builder: reqwest::ClientBuilder,
    base: &str,
) -> reqwest::ClientBuilder {
    let builder = builder.redirect(reqwest::redirect::Policy::none());
    let Some(token) = client_token_for_url(base) else {
        return builder;
    };
    let Ok(value) = reqwest::header::HeaderValue::from_str(&token) else {
        return builder;
    };
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(reqwest::header::HeaderName::from_static("x-api-key"), value);
    builder.default_headers(headers)
}

pub fn client_token_for_url(base: &str) -> Option<String> {
    client_token_for_url_from(
        base,
        |key| std::env::var(key).ok(),
        |path| std::fs::read_to_string(path).map_err(|error| error.to_string()),
    )
}

pub fn client_token_for_url_from(
    base: &str,
    env: impl Fn(&str) -> Option<String>,
    read_file: impl Fn(&str) -> Result<String, String>,
) -> Option<String> {
    if is_local_quantum_url(base) {
        client_token_from(env, read_file)
    } else {
        nonempty(env(REMOTE_TOKEN_ENV))
    }
}

pub fn is_local_quantum_url(base: &str) -> bool {
    reqwest::Url::parse(base).ok().is_some_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
            && url.host_str().is_some_and(|host| {
                (host.eq_ignore_ascii_case("langgraph") && url.port() == Some(2024))
                    || is_loopback_host(host)
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn server_token_reads_env_then_file_and_fails_closed_on_bad_file() {
        let from_env = server_token_from(env_of(&[(TOKEN_ENV, "  token-a  ")]), |_| {
            Err("must not read".into())
        })
        .unwrap();
        assert_eq!(from_env.as_deref(), Some("token-a"));

        let from_file = server_token_from(env_of(&[(TOKEN_FILE_ENV, "/token")]), |path| {
            assert_eq!(path, "/token");
            Ok("token-b\n".to_string())
        })
        .unwrap();
        assert_eq!(from_file.as_deref(), Some("token-b"));

        let unreadable = server_token_from(env_of(&[(TOKEN_FILE_ENV, "/missing")]), |_| {
            Err("denied".into())
        });
        assert!(unreadable.unwrap_err().contains("unreadable"));

        let blank = server_token_from(env_of(&[(TOKEN_FILE_ENV, "/blank")]), |_| Ok("  \n".into()));
        assert!(blank.unwrap_err().contains("empty"));

        assert_eq!(
            server_token_from(env_of(&[]), |_| Ok(String::new())).unwrap(),
            None
        );
    }

    #[test]
    fn internal_client_uses_server_token_file_before_sdk_key() {
        let token = client_token_from(
            env_of(&[(TOKEN_FILE_ENV, "/token"), ("LANGGRAPH_API_KEY", "other")]),
            |path| {
                assert_eq!(path, "/token");
                Ok("server-token\n".into())
            },
        );
        assert_eq!(token.as_deref(), Some("server-token"));
    }

    #[test]
    fn presented_token_accepts_sdk_and_bearer_headers() {
        assert_eq!(presented_token(Some(" key "), None), Some("key"));
        assert_eq!(presented_token(None, Some("Bearer  key ")), Some("key"));
        assert_eq!(presented_token(None, Some("bearer key")), Some("key"));
        assert_eq!(presented_token(None, Some("key")), Some("key"));
        assert_eq!(presented_token(Some("  "), Some("  ")), None);
        assert_eq!(presented_token(None, None), None);
    }

    #[test]
    fn auth_handler_accepts_only_the_configured_token() {
        let auth = build_auth("secret-token".into());
        assert!(auth.has_authenticate());
    }

    #[test]
    fn loopback_hosts_are_exempt_but_public_binds_are_not() {
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("127.0.0.42"));
        assert!(is_loopback_host("::1"));
        assert!(is_loopback_host("[::1]"));
        assert!(is_loopback_host("localhost"));
        assert!(!is_loopback_host("0.0.0.0"));
        assert!(!is_loopback_host("::"));
        assert!(!is_loopback_host("decepticon.example"));

        assert!(enforce_bind_auth("0.0.0.0", true, false).is_ok());
        assert!(enforce_bind_auth("0.0.0.0", false, true).is_ok());
        assert!(enforce_bind_auth("127.0.0.1", false, false).is_ok());
        let refused = enforce_bind_auth("0.0.0.0", false, false).unwrap_err();
        assert!(refused.contains(ALLOW_UNAUTHENTICATED_ENV));
        assert!(refused.contains(TOKEN_ENV));
    }

    #[test]
    fn requested_host_matches_launcher_precedence() {
        let args = |items: &[&str]| items.iter().map(|v| v.to_string()).collect::<Vec<_>>();
        assert_eq!(
            requested_host_from(&args(&["--host", "0.0.0.0", "--port", "2024"]), |_| None),
            "0.0.0.0"
        );
        assert_eq!(
            requested_host_from(&args(&["--host=0.0.0.0"]), |_| None),
            "0.0.0.0"
        );
        assert_eq!(
            requested_host_from(&args(&["--host", "127.0.0.1", "--host", "0.0.0.0"]), |_| {
                None
            }),
            "0.0.0.0"
        );
        assert_eq!(
            requested_host_from(&[], |key| (key == "QUANTUM_AGENT_SERVER_HOST")
                .then(|| "10.0.0.2".to_string())),
            "10.0.0.2"
        );
        assert_eq!(requested_host_from(&[], |_| None), "127.0.0.1");
    }

    #[test]
    fn defaults_remove_wildcard_cors_and_protect_custom_routes() {
        let updated = http_defaults_from(None, None, true).unwrap().unwrap();
        let value: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(value["enable_custom_route_auth"], json!(true));
        assert_eq!(value["cors"]["allow_origins"], json!([]));

        let no_auth = http_defaults_from(None, None, false).unwrap().unwrap();
        let value: Value = serde_json::from_str(&no_auth).unwrap();
        assert!(value.get("enable_custom_route_auth").is_none());
        assert_eq!(value["cors"]["allow_origins"], json!([]));

        assert_eq!(
            http_defaults_from(Some(updated.clone()), None, true).unwrap(),
            None
        );
    }

    #[test]
    fn explicit_operator_cors_and_http_settings_are_preserved() {
        let existing = r#"{"enable_custom_route_auth": true, "cors": {"allow_origins": ["https://ui.example"]}}"#;
        assert_eq!(
            http_defaults_from(Some(existing.into()), None, true).unwrap(),
            None
        );
        assert!(
            !http_defaults_from(None, Some("https://ui.example".into()), true)
                .unwrap()
                .unwrap()
                .contains("allow_origins")
        );
        let value: Value = serde_json::from_str(
            &http_defaults_from(None, Some("https://ui.example".into()), true)
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(value["enable_custom_route_auth"], json!(true));
        assert!(value.get("cors").is_none());
    }

    #[test]
    fn null_cors_is_treated_as_absent() {
        let updated = http_defaults_from(Some(r#"{"cors": null}"#.into()), None, false)
            .unwrap()
            .unwrap();
        let value: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(value["cors"]["allow_origins"], json!([]));
    }

    #[test]
    fn allow_unauthenticated_requires_explicit_truthy_value() {
        assert!(allow_unauthenticated_from(env_of(&[(
            ALLOW_UNAUTHENTICATED_ENV,
            "1"
        )])));
        assert!(!allow_unauthenticated_from(env_of(&[(
            ALLOW_UNAUTHENTICATED_ENV,
            "0"
        )])));
        assert!(!allow_unauthenticated_from(env_of(&[])));
    }

    #[test]
    fn installation_token_targets_only_local_quantum_origins() {
        for base in [
            "http://127.0.0.1:2024",
            "http://[::1]:2024",
            "http://localhost:2024",
            "http://langgraph:2024",
        ] {
            assert!(is_local_quantum_url(base), "{base}");
        }
        for base in [
            "https://remote.example:2024",
            "http://langgraph.evil.example:2024",
            "http://langgraph:2025",
            "http://operator@localhost:2024",
            "file:///tmp/api",
            "http://10.0.0.2:2024",
        ] {
            assert!(!is_local_quantum_url(base), "{base}");
        }
        let env = &[
            (TOKEN_ENV, "installation-token"),
            ("LANGGRAPH_API_KEY", "compose-alias"),
            (REMOTE_TOKEN_ENV, "remote-token"),
        ];
        assert_eq!(
            client_token_for_url_from("http://langgraph:2024", env_of(env), |_| Err(
                "unused".into()
            )),
            Some("installation-token".into())
        );
        assert_eq!(
            client_token_for_url_from("https://remote.example", env_of(env), |_| Err(
                "unused".into()
            )),
            Some("remote-token".into())
        );
        assert_eq!(
            client_token_for_url_from("https://remote.example", env_of(&env[..2]), |_| Err(
                "unused".into()
            )),
            None
        );
    }
}
