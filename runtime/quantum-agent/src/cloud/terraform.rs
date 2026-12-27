//! Terraform state audit: plaintext secrets, sensitive outputs, providers.

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};

use crate::python_json::loads;
use crate::python_tool::{object, python_error, truthy, type_name};
use crate::python_value::{items, iterate_or_empty, text};

const SECRET_KEYS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "private_key",
    "aws_secret_access_key",
    "client_secret",
    "connection_string",
    "jwt_secret",
    "db_password",
    "master_password",
];

#[derive(Default)]
struct Report {
    version: Value,
    terraform_version: Value,
    backend: Value,
    outputs: Vec<String>,
    sensitive_outputs: Vec<String>,
    secrets: usize,
    resources: usize,
    providers: Vec<Value>,
    findings: Vec<Value>,
}

impl Report {
    fn add(&mut self, kind: &str, resource: &str, detail: &str, severity: &str) {
        self.findings.push(json!({
            "kind": kind,
            "resource": resource,
            "detail": detail,
            "severity": severity,
        }));
    }

    /// Adds to the Python set of providers.
    fn add_provider(&mut self, provider: &Value) -> Result<(), Fail> {
        if provider.is_array() || provider.is_object() {
            return Err(python_error(
                "TypeError",
                format!("unhashable type: '{}'", type_name(provider)),
            ));
        }
        if !self.providers.contains(provider) {
            self.providers.push(provider.clone());
        }
        Ok(())
    }

    fn into_json(mut self) -> Result<Value, Fail> {
        sort_providers(&mut self.providers)?;
        Ok(json!({
            "version": self.version,
            "terraform_version": self.terraform_version,
            "backend": self.backend,
            "resources": self.resources,
            "providers": self.providers,
            "outputs": self.outputs,
            "sensitive_outputs": self.sensitive_outputs,
            "secrets_found": self.secrets,
            "findings": self.findings,
        }))
    }

    fn walk_secrets(&mut self, value: &Value, resource: &str, path: &str) {
        match value {
            Value::Object(map) => {
                for (key, item) in map {
                    let key_path = if path.is_empty() {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    let named = SECRET_KEYS.contains(&key.to_lowercase().as_str());
                    if named && item.as_str().is_some_and(|text| !text.is_empty()) {
                        self.secrets += 1;
                        let detail = format!("{key_path} contains a plaintext value");
                        self.add("plaintext_secret", resource, &detail, "high");
                    }
                    self.walk_secrets(item, resource, &key_path);
                }
            }
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    self.walk_secrets(item, resource, &format!("{path}[{index}]"));
                }
            }
            _ => {}
        }
    }
}

/// Python `sorted(providers)`, which cannot order text against numbers.
fn sort_providers(providers: &mut [Value]) -> Result<(), Fail> {
    if let Some(text) = providers.iter().find(|value| value.is_string())
        && let Some(other) = providers.iter().find(|value| !value.is_string())
    {
        return Err(python_error(
            "TypeError",
            format!(
                "'<' not supported between instances of '{}' and '{}'",
                type_name(other),
                type_name(text)
            ),
        ));
    }
    let number = |value: &Value| value.as_f64().unwrap_or(1.0);
    providers.sort_by(|left, right| match (left.as_str(), right.as_str()) {
        (Some(left), Some(right)) => left.cmp(right),
        _ => number(left).total_cmp(&number(right)),
    });
    Ok(())
}

fn given<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    map.get(key).filter(|value| truthy(value))
}

/// The audit report for a Terraform state document.
pub(crate) fn analyze_tfstate(state: &str) -> Result<Value, Fail> {
    let mut report = Report::default();
    let payload = match loads(state) {
        Ok(payload) => payload,
        Err(error) if error.is_decode_error() => {
            report.add("parse-error", "-", "Invalid JSON", "medium");
            return report.into_json();
        }
        Err(error) => return Err(error.into()),
    };
    let payload = object(&payload)?;
    let field = |key| payload.get(key).cloned().unwrap_or_default();
    report.version = field("version");
    report.terraform_version = field("terraform_version");
    if let Some(backend) = given(payload, "backend") {
        report.backend = object(backend)?.get("type").cloned().unwrap_or_default();
    }
    if let Some(outputs) = given(payload, "outputs") {
        for (name, output) in items(outputs)? {
            audit_output(name, object(output)?, &mut report);
        }
    }
    for resource in iterate_or_empty(payload.get("resources"))? {
        audit_resource(object(&resource)?, &mut report)?;
    }
    report.into_json()
}

fn audit_output(name: &str, output: &Map<String, Value>, report: &mut Report) {
    report.outputs.push(name.into());
    if given(output, "sensitive").is_some() {
        report.sensitive_outputs.push(name.into());
        report.add(
            "sensitive_output",
            &format!("output.{name}"),
            "Output marked sensitive — value stored in cleartext in state.",
            "high",
        );
    }
}

fn audit_resource(resource: &Map<String, Value>, report: &mut Report) -> Result<(), Fail> {
    if let Some(provider) = given(resource, "provider") {
        report.add_provider(provider)?;
    }
    let part = |key| resource.get(key).map_or_else(|| "?".into(), text);
    let name = format!("{}.{}.{}", part("mode"), part("type"), part("name"));
    report.resources += 1;
    for instance in iterate_or_empty(resource.get("instances"))? {
        if let Some(attributes) = given(object(&instance)?, "attributes") {
            report.walk_secrets(attributes, &name, "");
        }
    }
    Ok(())
}
