use std::{collections::BTreeMap, net::IpAddr};

use crate::{
    model_inventory::fetch_proxy_routes,
    role_models::{RoleModelAssignment, RoleModelCatalog},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RouteMode {
    Direct,
    LiteLlm,
}

impl RouteMode {
    fn parse(value: Option<String>) -> Result<Self, String> {
        match value.as_deref().unwrap_or("direct") {
            "" | "direct" => Ok(Self::Direct),
            "litellm" => Ok(Self::LiteLlm),
            _ => Err("Quantum model route mode must be direct or litellm".into()),
        }
    }
}

pub struct ResolvedModelRoute {
    pub base_url: String,
    pub key_file: String,
    pub assignments: BTreeMap<String, RoleModelAssignment>,
}

pub fn is_configured(env: &impl Fn(&str) -> Option<String>) -> bool {
    [
        "DECEPTICON_QUANTUM_MODEL_ROUTE_MODE",
        "DECEPTICON_QUANTUM_MODEL_BASE_URL",
        "DECEPTICON_QUANTUM_MODEL_KEY_FILE",
    ]
    .into_iter()
    .any(|name| env(name).is_some())
        || RoleModelCatalog::builtin()
            .selector_env_names()
            .into_iter()
            .any(|name| env(&name).is_some())
}

fn validate_url(base_url: &str, mode: RouteMode) -> Result<(), String> {
    let url = reqwest::Url::parse(base_url).map_err(|_| "Quantum model base URL is invalid")?;
    let host = url.host_str().ok_or("Quantum model base URL is invalid")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("Quantum model base URL is invalid".into());
    }
    let loopback = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
        .is_ok_and(|address| address.is_loopback());
    let compose_proxy = mode == RouteMode::LiteLlm
        && host == "litellm"
        && url.port() == Some(4000)
        && url.path().trim_end_matches('/') == "/v1";
    if url.scheme() == "http" && !loopback && !compose_proxy {
        return Err(
            "Quantum model HTTP requires a loopback address or the Compose LiteLLM service".into(),
        );
    }
    Ok(())
}

/// Normalize an operator-entered server address for a direct connection.
/// Returns the address and whether it stays on this device.
pub fn direct_base_url(entered: &str) -> Result<(String, bool), String> {
    let mut url = reqwest::Url::parse(entered.trim())
        .map_err(|_| "Enter a full server URL, such as https://api.openai.com/v1.")?;
    if url.host_str() == Some("localhost") {
        // Plain HTTP is accepted only for a literal loopback address.
        url.set_host(Some("127.0.0.1"))
            .map_err(|_| "Enter a valid server URL.")?;
    }
    let base_url = url.as_str().trim_end_matches('/').to_owned();
    validate_url(&base_url, RouteMode::Direct).map_err(
        |_| "Use HTTPS for a server outside this device, without credentials or a query in the URL.",
    )?;
    let loopback = url.host_str().is_some_and(|host| {
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
    });
    Ok((base_url, loopback))
}

impl ResolvedModelRoute {
    pub fn assignment(&self, role: &str) -> Option<&RoleModelAssignment> {
        self.assignments.get(role)
    }
}

pub async fn resolve(
    env: &impl Fn(&str) -> Option<String>,
    skip_inventory: bool,
) -> Result<ResolvedModelRoute, String> {
    let mode = RouteMode::parse(env("DECEPTICON_QUANTUM_MODEL_ROUTE_MODE"))?;
    let base_url = env("DECEPTICON_QUANTUM_MODEL_BASE_URL")
        .filter(|value| !value.trim().is_empty())
        .ok_or("Quantum model base URL is not configured")?;
    validate_url(&base_url, mode)?;
    let key_file = env("DECEPTICON_QUANTUM_MODEL_KEY_FILE")
        .filter(|value| !value.trim().is_empty())
        .ok_or("Quantum model key file is not configured")?;
    let key =
        std::fs::read_to_string(&key_file).map_err(|_| "Quantum model key file is unreadable")?;
    if key.trim().is_empty() {
        return Err("Quantum model key file is empty".into());
    }
    if mode == RouteMode::Direct
        && [
            "DECEPTICON_FORCED_MODEL",
            "DECEPTICON_DESKTOP_MODEL",
            "DECEPTICON_QUANTUM_MODEL",
        ]
        .iter()
        .all(|name| env(name).is_none_or(|value| value.trim().is_empty()))
    {
        return Err("Direct model route requires an explicit model".into());
    }
    let catalog = RoleModelCatalog::builtin();
    let assignments = if mode == RouteMode::LiteLlm && !skip_inventory {
        let routes = fetch_proxy_routes(&base_url, &key).await?;
        catalog.resolve_with_routes(env, &routes)?
    } else {
        catalog.resolve(env)?
    };
    Ok(ResolvedModelRoute {
        base_url,
        key_file,
        assignments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(values: &HashMap<String, String>, name: &str) -> Option<String> {
        values.get(name).cloned()
    }

    #[tokio::test]
    async fn configuration_inventory_distinguishes_none_partial_and_complete() {
        let none = HashMap::new();
        assert!(!is_configured(&|name| env(&none, name)));

        for name in [
            "DECEPTICON_QUANTUM_MODEL_ROUTE_MODE",
            "DECEPTICON_QUANTUM_MODEL",
            "DECEPTICON_FORCED_MODEL",
            "DECEPTICON_DESKTOP_MODEL",
            "DECEPTICON_MODEL_RECON",
        ] {
            let partial = HashMap::from([(name.to_owned(), "configured".to_owned())]);
            assert!(is_configured(&|key| env(&partial, key)), "{name}");
            assert!(resolve(&|key| env(&partial, key), true).await.is_err());
        }

        let home = tempfile::tempdir().unwrap();
        let key_file = home.path().join("model.key");
        std::fs::write(&key_file, "test-route-key").unwrap();
        let complete = HashMap::from([
            (
                "DECEPTICON_QUANTUM_MODEL_BASE_URL".to_owned(),
                "http://127.0.0.1:4000/v1".to_owned(),
            ),
            (
                "DECEPTICON_QUANTUM_MODEL_KEY_FILE".to_owned(),
                key_file.to_string_lossy().into_owned(),
            ),
            (
                "DECEPTICON_FORCED_MODEL".to_owned(),
                "openai/test-model".to_owned(),
            ),
        ]);
        assert!(is_configured(&|name| env(&complete, name)));
        assert!(resolve(&|name| env(&complete, name), true).await.is_ok());
    }
}
