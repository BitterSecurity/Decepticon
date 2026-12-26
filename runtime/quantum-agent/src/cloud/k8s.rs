//! Kubernetes manifest audit for cluster escape and privilege escalation.

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};

use crate::python_json::{contains, iterate, loads, string, text};
use crate::python_tool::{object, python_error, truthy, type_name};

const DANGEROUS_CAPS: &[&str] = &[
    "SYS_ADMIN",
    "SYS_PTRACE",
    "NET_ADMIN",
    "NET_RAW",
    "SYS_MODULE",
    "DAC_READ_SEARCH",
];
const DANGEROUS_PATHS: &[&str] = &[
    "/",
    "/var/run/docker.sock",
    "/var/lib/kubelet",
    "/proc",
    "/etc",
    "/root",
    "/var",
];
const DANGEROUS_PREFIXES: &[&str] = &["/var/run/", "/proc/", "/dev/"];
const SECRET_WORDS: &[&str] = &["password", "secret", "token", "key", "api"];
const WORKLOADS: &[&str] = &[
    "Deployment",
    "StatefulSet",
    "DaemonSet",
    "Job",
    "ReplicaSet",
    "CronJob",
];

type Object = Map<String, Value>;

/// The object under audit and the findings of the whole call.
struct Audit<'a> {
    kind: &'a Value,
    name: &'a Value,
    namespace: &'a Value,
    findings: &'a mut Vec<Value>,
}

impl Audit<'_> {
    fn add(&mut self, severity: &str, title: String, detail: &str) {
        let id = format!("k8s-{:04}", self.findings.len() + 1);
        self.findings.push(json!({
            "id": id,
            "severity": severity,
            "kind": self.kind,
            "name": self.name,
            "namespace": self.namespace,
            "title": title,
            "detail": detail,
        }));
    }
}

/// Python `map.get(key) or None`.
fn given<'a>(map: &'a Object, key: &str) -> Option<&'a Value> {
    map.get(key).filter(|value| truthy(value))
}

/// Python `(map.get(key) or {}).get(inner)`.
fn nested<'a>(map: &'a Object, key: &str, inner: &str) -> Result<Option<&'a Value>, Fail> {
    match given(map, key) {
        Some(value) => Ok(object(value)?.get(inner)),
        None => Ok(None),
    }
}

/// Findings for one manifest, a `List` or an array of manifests.
pub(crate) fn analyze_k8s_manifest(manifest: &str) -> Result<Vec<Value>, Fail> {
    let parsed = match loads(manifest) {
        Ok(parsed) => parsed,
        Err(error) if error.is_decode_error() => {
            return Ok(vec![json!({
                "id": "k8s.parse-error",
                "severity": "info",
                "kind": "?",
                "name": "?",
                "namespace": null,
                "title": "Not valid JSON (YAML not parsed here)",
                "detail": "",
            })]);
        }
        Err(error) => return Err(error.into()),
    };
    let mut findings = Vec::new();
    for document in documents(parsed)? {
        if let Value::Object(document) = document {
            audit_document(&document, &mut findings)?;
        }
    }
    Ok(findings)
}

fn documents(parsed: Value) -> Result<Vec<Value>, Fail> {
    match parsed {
        Value::Array(items) => Ok(items),
        Value::Object(map) if map.get("kind").is_some_and(|kind| kind == "List") => {
            iterate(map.get("items"))
        }
        other => Ok(vec![other]),
    }
}

fn audit_document(document: &Object, findings: &mut Vec<Value>) -> Result<(), Fail> {
    let unknown = json!("Unknown");
    let unnamed = json!("?");
    let empty = Object::new();
    let metadata = match given(document, "metadata") {
        Some(metadata) => object(metadata)?,
        None => &empty,
    };
    let mut audit = Audit {
        kind: document.get("kind").unwrap_or(&unknown),
        name: given(metadata, "name").unwrap_or(&unnamed),
        namespace: metadata.get("namespace").unwrap_or(&Value::Null),
        findings,
    };
    if matches!(audit.kind.as_str(), Some("ClusterRole" | "Role")) {
        for rule in iterate(document.get("rules"))? {
            audit_rule(object(&rule)?, &mut audit)?;
        }
    }
    let Some(spec) = pod_spec(document)?.filter(|spec| truthy(spec)) else {
        return Ok(());
    };
    let spec = object(spec)?;
    audit_host(spec, &mut audit)?;
    let mut containers = iterate(spec.get("containers"))?;
    containers.extend(iterate(spec.get("initContainers"))?);
    for container in &containers {
        if let Value::Object(container) = container {
            audit_container(container, &mut audit)?;
        }
    }
    Ok(())
}

fn audit_rule(rule: &Object, audit: &mut Audit) -> Result<(), Fail> {
    let mut verbs = Vec::new();
    for verb in iterate(rule.get("verbs"))? {
        verbs.push(string(&verb, "lower")?.to_lowercase());
    }
    let none = json!([]);
    let resources = given(rule, "resources").unwrap_or(&none);
    let core = json!([""]);
    let groups = text(given(rule, "apiGroups").unwrap_or(&core));
    let has = |wanted: &str| verbs.iter().any(|verb| verb == wanted);
    if has("*") && contains(resources, "*")? {
        audit.add(
            "critical",
            "Wildcard RBAC rule".into(),
            &format!("verbs=* resources=* apiGroups={groups} — cluster admin equivalent."),
        );
    } else if has("*") && contains(resources, "secrets")? {
        audit.add(
            "high",
            "Wildcard verbs on secrets".into(),
            "Any secret across the scope can be read and modified.",
        );
    } else if has("impersonate") {
        audit.add(
            "high",
            "Impersonation allowed".into(),
            "impersonate verb allows assuming other subjects' identities.",
        );
    }
    Ok(())
}

