//! One trusted model route decision for the API and Work service.

use std::collections::BTreeMap;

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
    let url = reqwest::Url::parse(&base_url).map_err(|_| "Quantum model base URL is invalid")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("Quantum model base URL is invalid".into());
    }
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
