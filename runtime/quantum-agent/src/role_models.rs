//! Role model selection from the recorded Python tier and credential catalog.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

use serde::Deserialize;

#[path = "custom_openai_rule.rs"]
mod custom_openai_rule;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Profile {
    Eco,
    Max,
    Test,
}

impl Profile {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "eco" => Ok(Self::Eco),
            "max" => Ok(Self::Max),
            "test" => Ok(Self::Test),
            _ => Err(format!("invalid DECEPTICON_MODEL_PROFILE: {value}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RoleModelAssignment {
    pub primary: String,
    pub fallbacks: Vec<String>,
    pub temperature: f64,
}

#[derive(Deserialize)]
struct RoleSpec {
    tier: String,
    temperature: f64,
}

#[derive(Deserialize)]
struct MethodSpec {
    models: BTreeMap<String, String>,
    key_env: Option<String>,
    oauth_flag: Option<String>,
    prefixes: Vec<String>,
    oauth_paths: Vec<(String, String)>,
    oauth_env: Vec<String>,
}

#[derive(Deserialize)]
struct Catalog {
    default_priority: Vec<String>,
    methods: BTreeMap<String, MethodSpec>,
    roles: BTreeMap<String, RoleSpec>,
}

pub struct RoleModelCatalog {
    catalog: Catalog,
}

/// Shared placeholder rule (kept identical across languages): empty,
/// `none`/`null`/`-`/`n/a`, a `your-` prefix or `-here` suffix, a
/// `__...__` or `<...>` form, or a placeholder token anywhere in the
/// value, all case-insensitive. Template `.env` files ship values such as
/// `your-lmstudio-model-here` next to a real local base URL; treating
/// those as configured sends the first request to a model that does not
/// exist.
fn is_placeholder(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    if lower.is_empty()
        || matches!(
            lower.as_str(),
            "none" | "null" | "-" | "n/a" | "na" | "todo"
        )
        || lower.starts_with("your-")
        || lower.ends_with("-here")
    {
        return true;
    }
    // `__...__` / `<...>` forms, with non-empty content, anywhere in the
    // value so `lm_studio/__LMSTUDIO_MODEL__` is caught as well.
    let wrapped = |open: &str, close: &str| {
        lower.find(open).is_some_and(|start| {
            lower[start + open.len()..]
                .find(close)
                .is_some_and(|end| end > 0)
        })
    };
    if wrapped("__", "__") || wrapped("<", ">") {
        return true;
    }
    [
        "placeholder",
        "not-used",
        "not_used",
        "dummy",
        "fake",
        "example",
        "changeme",
        "replace-me",
        "replace_me",
    ]
    .iter()
    .any(|token| lower.contains(token))
}

/// Placeholder check for a model env value that may already carry its
/// provider prefix (`lm_studio/none` is as much a placeholder as `none`).
fn is_placeholder_model(value: &str, prefixes: &[&str]) -> bool {
    let value = value.trim();
    if is_placeholder(value) {
        return true;
    }
    prefixes.iter().any(|prefix| {
        value
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
            && is_placeholder(&value[prefix.len()..])
    })
}

/// Placeholder check for a full `provider/model` id: the model part after
/// the first `/` must not be a placeholder either, so a placeholder model
/// never enters a role chain through a forced or per-role override.
fn is_placeholder_model_id(value: &str) -> bool {
    let value = value.trim();
    is_placeholder(value)
        || value
            .split_once('/')
            .is_some_and(|(_, model)| is_placeholder(model))
}

fn configured(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_owned())
        .filter(|v| !is_placeholder(v))
}

fn configured_model(value: Option<String>) -> Option<String> {
    configured(value).filter(|v| !is_placeholder_model_id(v))
}

/// Resolve the custom model with the shared generated rule.
fn custom_openai_model(env: &impl Fn(&str) -> Option<String>) -> Option<String> {
    custom_openai_rule::resolve_custom_openai_route(env)
}

fn real_key(value: &str, prefixes: &[String]) -> bool {
    let value = value.trim();
    value.len() >= 24
        && !is_placeholder(value)
        && (prefixes.is_empty() || prefixes.iter().any(|prefix| value.starts_with(prefix)))
}

/// State of one env field. `Empty` (unset or blank) is neutral: a local
/// provider with only a real base falls back to its default model, and
/// one with only a real model uses the default base. An explicitly set
/// placeholder is not neutral — it blocks the whole provider, because a
/// real base URL next to a placeholder model is an unfinished template,
/// not a working setup.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Field {
    Empty,
    Placeholder,
    Real,
}

fn field_state(value: Option<String>, model_prefixes: &[&str]) -> Field {
    let Some(value) = value else {
        return Field::Empty;
    };
    let value = value.trim();
    if value.is_empty() {
        Field::Empty
    } else if is_placeholder_model(value, model_prefixes) {
        Field::Placeholder
    } else {
        Field::Real
    }
}

/// Combine alternative env names for one category (e.g. the two Ollama
/// Cloud key names): a real value in any alternative makes the category
/// real, and only an all-placeholder category blocks the provider.
fn category_state(
    env: &impl Fn(&str) -> Option<String>,
    names: &[&str],
    model_prefixes: &[&str],
) -> Field {
    let mut state = Field::Empty;
    for name in names {
        match field_state(env(name), model_prefixes) {
            Field::Real => return Field::Real,
            Field::Placeholder => state = Field::Placeholder,
            Field::Empty => {}
        }
    }
    state
}

/// Local-provider semantics: configured when at least one of base/model/
/// key is real and no explicitly set field is a placeholder.
fn local_configured(
    env: &impl Fn(&str) -> Option<String>,
    base: &[&str],
    model: &[&str],
    model_prefixes: &[&str],
    key: &[&str],
) -> bool {
    let categories = [
        category_state(env, base, &[]),
        category_state(env, model, model_prefixes),
        category_state(env, key, &[]),
    ];
    !categories.contains(&Field::Placeholder) && categories.contains(&Field::Real)
}

