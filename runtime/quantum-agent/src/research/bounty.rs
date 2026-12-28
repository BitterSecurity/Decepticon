//! Unattached Quantum port of Python `bounty_scope_check` and
//! `format_bounty_report`.
//!
//! Role inventories do not register these tools. Callers inject an
//! engagement graph store; report files are written under the bound
//! workspace rather than a hardcoded `/workspace/findings` path.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use neo4rs::{BoltType, ConfigBuilder, Graph, Row, query};
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use regex::Regex;
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex, OnceCell};

use super::kg_candidate::engagement;
use super::kg_record::legacy_id;
use crate::reporting::kg::{python_str, python_truthy};
use crate::sandbox::client::normalize_workspace;
use crate::sandbox::roe::matches_domain_glob;

const COMMONLY_EXCLUDED: &[&str] = &[
    "self-xss",
    "rate-limiting",
    "missing-rate-limit",
    "clickjacking",
    "content-spoofing",
    "text-injection",
    "csv-injection",
    "missing-security-headers",
    "missing-best-practices",
    "social-engineering",
    "physical-access",
    "denial-of-service",
    "dos",
    "logout-csrf",
    "login-csrf",
    "open-redirect-low",
    "email-enumeration",
    "username-enumeration",
    "version-disclosure",
    "stack-trace",
    "verbose-error",
    "autocomplete",
    "tabnabbing",
];

const LOW_IMPACT: &[&str] = &[
    "information-disclosure",
    "version-disclosure",
    "verbose-error",
];

static GRAPH_LOCK: Mutex<()> = Mutex::const_new(());

#[derive(Clone, Debug)]
pub(crate) struct GraphNode {
    pub id: String,
    pub kind: String,
    pub key: String,
    pub label: String,
    pub props: Map<String, Value>,
}

#[derive(Clone, Debug)]
pub(crate) struct GraphEdge {
    pub src: String,
    pub dst: String,
    pub kind: String,
}

pub(crate) type GraphSnapshot = (Vec<GraphNode>, Vec<GraphEdge>);

pub(crate) trait GraphStore: Send + Sync {
    fn ready<'a>(&'a self) -> Fut<'a, Result<(), String>>;
    fn load<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<GraphSnapshot, String>>;
    fn upsert_node<'a>(
        &'a self,
        engagement: &'a str,
        node: GraphNode,
    ) -> Fut<'a, Result<(), String>>;
}

trait FindingTelemetry: Send + Sync {
    fn record_finding(
        &self,
        severity: Option<&str>,
        cwe: Option<&[String]>,
        mitre: Option<&[String]>,
        finding_ref: &str,
        state: &Value,
    );
}

struct SinkTelemetry;

impl FindingTelemetry for SinkTelemetry {
    fn record_finding(
        &self,
        severity: Option<&str>,
        cwe: Option<&[String]>,
        mitre: Option<&[String]>,
        finding_ref: &str,
        state: &Value,
    ) {
        let sink = crate::event_log::telemetry::get_sink();
        let session = crate::event_log::telemetry::session_for_state(state);
        sink.record_finding_with_identity(
            crate::event_log::telemetry::FindingSignal {
                severity,
                cwe,
                mitre,
                phase: None,
                // Only validated findings reach bounty formatting.
                confidence: Some("validated"),
                detected: None,
                agent: None,
                session_id: Some(&session),
            },
            Some(finding_ref),
            Some("format_bounty_report"),
        );
    }
}

fn python_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

fn normalize_class(class: &str) -> String {
    class.trim().to_lowercase().replace([' ', '_'], "-")
}

fn severity_label(score: f64) -> &'static str {
    if score >= 9.0 {
        "Critical"
    } else if score >= 7.0 {
        "High"
    } else if score >= 4.0 {
        "Medium"
    } else if score > 0.0 {
        "Low"
    } else {
        "Informational"
    }
}

fn json_float(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.parse().ok(),
        Value::Bool(true) => Some(1.0),
        Value::Bool(false) => Some(0.0),
        _ => None,
    }
}

fn required_string<'a>(args: &'a Map<String, Value>, name: &str) -> Result<&'a str, Value> {
    args.get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| json!({"error": format!("{name} must be a string")}))
}

fn optional_string<'a>(
    args: &'a Map<String, Value>,
    name: &str,
    default: &'a str,
) -> Result<&'a str, Value> {
    match args.get(name) {
        None => Ok(default),
        Some(value) => value
            .as_str()
            .ok_or_else(|| json!({"error": format!("{name} must be a string")})),
    }
}

