//! Checks of the model configuration: that a model id is a real one, and, for
//! `decepticon-cli auth doctor`, that a local model server has the model.

use std::time::Duration;

use quantum_agent_harness::prelude::Fail;
use serde_json::Value;

use crate::auth_inventory::AuthInventory;
use crate::httpx::{Body, Client, Flavor, Options};
use crate::python_json::loads_bytes;
use crate::python_tool::{object, python_error, strip, truthy, type_name};
use crate::python_value::{python_repr_str, text};
use crate::role_models::is_placeholder;

pub const SKIP_ENV: &str = "DECEPTICON_SKIP_MODEL_PREFLIGHT";
const TIMEOUT: Duration = Duration::from_secs(2);
const ERROR: &str = "ModelPreflightError";

const NO_PROVIDER: &str = "No usable model provider is configured. Run `decepticon onboard` to select a provider (API key, subscription, or a local model server), or set a non-placeholder credential in ~/.decepticon/.env. Placeholder values from the stock template do not count as configured.";

/// A model server on the operator's own machine.
struct Local {
    method: &'static str,
    label: &'static str,
    base_env: &'static str,
    model_env: &'static str,
    default_base: &'static str,
    default_model: &'static str,
}

const LOCAL: [Local; 2] = [
    Local {
        method: "lmstudio_local",
        label: "LM Studio",
        base_env: "LMSTUDIO_API_BASE",
        model_env: "LMSTUDIO_MODEL",
        default_base: "http://host.docker.internal:1234/v1",
        default_model: "qwen2.5-coder-7b-instruct",
    },
    Local {
        method: "ollama_local",
        label: "Ollama",
        base_env: "OLLAMA_API_BASE",
        model_env: "OLLAMA_MODEL",
        default_base: "http://host.docker.internal:11434",
        default_model: "llama3.2",
    },
];

/// Refuses a model id that is missing or still the text of a template.
pub fn require_callable_model(model: &str) -> Result<(), Fail> {
    let name = strip(model);
    let slug = name.split_once('/').map_or(name, |(_, slug)| slug);
    if !is_placeholder(name) && !is_placeholder(slug) {
        return Ok(());
    }
    let shown = if name.is_empty() { "<empty>" } else { name };
    Err(python_error(
        ERROR,
        format!(
            "Model {} is missing or a placeholder, not a configured model. Run `decepticon onboard` to select a provider and a real model id, or set the matching *_MODEL value in ~/.decepticon/.env.",
            python_repr_str(shown)
        ),
    ))
}

/// `require_callable_model`, and a usable provider in this environment. The
/// Quantum runtime reaches providers through LiteLLM and holds none of their
/// credentials, so it cannot ask this of itself.
pub fn require_callable_model_route(model: &str, inventory: &AuthInventory) -> Result<(), Fail> {
    require_callable_model(model)?;
    require_provider(inventory)
}

