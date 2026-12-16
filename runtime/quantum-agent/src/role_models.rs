//! Role model selection from the recorded Python tier and credential catalog.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

use serde::Deserialize;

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

fn configured(value: Option<String>) -> Option<String> {
    value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

fn real_key(value: &str, prefixes: &[String]) -> bool {
    let value = value.trim();
    let lower = value.to_ascii_lowercase();
    value.len() >= 24
        && !lower.starts_with("your-")
        && !lower.ends_with("-key-here")
        && ![
            "placeholder",
            "not-used",
            "not_used",
            "dummy",
            "fake",
            "example",
        ]
        .iter()
        .any(|token| lower.contains(token))
        && (prefixes.is_empty() || prefixes.iter().any(|prefix| value.starts_with(prefix)))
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
    if slug.is_empty()
        || ["none", "null", "-"].contains(&slug.to_ascii_lowercase().as_str())
        || slug.chars().any(char::is_whitespace)
    {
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
        let forced = configured(env("DECEPTICON_FORCED_MODEL"))
            .or_else(|| configured(env("DECEPTICON_DESKTOP_MODEL")))
            .or_else(|| configured(env("DECEPTICON_QUANTUM_MODEL")));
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
            if let Some(model) = configured(env(&format!(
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
                    "set DECEPTICON_QUANTUM_MODEL or provide credentials through DECEPTICON_AUTH_PRIORITY"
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
            return configured(env("GOOGLE_APPLICATION_CREDENTIALS"))
                .is_some_and(|path| oauth_file_exists(&path));
        }
        if let Some(key) = &spec.key_env {
            return env(key).is_some_and(|v| real_key(&v, &spec.prefixes));
        }
        if let Some(flag) = &spec.oauth_flag {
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
            "ollama_local" => ["OLLAMA_API_BASE", "OLLAMA_MODEL"]
                .iter()
                .any(|v| configured(env(v)).is_some()),
            "ollama_cloud" => [
                "OLLAMA_CLOUD_API_BASE",
                "OLLAMA_CLOUD_MODEL",
                "OLLAMA_CLOUD_API_KEY",
                "OLLAMA_API_KEY",
            ]
            .iter()
            .any(|v| configured(env(v)).is_some()),
            "lmstudio_local" => ["LMSTUDIO_API_BASE", "LMSTUDIO_MODEL"]
                .iter()
                .any(|v| configured(env(v)).is_some()),
            "llamacpp_local" => ["LLAMACPP_API_BASE", "LLAMACPP_MODEL"]
                .iter()
                .any(|v| configured(env(v)).is_some()),
            "custom_openai_api" => {
                configured(env("CUSTOM_OPENAI_API_BASE")).is_some()
                    && env("CUSTOM_OPENAI_API_KEY").is_some_and(|v| real_key(&v, &[]))
            }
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
        let dynamic = match name {
            "ollama_local" => Some(("ollama_chat/", "OLLAMA_MODEL", "llama3.2")),
            "ollama_cloud" => Some(("ollama_cloud/", "OLLAMA_CLOUD_MODEL", "llama3.2")),
            "lmstudio_local" => Some(("lm_studio/", "LMSTUDIO_MODEL", "qwen2.5-coder-7b-instruct")),
            "llamacpp_local" => Some((
                "llamacpp/",
                "LLAMACPP_MODEL",
                "qwen2.5-coder-7b-instruct-q4_k_m",
            )),
            "custom_openai_api" => Some(("custom/", "CUSTOM_OPENAI_MODEL", "gpt-4o-mini")),
            _ => None,
        };
        if let Some((prefix, key, default)) = dynamic {
            return Some(format!(
                "{prefix}{}",
                configured(env(key)).unwrap_or_else(|| default.into())
            ));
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
    fn proxy_inventory_selects_profile_without_provider_secrets() {
        let routes = [
            "anthropic/claude-opus-4-8",
            "anthropic/claude-sonnet-5",
            "anthropic/claude-haiku-4-5",
            "openai/gpt-5.5",
            "openai/gpt-5.4",
            "openai/gpt-5-nano",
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
        assert_eq!(selected["recon"].fallbacks, ["openai/gpt-5-nano"]);
        assert!(
            RoleModelCatalog::builtin()
                .resolve_with_routes(&fixture(&[]), &BTreeSet::new())
                .is_err()
        );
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

    fn fixture(entries: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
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
        assert_eq!(result["recon"].fallbacks, ["openai/gpt-5-nano"]);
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
        let access = "AKIA1234567890123456";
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
}