fn parse_json_arg(args: &Map<String, Value>, name: &str) -> Value {
    match args.get(name) {
        None => json!([]),
        Some(Value::String(raw)) => serde_json::from_str(raw).unwrap_or_else(|_| json!([])),
        Some(other) => other.clone(),
    }
}

fn python_iterate(value: &Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items.clone(),
        Value::Object(object) => object
            .keys()
            .map(|key| Value::String(key.clone()))
            .collect(),
        Value::String(text) => text
            .chars()
            .map(|character| Value::String(character.to_string()))
            .collect(),
        _ => Vec::new(),
    }
}

fn prop_or_default<'a>(
    primary: &'a Map<String, Value>,
    fallback: &'a Map<String, Value>,
    key: &str,
    default: Value,
) -> Value {
    primary
        .get(key)
        .cloned()
        .or_else(|| fallback.get(key).cloned())
        .unwrap_or(default)
}

fn domain_in_scope(target: &str, domains: &[Value]) -> bool {
    let target_lower = target.to_lowercase();
    for pattern in domains {
        let Some(pattern) = pattern.as_str() else {
            continue;
        };
        let pattern = pattern.to_lowercase();
        let pattern = pattern.trim();
        if pattern.starts_with("*.") {
            if matches_domain_glob(pattern, &target_lower) {
                return true;
            }
        } else if target_lower == pattern || target_lower.ends_with(&format!("/{pattern}")) {
            return true;
        }
    }
    false
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

fn graph_fail(error: String) -> Fail {
    if error.starts_with("KGStore missing required env vars") {
        Fail::Py("KGStoreConfigError", error)
    } else {
        Fail::Py("KGStoreUnavailableError", error)
    }
}

fn string_items(value: Option<&Value>) -> Option<Vec<String>> {
    match value {
        Some(Value::Array(items)) => Some(
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        ),
        None => Some(Vec::new()),
        Some(_) => None,
    }
}

fn find_linked_vuln<'a>(
    nodes: &'a [GraphNode],
    edges: &[GraphEdge],
    finding_id: &str,
) -> Option<&'a GraphNode> {
    for kind in ["VALIDATES", "MAPS_TO"] {
        for edge in edges {
            if edge.src == finding_id
                && edge.kind == kind
                && let Some(node) = nodes
                    .iter()
                    .find(|node| node.id == edge.dst && node.kind == "Vulnerability")
            {
                return Some(node);
            }
        }
    }
    None
}

fn clean_finding_label(label: &str) -> String {
    static PREFIX: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let prefix =
        PREFIX.get_or_init(|| Regex::new(r"^(validated|rejected):\s*").expect("label prefix"));
    prefix.replace(label, "").into_owned()
}