fn truthy(value: Option<String>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "true" | "1" | "yes" | "on"
        )
    })
}

fn clean_compat_model(value: Option<String>) -> Option<String> {
    let raw = configured(value)?;
    let prefixed = raw
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("compat/"));
    let slug = if prefixed { &raw[7..] } else { &raw };
    if is_placeholder(slug) || slug.chars().any(char::is_whitespace) {
        return None;
    }
    Some(if prefixed {
        raw
    } else {
        format!("compat/{slug}")
    })
}

fn compat_base_valid(value: Option<String>) -> bool {
    let Some(base) = configured(value) else {
        return false;
    };
    if base.chars().any(char::is_whitespace) {
        return false;
    }
    url::Url::parse(&base).ok().is_some_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.port() != Some(0)
    })
}

fn oauth_file_exists(path: &str) -> bool {
    let expanded = if let Some(rest) = path.strip_prefix("~/") {
        let Some(home) = std::env::var_os("HOME") else {
            return false;
        };
        PathBuf::from(home).join(rest)
    } else {
        PathBuf::from(path)
    };
    std::fs::read_to_string(expanded)
        .ok()
        .and_then(|data| serde_json::from_str::<serde_json::Value>(&data).ok())
        .is_some_and(|data| data.as_object().is_some_and(|obj| !obj.is_empty()))
}

impl RoleModelCatalog {
    pub fn selector_env_names(&self) -> Vec<String> {
        let mut names = vec![
            "DECEPTICON_FORCED_MODEL".into(),
            "DECEPTICON_DESKTOP_MODEL".into(),
            "DECEPTICON_QUANTUM_MODEL".into(),
            "DECEPTICON_MODEL_PROFILE".into(),
            "DECEPTICON_AUTH_PRIORITY".into(),
        ];
        names.extend(self.catalog.roles.keys().map(|role| {
            format!(
                "DECEPTICON_MODEL_{}",
                role.to_ascii_uppercase().replace('-', "_")
            )
        }));
        names
    }

    pub fn builtin() -> Self {
        Self {
            catalog: serde_json::from_str(include_str!("../role_model_catalog.json"))
                .expect("role model catalog is valid"),
        }
    }

    /// Build all role assignments from the same ordered method inventory.
    /// The caller supplies environment access so tests never mutate process env.
    pub fn resolve(
        &self,
        env: &impl Fn(&str) -> Option<String>,
    ) -> Result<BTreeMap<String, RoleModelAssignment>, String> {
        self.resolve_inner(env, None)
    }

