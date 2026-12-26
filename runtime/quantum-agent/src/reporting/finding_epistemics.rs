//! Finding epistemics tools: evidence, counterevidence, and CVSS from metrics.
//!
//! Ports Python `finding_epistemics.py`. Agents file findings under
//! `findings/vuln-NNNN.json`. Scores come from the 8-metric CVSS helper.

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use regex::Regex;
use serde_json::{Map, Value, json};

const UNBOUND: &str = "no engagement workspace is bound to this tool call; the run state carries workspace_path and EngagementContextMiddleware binds it per call";
const CREATE_DOC: &str = "File a vulnerability finding with full evidence discipline.\n\nWHEN TO USE: When you have confirmed a vulnerability with proof.\nEvery finding requires evidence, counterevidence, and CVSS metrics.\n\nArgs:\n    title: Concise vulnerability title\n    description: Full description with reproduction steps\n    finding_class: 'dynamic' or 'dependency_cve'\n    severity_metrics_json: JSON object with CVSS 3.1 metrics: {\"AV\": \"N\", \"AC\": \"L\", \"PR\": \"N\", \"UI\": \"N\", \"S\": \"U\", \"C\": \"H\", \"I\": \"H\", \"A\": \"H\"}\n    evidence: Proof this vulnerability exists\n    assumptions: What you assumed during testing\n    counterevidence: Strongest case AGAINST this finding being real/severe\n    confidence: high, medium, or low\n    confidence_rationale: REQUIRED when confidence is not 'high'\n    severity_change_conditions: What would raise or lower the severity\n    poc_script: Proof-of-concept script code\n    cve_ids: Comma-separated CVE IDs (e.g. \"CVE-2024-1234\")\n    cwe_ids: Comma-separated CWE IDs (e.g. \"CWE-79\")\n    fix_effort: Estimated fix effort (trivial/low/medium/high/critical)\n    code_locations_json: JSON array of {file, start_line, end_line, snippet, fix_before, fix_after}\n    http_exchange_ids: Comma-separated Caido proxy exchange IDs\n    agent_name: Filing agent";
const UPDATE_DOC: &str = "Update an existing finding. Appends to update_history.\n\nArgs:\n    finding_id: The finding ID (e.g. vuln-0001)\n    updates_json: JSON object of fields to update\n    reason: Why this update is being made";
const DELETE_DOC: &str = "Withdraw a finding with a tombstone record.\n\nArgs:\n    finding_id: The finding ID\n    reason: Why this finding is being withdrawn";
const LIST_DOC: &str = "List all filed findings with optional filtering.";
const GET_DOC: &str = "Get the full details of a specific finding.";

static LOCK: Mutex<()> = Mutex::new(());
static CVE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^CVE-\d{4}-\d{4,}\n?$").expect("cve regex"));
static CWE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^CWE-\d+\n?$").expect("cwe regex"));

thread_local! {
    static CLOCK: Cell<Option<f64>> = const { Cell::new(None) };
}

#[derive(Debug, Clone, PartialEq)]
pub struct EpistemicsError {
    pub kind: &'static str,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct CreateFinding<'a> {
    pub title: &'a str,
    pub description: &'a str,
    pub finding_class: &'a str,
    pub severity_metrics_json: &'a str,
    pub evidence: &'a str,
    pub assumptions: &'a str,
    pub counterevidence: &'a str,
    pub confidence: &'a str,
    pub confidence_rationale: &'a str,
    pub severity_change_conditions: &'a str,
    pub poc_script: &'a str,
    pub cve_ids: &'a str,
    pub cwe_ids: &'a str,
    pub fix_effort: &'a str,
    pub code_locations_json: &'a str,
    pub http_exchange_ids: &'a str,
    pub agent_name: &'a str,
}

#[derive(Debug, Clone)]
enum Json {
    Null,
    Bool(bool),
    Int(String),
    Float(f64),
    NaN,
    Inf,
    NegInf,
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn get<'a>(&'a self, key: &str) -> Option<&'a Json> {
        match self {
            Json::Object(fields) => fields
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    fn type_name(&self) -> &'static str {
        match self {
            Json::Null => "NoneType",
            Json::Bool(_) => "bool",
            Json::Int(_) => "int",
            Json::Float(_) | Json::NaN | Json::Inf | Json::NegInf => "float",
            Json::String(_) => "str",
            Json::Array(_) => "list",
            Json::Object(_) => "dict",
        }
    }

    /// Convert to a serde value for callers that analyse parsed JSON.
    /// Non-finite floats (`NaN`/`Infinity`/`-Infinity`, which Python's
    /// `json.loads` accepts but serde cannot represent) map to `null`.
    pub(crate) fn to_value(&self) -> Value {
        match self {
            Json::Null | Json::NaN | Json::Inf | Json::NegInf => Value::Null,
            Json::Bool(flag) => Value::Bool(*flag),
            Json::Int(digits) => digits
                .parse::<i64>()
                .map(Value::from)
                .or_else(|_| digits.parse::<f64>().map(Value::from))
                .unwrap_or(Value::Null),
            Json::Float(number) => {
                serde_json::Number::from_f64(*number).map_or(Value::Null, Value::Number)
            }
            Json::String(text) => Value::String(text.clone()),
            Json::Array(items) => Value::Array(items.iter().map(Json::to_value).collect()),
            Json::Object(fields) => Value::Object(
                fields
                    .iter()
                    .map(|(key, value)| (key.clone(), value.to_value()))
                    .collect(),
            ),
        }
    }
}

/// Parse `text` as Python's `json.loads` does, returning a serde value or the
/// exact `JSONDecodeError` message string Python would raise. Shared with the
/// ADCS tool, which embeds that message verbatim.
pub(crate) fn parse_python_json(text: &str) -> Result<Value, String> {
    parse_json(text).map(|value| value.to_value())
}

pub fn create_finding(
    workspace: &Path,
    input: CreateFinding<'_>,
) -> Result<String, EpistemicsError> {
    Ok(dump_tool(&create_finding_value(workspace, input)?))
}

pub fn update_finding(
    workspace: &Path,
    finding_id: &str,
    updates_json: &str,
    reason: &str,
    agent_name: &str,
) -> Result<String, EpistemicsError> {
    Ok(dump_tool(&update_finding_value(
        workspace,
        finding_id,
        updates_json,
        reason,
        agent_name,
    )?))
}

pub fn delete_finding(
    workspace: &Path,
    finding_id: &str,
    reason: &str,
    agent_name: &str,
) -> Result<String, EpistemicsError> {
    Ok(dump_tool(&delete_finding_value(
        workspace, finding_id, reason, agent_name,
    )?))
}

pub fn list_findings(
    workspace: &Path,
    severity: &str,
    finding_class: &str,
    search: &str,
) -> Result<String, EpistemicsError> {
    Ok(dump_tool(&list_findings_value(
        workspace,
        severity,
        finding_class,
        search,
    )?))
}

pub fn get_finding(workspace: &Path, finding_id: &str) -> Result<String, EpistemicsError> {
    let path = finding_file(workspace, finding_id);
    if !path.exists() {
        return Ok(dump_tool(&object(vec![(
            "error",
            Json::String(format!("finding not found: {finding_id}")),
        )])));
    }
    read_text(&path)
}

pub fn tools() -> Vec<ToolRef> {
    vec![
        create_finding_tool(),
        update_finding_tool(),
        delete_finding_tool(),
        list_findings_tool(),
        get_finding_tool(),
    ]
}

fn create_finding_tool() -> ToolRef {
    tool_fn(
        "create_finding",
        CREATE_DOC,
        json!({
            "type": "object",
            "properties": {
                "title": {"type": "string"},
                "description": {"type": "string"},
                "finding_class": {"type": "string"},
                "severity_metrics_json": {"type": "string"},
                "evidence": {"type": "string"},
                "assumptions": {"type": "string"},
                "counterevidence": {"type": "string"},
                "confidence": {"type": "string"},
                "confidence_rationale": {"type": "string", "default": ""},
                "severity_change_conditions": {"type": "string", "default": ""},
                "poc_script": {"type": "string", "default": ""},
                "cve_ids": {"type": "string", "default": ""},
                "cwe_ids": {"type": "string", "default": ""},
                "fix_effort": {"type": "string", "default": ""},
                "code_locations_json": {"type": "string", "default": "[]"},
                "http_exchange_ids": {"type": "string", "default": ""},
                "agent_name": {"type": "string", "default": ""}
            },
            "required": [
                "title",
                "description",
                "finding_class",
                "severity_metrics_json",
                "evidence",
                "assumptions",
                "counterevidence",
                "confidence"
            ]
        }),
        |args, runtime: ToolRuntime| async move {
            let Some(workspace) = bound_workspace(&runtime.state) else {
                return Ok::<_, Fail>(Value::String(unbound_json()));
            };
            let input = CreateFinding {
                title: required_str(&args, "create_finding", "title")?,
                description: required_str(&args, "create_finding", "description")?,
                finding_class: required_str(&args, "create_finding", "finding_class")?,
                severity_metrics_json: required_str(
                    &args,
                    "create_finding",
                    "severity_metrics_json",
                )?,
                evidence: required_str(&args, "create_finding", "evidence")?,
                assumptions: required_str(&args, "create_finding", "assumptions")?,
                counterevidence: required_str(&args, "create_finding", "counterevidence")?,
                confidence: required_str(&args, "create_finding", "confidence")?,
                confidence_rationale: optional_str(
                    &args,
                    "create_finding",
                    "confidence_rationale",
                    "",
                )?,
                severity_change_conditions: optional_str(
                    &args,
                    "create_finding",
                    "severity_change_conditions",
                    "",
                )?,
                poc_script: optional_str(&args, "create_finding", "poc_script", "")?,
                cve_ids: optional_str(&args, "create_finding", "cve_ids", "")?,
                cwe_ids: optional_str(&args, "create_finding", "cwe_ids", "")?,
                fix_effort: optional_str(&args, "create_finding", "fix_effort", "")?,
                code_locations_json: optional_str(
                    &args,
                    "create_finding",
                    "code_locations_json",
                    "[]",
                )?,
                http_exchange_ids: optional_str(&args, "create_finding", "http_exchange_ids", "")?,
                agent_name: optional_str(&args, "create_finding", "agent_name", "")?,
            };
            match create_finding(workspace, input) {
                Ok(payload) => Ok(Value::String(payload)),
                Err(error) => Err(Fail::Py(error.kind, error.message)),
            }
        },
    )
    .into_ref()
}

fn update_finding_tool() -> ToolRef {
    tool_fn(
        "update_finding",
        UPDATE_DOC,
        json!({
            "type": "object",
            "properties": {
                "finding_id": {"type": "string"},
                "updates_json": {"type": "string"},
                "reason": {"type": "string"},
                "agent_name": {"type": "string", "default": ""}
            },
            "required": ["finding_id", "updates_json", "reason"]
        }),
        |args, runtime: ToolRuntime| async move {
            let Some(workspace) = bound_workspace(&runtime.state) else {
                return Ok::<_, Fail>(Value::String(unbound_json()));
            };
            let finding_id = required_str(&args, "update_finding", "finding_id")?;
            let updates_json = required_str(&args, "update_finding", "updates_json")?;
            let reason = required_str(&args, "update_finding", "reason")?;
            let agent_name = optional_str(&args, "update_finding", "agent_name", "")?;
            match update_finding(workspace, finding_id, updates_json, reason, agent_name) {
                Ok(payload) => Ok(Value::String(payload)),
                Err(error) => Err(Fail::Py(error.kind, error.message)),
            }
        },
    )
    .into_ref()
}

