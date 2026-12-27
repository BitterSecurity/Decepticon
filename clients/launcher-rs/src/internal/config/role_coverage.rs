//! Whether the usable providers serve every model tier a profile needs.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::{Env, is_placeholder, provider_problem, usable_providers, value};
use crate::internal::platform::go;

/// The runtime reads the same catalog.
pub(super) const ROLE_MODEL_CATALOG: &str = include_str!("role_model_catalog.json");

#[derive(Deserialize)]
struct Method {
    #[serde(default)]
    models: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Role {
    #[serde(default)]
    tier: String,
}

#[derive(Deserialize)]
struct Catalog {
    default_priority: Vec<String>,
    methods: BTreeMap<String, Method>,
    roles: BTreeMap<String, Role>,
}

/// Which tiers of the selected profile no usable method serves; `None` when all
/// are served. An empty profile is `eco`, the configuration's default.
pub fn profile_coverage_problem(env: &Env, home_dir: &str) -> Option<String> {
    let Ok(catalog) = serde_json::from_str::<Catalog>(ROLE_MODEL_CATALOG) else {
        return Some("role model catalog is unreadable".to_string());
    };
    let mut profile = value(env, "DECEPTICON_MODEL_PROFILE").trim().to_lowercase();
    if profile.is_empty() {
        profile = "eco".to_string();
    }
    let shown = go::quote(&profile);
    let Some(required) = required_tiers(&catalog, &profile) else {
        return Some(format!("unknown model profile {shown}"));
    };
    let methods = chain_methods(&catalog, env, home_dir);
    let served = |tier: &str| {
        methods
            .iter()
            .any(|method| method_serves_tier(&catalog, env, method, tier))
    };
    let empty: Vec<String> = ["high", "mid", "low"]
        .into_iter()
        .filter_map(|tier| Some((tier, required.get(tier)?)))
        .filter(|(tier, _)| !served(tier))
        .map(|(tier, roles)| format!("{tier} (roles: {})", roles.join(", ")))
        .collect();
    if empty.is_empty() {
        return None;
    }
    let mut inventory = methods.join(", ");
    if inventory.is_empty() {
        inventory = "<none>".to_string();
    }
    Some(format!(
        "profile {shown} has no model for {}. Configured methods: [{inventory}]. Add a provider that serves the missing tier, or change DECEPTICON_MODEL_PROFILE.",
        empty.join("; ")
    ))
}

type Tiers<'a> = BTreeMap<&'a str, Vec<&'a str>>;

/// The roles that need each tier, sorted by name.
fn required_tiers<'a>(catalog: &'a Catalog, profile: &str) -> Option<Tiers<'a>> {
    let single = match profile {
        "max" => Some("high"),
        "test" => Some("low"),
        "eco" => None,
        _ => return None,
    };
    let mut tiers = Tiers::new();
    for (role, spec) in &catalog.roles {
        let tier = single.unwrap_or(&spec.tier);
        tiers.entry(tier).or_default().push(role);
    }
    Some(tiers)
}

/// The usable methods of the priority list, or every usable method when that
/// list has none.
fn chain_methods(catalog: &Catalog, env: &Env, home_dir: &str) -> Vec<String> {
    let chosen = value(env, "DECEPTICON_AUTH_PRIORITY").trim();
    let mut methods: Vec<String> = if chosen.is_empty() {
        catalog.default_priority.clone()
    } else {
        chosen
            .split(',')
            .map(|method| method.trim().to_lowercase())
            .filter(|method| !method.is_empty())
            .collect()
    };
    methods.retain(|method| provider_problem(env, home_dir, method).is_none());
    if methods.is_empty() {
        return usable_providers(env, home_dir);
    }
    methods
}

fn method_serves_tier(catalog: &Catalog, env: &Env, method: &str, tier: &str) -> bool {
    match method {
        "ollama_local" => has_default_model(env, &["OLLAMA_API_BASE", "OLLAMA_MODEL"]),
        "ollama_cloud" => has_default_model(
            env,
            &[
                "OLLAMA_CLOUD_API_BASE",
                "OLLAMA_CLOUD_MODEL",
                "OLLAMA_CLOUD_API_KEY",
                "OLLAMA_API_KEY",
            ],
        ),
        "lmstudio_local" => has_default_model(env, &["LMSTUDIO_API_BASE", "LMSTUDIO_MODEL"]),
        "llamacpp_local" => has_default_model(env, &["LLAMACPP_API_BASE", "LLAMACPP_MODEL"]),
        "custom_openai_api" => {
            !has_explicit_placeholder(env, &["CUSTOM_OPENAI_API_KEY"])
                && has_default_model(env, &["CUSTOM_OPENAI_API_BASE", "CUSTOM_OPENAI_MODEL"])
        }
        "openai_compat_gateway_api" => {
            let own = format!("OPENAI_COMPAT_GATEWAY_MODEL_{}", tier.to_uppercase());
            [own.as_str(), "OPENAI_COMPAT_GATEWAY_MODEL"]
                .iter()
                .any(|name| is_compat_model(value(env, name)))
        }
        _ => catalog
            .methods
            .get(method)
            .and_then(|spec| spec.models.get(tier))
            .is_some_and(|model| !model.trim().is_empty()),
    }
}

/// These providers fall back to a default model for every tier, so one real
/// field is enough, unless another still holds a placeholder.
fn has_default_model(env: &Env, names: &[&str]) -> bool {
    !has_explicit_placeholder(env, names)
        && names.iter().any(|name| !is_placeholder(value(env, name)))
}

fn has_explicit_placeholder(env: &Env, names: &[&str]) -> bool {
    names.iter().any(|name| {
        let value = value(env, name).trim();
        !value.is_empty() && is_placeholder(value)
    })
}

fn is_compat_model(value: &str) -> bool {
    const PREFIX: &str = "compat/";
    let model = value.trim();
    let slug = match model.get(..PREFIX.len()) {
        Some(prefix) if prefix.eq_ignore_ascii_case(PREFIX) => &model[PREFIX.len()..],
        _ => model,
    };
    !is_placeholder(slug) && !slug.contains([' ', '\t', '\r', '\n'])
}