fn pod_spec(document: &Object) -> Result<Option<&Value>, Fail> {
    let kind = document.get("kind").and_then(Value::as_str);
    if kind == Some("Pod") {
        return Ok(document.get("spec"));
    }
    if !kind.is_some_and(|kind| WORKLOADS.contains(&kind)) {
        return Ok(None);
    }
    let Some(spec) = given(document, "spec") else {
        return Ok(None);
    };
    let spec = object(spec)?;
    if let Some(template) = nested(spec, "template", "spec")?.filter(|value| value.is_object()) {
        return Ok(Some(template));
    }
    let Some(job) = nested(spec, "jobTemplate", "spec")?.filter(|value| truthy(value)) else {
        return Ok(None);
    };
    Ok(nested(object(job)?, "template", "spec")?.filter(|value| value.is_object()))
}

fn audit_host(spec: &Object, audit: &mut Audit) -> Result<(), Fail> {
    for (flag, namespace) in [
        ("hostNetwork", "network"),
        ("hostPID", "pid"),
        ("hostIPC", "ipc"),
    ] {
        if spec.get(flag) == Some(&Value::Bool(true)) {
            audit.add(
                "high",
                format!("{flag} enabled"),
                &format!("Pod shares the host's {namespace} namespace — escape surface."),
            );
        }
    }
    for volume in iterate(spec.get("volumes"))? {
        let host_path = volume
            .as_object()
            .and_then(|volume| given(volume, "hostPath"));
        if let Some(Value::Object(host_path)) = host_path {
            audit_host_path(host_path, audit)?;
        }
    }
    Ok(())
}

fn audit_host_path(host_path: &Object, audit: &mut Audit) -> Result<(), Fail> {
    let path = host_path.get("path").unwrap_or(&Value::Null);
    let path = match path {
        _ if !host_path.contains_key("path") => "",
        Value::Array(_) | Value::Object(_) => {
            return Err(python_error(
                "TypeError",
                format!("unhashable type: '{}'", type_name(path)),
            ));
        }
        path => string(path, "startswith")?,
    };
    if DANGEROUS_PATHS.contains(&path)
        || DANGEROUS_PREFIXES
            .iter()
            .any(|prefix| path.starts_with(prefix))
    {
        let severity = if path.contains("docker.sock") {
            "critical"
        } else {
            "high"
        };
        audit.add(
            severity,
            format!("hostPath volume at {path}"),
            "Container can read/modify the host filesystem — likely container escape.",
        );
    }
    Ok(())
}

/// Python `value == 0`, which also holds for `False` and `0.0`.
fn is_zero(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(flag)) => !flag,
        Some(Value::Number(number)) => number.as_f64() == Some(0.0),
        _ => false,
    }
}

fn audit_container(container: &Object, audit: &mut Audit) -> Result<(), Fail> {
    let empty = Object::new();
    let context = match given(container, "securityContext") {
        Some(context) => object(context)?,
        None => &empty,
    };
    let name = text(container.get("name").unwrap_or(&Value::Null));
    let enabled = |key: &str| context.get(key) == Some(&Value::Bool(true));
    if enabled("privileged") {
        audit.add(
            "critical",
            format!("Container {name} privileged"),
            "privileged: true — full host device access and kernel caps.",
        );
    }
    if enabled("allowPrivilegeEscalation") {
        audit.add(
            "medium",
            format!("Container {name} allowPrivilegeEscalation"),
            "allowPrivilegeEscalation: true lets setuid binaries elevate within the container.",
        );
    }
    let may_be_root = context.get("runAsNonRoot") == Some(&Value::Bool(false))
        && !context.contains_key("runAsUser");
    if is_zero(context.get("runAsUser")) || may_be_root {
        audit.add(
            "medium",
            format!("Container {name} runs as root"),
            "No runAsNonRoot enforcement — default root inside container.",
        );
    }
    let dangerous: Vec<_> = iterate(nested(context, "capabilities", "add")?)?
        .iter()
        .map(text)
        .filter(|cap| DANGEROUS_CAPS.contains(&cap.to_uppercase().as_str()))
        .collect();
    if !dangerous.is_empty() {
        audit.add(
            "high",
            format!("Dangerous capabilities: {}", dangerous.join(", ")),
            "Granting these caps often enables container escape.",
        );
    }
    audit_env(container, audit)
}

fn audit_env(container: &Object, audit: &mut Audit) -> Result<(), Fail> {
    for variable in iterate(container.get("env"))? {
        let Value::Object(variable) = variable else {
            continue;
        };
        if given(&variable, "value").is_none() {
            continue;
        }
        let name = match variable.get("name") {
            Some(name) => string(name, "lower")?,
            None => "",
        };
        let lower = name.to_lowercase();
        if SECRET_WORDS.iter().any(|word| lower.contains(word)) {
            audit.add(
                "medium",
                format!("Env var {name} has literal value"),
                "Secret-sounding env var with a plain value. Use valueFrom.secretKeyRef.",
            );
        }
    }
    Ok(())
}