fn delete_finding_tool() -> ToolRef {
    tool_fn(
        "delete_finding",
        DELETE_DOC,
        json!({
            "type": "object",
            "properties": {
                "finding_id": {"type": "string"},
                "reason": {"type": "string"},
                "agent_name": {"type": "string", "default": ""}
            },
            "required": ["finding_id", "reason"]
        }),
        |args, runtime: ToolRuntime| async move {
            let Some(workspace) = bound_workspace(&runtime.state) else {
                return Ok::<_, Fail>(Value::String(unbound_json()));
            };
            let finding_id = required_str(&args, "delete_finding", "finding_id")?;
            let reason = required_str(&args, "delete_finding", "reason")?;
            let agent_name = optional_str(&args, "delete_finding", "agent_name", "")?;
            match delete_finding(workspace, finding_id, reason, agent_name) {
                Ok(payload) => Ok(Value::String(payload)),
                Err(error) => Err(Fail::Py(error.kind, error.message)),
            }
        },
    )
    .into_ref()
}

fn list_findings_tool() -> ToolRef {
    tool_fn(
        "list_findings",
        LIST_DOC,
        json!({
            "type": "object",
            "properties": {
                "severity": {"type": "string", "default": ""},
                "finding_class": {"type": "string", "default": ""},
                "search": {"type": "string", "default": ""}
            }
        }),
        |args, runtime: ToolRuntime| async move {
            let Some(workspace) = bound_workspace(&runtime.state) else {
                return Ok::<_, Fail>(Value::String(unbound_json()));
            };
            let severity = optional_str(&args, "list_findings", "severity", "")?;
            let finding_class = optional_str(&args, "list_findings", "finding_class", "")?;
            let search = optional_str(&args, "list_findings", "search", "")?;
            match list_findings(workspace, severity, finding_class, search) {
                Ok(payload) => Ok(Value::String(payload)),
                Err(error) => Err(Fail::Py(error.kind, error.message)),
            }
        },
    )
    .into_ref()
}

fn get_finding_tool() -> ToolRef {
    tool_fn(
        "get_finding",
        GET_DOC,
        json!({
            "type": "object",
            "properties": {
                "finding_id": {"type": "string"}
            },
            "required": ["finding_id"]
        }),
        |args, runtime: ToolRuntime| async move {
            let Some(workspace) = bound_workspace(&runtime.state) else {
                return Ok::<_, Fail>(Value::String(unbound_json()));
            };
            let finding_id = required_str(&args, "get_finding", "finding_id")?;
            match get_finding(workspace, finding_id) {
                Ok(payload) => Ok(Value::String(payload)),
                Err(error) => Err(Fail::Py(error.kind, error.message)),
            }
        },
    )
    .into_ref()
}

fn bound_workspace(state: &Value) -> Option<&Path> {
    state
        .get("workspace_path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
        .map(Path::new)
}

fn unbound_json() -> String {
    dump_tool(&object(vec![("error", Json::String(UNBOUND.into()))]))
}

fn required_str<'a>(args: &'a Map<String, Value>, tool: &str, name: &str) -> Result<&'a str, Fail> {
    match args.get(name) {
        Some(Value::String(value)) => Ok(value),
        Some(value) => Err(string_type_error(tool, name, value)),
        None => Err(missing_error(tool, name, args)),
    }
}

fn optional_str<'a>(
    args: &'a Map<String, Value>,
    tool: &str,
    name: &str,
    default: &'a str,
) -> Result<&'a str, Fail> {
    match args.get(name) {
        None => Ok(default),
        Some(Value::String(value)) => Ok(value),
        Some(value) => Err(string_type_error(tool, name, value)),
    }
}

fn missing_error(tool: &str, name: &str, args: &Map<String, Value>) -> Fail {
    Fail::Py(
        "ValidationError",
        format!(
            "1 validation error for {tool}\n{name}\n  Field required [type=missing, input_value={}, input_type=dict]",
            pydantic_dict(args)
        ),
    )
}

fn string_type_error(tool: &str, name: &str, value: &Value) -> Fail {
    Fail::Py(
        "ValidationError",
        format!(
            "1 validation error for {tool}\n{name}\n  Input should be a valid string [type=string_type, input_value={}, input_type={}]",
            fail_input(value),
            fail_type(value)
        ),
    )
}

fn pydantic_dict(args: &Map<String, Value>) -> String {
    if args.is_empty() {
        return "{}".into();
    }
    let mut parts = Vec::new();
    for (key, value) in args {
        parts.push(format!("'{key}': {}", fail_input(value)));
    }
    format!("{{{}}}", parts.join(", "))
}

fn fail_input(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => format!("'{text}'"),
        other => other.to_string(),
    }
}

fn fail_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.as_i64().is_some() || number.as_u64().is_some() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn create_finding_value(
    workspace: &Path,
    input: CreateFinding<'_>,
) -> Result<Json, EpistemicsError> {
    if !matches!(input.finding_class, "dynamic" | "dependency_cve") {
        return Ok(object(vec![
            (
                "error",
                Json::String(format!("invalid finding_class: {}", input.finding_class)),
            ),
            (
                "valid",
                Json::Array(vec![
                    Json::String("dynamic".into()),
                    Json::String("dependency_cve".into()),
                ]),
            ),
        ]));
    }
    if !matches!(input.confidence, "high" | "medium" | "low") {
        return Ok(error_json(format!(
            "invalid confidence: {}",
            input.confidence
        )));
    }
    if input.confidence != "high" && python_strip(input.confidence_rationale).is_empty() {
        return Ok(error_json(
            "confidence_rationale REQUIRED when confidence is not 'high'".into(),
        ));
    }
    let metrics = match parse_json(input.severity_metrics_json) {
        Ok(value) => value,
        Err(_) => return Ok(error_json("invalid severity_metrics_json".into())),
    };
    let cvss = compute_cvss_score(&metrics)?;
    if let Some(error) = cvss.get("error") {
        return Ok(error_json(format!(
            "CVSS computation failed: {}",
            python_str(error)
        )));
    }
    for (field_name, field_val) in [
        ("evidence", input.evidence),
        ("counterevidence", input.counterevidence),
    ] {
        if python_strip(field_val).is_empty() {
            return Ok(error_json(format!("{field_name} is required")));
        }
    }
    let cve_list = split_ids(input.cve_ids);
    for cve in &cve_list {
        if !CVE_RE.is_match(cve) {
            return Ok(error_json(format!("invalid CVE format: {cve}")));
        }
    }
    let cwe_list = split_ids(input.cwe_ids);
    for cwe in &cwe_list {
        if !CWE_RE.is_match(cwe) {
            return Ok(error_json(format!("invalid CWE format: {cwe}")));
        }
    }
    let code_locs = if python_strip(input.code_locations_json).is_empty() {
        Json::Array(Vec::new())
    } else {
        parse_json(input.code_locations_json).unwrap_or_else(|_| Json::Array(Vec::new()))
    };
    probe_fix_after(&code_locs)?;

    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = findings_dir(workspace);
    mkdir_findings(&dir)?;
    let finding_num = glob_vuln_json(&dir).len() + 1;
    let finding_id = format!("vuln-{finding_num:04}");
    let severity = cvss
        .get("severity")
        .cloned()
        .unwrap_or(Json::String("none".into()));
    let score = cvss.get("score").cloned().unwrap_or(Json::Float(0.0));
    let vector = cvss
        .get("vector")
        .cloned()
        .unwrap_or(Json::String(String::new()));
    let finding = object(vec![
        ("id", Json::String(finding_id.clone())),
        ("title", Json::String(input.title.into())),
        ("description", Json::String(input.description.into())),
        ("finding_class", Json::String(input.finding_class.into())),
        ("cvss", cvss),
        ("severity", severity.clone()),
        ("evidence", Json::String(input.evidence.into())),
        ("assumptions", Json::String(input.assumptions.into())),
        (
            "counterevidence",
            Json::String(input.counterevidence.into()),
        ),
        ("confidence", Json::String(input.confidence.into())),
        (
            "confidence_rationale",
            Json::String(input.confidence_rationale.into()),
        ),
        (
            "severity_change_conditions",
            Json::String(input.severity_change_conditions.into()),
        ),
        ("poc_script", Json::String(input.poc_script.into())),
        (
            "cve_ids",
            Json::Array(cve_list.into_iter().map(Json::String).collect()),
        ),
        (
            "cwe_ids",
            Json::Array(cwe_list.into_iter().map(Json::String).collect()),
        ),
        ("fix_effort", Json::String(input.fix_effort.into())),
        ("code_locations", code_locs),
        (
            "http_exchange_ids",
            Json::Array(
                split_ids(input.http_exchange_ids)
                    .into_iter()
                    .map(Json::String)
                    .collect(),
            ),
        ),
        ("agent", Json::String(input.agent_name.into())),
        ("created_at", Json::Float(now_seconds())),
        ("update_history", Json::Array(Vec::new())),
    ]);
    write_finding(&dir.join(format!("{finding_id}.json")), &finding)?;
    Ok(object(vec![
        ("filed", Json::Bool(true)),
        ("id", Json::String(finding_id)),
        ("severity", severity),
        ("cvss_score", score),
        ("vector", vector),
    ]))
}

fn update_finding_value(
    workspace: &Path,
    finding_id: &str,
    updates_json: &str,
    reason: &str,
    agent_name: &str,
) -> Result<Json, EpistemicsError> {
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = finding_file(workspace, finding_id);
    if !path.exists() {
        return Ok(error_json(format!("finding not found: {finding_id}")));
    }
    let mut finding = parse_json(&read_text(&path)?).map_err(json_decode_error)?;
    let mut updates = match parse_json(updates_json) {
        Ok(value) => value,
        Err(_) => return Ok(error_json("invalid updates_json".into())),
    };
    let changed_fields = json_keys(&updates)?;
    let previous_values = previous_values(&finding, &updates)?;
    let history_entry = object(vec![
        ("agent", Json::String(agent_name.into())),
        ("reason", Json::String(reason.into())),
        ("updated_at", Json::Float(now_seconds())),
        (
            "changed_fields",
            Json::Array(changed_fields.into_iter().map(Json::String).collect()),
        ),
        ("previous_values", previous_values),
    ]);
    append_history(&mut finding, history_entry)?;
    if updates.contains_key("severity_metrics") {
        let metrics = updates
            .get("severity_metrics")
            .cloned()
            .unwrap_or(Json::Null);
        let cvss = compute_cvss_score(&metrics)?;
        if cvss.get("error").is_none() {
            set_field(&mut finding, "cvss", cvss.clone())?;
            let severity = cvss
                .get("severity")
                .cloned()
                .unwrap_or(Json::String("none".into()));
            set_field(&mut finding, "severity", severity)?;
        }
        delete_key(&mut updates, "severity_metrics")?;
    }
    update_object(&mut finding, &updates)?;
    write_finding(&path, &finding)?;
    Ok(object(vec![
        ("updated", Json::Bool(true)),
        ("id", Json::String(finding_id.into())),
    ]))
}