fn require_provider(inventory: &AuthInventory) -> Result<(), Fail> {
    if inventory.any_active() {
        Ok(())
    } else {
        Err(python_error(ERROR, NO_PROVIDER))
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct PreflightReport {
    pub checked_methods: Vec<&'static str>,
    pub warnings: Vec<String>,
    /// The models that each checked server has loaded.
    pub discovered_models: Vec<(&'static str, Vec<String>)>,
    pub skipped: bool,
}

impl Local {
    fn models_url(&self, base: &str) -> String {
        let base = base.trim_end_matches('/');
        let root = base.strip_suffix("/v1");
        if self.method == "lmstudio_local" {
            return match root {
                Some(_) => format!("{base}/models"),
                None => format!("{base}/v1/models"),
            };
        }
        format!("{}/api/tags", root.unwrap_or(base))
    }

    /// The names of the models that the server at `base` has loaded.
    async fn loaded(&self, base: &str, env: &[(String, String)]) -> Result<Vec<String>, Fail> {
        let options = Options {
            connect_timeout: TIMEOUT,
            timeout: TIMEOUT,
            verify: true,
            follow_redirects: false,
            flavor: Flavor::Sync,
        };
        let client = Client::with_env(options, env.to_vec())?;
        let url = self.models_url(base);
        let body = Body::Raw(Vec::new());
        let response = client.request("GET", &url, Ok(Vec::new()), body).await?;
        if !(200..300).contains(&response.status) {
            let message = format!("HTTP {}", response.status);
            return Err(python_error("HTTPStatusError", message));
        }
        let payload = loads_bytes(&response.content)?;
        let (list, name) = match self.method {
            "lmstudio_local" => ("data", "id"),
            _ => ("models", "name"),
        };
        let entries = object(&payload)?
            .get(list)
            .filter(|entries| truthy(entries));
        let entries = match entries {
            Some(Value::Array(entries)) => entries.as_slice(),
            // Python walks keys and characters, which are no models.
            None | Some(Value::Object(_) | Value::String(_)) => &[],
            Some(other) => {
                let message = format!("'{}' object is not iterable", type_name(other));
                return Err(python_error("TypeError", message));
            }
        };
        let named = |entry: &Value| entry.get(name).filter(|name| truthy(name)).map(text);
        Ok(entries.iter().filter_map(named).collect())
    }

    async fn validate(
        &self,
        base: &str,
        model: &str,
        env: &[(String, String)],
    ) -> Result<Vec<String>, Fail> {
        let label = self.label;
        let loaded = match self.loaded(base, env).await {
            Ok(loaded) => loaded,
            // Python does not catch these: they are no HTTP or value errors.
            Err(
                error @ Fail::Py(
                    "InvalidURL" | "AttributeError" | "TypeError" | "RecursionError",
                    _,
                ),
            ) => return Err(error),
            Err(error) => {
                let message = format!(
                    "{label} server is not reachable at {base} ({}). Start the {label} server or fix the base URL, then retry. Run `decepticon onboard` to reconfigure.",
                    error.kind()
                );
                return Err(python_error(ERROR, message));
            }
        };
        if loaded.iter().any(|name| name == model) {
            return Ok(loaded);
        }
        let hint = match loaded.as_slice() {
            [] => format!("No models are loaded on the {label} server; load one first."),
            [only] => format!(
                "Only one model is loaded: {} — configure that model id.",
                python_repr_str(only)
            ),
            several => format!("Loaded models: {}.", several.join(", ")),
        };
        let message = format!(
            "{label} model {} is not loaded on the server at {base}. {hint} Run `decepticon onboard` to select a loaded model.",
            python_repr_str(model)
        );
        Err(python_error(ERROR, message))
    }
}

/// Checks the local servers in the fallback chain. A problem with the first
/// method is an error, with a later one a warning.
pub async fn preflight_model_configuration(
    env: &[(String, String)],
    inventory: &AuthInventory,
) -> Result<PreflightReport, Fail> {
    require_provider(inventory)?;
    let value = |name: &str| {
        let found = env.iter().find(|(key, _)| key == name);
        found.map_or("", |(_, value)| strip(value))
    };
    let mut report = PreflightReport::default();
    let skip = value(SKIP_ENV).to_lowercase();
    if matches!(skip.as_str(), "1" | "true" | "yes" | "on") {
        report.skipped = true;
        let warning = format!("{SKIP_ENV} set; endpoint checks skipped");
        report.warnings.push(warning);
        return Ok(report);
    }
    let real = |name, default| match value(name) {
        value if is_placeholder(value) => default,
        value => value,
    };
    for method in &inventory.resolved_chain {
        let Some(local) = LOCAL.iter().find(|local| local.method == *method) else {
            continue;
        };
        let base = real(local.base_env, local.default_base);
        let model = real(local.model_env, local.default_model);
        match local.validate(base, model, env).await {
            Ok(loaded) => {
                report.checked_methods.push(local.method);
                report.discovered_models.push((local.method, loaded));
            }
            Err(Fail::Py(ERROR, message)) if inventory.resolved_chain[0] != *method => {
                let label = local.label;
                let warning = format!("{label} fallback will likely fail: {message}");
                report.warnings.push(warning);
            }
            Err(error) => return Err(error),
        }
    }
    Ok(report)
}