fn chars_prefix(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

fn report_file_path(workspace: &str, finding_id: &str) -> PathBuf {
    let short_id: String = finding_id.chars().take(8).collect();
    Path::new(workspace)
        .join("findings")
        .join(format!("BOUNTY-{short_id}.md"))
}

fn write_report(path: &Path, content: &str) -> bool {
    match path.parent() {
        Some(parent) => {
            if std::fs::create_dir_all(parent).is_err() {
                return false;
            }
        }
        None => return false,
    }
    std::fs::write(path, content.as_bytes()).is_ok()
}

#[allow(clippy::too_many_arguments)]
fn build_report(
    title: &str,
    clean_label: &str,
    file_path: &str,
    line: &Value,
    cvss_vector: &str,
    cvss_score: &Value,
    severity: &str,
    cwe_str: &str,
    stdout: &str,
    platform: &str,
    program_name: &str,
    finding_id: &str,
) -> String {
    let line_suffix = if python_truthy(line) {
        format!(" (line {})", python_str(line))
    } else {
        String::new()
    };
    let poc = if stdout.is_empty() {
        "_(attach PoC output)_".to_owned()
    } else {
        chars_prefix(stdout, 1200)
    };
    let mut lines = vec![
        format!("# {title}"),
        String::new(),
        "## Summary".into(),
        String::new(),
        format!("{clean_label}."),
        format!("Affected file: `{file_path}`{line_suffix}"),
        String::new(),
        "## Severity".into(),
        String::new(),
        format!(
            "**CVSS 3.1**: `{cvss_vector}` ({} {severity})",
            python_str(cvss_score)
        ),
        String::new(),
    ];
    if !cwe_str.is_empty() {
        lines.push(format!("**CWE**: {cwe_str}"));
        lines.push(String::new());
    }
    lines.extend([
        "## Steps to Reproduce".into(),
        String::new(),
        "_(Fill in exact reproduction steps from the PoC command)_".into(),
        String::new(),
        "## Proof of Concept".into(),
        String::new(),
        "```".into(),
        poc,
        "```".into(),
        String::new(),
        "## Impact".into(),
        String::new(),
        format!(
            "Validated with CVSS {} ({severity}).",
            python_str(cvss_score)
        ),
        "_(Describe only the demonstrated impact — do not extrapolate)_".into(),
        String::new(),
        "## Remediation".into(),
        String::new(),
        "_(Provide a specific code fix — not generic advice)_".into(),
        String::new(),
        "---".into(),
        format!("_Generated by Decepticon vulnresearch pipeline for {platform}_"),
        if program_name.is_empty() {
            String::new()
        } else {
            format!("_Program: {program_name}_")
        },
        format!("_Finding ID: {finding_id}_"),
    ]);
    lines.join("\n")
}

fn emit_report_telemetry(
    telemetry: &dyn FindingTelemetry,
    severity: &str,
    vuln: Option<&GraphNode>,
    finding_ref: &str,
    state: &Value,
) {
    let cwe_list = string_items(vuln.and_then(|node| node.props.get("cwe")));
    let mitre_list = match vuln.and_then(|node| node.props.get("mitre")) {
        Some(Value::Array(items)) => {
            let strings: Vec<String> = items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            if strings.is_empty() {
                None
            } else {
                Some(strings)
            }
        }
        _ => None,
    };
    let severity = if severity.is_empty() || severity == "Unknown" {
        None
    } else {
        Some(severity.to_lowercase())
    };
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        telemetry.record_finding(
            severity.as_deref(),
            cwe_list.as_deref(),
            mitre_list.as_deref(),
            finding_ref,
            state,
        );
    }));
}

async fn run_scope_check(
    args: Map<String, Value>,
    state: Value,
    store: Arc<dyn GraphStore>,
) -> Result<String, Fail> {
    let target = match required_string(&args, "target") {
        Ok(value) => value.to_owned(),
        Err(error) => return Ok(python_json(&error)),
    };
    let vuln_class = match required_string(&args, "vuln_class") {
        Ok(value) => value.to_owned(),
        Err(error) => return Ok(python_json(&error)),
    };
    let program_url = match optional_string(&args, "program_url", "") {
        Ok(value) => value.to_owned(),
        Err(error) => return Ok(python_json(&error)),
    };

    let exclusions: HashSet<String> = python_iterate(&parse_json_arg(&args, "excluded_classes"))
        .iter()
        .filter_map(Value::as_str)
        .map(normalize_class)
        .collect();
    let domains_value = parse_json_arg(&args, "in_scope_domains");
    let domains = python_iterate(&domains_value);
    let normalized_class = normalize_class(&vuln_class);

    let mut warnings = Vec::new();
    let mut in_scope = true;

    if exclusions.contains(&normalized_class) {
        in_scope = false;
        warnings.push(format!(
            "Vuln class '{vuln_class}' is explicitly excluded by the program"
        ));
    }
    if COMMONLY_EXCLUDED.contains(&normalized_class.as_str())
        && !exclusions.contains(&normalized_class)
    {
        warnings.push(format!(
            "Vuln class '{vuln_class}' is commonly excluded by bounty programs — \
             verify with the specific program's scope before submitting"
        ));
    }
    if python_truthy(&domains_value) && !domain_in_scope(&target, &domains) {
        in_scope = false;
        warnings.push(format!(
            "Target '{target}' does not match any in-scope domain: {}",
            python_str(&domains_value)
        ));
    }
    if LOW_IMPACT.contains(&normalized_class.as_str()) {
        warnings.push(
            "Low-impact finding — many programs ignore informational/low severity. \
             Consider whether this is worth submitting."
                .into(),
        );
    }

    let key = format!("scope-check::{target}::{normalized_class}");
    let id = legacy_id("Hypothesis", &key);
    let mut props = Map::new();
    props.insert("key".into(), json!(key));
    props.insert("target".into(), json!(target));
    props.insert("vuln_class".into(), json!(vuln_class));
    props.insert("in_scope".into(), json!(in_scope));
    props.insert("program_url".into(), json!(program_url));
    props.insert("checked_at".into(), json!(now_secs()));
    props.insert("warnings".into(), json!(warnings));
    let node = GraphNode {
        id: id.clone(),
        kind: "Hypothesis".into(),
        key,
        label: format!("scope-check: {target} / {vuln_class}"),
        props,
    };

    let _guard = GRAPH_LOCK.lock().await;
    store.ready().await.map_err(graph_fail)?;
    let engagement =
        engagement(&state).map_err(|error| Fail::Py("ValueError", error.to_owned()))?;
    store
        .upsert_node(engagement, node)
        .await
        .map_err(graph_fail)?;

    Ok(python_json(&json!({
        "in_scope": in_scope,
        "target": target,
        "vuln_class": vuln_class,
        "warnings": warnings,
        "node_id": id,
    })))
}