fn delete_finding_value(
    workspace: &Path,
    finding_id: &str,
    reason: &str,
    agent_name: &str,
) -> Result<Json, EpistemicsError> {
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = finding_file(workspace, finding_id);
    if !path.exists() {
        return Ok(error_json(format!("finding not found: {finding_id}")));
    }
    let finding = parse_json(&read_text(&path)?).map_err(json_decode_error)?;
    let tombstone = object(vec![
        ("id", Json::String(finding_id.into())),
        ("deleted", Json::Bool(true)),
        ("deleted_by", Json::String(agent_name.into())),
        ("deleted_at", Json::Float(now_seconds())),
        ("reason", Json::String(reason.into())),
        (
            "original_title",
            finding_get(&finding, "title")?
                .cloned()
                .unwrap_or(Json::Null),
        ),
        (
            "original_severity",
            finding_get(&finding, "severity")?
                .cloned()
                .unwrap_or(Json::Null),
        ),
    ]);
    write_finding(&path, &tombstone)?;
    Ok(object(vec![
        ("deleted", Json::Bool(true)),
        ("id", Json::String(finding_id.into())),
        ("tombstone", tombstone),
    ]))
}

fn list_findings_value(
    workspace: &Path,
    severity: &str,
    finding_class: &str,
    search: &str,
) -> Result<Json, EpistemicsError> {
    let findings = load_findings(workspace)?;
    let mut active = Vec::new();
    for finding in &findings {
        if !python_truthy_deleted(finding)? {
            active.push(finding);
        }
    }
    if !severity.is_empty() {
        let wanted = severity.to_lowercase();
        let mut filtered = Vec::new();
        for finding in active {
            if json_eq_str(finding_get(finding, "severity")?, &wanted) {
                filtered.push(finding);
            }
        }
        active = filtered;
    }
    if !finding_class.is_empty() {
        let mut filtered = Vec::new();
        for finding in active {
            if json_eq_str(finding_get(finding, "finding_class")?, finding_class) {
                filtered.push(finding);
            }
        }
        active = filtered;
    }
    if !search.is_empty() {
        let needle = search.to_lowercase();
        let mut filtered = Vec::new();
        for finding in active {
            if search_hit(finding, &needle)? {
                filtered.push(finding);
            }
        }
        active = filtered;
    }

    let mut counts = Counts::default();
    for finding in &findings {
        if python_truthy_deleted(finding)? {
            continue;
        }
        let sev = match finding_get(finding, "severity")? {
            Some(value) => value.clone(),
            None => Json::String("unknown".into()),
        };
        counts.add(sev)?;
    }

    let mut rows = Vec::new();
    for finding in active {
        let id = finding_require(finding, "id")?;
        let title = finding_require(finding, "title")?;
        let cvss_score = match finding_get(finding, "cvss")? {
            None => Json::Null,
            Some(cvss) => finding_get(cvss, "score")?.cloned().unwrap_or(Json::Null),
        };
        rows.push(object(vec![
            ("id", id),
            ("title", title),
            (
                "severity",
                finding_get(finding, "severity")?
                    .cloned()
                    .unwrap_or(Json::Null),
            ),
            ("cvss_score", cvss_score),
            (
                "confidence",
                finding_get(finding, "confidence")?
                    .cloned()
                    .unwrap_or(Json::Null),
            ),
            (
                "finding_class",
                finding_get(finding, "finding_class")?
                    .cloned()
                    .unwrap_or(Json::Null),
            ),
            (
                "cve_ids",
                finding_get(finding, "cve_ids")?
                    .cloned()
                    .unwrap_or(Json::Array(Vec::new())),
            ),
        ]));
    }
    Ok(object(vec![
        ("total", Json::Int(rows.len().to_string())),
        ("severity_counts", counts.dump_object()),
        ("findings", Json::Array(rows)),
    ]))
}

fn compute_cvss_score(metrics: &Json) -> Result<Json, EpistemicsError> {
    match compute_cvss_inner(metrics) {
        Ok(value) => Ok(value),
        Err(error) if error.kind == "KeyError" => Ok(error_json(format!(
            "invalid metric value: {}",
            error.message
        ))),
        Err(error) => Err(error),
    }
}

fn compute_cvss_inner(metrics: &Json) -> Result<Json, EpistemicsError> {
    let lookup = |table: &[(&str, f64)], key: &str| -> Result<f64, EpistemicsError> {
        let value = subscript(metrics, key)?;
        metric_weight(table, value)
    };
    let av = lookup(&[("N", 0.85), ("A", 0.62), ("L", 0.55), ("P", 0.20)], "AV")?;
    let ac = lookup(&[("L", 0.77), ("H", 0.44)], "AC")?;
    let scope_changed = metric_flag(&[("U", false), ("C", true)], subscript(metrics, "S")?)?;
    let pr = if scope_changed {
        lookup(&[("N", 0.85), ("L", 0.68), ("H", 0.50)], "PR")?
    } else {
        lookup(&[("N", 0.85), ("L", 0.62), ("H", 0.27)], "PR")?
    };
    let ui = lookup(&[("N", 0.85), ("R", 0.62)], "UI")?;
    let c = lookup(&[("H", 0.56), ("L", 0.22), ("N", 0.0)], "C")?;
    let i = lookup(&[("H", 0.56), ("L", 0.22), ("N", 0.0)], "I")?;
    let a = lookup(&[("H", 0.56), ("L", 0.22), ("N", 0.0)], "A")?;

    let iss = 1.0 - ((1.0 - c) * (1.0 - i) * (1.0 - a));
    if iss <= 0.0 {
        return cvss_ok(0.0, "none", metrics);
    }
    let exploitability = 8.22 * av * ac * pr * ui;
    let impact = if scope_changed {
        7.52 * (iss - 0.029) - 3.25 * (iss - 0.02).powi(15)
    } else {
        6.42 * iss
    };
    let mut base_score = if impact <= 0.0 {
        0.0
    } else if scope_changed {
        (1.08 * (impact + exploitability)).min(10.0)
    } else {
        (impact + exploitability).min(10.0)
    };
    base_score = (base_score * 10.0).ceil() / 10.0;
    let severity = if base_score == 0.0 {
        "none"
    } else if base_score < 4.0 {
        "low"
    } else if base_score < 7.0 {
        "medium"
    } else if base_score < 9.0 {
        "high"
    } else {
        "critical"
    };
    cvss_ok(base_score, severity, metrics)
}

fn cvss_ok(score: f64, severity: &str, metrics: &Json) -> Result<Json, EpistemicsError> {
    Ok(object(vec![
        ("score", Json::Float(score)),
        ("severity", Json::String(severity.into())),
        ("vector", Json::String(build_vector(metrics)?)),
    ]))
}

fn build_vector(metrics: &Json) -> Result<String, EpistemicsError> {
    Ok(format!(
        "CVSS:3.1/AV:{}/AC:{}/PR:{}/UI:{}/S:{}/C:{}/I:{}/A:{}",
        python_str(subscript(metrics, "AV")?),
        python_str(subscript(metrics, "AC")?),
        python_str(subscript(metrics, "PR")?),
        python_str(subscript(metrics, "UI")?),
        python_str(subscript(metrics, "S")?),
        python_str(subscript(metrics, "C")?),
        python_str(subscript(metrics, "I")?),
        python_str(subscript(metrics, "A")?),
    ))
}

fn subscript<'a>(metrics: &'a Json, key: &str) -> Result<&'a Json, EpistemicsError> {
    match metrics {
        Json::Object(_) => metrics.get(key).ok_or_else(|| key_error_str(key)),
        Json::Array(_) => Err(type_error(
            "list indices must be integers or slices, not str",
        )),
        Json::String(_) => Err(type_error("string indices must be integers, not 'str'")),
        other => Err(type_error(&format!(
            "'{}' object is not subscriptable",
            other.type_name()
        ))),
    }
}

fn metric_weight(table: &[(&str, f64)], value: &Json) -> Result<f64, EpistemicsError> {
    match hashable_metric(value)? {
        Json::String(text) => table
            .iter()
            .find(|(name, _)| *name == text)
            .map(|(_, weight)| *weight)
            .ok_or_else(|| invalid_metric(value)),
        _ => Err(invalid_metric(value)),
    }
}

fn metric_flag(table: &[(&str, bool)], value: &Json) -> Result<bool, EpistemicsError> {
    match hashable_metric(value)? {
        Json::String(text) => table
            .iter()
            .find(|(name, _)| *name == text)
            .map(|(_, flag)| *flag)
            .ok_or_else(|| invalid_metric(value)),
        _ => Err(invalid_metric(value)),
    }
}

fn hashable_metric(value: &Json) -> Result<&Json, EpistemicsError> {
    if matches!(value, Json::Array(_) | Json::Object(_)) {
        Err(type_error(&format!(
            "unhashable type: '{}'",
            value.type_name()
        )))
    } else {
        Ok(value)
    }
}

fn invalid_metric(value: &Json) -> EpistemicsError {
    EpistemicsError {
        kind: "KeyError",
        message: python_repr(value),
    }
}

fn probe_fix_after(code_locs: &Json) -> Result<(), EpistemicsError> {
    for loc in iterate(code_locs)? {
        loc_get(&loc, "fix_after")?;
    }
    Ok(())
}

fn loc_get(value: &Json, key: &str) -> Result<(), EpistemicsError> {
    match value {
        Json::Object(_) => {
            let _ = value.get(key);
            Ok(())
        }
        other => Err(attr_error(other, "get")),
    }
}

fn iterate(value: &Json) -> Result<Vec<Json>, EpistemicsError> {
    match value {
        Json::Array(items) => Ok(items.clone()),
        Json::String(text) => Ok(text
            .chars()
            .map(|ch| Json::String(ch.to_string()))
            .collect()),
        Json::Object(fields) => Ok(fields
            .iter()
            .map(|(key, _)| Json::String(key.clone()))
            .collect()),
        other => Err(type_error(&format!(
            "'{}' object is not iterable",
            other.type_name()
        ))),
    }
}

fn split_ids(raw: &str) -> Vec<String> {
    if raw.is_empty() {
        return Vec::new();
    }
    raw.split(',')
        .map(python_strip)
        .filter(|item| !item.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn python_isspace(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{001C}'..='\u{001F}')
}

fn python_strip(value: &str) -> &str {
    value.trim_matches(python_isspace)
}

fn now_seconds() -> f64 {
    if let Some(now) = CLOCK.with(Cell::get) {
        return now;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

fn findings_dir(workspace: &Path) -> PathBuf {
    workspace.join("findings")
}

fn finding_file(workspace: &Path, finding_id: &str) -> PathBuf {
    findings_dir(workspace).join(format!("{finding_id}.json"))
}

fn mkdir_findings(dir: &Path) -> Result<(), EpistemicsError> {
    match fs::create_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(error) => Err(os_error(dir, error)),
    }
}

fn glob_vuln_json(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_vuln_json)
        })
        .collect()
}