    /// Select only aliases advertised by the authenticated local proxy.
    /// The Quantum container does not need provider credentials for this path.
    pub fn resolve_with_routes(
        &self,
        env: &impl Fn(&str) -> Option<String>,
        routes: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, RoleModelAssignment>, String> {
        self.resolve_inner(env, Some(routes))
    }

    fn resolve_inner(
        &self,
        env: &impl Fn(&str) -> Option<String>,
        routes: Option<&BTreeSet<String>>,
    ) -> Result<BTreeMap<String, RoleModelAssignment>, String> {
        let forced = configured_model(env("DECEPTICON_FORCED_MODEL"))
            .or_else(|| configured_model(env("DECEPTICON_DESKTOP_MODEL")))
            .or_else(|| configured_model(env("DECEPTICON_QUANTUM_MODEL")));
        if let Some(model) = forced {
            if routes.is_some_and(|available| !available.contains(&model)) {
                return Err(format!(
                    "forced model is not registered by LiteLLM: {model}"
                ));
            }
            return Ok(self
                .catalog
                .roles
                .iter()
                .map(|(role, spec)| {
                    (
                        role.clone(),
                        RoleModelAssignment {
                            primary: model.clone(),
                            fallbacks: Vec::new(),
                            temperature: spec.temperature,
                        },
                    )
                })
                .collect());
        }
        let profile =
            Profile::parse(&env("DECEPTICON_MODEL_PROFILE").unwrap_or_else(|| "eco".into()))?;
        let priority = match configured(env("DECEPTICON_AUTH_PRIORITY")) {
            Some(raw) => raw
                .split(',')
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>(),
            None => self.catalog.default_priority.clone(),
        };
        let methods = priority
            .iter()
            .filter(|name| {
                if !self.catalog.methods.contains_key(*name) {
                    eprintln!("Ignoring unknown DECEPTICON_AUTH_PRIORITY method: {name}");
                    return false;
                }
                routes.is_some() || self.method_configured(name, env)
            })
            .collect::<Vec<_>>();
        let mut assignments = BTreeMap::new();
        for (role, spec) in &self.catalog.roles {
            let tier = match profile {
                Profile::Eco => spec.tier.as_str(),
                Profile::Max => "high",
                Profile::Test => "low",
            };
            let mut chain = methods
                .iter()
                .filter_map(|name| self.model_for(name, tier, env))
                .filter(|model| routes.is_none_or(|available| available.contains(model)))
                .collect::<Vec<_>>();
            if let Some(model) = configured_model(env(&format!(
                "DECEPTICON_MODEL_{}",
                role.to_ascii_uppercase()
            ))) {
                if routes.is_some_and(|available| !available.contains(&model)) {
                    return Err(format!(
                        "model override for role {role} is not registered by LiteLLM: {model}"
                    ));
                }
                chain.retain(|item| item != &model);
                chain.insert(0, model);
            }
            let Some(primary) = chain.first().cloned() else {
                let remedy = if routes.is_some() {
                    "register a matching LiteLLM route, adjust DECEPTICON_AUTH_PRIORITY, or set DECEPTICON_QUANTUM_MODEL"
                } else {
                    "enter at least one model API key, sign in to a subscription, \
                     or select a model that is actually loaded in a local server \
                     (LM Studio/Ollama), then restart; placeholder values do not count"
                };
                return Err(format!(
                    "no configured model for role {role} ({tier}); {remedy}"
                ));
            };
            assignments.insert(
                role.clone(),
                RoleModelAssignment {
                    primary,
                    fallbacks: chain.into_iter().skip(1).collect(),
                    temperature: spec.temperature,
                },
            );
        }
        Ok(assignments)
    }

    fn method_configured(&self, name: &str, env: &impl Fn(&str) -> Option<String>) -> bool {
        let Some(spec) = self.catalog.methods.get(name) else {
            return false;
        };
        if name == "bedrock_api" {
            let access = configured(env("AWS_ACCESS_KEY_ID"));
            let secret = configured(env("AWS_SECRET_ACCESS_KEY"));
            return access.is_some_and(|value| {
                value.len() == 20
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
            }) && secret.is_some_and(|value| {
                value.len() >= 40 && !value.to_ascii_lowercase().contains("placeholder")
            });
        }
        if name == "vertex_api" {
            // Companion field: a real credentials file next to a missing
            // or placeholder project still fails on the first call.
            return configured(env("GOOGLE_APPLICATION_CREDENTIALS"))
                .is_some_and(|path| oauth_file_exists(&path))
                && category_state(env, &["VERTEXAI_PROJECT"], &[]) == Field::Real;
        }
        if let Some(key) = &spec.key_env {
            // Companion fields for multi-field providers: Azure and
            // Cloudflare need their per-account base set to a real value,
            // not just a real key.
            let companion_ok = match name {
                "azure_api" => category_state(env, &["AZURE_API_BASE"], &[]) == Field::Real,
                "cloudflare_gateway_api" => {
                    category_state(env, &["CLOUDFLARE_AI_GATEWAY_API_BASE"], &[]) == Field::Real
                }
                _ => true,
            };
            return companion_ok && env(key).is_some_and(|v| real_key(&v, &spec.prefixes));
        }
        if let Some(flag) = &spec.oauth_flag {
            // configured() rejects placeholder env tokens, so a template
            // token alone never counts as an OAuth credential.
            return truthy(env(flag))
                && (spec
                    .oauth_env
                    .iter()
                    .any(|key| configured(env(key)).is_some())
                    || spec.oauth_paths.iter().any(|(key, default)| {
                        let path = configured(env(key)).unwrap_or_else(|| default.clone());
                        oauth_file_exists(&path)
                    }));
        }
        match name {
            "ollama_local" => local_configured(
                env,
                &["OLLAMA_API_BASE"],
                &["OLLAMA_MODEL"],
                &["ollama_chat/", "ollama/"],
                &[],
            ),
            "ollama_cloud" => local_configured(
                env,
                &["OLLAMA_CLOUD_API_BASE"],
                &["OLLAMA_CLOUD_MODEL"],
                &["ollama_cloud/"],
                &["OLLAMA_CLOUD_API_KEY", "OLLAMA_API_KEY"],
            ),
            "lmstudio_local" => local_configured(
                env,
                &["LMSTUDIO_API_BASE"],
                &["LMSTUDIO_MODEL"],
                &["lm_studio/"],
                &[],
            ),
            "llamacpp_local" => local_configured(
                env,
                &["LLAMACPP_API_BASE"],
                &["LLAMACPP_MODEL"],
                &["llamacpp/"],
                &[],
            ),
            "custom_openai_api" => custom_openai_rule::is_custom_openai_configured(env),
            "openai_compat_gateway_api" => {
                compat_base_valid(env("OPENAI_COMPAT_GATEWAY_API_BASE"))
                    && env("OPENAI_COMPAT_GATEWAY_API_KEY").is_some_and(|v| real_key(&v, &[]))
                    && [
                        "OPENAI_COMPAT_GATEWAY_MODEL",
                        "OPENAI_COMPAT_GATEWAY_MODEL_HIGH",
                        "OPENAI_COMPAT_GATEWAY_MODEL_MID",
                        "OPENAI_COMPAT_GATEWAY_MODEL_LOW",
                    ]
                    .iter()
                    .any(|v| clean_compat_model(env(v)).is_some())
            }
            _ => false,
        }
    }

    fn model_for(
        &self,
        name: &str,
        tier: &str,
        env: &impl Fn(&str) -> Option<String>,
    ) -> Option<String> {
        let dynamic: Option<(&str, &str, &str, &[&str])> = match name {
            "ollama_local" => Some((
                "ollama_chat/",
                "OLLAMA_MODEL",
                "llama3.2",
                &["ollama_chat/", "ollama/"],
            )),
            "ollama_cloud" => Some((
                "ollama_cloud/",
                "OLLAMA_CLOUD_MODEL",
                "llama3.2",
                &["ollama_cloud/"],
            )),
            "lmstudio_local" => Some((
                "lm_studio/",
                "LMSTUDIO_MODEL",
                "qwen2.5-coder-7b-instruct",
                &["lm_studio/"],
            )),
            "llamacpp_local" => Some((
                "llamacpp/",
                "LLAMACPP_MODEL",
                "qwen2.5-coder-7b-instruct-q4_k_m",
                &["llamacpp/"],
            )),
            "custom_openai_api" => return custom_openai_model(env),
            _ => None,
        };
        if let Some((prefix, key, default, aliases)) = dynamic {
            // An empty model keeps the default; an explicit placeholder
            // model resolves to nothing instead of entering the chain
            // (method_configured already excludes such providers, this
            // keeps model resolution safe on its own).
            return match field_state(env(key), aliases) {
                Field::Placeholder => None,
                Field::Empty => Some(format!("{prefix}{default}")),
                Field::Real => configured(env(key)).map(|model| {
                    // A value that already carries this provider prefix is
                    // the LiteLLM id. Prefixing it again would request a
                    // route the proxy never registered.
                    if model.len() > prefix.len()
                        && model.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
                    {
                        format!("{prefix}{}", &model[prefix.len()..])
                    } else {
                        format!("{prefix}{model}")
                    }
                }),
            };
        }
        if name == "openai_compat_gateway_api" {
            let key = format!("OPENAI_COMPAT_GATEWAY_MODEL_{}", tier.to_ascii_uppercase());
            return clean_compat_model(env(&key))
                .or_else(|| clean_compat_model(env("OPENAI_COMPAT_GATEWAY_MODEL")));
        }
        self.catalog.methods.get(name)?.models.get(tier).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use std::collections::HashMap;

    #[derive(Deserialize)]
    struct PythonCase {
        name: String,
        env: HashMap<String, String>,
        roles: BTreeMap<String, PythonAssignment>,
    }

    #[derive(Deserialize)]
    struct PythonAssignment {
        primary: String,
        fallbacks: Vec<String>,
        temperature: f64,
    }

    #[test]
    fn recorded_python_role_assignments() {
        let cases: Vec<PythonCase> =
            serde_json::from_str(include_str!("../fixtures/role_model_cases.json"))
                .expect("Python role model fixtures");
        for case in cases {
            let assignments = RoleModelCatalog::builtin()
                .resolve(&|key| case.env.get(key).cloned())
                .unwrap_or_else(|error| panic!("{}: {error}", case.name));
            for (role, expected) in case.roles {
                let actual = &assignments[&role];
                assert_eq!(actual.primary, expected.primary, "{} {role}", case.name);
                assert_eq!(actual.fallbacks, expected.fallbacks, "{} {role}", case.name);
                assert_eq!(
                    actual.temperature, expected.temperature,
                    "{} {role}",
                    case.name
                );
            }
        }
    }

    #[test]
    fn google_api_accepts_ai_studio_auth_keys() {
        let catalog: Catalog =
            serde_json::from_str(include_str!("../role_model_catalog.json")).unwrap();
        let prefixes = &catalog.methods["google_api"].prefixes;
        assert!(prefixes.iter().any(|prefix| prefix == "AIza"));
        assert!(prefixes.iter().any(|prefix| prefix == "AQ."));
        let auth_key = format!("AQ.{}", "c".repeat(50));
        assert!(real_key(&auth_key, prefixes));
        assert!(!real_key(&format!("sk-{}", "c".repeat(40)), prefixes));
    }

    #[test]
    fn proxy_inventory_selects_profile_without_provider_secrets() {
        let routes = [
            "anthropic/claude-opus-4-8",
            "anthropic/claude-sonnet-5",
            "anthropic/claude-haiku-4-5",
            "openai/gpt-5.5",
            "openai/gpt-5.4",
            "openai/gpt-6-luna",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let selected = RoleModelCatalog::builtin()
            .resolve_with_routes(
                &fixture(&[
                    ("DECEPTICON_MODEL_PROFILE", "eco"),
                    ("DECEPTICON_AUTH_PRIORITY", "anthropic_api,openai_api"),
                ]),
                &routes,
            )
            .expect("proxy aliases select roles");
        assert_eq!(selected["decepticon"].primary, "anthropic/claude-opus-4-8");
        assert_eq!(selected["recon"].primary, "anthropic/claude-haiku-4-5");
        assert_eq!(selected["recon"].fallbacks, ["openai/gpt-6-luna"]);
        assert!(
            RoleModelCatalog::builtin()
                .resolve_with_routes(&fixture(&[]), &BTreeSet::new())
                .is_err()
        );
    }

    #[test]
    fn ollama_only_proxy_inventory_selects_local_model_without_cloud_credentials() {
        let routes = BTreeSet::from(["ollama_chat/qwen2.5:0.5b".to_owned()]);
        let selected = RoleModelCatalog::builtin()
            .resolve_with_routes(&fixture(&[("OLLAMA_MODEL", "qwen2.5:0.5b")]), &routes)
            .expect("Ollama-only proxy inventory selects local model");
        for assignment in selected.values() {
            assert_eq!(assignment.primary, "ollama_chat/qwen2.5:0.5b");
            assert!(assignment.fallbacks.is_empty());
        }
    }

    #[test]
    fn forced_models_must_be_advertised_by_proxy() {
        let routes = BTreeSet::from(["local/available".to_owned()]);
        for key in [
            "DECEPTICON_FORCED_MODEL",
            "DECEPTICON_DESKTOP_MODEL",
            "DECEPTICON_QUANTUM_MODEL",
        ] {
            let unavailable_entries = [(key, "local/unavailable")];
            let unavailable = fixture(&unavailable_entries);
            assert!(
                RoleModelCatalog::builtin()
                    .resolve_with_routes(&unavailable, &routes)
                    .is_err(),
                "{key} must be advertised by LiteLLM"
            );
            let available_entries = [(key, "local/available")];
            let available = fixture(&available_entries);
            let selected = RoleModelCatalog::builtin()
                .resolve_with_routes(&available, &routes)
                .expect("advertised forced route");
            assert_eq!(selected["decepticon"].primary, "local/available");
            let direct = RoleModelCatalog::builtin()
                .resolve(&unavailable)
                .expect("direct provider may use an explicit model");
            assert_eq!(direct["decepticon"].primary, "local/unavailable");
        }
    }

    #[test]
    fn recorded_python_profiles_match_proxy_routes_without_provider_keys() {
        let cases: Vec<PythonCase> =
            serde_json::from_str(include_str!("../fixtures/role_model_cases.json"))
                .expect("Python role model fixtures");
        for case in cases {
            let routes = case
                .roles
                .values()
                .flat_map(|role| {
                    std::iter::once(role.primary.clone()).chain(role.fallbacks.iter().cloned())
                })
                .collect::<BTreeSet<_>>();
            let env = |key: &str| match key {
                "DECEPTICON_MODEL_PROFILE" | "DECEPTICON_AUTH_PRIORITY" => {
                    case.env.get(key).cloned()
                }
                _ => None,
            };
            let assignments = RoleModelCatalog::builtin()
                .resolve_with_routes(&env, &routes)
                .unwrap_or_else(|error| panic!("{}: {error}", case.name));
            for (role, expected) in case.roles {
                let actual = &assignments[&role];
                assert_eq!(actual.primary, expected.primary, "{} {role}", case.name);
                assert_eq!(actual.fallbacks, expected.fallbacks, "{} {role}", case.name);
            }
        }
    }

    fn fixture(entries: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let map = entries
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<HashMap<_, _>>();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn recorded_python_eco_priority_and_tier_fixture() {
        let env = fixture(&[
            ("DECEPTICON_AUTH_PRIORITY", "anthropic_api,openai_api"),
            ("ANTHROPIC_API_KEY", "sk-ant-123456789012345678901234"),
            ("OPENAI_API_KEY", "sk-123456789012345678901234"),
        ]);
        let result = RoleModelCatalog::builtin().resolve(&env).unwrap();
        assert_eq!(result["decepticon"].primary, "anthropic/claude-opus-4-8");
        assert_eq!(result["decepticon"].fallbacks, ["openai/gpt-5.5"]);
        assert_eq!(result["recon"].primary, "anthropic/claude-haiku-4-5");
        assert_eq!(result["recon"].fallbacks, ["openai/gpt-6-luna"]);
        assert_eq!(result["detector"].primary, "anthropic/claude-sonnet-5");
        assert_eq!(result["decepticon"].temperature, 0.4);
    }

    #[test]
    fn profile_and_explicit_role_override_preserve_order() {
        let env = fixture(&[
            ("DECEPTICON_MODEL_PROFILE", "max"),
            ("DECEPTICON_AUTH_PRIORITY", "openai_api,anthropic_api"),
            ("ANTHROPIC_API_KEY", "sk-ant-123456789012345678901234"),
            ("OPENAI_API_KEY", "sk-123456789012345678901234"),
            ("DECEPTICON_MODEL_RECON", "my/recon-model"),
        ]);
        let result = RoleModelCatalog::builtin().resolve(&env).unwrap();
        assert_eq!(result["recon"].primary, "my/recon-model");
        assert_eq!(
            result["recon"].fallbacks,
            ["openai/gpt-5.5", "anthropic/claude-opus-4-8"]
        );
        assert_eq!(result["detector"].primary, "openai/gpt-5.5");
    }

    #[test]
    fn forced_model_has_no_unrelated_fallback() {
        let env = fixture(&[
            ("DECEPTICON_QUANTUM_MODEL", "local/selected"),
            ("DECEPTICON_MODEL_PROFILE", "invalid"),
        ]);
        let result = RoleModelCatalog::builtin().resolve(&env).unwrap();
        assert_eq!(result["decepticon"].primary, "local/selected");
        assert!(result["decepticon"].fallbacks.is_empty());
    }

    #[test]
    fn absent_credentials_fail_before_model_call() {
        assert!(
            RoleModelCatalog::builtin()
                .resolve(&fixture(&[]))
                .unwrap_err()
                .contains("no configured model")
        );
    }

    #[test]
    fn bedrock_accepts_real_length_aws_keys_and_vertex_uses_a_json_path() {
        let access = concat!("AKIA", "1234567890123456");
        let secret = "1234567890123456789012345678901234567890";
        let aws_env = [
            ("DECEPTICON_AUTH_PRIORITY", "bedrock_api"),
            ("AWS_ACCESS_KEY_ID", access),
            ("AWS_SECRET_ACCESS_KEY", secret),
        ];
        let aws = fixture(&aws_env);
        let selected = RoleModelCatalog::builtin().resolve(&aws).unwrap();
        assert_eq!(
            selected["decepticon"].primary,
            "bedrock/anthropic.claude-opus-4-7"
        );
        assert!(
            RoleModelCatalog::builtin()
                .resolve(&fixture(&[
                    ("DECEPTICON_AUTH_PRIORITY", "bedrock_api"),
                    ("AWS_ACCESS_KEY_ID", access)
                ]))
                .is_err()
        );

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("gcp.json");
        std::fs::write(&path, r#"{"type":"service_account"}"#).unwrap();
        let path_text = path.to_string_lossy().into_owned();
        let gcp_env = [
            ("DECEPTICON_AUTH_PRIORITY", "vertex_api"),
            ("GOOGLE_APPLICATION_CREDENTIALS", path_text.as_str()),
            ("VERTEXAI_PROJECT", "my-gcp-project"),
        ];
        let selected = RoleModelCatalog::builtin()
            .resolve(&fixture(&gcp_env))
            .unwrap();
        assert_eq!(
            selected["decepticon"].primary,
            "vertex_ai/claude-opus-4-7@latest"
        );
        std::fs::write(&path, "not-json").unwrap();
        assert!(
            RoleModelCatalog::builtin()
                .resolve(&fixture(&gcp_env))
                .is_err()
        );
    }

    #[test]
    fn invalid_tier_gateway_model_falls_back_to_shared_model() {
        assert_eq!(
            clean_compat_model(Some("COMPAT/Upper".into())),
            Some("COMPAT/Upper".into())
        );
        let env = fixture(&[
            ("DECEPTICON_AUTH_PRIORITY", "openai_compat_gateway_api"),
            ("OPENAI_COMPAT_GATEWAY_API_BASE", "http://localhost:4000/v1"),
            ("OPENAI_COMPAT_GATEWAY_API_KEY", "123456789012345678901234"),
            ("OPENAI_COMPAT_GATEWAY_MODEL_HIGH", "none"),
            ("OPENAI_COMPAT_GATEWAY_MODEL", "shared/model"),
        ]);
        let result = RoleModelCatalog::builtin().resolve(&env).unwrap();
        assert_eq!(result["decepticon"].primary, "compat/shared/model");
        let malformed = fixture(&[
            ("DECEPTICON_AUTH_PRIORITY", "openai_compat_gateway_api"),
            ("OPENAI_COMPAT_GATEWAY_API_BASE", "file:///tmp/models"),
            ("OPENAI_COMPAT_GATEWAY_API_KEY", "123456789012345678901234"),
            ("OPENAI_COMPAT_GATEWAY_MODEL", "shared/model"),
        ]);
        assert!(RoleModelCatalog::builtin().resolve(&malformed).is_err());
    }

    #[test]
    fn placeholder_rule_covers_the_shared_forms() {
        for value in [
            "",
            "  ",
            "none",
            "None",
            "null",
            "-",
            "n/a",
            "N/A",
            "your-lmstudio-model-here",
            "your-model",
            "model-here",
            "__LMSTUDIO_MODEL__",
            "lm_studio/__LMSTUDIO_MODEL__",
            "lm_studio/__MODEL__",
            "<your model>",
            "https://<resource>.openai.azure.com",
            "placeholder-model",
            "not-used",
            "not_used",
            "dummy-key-12345678901234",
            "fake-model",
            "http://example.com/v1",
            "changeme-1234567890123456",
            "replace-me-please",
            "replace_me",
            "na",
            "todo",
            "PLACEHOLDER",
        ] {
            assert!(is_placeholder(value), "{value:?} should be a placeholder");
        }
        for value in [
            "qwen2.5-coder-7b-instruct",
            "llama3.2",
            "http://localhost:1234/v1",
            "my-model",
            "here-model",
            "gpt-4o-mini",
        ] {
            assert!(!is_placeholder(value), "{value:?} should be real");
        }
        assert!(is_placeholder_model("lm_studio/none", &["lm_studio/"]));
        assert!(is_placeholder_model_id("ollama_chat/null"));
        assert!(!is_placeholder_model_id("compat/shared/model"));
    }

    #[test]
    fn lmstudio_placeholder_model_blocks_despite_real_base() {
        // The shipped-template shape behind first-response drop-off: a
        // real local base URL next to a placeholder model.
        let template = fixture(&[
            ("DECEPTICON_AUTH_PRIORITY", "lmstudio_local"),
            ("LMSTUDIO_API_BASE", "http://localhost:1234/v1"),
            ("LMSTUDIO_MODEL", "your-lmstudio-model-here"),
        ]);
        assert!(RoleModelCatalog::builtin().resolve(&template).is_err());

        let placeholder_base = fixture(&[
            ("DECEPTICON_AUTH_PRIORITY", "lmstudio_local"),
            ("LMSTUDIO_API_BASE", "your-lmstudio-base-here"),
            ("LMSTUDIO_MODEL", "qwen2.5-coder-7b-instruct"),
        ]);
        assert!(
            RoleModelCatalog::builtin()
                .resolve(&placeholder_base)
                .is_err()
        );

        // Base only: default model. Model only: default base.
        let base_only = fixture(&[
            ("DECEPTICON_AUTH_PRIORITY", "lmstudio_local"),
            ("LMSTUDIO_API_BASE", "http://localhost:1234/v1"),
        ]);
        assert_eq!(
            RoleModelCatalog::builtin().resolve(&base_only).unwrap()["decepticon"].primary,
            "lm_studio/qwen2.5-coder-7b-instruct"
        );
        let model_only = fixture(&[
            ("DECEPTICON_AUTH_PRIORITY", "lmstudio_local"),
            ("LMSTUDIO_MODEL", "my-loaded-model"),
        ]);
        assert_eq!(
            RoleModelCatalog::builtin().resolve(&model_only).unwrap()["decepticon"].primary,
            "lm_studio/my-loaded-model"
        );

        // A placeholder provider never enters the chain as a fallback.
        let mixed = fixture(&[
            ("DECEPTICON_AUTH_PRIORITY", "lmstudio_local,openai_api"),
            ("LMSTUDIO_API_BASE", "http://localhost:1234/v1"),
            ("LMSTUDIO_MODEL", "your-lmstudio-model-here"),
            ("OPENAI_API_KEY", "sk-123456789012345678901234"),
        ]);
        let result = RoleModelCatalog::builtin().resolve(&mixed).unwrap();
        assert_eq!(result["decepticon"].primary, "openai/gpt-5.5");
        assert!(result["decepticon"].fallbacks.is_empty());
    }

    #[test]
    fn custom_openai_route_parity() {
        #[derive(Deserialize)]
        struct Case {
            env: HashMap<String, String>,
            route: Option<String>,
        }
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../fixtures/custom_openai_cases.json")).unwrap();
        let catalog = RoleModelCatalog::builtin();
        for (index, case) in cases.into_iter().enumerate() {
            let env = |key: &str| case.env.get(key).cloned();
            assert_eq!(
                catalog.method_configured("custom_openai_api", &env),
                case.route.is_some(),
                "case {index}"
            );
            let resolved = catalog
                .resolve(&env)
                .ok()
                .map(|roles| roles["decepticon"].primary.clone());
            assert_eq!(resolved, case.route, "case {index}");
            if let Some(route) = case.route.as_ref() {
                let routes = BTreeSet::from([route.clone()]);
                let inventory = catalog.resolve_with_routes(&env, &routes).unwrap();
                assert_eq!(&inventory["decepticon"].primary, route, "case {index}");
            }
        }
    }

    #[test]
    fn short_keys_do_not_enable_vendors_or_compat() {
        let env = fixture(&[
            ("OPENAI_API_KEY", "sk-local"),
            ("ANTHROPIC_API_KEY", "sk-ant-local"),
            ("OPENAI_COMPAT_GATEWAY_API_BASE", "http://localhost:9000/v1"),
            ("OPENAI_COMPAT_GATEWAY_API_KEY", "sk-local"),
            ("OPENAI_COMPAT_GATEWAY_MODEL", "qwen"),
        ]);
        for name in ["openai_api", "anthropic_api", "openai_compat_gateway_api"] {
            assert!(
                !RoleModelCatalog::builtin().method_configured(name, &env),
                "{name}"
            );
        }
    }

    #[test]
    fn local_providers_reject_explicit_placeholders() {
        let cases: &[&[(&str, &str)]] = &[
            // Ollama: real base + placeholder model.
            &[
                ("DECEPTICON_AUTH_PRIORITY", "ollama_local"),
                ("OLLAMA_API_BASE", "http://localhost:11434"),
                ("OLLAMA_MODEL", "__OLLAMA_MODEL__"),
            ],
            // llama.cpp: placeholder base + real model.
            &[
                ("DECEPTICON_AUTH_PRIORITY", "llamacpp_local"),
                ("LLAMACPP_API_BASE", "<your llamacpp base>"),
                ("LLAMACPP_MODEL", "qwen2.5-coder-7b-instruct-q4_k_m"),
            ],
            // Ollama Cloud: real key + placeholder model.
            &[
                ("DECEPTICON_AUTH_PRIORITY", "ollama_cloud"),
                ("OLLAMA_CLOUD_API_KEY", "123456789012345678901234"),
                ("OLLAMA_CLOUD_MODEL", "your-ollama-cloud-model-here"),
            ],
            // Ollama Cloud: real base + placeholder key.
            &[
                ("DECEPTICON_AUTH_PRIORITY", "ollama_cloud"),
                ("OLLAMA_CLOUD_API_BASE", "https://ollama.com"),
                ("OLLAMA_CLOUD_API_KEY", "changeme-1234567890123456"),
            ],
            // Custom OpenAI: real base and key + placeholder model.
            &[
                ("DECEPTICON_AUTH_PRIORITY", "custom_openai_api"),
                ("CUSTOM_OPENAI_API_BASE", "http://localhost:9000/v1"),
                ("CUSTOM_OPENAI_API_KEY", "123456789012345678901234"),
                ("CUSTOM_OPENAI_MODEL", "your-custom-model-here"),
            ],
            // Custom OpenAI: placeholder base + real key and model.
            &[
                ("DECEPTICON_AUTH_PRIORITY", "custom_openai_api"),
                ("CUSTOM_OPENAI_API_BASE", "http://example.com/v1"),
                ("CUSTOM_OPENAI_API_KEY", "123456789012345678901234"),
                ("CUSTOM_OPENAI_MODEL", "my-model"),
            ],
        ];
        for entries in cases {
            assert!(
                RoleModelCatalog::builtin()
                    .resolve(&fixture(entries))
                    .is_err(),
                "{entries:?} should not be configured"
            );
        }

        // Empty model keeps the defaults; a real model alone configures.
        let custom_default = fixture(&[
            ("DECEPTICON_AUTH_PRIORITY", "custom_openai_api"),
            ("CUSTOM_OPENAI_API_BASE", "http://localhost:9000/v1"),
            ("CUSTOM_OPENAI_API_KEY", "123456789012345678901234"),
        ]);
        assert_eq!(
            RoleModelCatalog::builtin()
                .resolve(&custom_default)
                .unwrap()["decepticon"]
                .primary,
            "custom/gpt-4o-mini"
        );
        let custom_qualified = fixture(&[
            ("DECEPTICON_AUTH_PRIORITY", "custom_openai_api"),
            ("CUSTOM_OPENAI_API_BASE", "http://localhost:9000/v1"),
            ("CUSTOM_OPENAI_API_KEY", "123456789012345678901234"),
            ("CUSTOM_OPENAI_MODEL", "custom/qwen3-coder"),
        ]);
        assert_eq!(
            RoleModelCatalog::builtin()
                .resolve(&custom_qualified)
                .unwrap()["decepticon"]
                .primary,
            "custom/qwen3-coder"
        );
        let ollama_model_only = fixture(&[
            ("DECEPTICON_AUTH_PRIORITY", "ollama_local"),
            ("OLLAMA_MODEL", "qwen3-coder:30b"),
        ]);
        assert_eq!(
            RoleModelCatalog::builtin()
                .resolve(&ollama_model_only)
                .unwrap()["decepticon"]
                .primary,
            "ollama_chat/qwen3-coder:30b"
        );
        // Alternative key names: one real key outweighs a placeholder in
        // the other slot.
        let cloud_alt_key = fixture(&[
            ("DECEPTICON_AUTH_PRIORITY", "ollama_cloud"),
            ("OLLAMA_CLOUD_API_KEY", "your-ollama-cloud-key-here"),
            ("OLLAMA_API_KEY", "123456789012345678901234"),
            ("OLLAMA_CLOUD_MODEL", "kimi-k3"),
        ]);
        assert_eq!(
            RoleModelCatalog::builtin().resolve(&cloud_alt_key).unwrap()["decepticon"].primary,
            "ollama_cloud/kimi-k3"
        );
    }

    #[test]
    fn placeholder_models_never_enter_the_chain() {
        let catalog = RoleModelCatalog::builtin();
        let placeholder = fixture(&[("LMSTUDIO_MODEL", "your-lmstudio-model-here")]);
        assert_eq!(
            catalog.model_for("lmstudio_local", "high", &placeholder),
            None
        );
        let empty = fixture(&[]);
        assert_eq!(
            catalog.model_for("lmstudio_local", "high", &empty),
            Some("lm_studio/qwen2.5-coder-7b-instruct".into())
        );

        // Forced and per-role placeholder models are ignored, not used.
        let forced = fixture(&[
            ("DECEPTICON_AUTH_PRIORITY", "openai_api"),
            ("DECEPTICON_QUANTUM_MODEL", "lm_studio/your-model-here"),
            ("DECEPTICON_MODEL_RECON", "ollama_chat/none"),
            ("OPENAI_API_KEY", "sk-123456789012345678901234"),
        ]);
        let result = RoleModelCatalog::builtin().resolve(&forced).unwrap();
        assert_eq!(result["decepticon"].primary, "openai/gpt-5.5");
        assert_eq!(result["recon"].primary, "openai/gpt-6-luna");
        assert_eq!(result["autobot"].temperature, 0.2);
    }

    #[test]
    fn autobot_role_has_a_mid_tier_catalog_assignment() {
        let forced = fixture(&[("DECEPTICON_FORCED_MODEL", "test-only-model")]);
        let assignments = RoleModelCatalog::builtin().resolve(&forced).unwrap();
        assert_eq!(assignments["autobot"].primary, "test-only-model");
        assert_eq!(assignments["autobot"].temperature, 0.2);
        let overridden = fixture(&[
            ("DECEPTICON_FORCED_MODEL", "test-only-model"),
            ("DECEPTICON_MODEL_AUTOBOT", "autobot-override"),
        ]);
        // Forced model wins over per-role overrides, matching the other roles.
        assert_eq!(
            RoleModelCatalog::builtin().resolve(&overridden).unwrap()["autobot"].primary,
            "test-only-model"
        );
        let catalog = RoleModelCatalog::builtin();
        assert!(
            catalog
                .selector_env_names()
                .iter()
                .any(|name| name == "DECEPTICON_MODEL_AUTOBOT")
        );
    }

    #[test]
    fn companion_fields_must_be_real_not_just_the_key() {
        let key = "1234567890123456789012345678901234567890";
        // Azure: real key + placeholder or missing base is not configured.
        for base in [Some("your-azure-endpoint-here"), None] {
            let mut entries = vec![
                ("DECEPTICON_AUTH_PRIORITY", "azure_api"),
                ("AZURE_API_KEY", key),
            ];
            if let Some(base) = base {
                entries.push(("AZURE_API_BASE", base));
            }
            assert!(
                RoleModelCatalog::builtin()
                    .resolve(&fixture(&entries))
                    .is_err(),
                "azure base {base:?} should not be configured"
            );
        }
        let azure = fixture(&[
            ("DECEPTICON_AUTH_PRIORITY", "azure_api"),
            ("AZURE_API_KEY", key),
            ("AZURE_API_BASE", "https://my-resource.openai.azure.com"),
        ]);
        assert_eq!(
            RoleModelCatalog::builtin().resolve(&azure).unwrap()["decepticon"].primary,
            "azure/gpt-5.5"
        );

        // Cloudflare: real key + placeholder or missing base likewise.
        for base in [Some("your-cloudflare-gateway-base-here"), None] {
            let mut entries = vec![
                ("DECEPTICON_AUTH_PRIORITY", "cloudflare_gateway_api"),
                ("CLOUDFLARE_AI_GATEWAY_API_KEY", key),
            ];
            if let Some(base) = base {
                entries.push(("CLOUDFLARE_AI_GATEWAY_API_BASE", base));
            }
            assert!(
                RoleModelCatalog::builtin()
                    .resolve(&fixture(&entries))
                    .is_err(),
                "cloudflare base {base:?} should not be configured"
            );
        }
        let cloudflare = fixture(&[
            ("DECEPTICON_AUTH_PRIORITY", "cloudflare_gateway_api"),
            ("CLOUDFLARE_AI_GATEWAY_API_KEY", key),
            (
                "CLOUDFLARE_AI_GATEWAY_API_BASE",
                "https://gateway.ai.cloudflare.com/v1/account/gateway/compat",
            ),
        ]);
        assert_eq!(
            RoleModelCatalog::builtin().resolve(&cloudflare).unwrap()["decepticon"].primary,
            "cfgateway/anthropic/claude-opus-4-6"
        );

        // Vertex: real credentials file + placeholder or missing project.
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("gcp.json");
        std::fs::write(&path, r#"{"type":"service_account"}"#).unwrap();
        let path_text = path.to_string_lossy().into_owned();
        for project in [Some("your-gcp-project-id-here"), None] {
            let mut entries = vec![
                ("DECEPTICON_AUTH_PRIORITY", "vertex_api"),
                ("GOOGLE_APPLICATION_CREDENTIALS", path_text.as_str()),
            ];
            if let Some(project) = project {
                entries.push(("VERTEXAI_PROJECT", project));
            }
            assert!(
                RoleModelCatalog::builtin()
                    .resolve(&fixture(&entries))
                    .is_err(),
                "vertex project {project:?} should not be configured"
            );
        }
    }

    #[test]
    fn oauth_placeholder_env_token_is_rejected() {
        let placeholder = fixture(&[
            ("DECEPTICON_MODEL_PROFILE", "max"),
            ("DECEPTICON_AUTH_PRIORITY", "google_oauth"),
            ("DECEPTICON_AUTH_GEMINI", "true"),
            ("GEMINI_ACCESS_TOKEN", "your-gemini-access-token-here"),
            ("GEMINI_TOKENS_PATH", "/nonexistent/gemini/tokens.json"),
        ]);
        assert!(RoleModelCatalog::builtin().resolve(&placeholder).is_err());
        let real = fixture(&[
            ("DECEPTICON_MODEL_PROFILE", "max"),
            ("DECEPTICON_AUTH_PRIORITY", "google_oauth"),
            ("DECEPTICON_AUTH_GEMINI", "true"),
            ("GEMINI_ACCESS_TOKEN", "123456789012345678901234"),
            ("GEMINI_TOKENS_PATH", "/nonexistent/gemini/tokens.json"),
        ]);
        assert_eq!(
            RoleModelCatalog::builtin().resolve(&real).unwrap()["decepticon"].primary,
            "gemini-sub/gemini-2.5-pro"
        );
    }

    #[test]
    fn compat_placeholder_model_is_rejected() {
        let placeholder = fixture(&[
            ("DECEPTICON_AUTH_PRIORITY", "openai_compat_gateway_api"),
            ("OPENAI_COMPAT_GATEWAY_API_BASE", "http://localhost:4000/v1"),
            ("OPENAI_COMPAT_GATEWAY_API_KEY", "123456789012345678901234"),
            ("OPENAI_COMPAT_GATEWAY_MODEL", "your-gateway-model-here"),
        ]);
        let err = RoleModelCatalog::builtin()
            .resolve(&placeholder)
            .unwrap_err();
        assert!(err.contains("at least one model API key"), "{err}");
        assert!(err.contains("actually loaded"), "{err}");
    }
}