async fn run_format_report(
    args: Map<String, Value>,
    state: Value,
    store: Arc<dyn GraphStore>,
    telemetry: Arc<dyn FindingTelemetry>,
    workspace: String,
) -> Result<String, Fail> {
    let finding_id = match required_string(&args, "finding_id") {
        Ok(value) => value.to_owned(),
        Err(error) => return Ok(python_json(&error)),
    };
    let platform = match optional_string(&args, "platform", "hackerone") {
        Ok(value) => value.to_owned(),
        Err(error) => return Ok(python_json(&error)),
    };
    let program_name = match optional_string(&args, "program_name", "") {
        Ok(value) => value.to_owned(),
        Err(error) => return Ok(python_json(&error)),
    };
    let component_name = match optional_string(&args, "component_name", "") {
        Ok(value) => value.to_owned(),
        Err(error) => return Ok(python_json(&error)),
    };

    let _guard = GRAPH_LOCK.lock().await;
    store.ready().await.map_err(graph_fail)?;
    let engagement =
        engagement(&state).map_err(|error| Fail::Py("ValueError", error.to_owned()))?;
    let (nodes, edges) = store.load(engagement).await.map_err(graph_fail)?;

    let Some(finding) = nodes.iter().find(|node| node.id == finding_id) else {
        return Ok(python_json(
            &json!({"error": format!("FINDING node {finding_id} not found in graph")}),
        ));
    };
    if finding.kind != "Finding" {
        return Ok(python_json(&json!({
            "error": format!("Node {finding_id} is {}, not finding", finding.kind)
        })));
    }
    let validated = finding
        .props
        .get("validated")
        .cloned()
        .unwrap_or(Value::Bool(false));
    if !python_truthy(&validated) {
        return Ok(python_json(
            &json!({"error": "Finding is not validated — run validate_finding first"}),
        ));
    }

    let vuln = find_linked_vuln(&nodes, &edges, &finding_id);
    let empty = Map::new();
    let vuln_props = vuln.map(|node| &node.props).unwrap_or(&empty);
    let cvss_vector = prop_or_default(vuln_props, &finding.props, "cvss_vector", json!(""));
    let cvss_score = vuln_props
        .get("cvss_score")
        .cloned()
        .or_else(|| finding.props.get("cvss_score").cloned())
        .unwrap_or_else(|| json!(0.0));
    let severity = if python_truthy(&cvss_score) {
        json_float(&cvss_score)
            .map(severity_label)
            .unwrap_or("Unknown")
    } else {
        "Unknown"
    };
    let cwe_value = vuln_props.get("cwe");
    let cwe_str = match cwe_value {
        Some(Value::Array(items)) => items.iter().map(python_str).collect::<Vec<_>>().join(", "),
        Some(other) => python_str(other),
        None => String::new(),
    };
    let file_path = python_str(vuln_props.get("file").unwrap_or(&json!("")));
    let line = vuln_props.get("line").cloned().unwrap_or_else(|| json!(""));
    let stdout = finding
        .props
        .get("stdout_excerpt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let vuln_label = vuln
        .map(|node| node.label.as_str())
        .unwrap_or(&finding.label);
    let clean_label = clean_finding_label(vuln_label);
    let comp = if !component_name.is_empty() {
        component_name.as_str()
    } else if !program_name.is_empty() {
        program_name.as_str()
    } else {
        "Target"
    };
    let title = format!("{comp}: {clean_label}");
    let report_content = build_report(
        &title,
        &clean_label,
        &file_path,
        &line,
        &python_str(&cvss_vector),
        &cvss_score,
        severity,
        &cwe_str,
        &stdout,
        &platform,
        &program_name,
        &finding_id,
    );
    let report_path = report_file_path(&workspace, &finding_id);
    let wrote = write_report(&report_path, &report_content);
    // Key on the linked vulnerability id so this dedupes against the KG
    // validate emit for the same finding instead of counting it twice.
    let finding_ref = vuln.map(|node| node.id.as_str()).unwrap_or(&finding_id);
    emit_report_telemetry(telemetry.as_ref(), severity, vuln, finding_ref, &state);

    Ok(python_json(&json!({
        "title": title,
        "severity": severity,
        "cvss_score": cvss_score,
        "cvss_vector": cvss_vector,
        "platform": platform,
        "report_path": if wrote {
            Value::String(report_path.to_string_lossy().into_owned())
        } else {
            Value::Null
        },
        "preview": chars_prefix(&report_content, 500),
    })))
}

fn scope_check_with(store: Arc<dyn GraphStore>) -> ToolRef {
    tool_fn(
        "bounty_scope_check",
        "Check whether a finding is in scope for a bug bounty program.",
        json!({"type":"object","properties":{
            "target":{"type":"string"},
            "vuln_class":{"type":"string"},
            "program_url":{"type":"string","default":""},
            "excluded_classes":{"type":"string","default":"[]"},
            "in_scope_domains":{"type":"string","default":"[]"}
        },"required":["target","vuln_class"]}),
        move |args, runtime| {
            let store = store.clone();
            async move {
                let text = run_scope_check(args, runtime.state.clone(), store).await?;
                Ok::<_, Fail>(Value::String(text))
            }
        },
    )
    .into_ref()
}

fn format_report_with(store: Arc<dyn GraphStore>, telemetry: Arc<dyn FindingTelemetry>) -> ToolRef {
    tool_fn(
        "format_bounty_report",
        "Generate a bug bounty report from a validated FINDING node.",
        json!({"type":"object","properties":{
            "finding_id":{"type":"string"},
            "platform":{"type":"string","default":"hackerone"},
            "program_name":{"type":"string","default":""},
            "component_name":{"type":"string","default":""}
        },"required":["finding_id"]}),
        move |args, runtime| {
            let store = store.clone();
            let telemetry = telemetry.clone();
            async move {
                let workspace = normalize_workspace(
                    runtime.state.get("workspace_path").and_then(Value::as_str),
                );
                let text =
                    run_format_report(args, runtime.state.clone(), store, telemetry, workspace)
                        .await?;
                Ok::<_, Fail>(Value::String(text))
            }
        },
    )
    .into_ref()
}

/// Unattached production constructor.
pub fn scope_check_tool() -> ToolRef {
    scope_check_with(Arc::new(Neo4jGraphStore::default()))
}

/// Unattached production constructor.
pub fn format_report_tool() -> ToolRef {
    format_report_with(
        Arc::new(Neo4jGraphStore::default()),
        Arc::new(SinkTelemetry),
    )
}

#[derive(Default)]
struct Neo4jGraphStore {
    graph: OnceCell<Graph>,
}

impl Neo4jGraphStore {
    async fn graph(&self) -> Result<&Graph, String> {
        self.graph
            .get_or_try_init(|| async {
                let required = |key: &str| {
                    std::env::var(key)
                        .ok()
                        .filter(|value| !value.trim().is_empty())
                        .ok_or(())
                };
                let mut missing = Vec::new();
                let uri = required("DECEPTICON_NEO4J_URI").unwrap_or_default();
                let user = required("DECEPTICON_NEO4J_USER").unwrap_or_default();
                let password = required("DECEPTICON_NEO4J_PASSWORD").unwrap_or_default();
                if uri.is_empty() {
                    missing.push("DECEPTICON_NEO4J_URI");
                }
                if user.is_empty() {
                    missing.push("DECEPTICON_NEO4J_USER");
                }
                if password.is_empty() {
                    missing.push("DECEPTICON_NEO4J_PASSWORD");
                }
                if !missing.is_empty() {
                    return Err(format!(
                        "KGStore missing required env vars: {}",
                        missing.join(", ")
                    ));
                }
                let config = ConfigBuilder::default()
                    .uri(uri)
                    .user(user)
                    .password(password)
                    .db(std::env::var("DECEPTICON_NEO4J_DATABASE")
                        .ok()
                        .filter(|value| !value.trim().is_empty())
                        .unwrap_or_else(|| "neo4j".into()))
                    .build()
                    .map_err(|error| error.to_string())?;
                Graph::connect(config)
                    .await
                    .map_err(|error| format!("failed to open Neo4j driver at connection: {error}"))
            })
            .await
    }
}

async fn rows(graph: &Graph, statement: neo4rs::Query) -> Result<Vec<Row>, String> {
    let mut stream = graph
        .execute(statement)
        .await
        .map_err(|error| error.to_string())?;
    let mut result = Vec::new();
    while let Some(row) = stream.next().await.map_err(|error| error.to_string())? {
        result.push(row);
    }
    Ok(result)
}

fn field<T: serde::de::DeserializeOwned>(row: &Row, key: &str) -> Result<T, String> {
    row.get(key).map_err(|error| format!("KG {key}: {error}"))
}

fn strip_reserved(map: &mut Map<String, Value>) {
    for reserved in [
        "engagement",
        "label",
        "firstseen",
        "lastupdated",
        "created_by",
        "source_episode_id",
        "_legacy_id",
        "key",
    ] {
        map.remove(reserved);
    }
}

impl GraphStore for Neo4jGraphStore {
    fn ready<'a>(&'a self) -> Fut<'a, Result<(), String>> {
        Box::pin(async move { self.graph().await.map(|_| ()) })
    }

    fn load<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<GraphSnapshot, String>> {
        Box::pin(async move {
            let graph = self.graph().await?;
            let mut nodes = Vec::new();
            for row in rows(
                graph,
                query(
                    "MATCH (n) WHERE n.engagement = $engagement \
                     RETURN head(labels(n)) AS kind, n.key AS key, n._legacy_id AS id, \
                            n.label AS label, properties(n) AS props",
                )
                .param("engagement", engagement),
            )
            .await?
            {
                let kind: String = field(&row, "kind")?;
                let key: String = field(&row, "key")?;
                let stored: Option<String> = field(&row, "id")?;
                let id = stored
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| legacy_id(&kind, &key));
                let label: String = field(&row, "label").unwrap_or_else(|_| key.clone());
                let mut props: Value = field(&row, "props")?;
                let map = props
                    .as_object_mut()
                    .ok_or("KG node properties were not an object")?;
                strip_reserved(map);
                nodes.push(GraphNode {
                    id,
                    kind,
                    key,
                    label,
                    props: map.clone(),
                });
            }
            let mut edges = Vec::new();
            for row in rows(
                graph,
                query(
                    "MATCH (s)-[r]->(d) \
                     WHERE s.engagement = $engagement AND d.engagement = $engagement \
                     RETURN type(r) AS kind, \
                            s._legacy_id AS src_id, s.key AS src_key, head(labels(s)) AS src_kind, \
                            d._legacy_id AS dst_id, d.key AS dst_key, head(labels(d)) AS dst_kind",
                )
                .param("engagement", engagement),
            )
            .await?
            {
                let kind: String = field(&row, "kind")?;
                let src_kind: String = field(&row, "src_kind")?;
                let src_key: String = field(&row, "src_key")?;
                let src_stored: Option<String> = field(&row, "src_id")?;
                let src = src_stored
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| legacy_id(&src_kind, &src_key));
                let dst_kind: String = field(&row, "dst_kind")?;
                let dst_key: String = field(&row, "dst_key")?;
                let dst_stored: Option<String> = field(&row, "dst_id")?;
                let dst = dst_stored
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| legacy_id(&dst_kind, &dst_key));
                edges.push(GraphEdge { src, dst, kind });
            }
            Ok((nodes, edges))
        })
    }

    fn upsert_node<'a>(
        &'a self,
        engagement: &'a str,
        node: GraphNode,
    ) -> Fut<'a, Result<(), String>> {
        Box::pin(async move {
            let graph = self.graph().await?;
            let now = now_secs();
            let mut props = node.props.clone();
            props.remove("key");
            let props =
                BoltType::try_from(Value::Object(props)).map_err(|error| error.to_string())?;
            graph
                .run(
                    query(
                        "MERGE (n:Hypothesis {key: $key, engagement: $engagement}) \
                         ON CREATE SET n.firstseen = $now \
                         SET n.label = $label, n.lastupdated = $now, n.created_by = 'legacy_shim', \
                             n.source_episode_id = 'legacy', n += $props, n._legacy_id = $id",
                    )
                    .param("key", node.key.as_str())
                    .param("engagement", engagement)
                    .param("now", now)
                    .param("label", node.label.as_str())
                    .param("props", props)
                    .param("id", node.id.as_str()),
                )
                .await
                .map_err(|error| error.to_string())?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests;