fn is_vuln_json(name: &str) -> bool {
    name.starts_with("vuln-") && name.ends_with(".json")
}

fn load_findings(workspace: &Path) -> Result<Vec<Json>, EpistemicsError> {
    let dir = findings_dir(workspace);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut paths = glob_vuln_json(&dir);
    paths.sort();
    let mut findings = Vec::new();
    for path in paths {
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        let Ok(value) = parse_json(&text) else {
            continue;
        };
        findings.push(value);
    }
    Ok(findings)
}

fn read_text(path: &Path) -> Result<String, EpistemicsError> {
    let bytes = fs::read(path).map_err(|error| os_error(path, error))?;
    decode_utf8(&bytes)
}

fn decode_utf8(bytes: &[u8]) -> Result<String, EpistemicsError> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok(text.to_owned()),
        Err(error) => {
            let pos = error.valid_up_to();
            let byte = bytes.get(pos).copied().unwrap_or(0);
            let reason = if error.error_len().is_none() {
                "unexpected end of data"
            } else if is_utf8_start(byte) {
                "invalid continuation byte"
            } else {
                "invalid start byte"
            };
            Err(EpistemicsError {
                kind: "UnicodeDecodeError",
                message: format!(
                    "'utf-8' codec can't decode byte 0x{byte:02x} in position {pos}: {reason}"
                ),
            })
        }
    }
}

fn is_utf8_start(byte: u8) -> bool {
    matches!(byte, 0xC2..=0xF4)
}

fn write_finding(path: &Path, value: &Json) -> Result<(), EpistemicsError> {
    fs::write(path, dump_file(value)).map_err(|error| os_error(path, error))
}

fn os_error(path: &Path, error: std::io::Error) -> EpistemicsError {
    let display = path.display();
    match error.kind() {
        std::io::ErrorKind::AlreadyExists => EpistemicsError {
            kind: "FileExistsError",
            message: format!("[Errno 17] File exists: '{display}'"),
        },
        std::io::ErrorKind::NotADirectory => EpistemicsError {
            kind: "NotADirectoryError",
            message: format!("[Errno 20] Not a directory: '{display}'"),
        },
        std::io::ErrorKind::IsADirectory => EpistemicsError {
            kind: "IsADirectoryError",
            message: format!("[Errno 21] Is a directory: '{display}'"),
        },
        _ => {
            if path.exists() && path.is_dir() {
                EpistemicsError {
                    kind: "IsADirectoryError",
                    message: format!("[Errno 21] Is a directory: '{display}'"),
                }
            } else if path.exists()
                && !path.is_dir()
                && path.file_name().is_some_and(|n| n == "findings")
            {
                EpistemicsError {
                    kind: "FileExistsError",
                    message: format!("[Errno 17] File exists: '{display}'"),
                }
            } else {
                EpistemicsError {
                    kind: "OSError",
                    message: error.to_string(),
                }
            }
        }
    }
}

fn json_decode_error(message: String) -> EpistemicsError {
    EpistemicsError {
        kind: "JSONDecodeError",
        message,
    }
}

fn error_json(message: String) -> Json {
    object(vec![("error", Json::String(message))])
}

fn object(fields: Vec<(&str, Json)>) -> Json {
    Json::Object(
        fields
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

fn attr_error(value: &Json, attr: &str) -> EpistemicsError {
    EpistemicsError {
        kind: "AttributeError",
        message: format!("'{}' object has no attribute '{attr}'", value.type_name()),
    }
}

fn type_error(message: &str) -> EpistemicsError {
    EpistemicsError {
        kind: "TypeError",
        message: message.into(),
    }
}

fn key_error_str(key: &str) -> EpistemicsError {
    EpistemicsError {
        kind: "KeyError",
        message: format!("'{key}'"),
    }
}

fn finding_get<'a>(finding: &'a Json, key: &str) -> Result<Option<&'a Json>, EpistemicsError> {
    match finding {
        Json::Object(_) => Ok(finding.get(key)),
        other => Err(attr_error(other, "get")),
    }
}

fn finding_require(finding: &Json, key: &str) -> Result<Json, EpistemicsError> {
    match finding {
        Json::Object(_) => finding.get(key).cloned().ok_or_else(|| key_error_str(key)),
        other => Err(attr_error(other, "get")),
    }
}

fn python_truthy_deleted(finding: &Json) -> Result<bool, EpistemicsError> {
    Ok(finding_get(finding, "deleted")?.is_some_and(python_truthy))
}

fn python_truthy(value: &Json) -> bool {
    match value {
        Json::Null | Json::Bool(false) => false,
        Json::Bool(true) => true,
        Json::Int(digits) => digits != "0",
        Json::Float(number) => *number != 0.0,
        Json::NaN | Json::Inf | Json::NegInf => true,
        Json::String(text) => !text.is_empty(),
        Json::Array(items) => !items.is_empty(),
        Json::Object(fields) => !fields.is_empty(),
    }
}

fn json_eq_str(value: Option<&Json>, expected: &str) -> bool {
    matches!(value, Some(Json::String(text)) if text == expected)
}

fn search_hit(finding: &Json, needle: &str) -> Result<bool, EpistemicsError> {
    let title = match finding_get(finding, "title")? {
        None => String::new(),
        Some(Json::String(text)) => text.clone(),
        Some(other) => return Err(attr_error(other, "lower")),
    };
    if title.to_lowercase().contains(needle) {
        return Ok(true);
    }
    let description = match finding_get(finding, "description")? {
        None => String::new(),
        Some(Json::String(text)) => text.clone(),
        Some(other) => return Err(attr_error(other, "lower")),
    };
    Ok(description.to_lowercase().contains(needle))
}

fn json_keys(value: &Json) -> Result<Vec<String>, EpistemicsError> {
    match value {
        Json::Object(fields) => Ok(fields.iter().map(|(key, _)| key.clone()).collect()),
        other => Err(attr_error(other, "keys")),
    }
}

fn previous_values(finding: &Json, updates: &Json) -> Result<Json, EpistemicsError> {
    let Json::Object(fields) = updates else {
        return Err(attr_error(updates, "keys"));
    };
    let mut previous = Vec::new();
    for (key, _) in fields {
        if contains_key_py(finding, key)? {
            previous.push((
                key.clone(),
                finding_get(finding, key)?.cloned().unwrap_or(Json::Null),
            ));
        }
    }
    Ok(Json::Object(previous))
}

fn contains_key_py(finding: &Json, key: &str) -> Result<bool, EpistemicsError> {
    match finding {
        Json::Object(_) => Ok(finding.contains_key(key)),
        Json::Array(items) => Ok(items.iter().any(|item| json_eq_str(Some(item), key))),
        Json::String(text) => Ok(text.contains(key)),
        other => Err(type_error(&format!(
            "argument of type '{}' is not iterable",
            other.type_name()
        ))),
    }
}

fn append_history(finding: &mut Json, entry: Json) -> Result<(), EpistemicsError> {
    match finding {
        Json::Object(fields) => {
            if let Some((_, history)) = fields.iter_mut().find(|(name, _)| name == "update_history")
            {
                match history {
                    Json::Array(items) => {
                        items.push(entry);
                        Ok(())
                    }
                    other => Err(attr_error(other, "append")),
                }
            } else {
                fields.push(("update_history".into(), Json::Array(vec![entry])));
                Ok(())
            }
        }
        other => Err(attr_error(other, "setdefault")),
    }
}

fn set_field(finding: &mut Json, key: &str, value: Json) -> Result<(), EpistemicsError> {
    match finding {
        Json::Object(fields) => {
            if let Some((_, existing)) = fields.iter_mut().find(|(name, _)| name == key) {
                *existing = value;
            } else {
                fields.push((key.to_string(), value));
            }
            Ok(())
        }
        other => Err(type_error(&format!(
            "'{}' object does not support item assignment",
            other.type_name()
        ))),
    }
}

fn delete_key(value: &mut Json, key: &str) -> Result<(), EpistemicsError> {
    match value {
        Json::Object(fields) => {
            fields.retain(|(name, _)| name != key);
            Ok(())
        }
        other => Err(type_error(&format!(
            "'{}' object does not support item deletion",
            other.type_name()
        ))),
    }
}

fn update_object(finding: &mut Json, updates: &Json) -> Result<(), EpistemicsError> {
    let Json::Object(fields) = updates else {
        return Err(attr_error(updates, "keys"));
    };
    for (key, value) in fields {
        set_field(finding, key, value.clone())?;
    }
    Ok(())
}

#[derive(Default)]
struct Counts {
    rows: Vec<(Json, u64)>,
}

impl Counts {
    fn add(&mut self, key: Json) -> Result<(), EpistemicsError> {
        if matches!(key, Json::Array(_) | Json::Object(_)) {
            return Err(type_error(&format!(
                "unhashable type: '{}'",
                key.type_name()
            )));
        }
        if let Some((_, count)) = self.rows.iter_mut().find(|(seen, _)| py_key_eq(seen, &key)) {
            *count += 1;
        } else {
            self.rows.push((key, 1));
        }
        Ok(())
    }

    fn dump_object(&self) -> Json {
        Json::Object(
            self.rows
                .iter()
                .map(|(key, count)| (key_name(key), Json::Int(count.to_string())))
                .collect(),
        )
    }
}

fn py_key_eq(left: &Json, right: &Json) -> bool {
    match (numeric_key(left), numeric_key(right)) {
        (Some(Numeric::NaN), Some(Numeric::NaN)) => true,
        (Some(Numeric::Inf), Some(Numeric::Inf)) => true,
        (Some(Numeric::NegInf), Some(Numeric::NegInf)) => true,
        (Some(Numeric::Int(left)), Some(Numeric::Int(right))) => left == right,
        (Some(Numeric::Float(left)), Some(Numeric::Float(right))) => left == right,
        (Some(Numeric::Int(left)), Some(Numeric::Float(right)))
        | (Some(Numeric::Float(right)), Some(Numeric::Int(left))) => int_eq_float(&left, right),
        (Some(_), Some(_)) => false,
        _ => match (left, right) {
            (Json::Null, Json::Null) => true,
            (Json::String(left), Json::String(right)) => left == right,
            _ => false,
        },
    }
}

enum Numeric {
    Int(String),
    Float(f64),
    NaN,
    Inf,
    NegInf,
}

fn numeric_key(value: &Json) -> Option<Numeric> {
    match value {
        Json::Bool(true) => Some(Numeric::Int("1".into())),
        Json::Bool(false) => Some(Numeric::Int("0".into())),
        Json::Int(digits) => Some(Numeric::Int(digits.clone())),
        Json::Float(number) => Some(Numeric::Float(*number)),
        Json::NaN => Some(Numeric::NaN),
        Json::Inf => Some(Numeric::Inf),
        Json::NegInf => Some(Numeric::NegInf),
        _ => None,
    }
}

fn int_eq_float(digits: &str, number: f64) -> bool {
    if !number.is_finite() || number.fract() != 0.0 {
        return false;
    }
    let Ok(parsed) = digits.parse::<i128>() else {
        return format!("{number:.0}") == digits;
    };
    parsed as f64 == number && (parsed as f64) as i128 == parsed
}

fn key_name(value: &Json) -> String {
    match value {
        Json::String(text) => text.clone(),
        Json::Null => "null".into(),
        Json::Bool(true) => "true".into(),
        Json::Bool(false) => "false".into(),
        Json::Int(digits) => digits.clone(),
        Json::Float(number) => python_float(*number),
        Json::NaN => "NaN".into(),
        Json::Inf => "Infinity".into(),
        Json::NegInf => "-Infinity".into(),
        Json::Array(_) | Json::Object(_) => String::new(),
    }
}

fn python_str(value: &Json) -> String {
    match value {
        Json::Null => "None".into(),
        Json::Bool(true) => "True".into(),
        Json::Bool(false) => "False".into(),
        Json::Int(digits) => digits.clone(),
        Json::Float(number) => python_float(*number),
        Json::NaN => "nan".into(),
        Json::Inf => "inf".into(),
        Json::NegInf => "-inf".into(),
        Json::String(text) => text.clone(),
        Json::Array(_) | Json::Object(_) => dump_compact(value),
    }
}

fn python_repr(value: &Json) -> String {
    match value {
        Json::String(text) => python_repr_str(text),
        other => python_str(other),
    }
}

fn python_repr_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
    out.push(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch == quote => {
                out.push('\\');
                out.push(ch);
            }
            ch if (ch as u32) < 0x20 || ch == '\u{007F}' => {
                out.push_str(&format!("\\x{:02x}", ch as u32));
            }
            ch => out.push(ch),
        }
    }
    out.push(quote);
    out
}

fn dump_tool(value: &Json) -> String {
    dump(value, false)
}

fn dump_file(value: &Json) -> String {
    dump(value, true)
}

fn dump(value: &Json, ensure_ascii: bool) -> String {
    let mut out = String::new();
    write_json(&mut out, value, 0, ensure_ascii);
    out
}

fn write_json(out: &mut String, value: &Json, indent: usize, ensure_ascii: bool) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Int(digits) => out.push_str(digits),
        Json::Float(number) => out.push_str(&python_float(*number)),
        Json::NaN => out.push_str("NaN"),
        Json::Inf => out.push_str("Infinity"),
        Json::NegInf => out.push_str("-Infinity"),
        Json::String(text) => write_string(out, text, ensure_ascii),
        Json::Array(items) => write_array(out, items, indent, ensure_ascii),
        Json::Object(fields) => write_object(out, fields, indent, ensure_ascii),
    }
}

fn write_array(out: &mut String, items: &[Json], indent: usize, ensure_ascii: bool) {
    if items.is_empty() {
        out.push_str("[]");
        return;
    }
    out.push_str("[\n");
    for (index, item) in items.iter().enumerate() {
        pad(out, indent + 1);
        write_json(out, item, indent + 1, ensure_ascii);
        if index + 1 != items.len() {
            out.push(',');
        }
        out.push('\n');
    }
    pad(out, indent);
    out.push(']');
}

fn write_object(out: &mut String, fields: &[(String, Json)], indent: usize, ensure_ascii: bool) {
    if fields.is_empty() {
        out.push_str("{}");
        return;
    }
    out.push_str("{\n");
    for (index, (key, value)) in fields.iter().enumerate() {
        pad(out, indent + 1);
        write_string(out, key, ensure_ascii);
        out.push_str(": ");
        write_json(out, value, indent + 1, ensure_ascii);
        if index + 1 != fields.len() {
            out.push(',');
        }
        out.push('\n');
    }
    pad(out, indent);
    out.push('}');
}

fn pad(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push_str("  ");
    }
}

fn write_string(out: &mut String, text: &str, ensure_ascii: bool) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch if ensure_ascii && (ch as u32) > 0x7E => write_ascii_escape(out, ch),
            ch => out.push(ch),
        }
    }
    out.push('"');
}

fn write_ascii_escape(out: &mut String, ch: char) {
    let mut units = [0u16; 2];
    for unit in ch.encode_utf16(&mut units) {
        out.push_str(&format!("\\u{unit:04x}"));
    }
}

fn dump_compact(value: &Json) -> String {
    match value {
        Json::String(text) => {
            let mut out = String::new();
            write_string(&mut out, text, false);
            out
        }
        Json::Array(items) => {
            let inner = items
                .iter()
                .map(dump_compact)
                .collect::<Vec<_>>()
                .join(", ");
            format!("[{inner}]")
        }
        Json::Object(fields) => {
            let inner = fields
                .iter()
                .map(|(key, value)| {
                    let mut name = String::new();
                    write_string(&mut name, key, false);
                    format!("{name}: {}", dump_compact(value))
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("{{{inner}}}")
        }
        other => dump_tool(other),
    }
}

fn python_float(value: f64) -> String {
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0.0".into()
        } else {
            "0.0".into()
        };
    }
    let mut text = format!("{value:?}");
    if let Some(index) = text.find('e') {
        let (mantissa, exp) = text.split_at(index);
        let exp = &exp[1..];
        let (sign, digits) = if let Some(rest) = exp.strip_prefix('-') {
            ("-", rest)
        } else if let Some(rest) = exp.strip_prefix('+') {
            ("+", rest)
        } else {
            ("+", exp)
        };
        let digits = if digits.len() < 2 {
            format!("0{digits}")
        } else {
            digits.to_string()
        };
        text = format!("{mantissa}e{sign}{digits}");
    } else if !text.contains('.') {
        text.push_str(".0");
    }
    text
}

fn parse_json(text: &str) -> Result<Json, String> {
    if text.starts_with('\u{feff}') {
        return Err(
            "Unexpected UTF-8 BOM (decode using utf-8-sig): line 1 column 1 (char 0)".into(),
        );
    }
    let mut parser = Parser {
        bytes: text.as_bytes(),
        index: 0,
        depth: 0,
        source: text,
    };
    parser.skip_ws();
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.index != parser.bytes.len() {
        return Err(parser.error("Extra data"));
    }
    Ok(value)
}

struct Parser<'a> {
    bytes: &'a [u8],
    index: usize,
    depth: usize,
    source: &'a str,
}

impl Parser<'_> {
    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.index += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.index).copied()
    }

    fn bump(&mut self) -> Result<u8, String> {
        let byte = self.peek().ok_or_else(|| self.error("Expecting value"))?;
        self.index += 1;
        Ok(byte)
    }

    fn error(&self, message: &str) -> String {
        let (line, column) = line_col(self.source, self.index);
        format!(
            "{message}: line {line} column {column} (char {})",
            self.index
        )
    }

    fn parse_value(&mut self) -> Result<Json, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'n') => self.parse_literal(b"null", Json::Null),
            Some(b't') => self.parse_literal(b"true", Json::Bool(true)),
            Some(b'f') => self.parse_literal(b"false", Json::Bool(false)),
            Some(b'N') => self.parse_literal(b"NaN", Json::NaN),
            Some(b'I') => self.parse_literal(b"Infinity", Json::Inf),
            Some(b'-') if self.starts_with(b"-Infinity") => {
                self.parse_literal(b"-Infinity", Json::NegInf)
            }
            Some(b'"') => Ok(Json::String(self.parse_string()?)),
            Some(open @ (b'[' | b'{')) => self.parse_nested(open),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(_) => Err(self.error("Expecting value")),
            None => Err(self.error("Expecting value")),
        }
    }

    fn parse_nested(&mut self, open: u8) -> Result<Json, String> {
        self.depth += 1;
        if self.depth > crate::python_tool::MAX_JSON_DEPTH {
            return Err(self.error("maximum recursion depth exceeded"));
        }
        let value = if open == b'[' {
            self.parse_array()
        } else {
            self.parse_object()
        };
        self.depth -= 1;
        value
    }

    fn starts_with(&self, token: &[u8]) -> bool {
        self.bytes[self.index..].starts_with(token)
    }

    fn parse_literal(&mut self, token: &[u8], value: Json) -> Result<Json, String> {
        if self.starts_with(token) {
            self.index += token.len();
            Ok(value)
        } else {
            Err(self.error("Expecting value"))
        }
    }

    fn parse_array(&mut self) -> Result<Json, String> {
        self.bump()?;
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.bump()?;
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.bump()? {
                b',' => {
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        return Err(self.error("Expecting value"));
                    }
                }
                b']' => return Ok(Json::Array(items)),
                _ => return Err(self.error("Expecting ',' delimiter")),
            }
        }
    }

    fn parse_object(&mut self) -> Result<Json, String> {
        self.bump()?;
        self.skip_ws();
        let mut fields: Vec<(String, Json)> = Vec::new();
        if self.peek() == Some(b'}') {
            self.bump()?;
            return Ok(Json::Object(fields));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(self.error("Expecting property name enclosed in double quotes"));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bump()? != b':' {
                return Err(self.error("Expecting ':' delimiter"));
            }
            let value = self.parse_value()?;
            if let Some((_, existing)) = fields.iter_mut().find(|(name, _)| name == &key) {
                *existing = value;
            } else {
                fields.push((key, value));
            }
            self.skip_ws();
            match self.bump()? {
                b',' => {
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        return Err(self.error("Expecting property name enclosed in double quotes"));
                    }
                }
                b'}' => return Ok(Json::Object(fields)),
                _ => return Err(self.error("Expecting ',' delimiter")),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.bump()? != b'"' {
            return Err(self.error("Expecting value"));
        }
        let mut out = String::new();
        loop {
            let byte = self
                .bump()
                .map_err(|_| self.error("Unterminated string starting at"))?;
            match byte {
                b'"' => return Ok(out),
                b'\\' => out.push(self.parse_escape()?),
                0x00..=0x1F => return Err(self.error("Invalid control character at")),
                _ => {
                    let start = self.index - 1;
                    let width = utf8_width(byte).map_err(|_| self.error("Expecting value"))?;
                    if self.index - 1 + width > self.bytes.len() {
                        return Err(self.error("Unterminated string starting at"));
                    }
                    let slice = std::str::from_utf8(&self.bytes[start..start + width])
                        .map_err(|_| self.error("Expecting value"))?;
                    out.push_str(slice);
                    self.index = start + width;
                }
            }
        }
    }

    fn parse_escape(&mut self) -> Result<char, String> {
        match self.bump()? {
            b'"' => Ok('"'),
            b'\\' => Ok('\\'),
            b'/' => Ok('/'),
            b'b' => Ok('\u{08}'),
            b'f' => Ok('\u{0C}'),
            b'n' => Ok('\n'),
            b'r' => Ok('\r'),
            b't' => Ok('\t'),
            b'u' => self.parse_unicode_escape(),
            _ => Err(self.error("Invalid \\escape")),
        }
    }

    fn parse_unicode_escape(&mut self) -> Result<char, String> {
        let unit = self.parse_hex_unit()?;
        if (0xD800..=0xDBFF).contains(&unit) {
            if self.bump()? != b'\\' || self.bump()? != b'u' {
                return Err(self.error("Invalid \\uXXXX escape"));
            }
            let low = self.parse_hex_unit()?;
            if !(0xDC00..=0xDFFF).contains(&low) {
                return Err(self.error("Invalid \\uXXXX escape"));
            }
            let scalar = 0x10000 + (((unit - 0xD800) as u32) << 10) + (low - 0xDC00) as u32;
            char::from_u32(scalar).ok_or_else(|| self.error("Invalid \\uXXXX escape"))
        } else if (0xDC00..=0xDFFF).contains(&unit) {
            Err(self.error("Invalid \\uXXXX escape"))
        } else {
            char::from_u32(unit as u32).ok_or_else(|| self.error("Invalid \\uXXXX escape"))
        }
    }

    fn parse_hex_unit(&mut self) -> Result<u16, String> {
        let mut value = 0u16;
        for _ in 0..4 {
            let byte = self.bump()?;
            let digit = match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                b'A'..=b'F' => byte - b'A' + 10,
                _ => return Err(self.error("Invalid \\uXXXX escape")),
            };
            value = (value << 4) | u16::from(digit);
        }
        Ok(value)
    }

    fn parse_number(&mut self) -> Result<Json, String> {
        let start = self.index;
        if self.peek() == Some(b'-') {
            self.index += 1;
        }
        match self.peek() {
            Some(b'0') => self.index += 1,
            Some(b'1'..=b'9') => {
                self.index += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.index += 1;
                }
            }
            _ => return Err(self.error("Expecting value")),
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.index += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.error("Expecting value"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.index += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.index += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.index += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.error("Expecting value"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.index += 1;
            }
        }
        let token = std::str::from_utf8(&self.bytes[start..self.index])
            .map_err(|_| self.error("Expecting value"))?;
        if is_float {
            let number: f64 = token.parse().map_err(|_| self.error("Expecting value"))?;
            if number.is_nan() {
                Ok(Json::NaN)
            } else if number.is_infinite() {
                Ok(if number.is_sign_negative() {
                    Json::NegInf
                } else {
                    Json::Inf
                })
            } else {
                Ok(Json::Float(number))
            }
        } else if token == "-0" {
            Ok(Json::Int("0".into()))
        } else {
            Ok(Json::Int(token.into()))
        }
    }
}

fn line_col(source: &str, index: usize) -> (usize, usize) {
    let mut line = 1;
    let mut column = 1;
    for (offset, ch) in source.char_indices() {
        if offset >= index {
            break;
        }
        if ch == '\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    (line, column)
}

fn utf8_width(byte: u8) -> Result<usize, ()> {
    match byte {
        0x00..=0x7F => Ok(1),
        0xC2..=0xDF => Ok(2),
        0xE0..=0xEF => Ok(3),
        0xF0..=0xF4 => Ok(4),
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles;
    use crate::{AgentBuild, build_agent};
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use std::sync::Arc;

    const NAMES: [&str; 5] = [
        "create_finding",
        "update_finding",
        "delete_finding",
        "list_findings",
        "get_finding",
    ];
    const FROZEN: f64 = 1_700_000_000.5;
    const METRICS: &str =
        r#"{"AV":"N","AC":"L","PR":"N","UI":"N","S":"U","C":"H","I":"H","A":"H"}"#;

    struct Freeze;

    impl Freeze {
        fn new() -> Self {
            CLOCK.with(|clock| clock.set(Some(FROZEN)));
            Freeze
        }
    }

    impl Drop for Freeze {
        fn drop(&mut self) {
            CLOCK.with(|clock| clock.set(None));
        }
    }

    fn temp_workspace() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn base<'a>() -> CreateFinding<'a> {
        CreateFinding {
            title: "SQL injection",
            description: "login bypass",
            finding_class: "dynamic",
            severity_metrics_json: METRICS,
            evidence: "proof",
            assumptions: "none",
            counterevidence: "maybe waf",
            confidence: "high",
            confidence_rationale: "",
            severity_change_conditions: "",
            poc_script: "",
            cve_ids: "",
            cwe_ids: "",
            fix_effort: "",
            code_locations_json: "[]",
            http_exchange_ids: "",
            agent_name: "",
        }
    }

    fn filed() -> &'static str {
        "{\n  \"filed\": true,\n  \"id\": \"vuln-0001\",\n  \"severity\": \"critical\",\n  \"cvss_score\": 9.8,\n  \"vector\": \"CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H\"\n}"
    }

    #[test]
    fn create_list_get_update_delete_round_trip_matches_python() {
        let _clock = Freeze::new();
        let workspace = temp_workspace();
        assert_eq!(create_finding(workspace.path(), base()).unwrap(), filed());
        let file = fs::read_to_string(workspace.path().join("findings/vuln-0001.json")).unwrap();
        assert_eq!(
            file,
            "{\n  \"id\": \"vuln-0001\",\n  \"title\": \"SQL injection\",\n  \"description\": \"login bypass\",\n  \"finding_class\": \"dynamic\",\n  \"cvss\": {\n    \"score\": 9.8,\n    \"severity\": \"critical\",\n    \"vector\": \"CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H\"\n  },\n  \"severity\": \"critical\",\n  \"evidence\": \"proof\",\n  \"assumptions\": \"none\",\n  \"counterevidence\": \"maybe waf\",\n  \"confidence\": \"high\",\n  \"confidence_rationale\": \"\",\n  \"severity_change_conditions\": \"\",\n  \"poc_script\": \"\",\n  \"cve_ids\": [],\n  \"cwe_ids\": [],\n  \"fix_effort\": \"\",\n  \"code_locations\": [],\n  \"http_exchange_ids\": [],\n  \"agent\": \"\",\n  \"created_at\": 1700000000.5,\n  \"update_history\": []\n}"
        );
        assert!(!file.ends_with('\n'));
        assert_eq!(get_finding(workspace.path(), "vuln-0001").unwrap(), file);
        let listed = list_findings(workspace.path(), "", "", "").unwrap();
        assert!(listed.contains("\"cvss_score\": 9.8"));
        assert!(listed.contains("\"id\": \"vuln-0001\""));
        assert_eq!(
            update_finding(
                workspace.path(),
                "vuln-0001",
                r#"{"title":"New"}"#,
                "rename",
                "agent"
            )
            .unwrap(),
            "{\n  \"updated\": true,\n  \"id\": \"vuln-0001\"\n}"
        );
        let updated = fs::read_to_string(workspace.path().join("findings/vuln-0001.json")).unwrap();
        assert!(updated.contains("\"title\": \"New\""));
        assert!(updated.contains("\"reason\": \"rename\""));
        assert!(updated.contains("\"updated_at\": 1700000000.5"));
        assert!(
            updated
                .contains("\"previous_values\": {\n        \"title\": \"SQL injection\"\n      }")
        );
        let deleted = delete_finding(workspace.path(), "vuln-0001", "withdraw", "bot").unwrap();
        assert_eq!(
            deleted,
            "{\n  \"deleted\": true,\n  \"id\": \"vuln-0001\",\n  \"tombstone\": {\n    \"id\": \"vuln-0001\",\n    \"deleted\": true,\n    \"deleted_by\": \"bot\",\n    \"deleted_at\": 1700000000.5,\n    \"reason\": \"withdraw\",\n    \"original_title\": \"New\",\n    \"original_severity\": \"critical\"\n  }\n}"
        );
        assert_eq!(
            list_findings(workspace.path(), "", "", "").unwrap(),
            "{\n  \"total\": 0,\n  \"severity_counts\": {},\n  \"findings\": []\n}"
        );
        assert_eq!(
            get_finding(workspace.path(), "vuln-0001").unwrap(),
            fs::read_to_string(workspace.path().join("findings/vuln-0001.json")).unwrap()
        );
    }

    #[test]
    fn unicode_title_escapes_in_file_and_not_in_list() {
        let _clock = Freeze::new();
        let workspace = temp_workspace();
        let mut input = base();
        input.title = "注入";
        create_finding(workspace.path(), input).unwrap();
        let file = fs::read_to_string(workspace.path().join("findings/vuln-0001.json")).unwrap();
        assert!(file.contains("\"title\": \"\\u6ce8\\u5165\""));
        let listed = list_findings(workspace.path(), "", "", "").unwrap();
        assert!(listed.contains("\"title\": \"注入\""));
        assert_eq!(get_finding(workspace.path(), "vuln-0001").unwrap(), file);
    }

    #[test]
    fn cvss_vectors_and_metric_errors_match_python() {
        let cases = [
            (
                r#"{"AV":"N","AC":"L","PR":"N","UI":"N","S":"U","C":"H","I":"H","A":"H"}"#,
                9.8,
                "critical",
            ),
            (
                r#"{"AV":"N","AC":"L","PR":"N","UI":"N","S":"U","C":"N","I":"N","A":"N"}"#,
                0.0,
                "none",
            ),
            (
                r#"{"AV":"N","AC":"L","PR":"N","UI":"N","S":"C","C":"H","I":"H","A":"H"}"#,
                10.0,
                "critical",
            ),
            (
                r#"{"AV":"N","AC":"L","PR":"N","UI":"N","S":"U","C":"L","I":"L","A":"N"}"#,
                6.5,
                "medium",
            ),
            (
                r#"{"AV":"N","AC":"L","PR":"N","UI":"N","S":"U","C":"H","I":"H","A":"H","E":"X"}"#,
                9.8,
                "critical",
            ),
        ];
        for (metrics, score, severity) in cases {
            let workspace = temp_workspace();
            let mut input = base();
            input.severity_metrics_json = metrics;
            let text = create_finding(workspace.path(), input).unwrap();
            assert!(text.contains(&format!("\"cvss_score\": {score}")));
            assert!(text.contains(&format!("\"severity\": \"{severity}\"")));
        }
        let workspace = temp_workspace();
        let mut input = base();
        input.severity_metrics_json =
            r#"{"AV":"n","AC":"L","PR":"N","UI":"N","S":"U","C":"H","I":"H","A":"H"}"#;
        assert_eq!(
            create_finding(workspace.path(), input).unwrap(),
            "{\n  \"error\": \"CVSS computation failed: invalid metric value: 'n'\"\n}"
        );
        let mut missing = base();
        missing.severity_metrics_json =
            r#"{"AC":"L","PR":"N","UI":"N","S":"U","C":"H","I":"H","A":"H"}"#;
        assert_eq!(
            create_finding(workspace.path(), missing).unwrap(),
            "{\n  \"error\": \"CVSS computation failed: invalid metric value: 'AV'\"\n}"
        );
    }

    #[test]
    fn create_validation_matches_python() {
        let workspace = temp_workspace();
        let mut class = base();
        class.finding_class = "other";
        assert_eq!(
            create_finding(workspace.path(), class).unwrap(),
            "{\n  \"error\": \"invalid finding_class: other\",\n  \"valid\": [\n    \"dynamic\",\n    \"dependency_cve\"\n  ]\n}"
        );
        let mut confidence = base();
        confidence.confidence = "nope";
        assert_eq!(
            create_finding(workspace.path(), confidence).unwrap(),
            "{\n  \"error\": \"invalid confidence: nope\"\n}"
        );
        let mut rationale = base();
        rationale.confidence = "medium";
        rationale.confidence_rationale = "\u{001C}";
        assert_eq!(
            create_finding(workspace.path(), rationale).unwrap(),
            "{\n  \"error\": \"confidence_rationale REQUIRED when confidence is not 'high'\"\n}"
        );
        let mut evidence = base();
        evidence.evidence = "\u{001F}";
        assert_eq!(
            create_finding(workspace.path(), evidence).unwrap(),
            "{\n  \"error\": \"evidence is required\"\n}"
        );
        let mut counter = base();
        counter.counterevidence = "  ";
        assert_eq!(
            create_finding(workspace.path(), counter).unwrap(),
            "{\n  \"error\": \"counterevidence is required\"\n}"
        );
        let mut bad_json = base();
        bad_json.severity_metrics_json = "{";
        assert_eq!(
            create_finding(workspace.path(), bad_json).unwrap(),
            "{\n  \"error\": \"invalid severity_metrics_json\"\n}"
        );
        let mut cve = base();
        cve.cve_ids = "CVE-2024-123";
        assert_eq!(
            create_finding(workspace.path(), cve).unwrap(),
            "{\n  \"error\": \"invalid CVE format: CVE-2024-123\"\n}"
        );
        let mut cwe = base();
        cwe.cwe_ids = "CWE-";
        assert_eq!(
            create_finding(workspace.path(), cwe).unwrap(),
            "{\n  \"error\": \"invalid CWE format: CWE-\"\n}"
        );
        let mut ok = base();
        ok.confidence = "medium";
        ok.confidence_rationale = "reviewed";
        ok.cve_ids = "CVE-2024-1234";
        ok.cwe_ids = "CWE-79";
        assert!(
            create_finding(workspace.path(), ok)
                .unwrap()
                .contains("\"filed\": true")
        );
    }

    #[test]
    fn non_object_metrics_raise_python_type_errors() {
        let workspace = temp_workspace();
        for (raw, message) in [
            ("[]", "list indices must be integers or slices, not str"),
            ("null", "'NoneType' object is not subscriptable"),
            ("true", "'bool' object is not subscriptable"),
            ("1", "'int' object is not subscriptable"),
            ("\"x\"", "string indices must be integers, not 'str'"),
        ] {
            let mut input = base();
            input.severity_metrics_json = raw;
            let error = create_finding(workspace.path(), input).unwrap_err();
            assert_eq!(error.kind, "TypeError");
            assert_eq!(error.message, message);
        }
    }

    #[test]
    fn code_locations_match_python_raise_and_file_paths() {
        let _clock = Freeze::new();
        let workspace = temp_workspace();
        let mut invalid = base();
        invalid.code_locations_json = "{";
        assert!(
            create_finding(workspace.path(), invalid)
                .unwrap()
                .contains("\"filed\": true")
        );
        let mut empty = base();
        empty.code_locations_json = "  ";
        create_finding(workspace.path(), empty).unwrap();
        let mut object = base();
        object.code_locations_json = r#"{"a":1}"#;
        let error = create_finding(workspace.path(), object).unwrap_err();
        assert_eq!(error.kind, "AttributeError");
        assert_eq!(error.message, "'str' object has no attribute 'get'");
        let mut item = base();
        item.code_locations_json = "[1]";
        let error = create_finding(workspace.path(), item).unwrap_err();
        assert_eq!(error.message, "'int' object has no attribute 'get'");
        let mut none = base();
        none.code_locations_json = "null";
        let error = create_finding(workspace.path(), none).unwrap_err();
        assert_eq!(error.kind, "TypeError");
        assert_eq!(error.message, "'NoneType' object is not iterable");
        let mut ok = base();
        ok.code_locations_json = r#"[{"fix_after":"x"}]"#;
        create_finding(workspace.path(), ok).unwrap();
    }

    #[test]
    fn numbering_counts_glob_not_max_id() {
        let _clock = Freeze::new();
        let workspace = temp_workspace();
        let findings = workspace.path().join("findings");
        fs::create_dir(&findings).unwrap();
        fs::write(findings.join("vuln-0001.json"), "{}").unwrap();
        fs::write(findings.join("vuln-0003.json"), "{}").unwrap();
        fs::write(findings.join("vuln-bad.json"), "{").unwrap();
        fs::write(findings.join("other.json"), "{}").unwrap();
        fs::write(findings.join("vuln-utf.json"), [0xff, 0xfe]).unwrap();
        let text = create_finding(workspace.path(), base()).unwrap();
        assert!(text.contains("\"id\": \"vuln-0005\""));
        delete_finding(workspace.path(), "vuln-0005", "gone", "").unwrap();
        let next = create_finding(workspace.path(), base()).unwrap();
        assert!(next.contains("\"id\": \"vuln-0006\""));
    }

    #[test]
    fn missing_findings_dir_lists_empty_and_get_misses() {
        let workspace = temp_workspace();
        assert_eq!(
            list_findings(workspace.path(), "", "", "").unwrap(),
            "{\n  \"total\": 0,\n  \"severity_counts\": {},\n  \"findings\": []\n}"
        );
        assert_eq!(
            get_finding(workspace.path(), "vuln-0001").unwrap(),
            "{\n  \"error\": \"finding not found: vuln-0001\"\n}"
        );
    }

    #[test]
    fn create_makes_missing_workspace_and_rejects_findings_file() {
        let _clock = Freeze::new();
        let parent = temp_workspace();
        let missing = parent.path().join("nope").join("ws");
        assert_eq!(create_finding(&missing, base()).unwrap(), filed());
        assert!(missing.join("findings/vuln-0001.json").exists());
        let blocked = temp_workspace();
        fs::write(blocked.path().join("findings"), "x").unwrap();
        let error = create_finding(blocked.path(), base()).unwrap_err();
        assert_eq!(error.kind, "FileExistsError");
        assert!(error.message.contains("[Errno 17] File exists:"));
        assert!(error.message.contains("findings"));
    }

    #[test]
    fn list_filters_counts_and_null_cve_ids_match_python() {
        let workspace = temp_workspace();
        let findings = workspace.path().join("findings");
        fs::create_dir(&findings).unwrap();
        fs::write(
            findings.join("vuln-0001.json"),
            r#"{"id":"vuln-0001","title":"Alpha","description":"one","severity":"HIGH","finding_class":"dynamic","cvss":{"score":9.8},"confidence":"high","cve_ids":["CVE-2024-1234"]}"#,
        )
        .unwrap();
        fs::write(
            findings.join("vuln-0002.json"),
            r#"{"id":"vuln-0002","title":"Beta","description":"two","severity":"high","finding_class":"dependency_cve","cvss":{"score":6.5},"confidence":"low","cve_ids":null}"#,
        )
        .unwrap();
        fs::write(
            findings.join("vuln-0003.json"),
            r#"{"id":"vuln-0003","title":"Gamma","description":"three","severity":"medium","deleted":"yes"}"#,
        )
        .unwrap();
        fs::write(
            findings.join("vuln-0004.json"),
            r#"{"id":"vuln-0004","title":"Delta","description":"four","severity":"low","deleted":false}"#,
        )
        .unwrap();
        fs::write(
            findings.join("vuln-0005.json"),
            r#"{"id":"vuln-0005","title":"Eps","description":"five"}"#,
        )
        .unwrap();
        let all = list_findings(workspace.path(), "", "", "").unwrap();
        assert!(all.contains("\"HIGH\": 1"));
        assert!(all.contains("\"high\": 1"));
        assert!(all.contains("\"unknown\": 1"));
        assert!(all.contains("\"cve_ids\": null"));
        assert!(!all.contains("Gamma"));
        let high = list_findings(workspace.path(), "HIGH", "", "").unwrap();
        assert!(high.contains("\"id\": \"vuln-0002\""));
        assert!(!high.contains("\"id\": \"vuln-0001\""));
        let lower = list_findings(workspace.path(), "high", "", "").unwrap();
        assert_eq!(high, lower);
        let class = list_findings(workspace.path(), "", "dependency_cve", "").unwrap();
        assert!(class.contains("\"total\": 1"));
        let search = list_findings(workspace.path(), "", "", "ALP").unwrap();
        assert!(search.contains("\"id\": \"vuln-0001\""));
        let ordered = temp_workspace();
        let dir = ordered.path().join("findings");
        fs::create_dir(&dir).unwrap();
        fs::write(
            dir.join("vuln-b.json"),
            r#"{"id":"b","title":"B","severity":"low"}"#,
        )
        .unwrap();
        fs::write(
            dir.join("vuln-a.json"),
            r#"{"id":"a","title":"A","severity":"high"}"#,
        )
        .unwrap();
        let text = list_findings(ordered.path(), "", "", "").unwrap();
        let high_at = text.find("\"high\": 1").unwrap();
        let low_at = text.find("\"low\": 1").unwrap();
        assert!(high_at < low_at);
    }

    #[test]
    fn list_raise_paths_match_python() {
        let missing_id = temp_workspace();
        fs::create_dir(missing_id.path().join("findings")).unwrap();
        fs::write(
            missing_id.path().join("findings/vuln-0001.json"),
            r#"{"title":"A"}"#,
        )
        .unwrap();
        let error = list_findings(missing_id.path(), "", "", "").unwrap_err();
        assert_eq!(error.kind, "KeyError");
        assert_eq!(error.message, "'id'");
        let missing_title = temp_workspace();
        fs::create_dir(missing_title.path().join("findings")).unwrap();
        fs::write(
            missing_title.path().join("findings/vuln-0001.json"),
            r#"{"id":"1"}"#,
        )
        .unwrap();
        assert_eq!(
            list_findings(missing_title.path(), "", "", "")
                .unwrap_err()
                .message,
            "'title'"
        );
        let array = temp_workspace();
        fs::create_dir(array.path().join("findings")).unwrap();
        fs::write(array.path().join("findings/vuln-0001.json"), "[]").unwrap();
        let error = list_findings(array.path(), "", "", "").unwrap_err();
        assert_eq!(error.kind, "AttributeError");
        assert_eq!(error.message, "'list' object has no attribute 'get'");
        let int_title = temp_workspace();
        fs::create_dir(int_title.path().join("findings")).unwrap();
        fs::write(
            int_title.path().join("findings/vuln-0001.json"),
            r#"{"id":"1","title":1}"#,
        )
        .unwrap();
        assert_eq!(
            list_findings(int_title.path(), "", "", "a")
                .unwrap_err()
                .message,
            "'int' object has no attribute 'lower'"
        );
        let null_desc = temp_workspace();
        fs::create_dir(null_desc.path().join("findings")).unwrap();
        fs::write(
            null_desc.path().join("findings/vuln-0001.json"),
            r#"{"id":"1","title":"ok","description":null}"#,
        )
        .unwrap();
        assert_eq!(
            list_findings(null_desc.path(), "", "", "zzz")
                .unwrap_err()
                .message,
            "'NoneType' object has no attribute 'lower'"
        );
        let short = temp_workspace();
        fs::create_dir(short.path().join("findings")).unwrap();
        fs::write(
            short.path().join("findings/vuln-0001.json"),
            r#"{"id":"1","title":"hit","description":null}"#,
        )
        .unwrap();
        assert!(
            list_findings(short.path(), "", "", "hit")
                .unwrap()
                .contains("\"total\": 1")
        );
        let cvss = temp_workspace();
        fs::create_dir(cvss.path().join("findings")).unwrap();
        fs::write(
            cvss.path().join("findings/vuln-0001.json"),
            r#"{"id":"1","title":"A","cvss":"x"}"#,
        )
        .unwrap();
        assert_eq!(
            list_findings(cvss.path(), "", "", "").unwrap_err().message,
            "'str' object has no attribute 'get'"
        );
    }

    #[test]
    fn get_returns_raw_text_and_joins_without_sanitizer() {
        let workspace = temp_workspace();
        fs::create_dir(workspace.path().join("findings")).unwrap();
        fs::write(
            workspace.path().join("findings/vuln-0001.json"),
            r#"{"id":"vuln-0001","title":"\u6ce8\u5165"}"#,
        )
        .unwrap();
        assert_eq!(
            get_finding(workspace.path(), "vuln-0001").unwrap(),
            r#"{"id":"vuln-0001","title":"\u6ce8\u5165"}"#
        );
        fs::write(workspace.path().join("secret.json"), "SECRET").unwrap();
        assert_eq!(
            get_finding(workspace.path(), "../secret").unwrap(),
            "SECRET"
        );
        fs::write(workspace.path().join("findings/vuln-bad.json"), [0xff]).unwrap();
        let error = get_finding(workspace.path(), "vuln-bad").unwrap_err();
        assert_eq!(error.kind, "UnicodeDecodeError");
        assert_eq!(
            error.message,
            "'utf-8' codec can't decode byte 0xff in position 0: invalid start byte"
        );
    }

    #[test]
    fn update_recalculates_cvss_and_keeps_going_after_bad_metrics() {
        let _clock = Freeze::new();
        let workspace = temp_workspace();
        create_finding(workspace.path(), base()).unwrap();
        update_finding(
            workspace.path(),
            "vuln-0001",
            r#"{"title":"New","severity_metrics":{"AV":"N","AC":"L","PR":"N","UI":"N","S":"U","C":"L","I":"L","A":"N"}}"#,
            "recalc",
            "agent",
        )
        .unwrap();
        let file = fs::read_to_string(workspace.path().join("findings/vuln-0001.json")).unwrap();
        assert!(file.contains("\"score\": 6.5"));
        assert!(file.contains("\"severity\": \"medium\""));
        assert!(!file.contains("\"severity_metrics\":"));
        assert!(file.contains(
            "\"changed_fields\": [\n        \"title\",\n        \"severity_metrics\"\n      ]"
        ));
        update_finding(
            workspace.path(),
            "vuln-0001",
            r#"{"title":"T2","severity_metrics":{"AV":"Z"}}"#,
            "badcvss",
            "",
        )
        .unwrap();
        let file = fs::read_to_string(workspace.path().join("findings/vuln-0001.json")).unwrap();
        assert!(file.contains("\"title\": \"T2\""));
        assert!(file.contains("\"severity\": \"medium\""));
        assert_eq!(
            update_finding(workspace.path(), "vuln-0001", r#"{"id":"other"}"#, "id", "").unwrap(),
            "{\n  \"updated\": true,\n  \"id\": \"vuln-0001\"\n}"
        );
        let file = fs::read_to_string(workspace.path().join("findings/vuln-0001.json")).unwrap();
        assert!(file.contains("\"id\": \"other\""));
        assert_eq!(
            update_finding(workspace.path(), "nope", "{}", "r", "").unwrap(),
            "{\n  \"error\": \"finding not found: nope\"\n}"
        );
        assert_eq!(
            update_finding(workspace.path(), "vuln-0001", "{", "r", "").unwrap(),
            "{\n  \"error\": \"invalid updates_json\"\n}"
        );
    }

    #[test]
    fn update_and_delete_raise_paths_match_python() {
        let workspace = temp_workspace();
        let findings = workspace.path().join("findings");
        fs::create_dir(&findings).unwrap();
        fs::write(findings.join("vuln-0001.json"), "{").unwrap();
        let error = update_finding(workspace.path(), "vuln-0001", "{}", "r", "").unwrap_err();
        assert_eq!(error.kind, "JSONDecodeError");
        assert_eq!(
            error.message,
            "Expecting property name enclosed in double quotes: line 1 column 2 (char 1)"
        );
        fs::write(findings.join("vuln-0001.json"), "[]").unwrap();
        let error = update_finding(workspace.path(), "vuln-0001", "{}", "r", "").unwrap_err();
        assert_eq!(error.kind, "AttributeError");
        assert_eq!(error.message, "'list' object has no attribute 'setdefault'");
        fs::write(findings.join("vuln-0001.json"), r#"{"id":"vuln-0001"}"#).unwrap();
        let error = update_finding(workspace.path(), "vuln-0001", "[]", "r", "").unwrap_err();
        assert_eq!(error.message, "'list' object has no attribute 'keys'");
        let error = update_finding(
            workspace.path(),
            "vuln-0001",
            r#"{"severity_metrics":[]}"#,
            "r",
            "",
        )
        .unwrap_err();
        assert_eq!(error.kind, "TypeError");
        assert_eq!(
            error.message,
            "list indices must be integers or slices, not str"
        );
        fs::write(
            findings.join("vuln-0001.json"),
            r#"{"id":"vuln-0001","update_history":{}}"#,
        )
        .unwrap();
        let error =
            update_finding(workspace.path(), "vuln-0001", r#"{"title":"x"}"#, "r", "").unwrap_err();
        assert_eq!(error.message, "'dict' object has no attribute 'append'");
        fs::write(findings.join("vuln-0001.json"), "[]").unwrap();
        let error = delete_finding(workspace.path(), "vuln-0001", "r", "").unwrap_err();
        assert_eq!(error.message, "'list' object has no attribute 'get'");
        fs::write(findings.join("vuln-0001.json"), "{").unwrap();
        let error = delete_finding(workspace.path(), "vuln-0001", "r", "").unwrap_err();
        assert_eq!(error.kind, "JSONDecodeError");
        assert_eq!(
            error.message,
            "Expecting property name enclosed in double quotes: line 1 column 2 (char 1)"
        );
        assert_eq!(
            delete_finding(workspace.path(), "nope", "r", "").unwrap(),
            "{\n  \"error\": \"finding not found: nope\"\n}"
        );
        fs::write(findings.join("vuln-0001.json"), r#"{"id":"x"}"#).unwrap();
        let _clock = Freeze::new();
        let deleted = delete_finding(workspace.path(), "vuln-0001", "r", "").unwrap();
        assert!(deleted.contains("\"original_title\": null"));
        assert!(deleted.contains("\"original_severity\": null"));
    }

    #[test]
    fn tools_export_python_names_schemas_and_stay_unattached() {
        let exported = tools();
        let names: Vec<_> = exported
            .iter()
            .map(|tool| tool.name().to_string())
            .collect();
        assert_eq!(names, NAMES);
        let create = exported[0].args_schema();
        assert_eq!(create["properties"]["title"]["type"], "string");
        assert_eq!(create["properties"]["code_locations_json"]["default"], "[]");
        assert_eq!(create["properties"]["agent_name"]["default"], "");
        assert!(
            create["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item == "assumptions")
        );
        assert!(create["properties"].get("workspace_path").is_none());
        assert_eq!(exported[0].description(), CREATE_DOC);
        assert_eq!(exported[1].description(), UPDATE_DOC);
        assert_eq!(
            exported[1].args_schema()["properties"]["agent_name"]["default"],
            ""
        );
        assert_eq!(exported[2].description(), DELETE_DOC);
        assert_eq!(exported[3].description(), LIST_DOC);
        assert_eq!(
            exported[3].args_schema()["properties"]["severity"]["default"],
            ""
        );
        assert_eq!(exported[4].description(), GET_DOC);
        assert_eq!(exported[4].args_schema()["required"][0], "finding_id");
        let backend: BackendRef = Arc::new(StateBackend);
        for role in [
            "analyst",
            "recon",
            "exploit",
            "finding_reporter",
            "finding_verifier",
            "verifier",
            "detector",
        ] {
            let inventories = [
                roles::standard_tools(role, &[], &[], &[], &backend),
                roles::tools_for_role(role, &[], &[], &[], &backend),
            ];
            for inventory in inventories {
                let attached: Vec<_> = inventory
                    .iter()
                    .map(|tool| tool.name().to_string())
                    .collect();
                for name in NAMES {
                    assert!(
                        !attached.iter().any(|item| item == name),
                        "{role} attached {name}"
                    );
                }
            }
        }
    }

    fn untrusted_payload(text: &str) -> String {
        text.strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .unwrap_or(text)
            .to_owned()
    }

    async fn invoke_text(
        name: &str,
        args: Value,
        workspace: Option<&str>,
    ) -> Result<String, String> {
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai("", None, &[messages::ToolCall::new(name, args, "epi-1")]),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Use finding epistemics tools as data.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: tools(),
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .expect("graph");
        let mut state = json!({"messages":[{"role":"user","content":"File a finding"}]});
        if let Some(workspace) = workspace {
            state["workspace_path"] = json!(workspace);
        }
        let output = Arc::new(graph)
            .invoke(state)
            .await
            .map_err(|error| format!("{error:?}"))?
            .value;
        let message = output["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("epi-1"))
            .unwrap();
        Ok(untrusted_payload(&messages::content_text(message)))
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unbound_workspace_returns_retest_json() {
        let text = invoke_text("list_findings", json!({}), None).await.unwrap();
        assert!(text.contains(UNBOUND));
        let empty = invoke_text("get_finding", json!({"finding_id":"vuln-0001"}), Some(""))
            .await
            .unwrap();
        assert!(empty.contains(UNBOUND));
        assert!(!empty.contains("/workspace"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn bound_wrapper_output_equals_path_function() {
        let _clock = Freeze::new();
        let workspace = temp_workspace();
        let args = json!({
            "title": "SQL injection",
            "description": "login bypass",
            "finding_class": "dynamic",
            "severity_metrics_json": METRICS,
            "evidence": "proof",
            "assumptions": "none",
            "counterevidence": "maybe waf",
            "confidence": "high"
        });
        let text = invoke_text(
            "create_finding",
            args,
            Some(workspace.path().to_str().unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(text, filed());
        assert_eq!(
            invoke_text(
                "list_findings",
                json!({}),
                Some(workspace.path().to_str().unwrap()),
            )
            .await
            .unwrap(),
            list_findings(workspace.path(), "", "", "").unwrap()
        );
        assert_eq!(
            invoke_text(
                "get_finding",
                json!({"finding_id":"vuln-0001"}),
                Some(workspace.path().to_str().unwrap()),
            )
            .await
            .unwrap(),
            get_finding(workspace.path(), "vuln-0001").unwrap()
        );
    }

    #[test]
    fn json_nesting_is_limited() {
        let limit = crate::python_tool::MAX_JSON_DEPTH;
        let nested = |depth: usize| "[".repeat(depth) + &"]".repeat(depth);
        assert!(parse_json(&nested(limit)).is_ok());
        assert!(parse_json(&nested(limit + 1)).is_err());
        assert!(parse_json(&"{\"a\":".repeat(200_000)).is_err());
        let siblings = format!("[{}]", vec!["[]"; limit + 1].join(","));
        assert!(parse_json(&siblings).is_ok());
    }
}
