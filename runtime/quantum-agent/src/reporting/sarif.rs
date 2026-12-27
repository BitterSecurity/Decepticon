use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::thread;
use std::time::{Duration, Instant};

use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::{BackendRef, Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::kg::{
    KnowledgeGraph, Node, load_engagement_graph, prop_or_empty, python_json, python_str,
    python_truthy, valid_engagement,
};
use crate::workspace::{LOCKED_ROE_ERROR, WorkspaceScope};

const SARIF_VERSION: &str = "2.1.0";
const SARIF_SCHEMA: &str =
    "https://docs.oasis-open.org/sarif/sarif/v2.1.0/errata01/os/schemas/sarif-schema-2.1.0.json";
const DRIVER_NAME: &str = "Decepticon";
const DRIVER_INFORMATION_URI: &str = "https://github.com/BitterSecurity/Decepticon";
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
static RULE_ID_SAFE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^A-Za-z0-9_.\-:]+").expect("rule id"));

struct OwnedScope {
    engagement_name: String,
    graph_label: String,
    workspace: String,
}

pub fn render_sarif(graph: &KnowledgeGraph, engagement_id: &str) -> String {
    let mut nodes: Vec<&Node> = graph
        .nodes
        .values()
        .filter(|node| matches!(node.kind.as_str(), "Vulnerability" | "Finding"))
        .collect();
    nodes.sort_by(|left, right| left.created_at.total_cmp(&right.created_at));
    let mut rules = Vec::new();
    let mut rule_index_by_id = Map::new();
    for node in &nodes {
        let rule_id = stable_rule_id(node);
        if rule_index_by_id.contains_key(&rule_id) {
            continue;
        }
        let title = node_title(node);
        let description = node_description(node, &title);
        rule_index_by_id.insert(rule_id.clone(), json!(rules.len()));
        rules.push(json!({
            "id": rule_id,
            "name": title,
            "shortDescription": {"text": title},
            "fullDescription": {"text": description},
            "defaultConfiguration": {
                "level": sarif_level(node.props.get("severity"), node.props.get("cvss_score"))
            }
        }));
    }
    let results: Vec<Value> = nodes
        .iter()
        .map(|node| result_for(node, &rule_index_by_id))
        .collect();
    python_json(&json!({
        "$schema": SARIF_SCHEMA,
        "version": SARIF_VERSION,
        "runs": [{
            "tool": {"driver": {"name": DRIVER_NAME, "informationUri": DRIVER_INFORMATION_URI, "rules": rules}},
            "automationDetails": {"id": format!("{engagement_id}/sarif")},
            "results": results,
        }]
    }))
}

pub async fn render_sarif_scoped(
    engagement_id: &str,
    output_path: &str,
    state: &Value,
    config: Option<&Value>,
    backend: &BackendRef,
    graph: Option<&KnowledgeGraph>,
) -> Result<Value, String> {
    let scope = resolve_owned_scope(state, config)?;
    if scope.workspace != "/workspace"
        && scope.workspace != format!("/workspace/{}", scope.engagement_name)
    {
        return Err("engagement workspace mismatch".into());
    }
    let workspace =
        WorkspaceScope::new(Some(&scope.workspace), false).map_err(|error| error.to_string())?;
    let real_path = workspace.real(Some(&output_path.replace('\\', "/")))?;
    if workspace.roe_locked(&real_path) {
        return Err(LOCKED_ROE_ERROR.into());
    }
    let loaded;
    let graph = match graph {
        Some(graph) => graph,
        None => {
            loaded = load_engagement_graph(&scope.graph_label).await?;
            &loaded
        }
    };
    let text = render_sarif(graph, engagement_id);
    let parsed: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
    let content = text.into_bytes();
    if content.len() > MAX_OUTPUT_BYTES {
        return Err("SARIF output exceeds 1 MiB".into());
    }
    let bytes = content.len();
    let mut cx = BackendCx::new(state, None, config.cloned());
    let replies = backend
        .upload_files(&mut cx, &[(output_path.to_owned(), content)])
        .ok_or_else(|| "upload_files unsupported".to_string())?
        .await;
    if replies.len() != 1 || replies[0].path != output_path {
        return Err("sandbox write response mismatch".into());
    }
    if let Some(error) = replies[0].error.as_deref() {
        if error == LOCKED_ROE_ERROR {
            return Err(LOCKED_ROE_ERROR.into());
        }
        return Err(format!("sandbox write failed: {error}"));
    }
    Ok(json!({
        "engagement_id": engagement_id,
        "path": output_path,
        "bytes": bytes,
        "results": parsed["runs"][0]["results"].as_array().map(Vec::len).unwrap_or(0),
    }))
}

pub fn tool(backend: BackendRef) -> ToolRef {
    tool_fn(
        "report_sarif",
        "Export the current graph as SARIF into the owned sandbox workspace.",
        json!({
            "type": "object",
            "properties": {
                "engagement_id": {"type": "string"},
                "output_path": {"type": "string"}
            },
            "required": ["engagement_id", "output_path"]
        }),
        move |args, runtime: ToolRuntime| {
            let backend = backend.clone();
            async move {
                let engagement_id = args
                    .get("engagement_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let output_path = args
                    .get("output_path")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let config = runtime.ctx.context().cloned();
                match render_sarif_scoped(
                    engagement_id,
                    output_path,
                    &runtime.state,
                    config.as_ref(),
                    &backend,
                    None,
                )
                .await
                {
                    Ok(value) => Ok::<_, Fail>(value),
                    Err(error) => Err(Fail::Py("ValueError", error)),
                }
            }
        },
    )
    .into_ref()
}

const ENHANCED_SARIF_SCHEMA: &str = "https://raw.githubusercontent.com/oasis-tcs/sarif-spec/main/sarif-2.1/schema/sarif-schema-2.1.0.json";
const UNBOUND_WORKSPACE: &str = "no engagement workspace is bound to this tool call; the run state carries workspace_path and EngagementContextMiddleware binds it per call";
const ENHANCED_SARIF_DESCRIPTION: &str = "Generate an enhanced SARIF 2.1.0 report from engagement findings.\n\nWHEN TO USE: At engagement end for CI/CD integration or code-scanning\ntool import (GitHub Advanced Security, CodeQL, etc.).\n\nIncludes STRIDE tags, security-severity, partial fingerprints,\nfix suggestions, coverage results, and git provenance.";

#[derive(Clone, Debug)]
enum PyJson {
    Null,
    Bool(bool),
    Int(String),
    Float(f64),
    String(String),
    Array(Vec<PyJson>),
    Object(Vec<(String, PyJson)>),
}

#[derive(Clone, Debug)]
struct PyFail {
    kind: &'static str,
    message: String,
}

impl PyFail {
    fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

fn cwe_stride(cwe: &str) -> Option<&'static str> {
    Some(match cwe {
        "CWE-287" | "CWE-290" | "CWE-294" | "CWE-384" | "CWE-613" => "spoofing",
        "CWE-20" | "CWE-74" | "CWE-79" | "CWE-89" | "CWE-94" | "CWE-352" => "tampering",
        "CWE-117" | "CWE-223" | "CWE-778" => "repudiation",
        "CWE-200" | "CWE-209" | "CWE-319" | "CWE-532" | "CWE-611" | "CWE-918" => {
            "information_disclosure"
        }
        "CWE-400" | "CWE-770" | "CWE-834" => "denial_of_service",
        "CWE-250" | "CWE-269" | "CWE-276" | "CWE-732" | "CWE-863" | "CWE-862" => {
            "elevation_of_privilege"
        }
        _ => return None,
    })
}

fn bound_workspace(state: &Value) -> Option<&Path> {
    state
        .get("workspace_path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
        .map(Path::new)
}

pub fn enhanced_tool() -> ToolRef {
    tool_fn(
        "generate_enhanced_sarif",
        ENHANCED_SARIF_DESCRIPTION,
        json!({
            "type": "object",
            "properties": {
                "output_path": {"type": "string", "default": ""}
            }
        }),
        |args, runtime: ToolRuntime| async move {
            let Some(workspace) = bound_workspace(&runtime.state) else {
                return Ok::<_, Fail>(Value::String(python_json(
                    &json!({"error": UNBOUND_WORKSPACE}),
                )));
            };
            let output_path = match args.get("output_path") {
                None => "",
                Some(Value::String(path)) => path.as_str(),
                Some(_) => {
                    return Err(Fail::Py(
                        "ValidationError",
                        "output_path must be a string".into(),
                    ));
                }
            };
            match generate_enhanced_sarif(workspace, output_path) {
                Ok(payload) => Ok(Value::String(payload)),
                Err(error) => Err(Fail::Py(error.kind, error.message)),
            }
        },
    )
    .into_ref()
}

fn generate_enhanced_sarif(workspace: &Path, output_path: &str) -> Result<String, PyFail> {
    let findings_dir = workspace.join("findings");
    let chosen = if output_path.is_empty() {
        let export_dir = workspace.join("export");
        fs::create_dir_all(&export_dir).map_err(io_fail)?;
        export_dir.join("results.sarif")
    } else {
        PathBuf::from(output_path)
    };
    let chosen_text = if output_path.is_empty() {
        chosen.to_string_lossy().into_owned()
    } else {
        output_path.to_string()
    };

    let mut findings = Vec::new();
    if findings_dir.exists() {
        let mut paths: Vec<PathBuf> = fs::read_dir(&findings_dir)
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                    .filter(|path| {
                        path.file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| {
                                name.starts_with("vuln-") && name.ends_with(".json")
                            })
                    })
                    .collect()
            })
            .unwrap_or_default();
        paths.sort();
        for path in paths {
            if let Some(finding) = load_finding(&path) {
                findings.push(finding);
            }
        }
    }

    let mut rules = Vec::new();
    let mut results = Vec::new();
    for finding in &findings {
        let rule_id = finding_get(finding, "id")
            .cloned()
            .unwrap_or(PyJson::String("unknown".into()));
        let cvss = match finding_get(finding, "cvss") {
            None => PyJson::Object(Vec::new()),
            Some(value) => value.clone(),
        };
        let cvss_score = object_get(&cvss, "score")?
            .cloned()
            .unwrap_or(PyJson::Float(0.0));
        let cvss_vector = object_get(&cvss, "vector")?
            .cloned()
            .unwrap_or(PyJson::String(String::new()));
        let cwe_ids = finding_get(finding, "cwe_ids")
            .cloned()
            .unwrap_or(PyJson::Array(Vec::new()));
        let cwe_items = iterate_cwe(&cwe_ids)?;
        let mut stride_tags = Vec::new();
        for cwe in &cwe_items {
            let key = match cwe {
                PyJson::String(key) => key.clone(),
                other => py_str(other),
            };
            if let Some(tag) = cwe_stride(&key)
                && !stride_tags.contains(&tag)
            {
                stride_tags.push(tag);
            }
        }
        let title = finding_get(finding, "title")
            .cloned()
            .unwrap_or(PyJson::String(String::new()));
        let description = finding_get(finding, "description")
            .cloned()
            .unwrap_or(PyJson::String(String::new()));
        let mut tags = vec![PyJson::String("security".into())];
        tags.extend(
            stride_tags
                .into_iter()
                .map(|tag| PyJson::String(tag.into())),
        );
        for cwe in &cwe_items {
            tags.push(PyJson::String(format!("cwe/{}", py_str(cwe))));
        }
        let mut properties = vec![
            (
                "security-severity".into(),
                PyJson::String(py_str(&cvss_score)),
            ),
            ("tags".into(), PyJson::Array(tags)),
        ];
        if py_truthy(&cvss_vector) {
            properties.push(("cvss-vector".into(), cvss_vector));
        }
        rules.push(PyJson::Object(vec![
            ("id".into(), rule_id.clone()),
            ("name".into(), title.clone()),
            (
                "shortDescription".into(),
                PyJson::Object(vec![("text".into(), title)]),
            ),
            (
                "fullDescription".into(),
                PyJson::Object(vec![("text".into(), py_slice(&description, 2000)?)]),
            ),
            ("properties".into(), PyJson::Object(properties)),
        ]));

        let severity = finding_get(finding, "severity")
            .cloned()
            .unwrap_or(PyJson::String("low".into()));
        let level = match severity {
            PyJson::String(ref text) if text == "critical" || text == "high" => "error",
            PyJson::String(ref text) if text == "medium" => "warning",
            PyJson::String(ref text) if text == "low" => "note",
            _ => "note",
        };
        let mut result = vec![
            ("ruleId".into(), rule_id.clone()),
            ("level".into(), PyJson::String(level.into())),
            (
                "message".into(),
                PyJson::Object(vec![("text".into(), py_slice(&description, 1000)?)]),
            ),
        ];
        let locations_value = finding_get(finding, "code_locations")
            .cloned()
            .unwrap_or(PyJson::Array(Vec::new()));
        let location_items = iterate_locations(&locations_value)?;
        let mut locations = Vec::new();
        let mut fixes = Vec::new();
        let mut fingerprint = None;
        for loc in location_items {
            let file = object_get(&loc, "file")?
                .cloned()
                .unwrap_or(PyJson::String(String::new()));
            let start_line = object_get(&loc, "start_line")?
                .cloned()
                .unwrap_or(PyJson::Int("1".into()));
            let end_line = object_get(&loc, "end_line")?
                .cloned()
                .unwrap_or_else(|| start_line.clone());
            locations.push(PyJson::Object(vec![(
                "physicalLocation".into(),
                PyJson::Object(vec![
                    (
                        "artifactLocation".into(),
                        PyJson::Object(vec![("uri".into(), file.clone())]),
                    ),
                    (
                        "region".into(),
                        PyJson::Object(vec![
                            ("startLine".into(), start_line.clone()),
                            ("endLine".into(), end_line.clone()),
                        ]),
                    ),
                ]),
            )]));
            let hash_line = object_get(&loc, "start_line")?
                .cloned()
                .unwrap_or(PyJson::Int("0".into()));
            fingerprint = Some(partial_fingerprint(&rule_id, &file, &hash_line));
            if let Some(fix_after) = object_get(&loc, "fix_after")?
                && py_truthy(fix_after)
            {
                fixes.push(PyJson::Object(vec![
                    (
                        "description".into(),
                        PyJson::Object(vec![(
                            "text".into(),
                            PyJson::String(format!("Apply fix for {}", py_str(&rule_id))),
                        )]),
                    ),
                    (
                        "artifactChanges".into(),
                        PyJson::Array(vec![PyJson::Object(vec![
                            (
                                "artifactLocation".into(),
                                PyJson::Object(vec![("uri".into(), file)]),
                            ),
                            (
                                "replacements".into(),
                                PyJson::Array(vec![PyJson::Object(vec![
                                    (
                                        "deletedRegion".into(),
                                        PyJson::Object(vec![
                                            ("startLine".into(), start_line),
                                            ("endLine".into(), end_line),
                                        ]),
                                    ),
                                    (
                                        "insertedContent".into(),
                                        PyJson::Object(vec![("text".into(), fix_after.clone())]),
                                    ),
                                ])]),
                            ),
                        ])]),
                    ),
                ]));
            }
        }
        if let Some(hash) = fingerprint {
            result.push((
                "partialFingerprints".into(),
                PyJson::Object(vec![(
                    "primaryLocationLineHash".into(),
                    PyJson::String(hash),
                )]),
            ));
        }
        if !locations.is_empty() {
            result.push(("locations".into(), PyJson::Array(locations)));
        }
        if !fixes.is_empty() {
            result.push(("fixes".into(), PyJson::Array(fixes)));
        }
        results.push(PyJson::Object(result));
    }

    let finding_count = findings.len();
    append_coverage(workspace, &mut results);
    let provenance = git_provenance(workspace);
    let mut version_control = Vec::new();
    if let Some(provenance) = &provenance {
        version_control.push(PyJson::Object(vec![
            (
                "repositoryUri".into(),
                PyJson::String(provenance.repository_uri.clone()),
            ),
            (
                "revisionId".into(),
                PyJson::String(provenance.commit_sha.clone()),
            ),
            ("branch".into(), PyJson::String(provenance.branch.clone())),
        ]));
    }
    let sarif = PyJson::Object(vec![
        (
            "$schema".into(),
            PyJson::String(ENHANCED_SARIF_SCHEMA.into()),
        ),
        ("version".into(), PyJson::String(SARIF_VERSION.into())),
        (
            "runs".into(),
            PyJson::Array(vec![PyJson::Object(vec![
                (
                    "tool".into(),
                    PyJson::Object(vec![(
                        "driver".into(),
                        PyJson::Object(vec![
                            ("name".into(), PyJson::String(DRIVER_NAME.into())),
                            (
                                "informationUri".into(),
                                PyJson::String(DRIVER_INFORMATION_URI.into()),
                            ),
                            ("rules".into(), PyJson::Array(rules)),
                        ]),
                    )]),
                ),
                (
                    "invocations".into(),
                    PyJson::Array(vec![PyJson::Object(vec![(
                        "executionSuccessful".into(),
                        PyJson::Bool(true),
                    )])]),
                ),
                ("results".into(), PyJson::Array(results.clone())),
                (
                    "versionControlProvenance".into(),
                    PyJson::Array(version_control),
                ),
            ])]),
        ),
    ]);

    if let Some(parent) = chosen.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|error| parent_fail(parent, error))?;
    }
    if chosen.is_dir() {
        return Err(PyFail::new(
            "IsADirectoryError",
            format!("[Errno 21] Is a directory: '{}'", chosen.display()),
        ));
    }
    fs::write(&chosen, dump_py(&sarif, true)).map_err(io_fail)?;

    Ok(python_json(&json!({
        "generated": true,
        "path": chosen_text,
        "findings": finding_count,
        "coverage_results": results.len() - finding_count,
        "has_git_provenance": provenance.is_some(),
    })))
}

fn finding_get<'a>(finding: &'a PyJson, key: &str) -> Option<&'a PyJson> {
    match finding {
        PyJson::Object(entries) => entries
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value),
        _ => None,
    }
}

fn object_get<'a>(value: &'a PyJson, key: &str) -> Result<Option<&'a PyJson>, PyFail> {
    match value {
        PyJson::Object(entries) => Ok(entries
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, item)| item)),
        other => Err(PyFail::new(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", py_type(other)),
        )),
    }
}

fn load_finding(path: &Path) -> Option<PyJson> {
    let bytes = fs::read(path).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let value = parse_py_json(&text).ok()?;
    match &value {
        PyJson::Object(_) => {
            if finding_get(&value, "deleted").is_some_and(py_truthy) {
                None
            } else {
                Some(value)
            }
        }
        _ => None,
    }
}

fn iterate_cwe(value: &PyJson) -> Result<Vec<PyJson>, PyFail> {
    match value {
        PyJson::Array(items) => Ok(items.clone()),
        PyJson::String(text) => Ok(text
            .chars()
            .map(|ch| PyJson::String(ch.to_string()))
            .collect()),
        PyJson::Object(entries) => Ok(entries
            .iter()
            .map(|(key, _)| PyJson::String(key.clone()))
            .collect()),
        other => Err(PyFail::new(
            "TypeError",
            format!("'{}' object is not iterable", py_type(other)),
        )),
    }
}

fn iterate_locations(value: &PyJson) -> Result<Vec<PyJson>, PyFail> {
    match value {
        PyJson::Array(items) => Ok(items.clone()),
        PyJson::String(text) => Ok(text
            .chars()
            .map(|ch| PyJson::String(ch.to_string()))
            .collect()),
        PyJson::Object(entries) => Ok(entries
            .iter()
            .map(|(key, _)| PyJson::String(key.clone()))
            .collect()),
        PyJson::Null => Err(PyFail::new(
            "TypeError",
            "'NoneType' object is not iterable",
        )),
        other => Err(PyFail::new(
            "TypeError",
            format!("'{}' object is not iterable", py_type(other)),
        )),
    }
}

fn py_slice(value: &PyJson, limit: usize) -> Result<PyJson, PyFail> {
    match value {
        PyJson::String(text) => Ok(PyJson::String(text.chars().take(limit).collect())),
        PyJson::Array(items) => Ok(PyJson::Array(items.iter().take(limit).cloned().collect())),
        PyJson::Object(_) => Err(PyFail::new(
            "KeyError",
            format!("slice(None, {limit}, None)"),
        )),
        other => Err(PyFail::new(
            "TypeError",
            format!("'{}' object is not subscriptable", py_type(other)),
        )),
    }
}

fn py_truthy(value: &PyJson) -> bool {
    match value {
        PyJson::Null | PyJson::Bool(false) => false,
        PyJson::Bool(true) => true,
        PyJson::Int(text) => text
            .parse::<i128>()
            .map(|number| number != 0)
            .unwrap_or(true),
        PyJson::Float(number) => *number != 0.0,
        PyJson::String(text) => !text.is_empty(),
        PyJson::Array(items) => !items.is_empty(),
        PyJson::Object(entries) => !entries.is_empty(),
    }
}

fn py_type(value: &PyJson) -> &'static str {
    match value {
        PyJson::Null => "NoneType",
        PyJson::Bool(_) => "bool",
        PyJson::Int(_) => "int",
        PyJson::Float(_) => "float",
        PyJson::String(_) => "str",
        PyJson::Array(_) => "list",
        PyJson::Object(_) => "dict",
    }
}

fn py_str(value: &PyJson) -> String {
    match value {
        PyJson::Null => "None".into(),
        PyJson::Bool(true) => "True".into(),
        PyJson::Bool(false) => "False".into(),
        PyJson::Int(text) => text.clone(),
        PyJson::Float(number) => py_float_str(*number),
        PyJson::String(text) => text.clone(),
        PyJson::Array(_) | PyJson::Object(_) => py_repr(value),
    }
}

fn py_repr(value: &PyJson) -> String {
    match value {
        PyJson::String(text) => py_quote(text),
        PyJson::Array(items) => format!(
            "[{}]",
            items.iter().map(py_repr).collect::<Vec<_>>().join(", ")
        ),
        PyJson::Object(entries) => format!(
            "{{{}}}",
            entries
                .iter()
                .map(|(key, item)| format!("{}: {}", py_quote(key), py_repr(item)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => py_str(other),
    }
}

fn py_quote(value: &str) -> String {
    let quote = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut result = String::from(quote);
    for character in value.chars() {
        match character {
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            c if c == quote => {
                result.push('\\');
                result.push(c);
            }
            c => result.push(c),
        }
    }
    result.push(quote);
    result
}

fn py_float_str(number: f64) -> String {
    if number.is_nan() {
        "nan".into()
    } else if number.is_infinite() {
        if number.is_sign_negative() {
            "-inf".into()
        } else {
            "inf".into()
        }
    } else if number.fract() == 0.0 {
        format!("{number:.1}")
    } else {
        let text = number.to_string();
        if text.contains('.') || text.contains('e') || text.contains('E') {
            text
        } else {
            format!("{text}.0")
        }
    }
}

fn py_float_dump(number: f64) -> String {
    if number.is_nan() {
        "NaN".into()
    } else if number.is_infinite() {
        if number.is_sign_negative() {
            "-Infinity".into()
        } else {
            "Infinity".into()
        }
    } else {
        let dumped = serde_json::Number::from_f64(number)
            .map(|value| value.to_string())
            .unwrap_or_else(|| number.to_string());
        if dumped.contains('.') || dumped.contains('e') || dumped.contains('E') {
            dumped
        } else {
            format!("{dumped}.0")
        }
    }
}

fn partial_fingerprint(rule_id: &PyJson, uri: &PyJson, line: &PyJson) -> String {
    let data = format!("{}:{}:{}", py_str(rule_id), py_str(uri), py_str(line));
    let digest = format!("{:x}", Sha256::digest(data.as_bytes()));
    digest[..16].to_string()
}

fn append_coverage(workspace: &Path, results: &mut Vec<PyJson>) {
    let path = workspace.join("coverage.json");
    if !path.exists() {
        return;
    }
    let Ok(bytes) = fs::read(&path) else {
        return;
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return;
    };
    let Ok(cov) = parse_py_json(&text) else {
        return;
    };
    let PyJson::Object(_) = cov else {
        return;
    };
    let entries = finding_get(&cov, "entries")
        .cloned()
        .unwrap_or(PyJson::Array(Vec::new()));
    let PyJson::Array(entries) = entries else {
        return;
    };
    for entry in entries {
        let outcome = match object_get(&entry, "outcome") {
            Ok(Some(value)) => value.clone(),
            Ok(None) => PyJson::String(String::new()),
            Err(_) => return,
        };
        if matches!(outcome, PyJson::Array(_) | PyJson::Object(_)) {
            return;
        }
        let kind = match &outcome {
            PyJson::String(text) if text == "no_issue_found" || text == "ruled_out" => Some("pass"),
            PyJson::String(text) if text == "not_applicable" => Some("notApplicable"),
            PyJson::String(text) if text == "needs_follow_up" => Some("open"),
            _ => None,
        };
        let reported = matches!(&outcome, PyJson::String(text) if text == "reported");
        if let Some(kind) = kind
            && !reported
        {
            let risk_value = match object_get(&entry, "risk_area") {
                Ok(value) => value.cloned(),
                Err(_) => return,
            };
            let surface_value = match object_get(&entry, "surface") {
                Ok(value) => value.cloned(),
                Err(_) => return,
            };
            let rule_risk = match &risk_value {
                Some(value) => py_str(value),
                None => "unknown".into(),
            };
            let surface = surface_value.as_ref().map(py_str).unwrap_or_default();
            let risk_text = risk_value.as_ref().map(py_str).unwrap_or_default();
            results.push(PyJson::Object(vec![
                (
                    "ruleId".into(),
                    PyJson::String(format!("coverage/{rule_risk}")),
                ),
                ("kind".into(), PyJson::String(kind.into())),
                ("level".into(), PyJson::String("none".into())),
                (
                    "message".into(),
                    PyJson::Object(vec![(
                        "text".into(),
                        PyJson::String(format!("{surface}: {risk_text} - {}", py_str(&outcome))),
                    )]),
                ),
            ]));
        }
    }
}

struct GitProvenance {
    commit_sha: String,
    branch: String,
    repository_uri: String,
}

fn git_provenance(workspace: &Path) -> Option<GitProvenance> {
    let commit_sha = git_stdout(workspace, &["rev-parse", "HEAD"])?;
    if commit_sha.is_empty() {
        return None;
    }
    let branch = git_stdout(workspace, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    let repository_uri =
        git_stdout(workspace, &["remote", "get-url", "origin"]).unwrap_or_default();
    Some(GitProvenance {
        commit_sha,
        branch,
        repository_uri,
    })
}

fn git_stdout(workspace: &Path, args: &[&str]) -> Option<String> {
    let mut child = Command::new("git")
        .args(args)
        .current_dir(workspace)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let mut stdout = String::new();
                child.stdout.take()?.read_to_string(&mut stdout).ok()?;
                return Some(stdout.trim().to_string());
            }
            Ok(None) if started.elapsed() >= Duration::from_secs(5) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => thread::sleep(Duration::from_millis(15)),
            Err(_) => return None,
        }
    }
}

fn io_fail(error: std::io::Error) -> PyFail {
    PyFail::new("OSError", error.to_string())
}

fn parent_fail(parent: &Path, error: std::io::Error) -> PyFail {
    if parent.exists() && parent.is_file() {
        PyFail::new(
            "FileExistsError",
            format!("[Errno 17] File exists: '{}'", parent.display()),
        )
    } else {
        io_fail(error)
    }
}

fn dump_py(value: &PyJson, ensure_ascii: bool) -> String {
    let mut out = String::new();
    dump_py_into(value, ensure_ascii, 0, &mut out);
    out
}

fn dump_py_into(value: &PyJson, ensure_ascii: bool, indent: usize, out: &mut String) {
    match value {
        PyJson::Null => out.push_str("null"),
        PyJson::Bool(true) => out.push_str("true"),
        PyJson::Bool(false) => out.push_str("false"),
        PyJson::Int(text) => out.push_str(text),
        PyJson::Float(number) => out.push_str(&py_float_dump(*number)),
        PyJson::String(text) => dump_py_string(text, ensure_ascii, out),
        PyJson::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            for (index, item) in items.iter().enumerate() {
                pad(indent + 1, out);
                dump_py_into(item, ensure_ascii, indent + 1, out);
                if index + 1 != items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            pad(indent, out);
            out.push(']');
        }
        PyJson::Object(entries) => {
            if entries.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            for (index, (key, item)) in entries.iter().enumerate() {
                pad(indent + 1, out);
                dump_py_string(key, ensure_ascii, out);
                out.push_str(": ");
                dump_py_into(item, ensure_ascii, indent + 1, out);
                if index + 1 != entries.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            pad(indent, out);
            out.push('}');
        }
    }
}

fn pad(indent: usize, out: &mut String) {
    for _ in 0..indent {
        out.push_str("  ");
    }
}

fn dump_py_string(text: &str, ensure_ascii: bool, out: &mut String) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() || (ensure_ascii && !c.is_ascii()) => {
                let code = c as u32;
                if code > 0xFFFF {
                    let pair = code - 0x10000;
                    let high = 0xD800 + (pair >> 10);
                    let low = 0xDC00 + (pair & 0x3FF);
                    out.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
                } else {
                    out.push_str(&format!("\\u{code:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn parse_py_json(text: &str) -> Result<PyJson, ()> {
    let mut parser = Parser {
        chars: text.chars().collect(),
        index: 0,
        depth: 0,
    };
    parser.skip();
    let value = parser.value()?;
    parser.skip();
    if parser.index != parser.chars.len() {
        return Err(());
    }
    Ok(value)
}

struct Parser {
    chars: Vec<char>,
    index: usize,
    depth: usize,
}

impl Parser {
    fn skip(&mut self) {
        while matches!(self.peek(), Some(' ' | '\n' | '\r' | '\t')) {
            self.index += 1;
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.index).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let current = self.peek()?;
        self.index += 1;
        Some(current)
    }

    fn value(&mut self) -> Result<PyJson, ()> {
        self.skip();
        match self.peek() {
            Some('n') => self.literal("null", PyJson::Null),
            Some('t') => self.literal("true", PyJson::Bool(true)),
            Some('f') => self.literal("false", PyJson::Bool(false)),
            Some('N') => self.literal("NaN", PyJson::Float(f64::NAN)),
            Some('I') => self.literal("Infinity", PyJson::Float(f64::INFINITY)),
            Some('"') => self.string().map(PyJson::String),
            Some('[') => self.array(),
            Some('{') => self.object(),
            Some('-') | Some('0'..='9') => self.number(),
            _ => Err(()),
        }
    }

    /// A value inside an array or object. Too deep a file would overflow the
    /// stack, so it counts as malformed.
    fn nested(&mut self) -> Result<PyJson, ()> {
        self.depth += 1;
        if self.depth > crate::python_tool::MAX_JSON_DEPTH {
            return Err(());
        }
        let value = self.value()?;
        self.depth -= 1;
        Ok(value)
    }

    fn literal(&mut self, text: &str, value: PyJson) -> Result<PyJson, ()> {
        for expected in text.chars() {
            if self.bump() != Some(expected) {
                return Err(());
            }
        }
        Ok(value)
    }

    fn string(&mut self) -> Result<String, ()> {
        if self.bump() != Some('"') {
            return Err(());
        }
        let mut out = String::new();
        loop {
            match self.bump() {
                Some('"') => return Ok(out),
                Some('\\') => match self.bump() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('/') => out.push('/'),
                    Some('b') => out.push('\u{08}'),
                    Some('f') => out.push('\u{0c}'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('u') => out.push(self.unicode_escape()?),
                    _ => return Err(()),
                },
                Some(c) if c.is_control() => return Err(()),
                Some(c) => out.push(c),
                None => return Err(()),
            }
        }
    }

    fn unicode_escape(&mut self) -> Result<char, ()> {
        let high = self.hex4()?;
        if (0xD800..=0xDBFF).contains(&high) {
            if self.bump() != Some('\\') || self.bump() != Some('u') {
                return Err(());
            }
            let low = self.hex4()?;
            if !(0xDC00..=0xDFFF).contains(&low) {
                return Err(());
            }
            let code = 0x10000 + (((high - 0xD800) << 10) | (low - 0xDC00));
            char::from_u32(code).ok_or(())
        } else {
            char::from_u32(high).ok_or(())
        }
    }

    fn hex4(&mut self) -> Result<u32, ()> {
        let mut value = 0;
        for _ in 0..4 {
            let digit = self.bump().and_then(|c| c.to_digit(16)).ok_or(())?;
            value = (value << 4) | digit;
        }
        Ok(value)
    }

    fn array(&mut self) -> Result<PyJson, ()> {
        self.bump();
        self.skip();
        let mut items = Vec::new();
        if self.peek() == Some(']') {
            self.bump();
            return Ok(PyJson::Array(items));
        }
        loop {
            items.push(self.nested()?);
            self.skip();
            match self.bump() {
                Some(',') => {
                    self.skip();
                    if self.peek() == Some(']') {
                        return Err(());
                    }
                }
                Some(']') => return Ok(PyJson::Array(items)),
                _ => return Err(()),
            }
        }
    }

    fn object(&mut self) -> Result<PyJson, ()> {
        self.bump();
        self.skip();
        let mut entries: Vec<(String, PyJson)> = Vec::new();
        if self.peek() == Some('}') {
            self.bump();
            return Ok(PyJson::Object(entries));
        }
        loop {
            self.skip();
            let key = self.string()?;
            self.skip();
            if self.bump() != Some(':') {
                return Err(());
            }
            let value = self.nested()?;
            if let Some(existing) = entries.iter_mut().find(|(name, _)| name == &key) {
                existing.1 = value;
            } else {
                entries.push((key, value));
            }
            self.skip();
            match self.bump() {
                Some(',') => {
                    self.skip();
                    if self.peek() == Some('}') {
                        return Err(());
                    }
                }
                Some('}') => return Ok(PyJson::Object(entries)),
                _ => return Err(()),
            }
        }
    }

    fn number(&mut self) -> Result<PyJson, ()> {
        let start = self.index;
        if self.peek() == Some('-') {
            self.bump();
            if self.peek() == Some('I') {
                self.literal("Infinity", PyJson::Float(f64::NEG_INFINITY))?;
                return Ok(PyJson::Float(f64::NEG_INFINITY));
            }
        }
        if self.peek() == Some('0') {
            self.bump();
        } else if matches!(self.peek(), Some('1'..='9')) {
            self.bump();
            while matches!(self.peek(), Some('0'..='9')) {
                self.bump();
            }
        } else {
            return Err(());
        }
        let mut is_float = false;
        if self.peek() == Some('.') {
            is_float = true;
            self.bump();
            if !matches!(self.peek(), Some('0'..='9')) {
                return Err(());
            }
            while matches!(self.peek(), Some('0'..='9')) {
                self.bump();
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            is_float = true;
            self.bump();
            if matches!(self.peek(), Some('+' | '-')) {
                self.bump();
            }
            if !matches!(self.peek(), Some('0'..='9')) {
                return Err(());
            }
            while matches!(self.peek(), Some('0'..='9')) {
                self.bump();
            }
        }
        let token: String = self.chars[start..self.index].iter().collect();
        if is_float {
            token.parse::<f64>().map(PyJson::Float).map_err(|_| ())
        } else {
            Ok(PyJson::Int(token))
        }
    }
}

fn resolve_owned_scope(state: &Value, config: Option<&Value>) -> Result<OwnedScope, String> {
    let Some(state) = state.as_object() else {
        return Err("trusted engagement state missing".into());
    };
    let Some(label) = state.get("engagement_name").and_then(Value::as_str) else {
        return Err("trusted engagement label invalid".into());
    };
    let graph_label = match state.get("kg_engagement") {
        Some(value) => value
            .as_str()
            .ok_or_else(|| "trusted engagement label invalid".to_string())?,
        None => label,
    };
    for value in [label, graph_label] {
        if value != value.trim() || !valid_engagement(value) {
            return Err("trusted engagement label invalid".into());
        }
    }
    let Some(workspace) = state.get("workspace_path").and_then(Value::as_str) else {
        return Err("engagement workspace mismatch".into());
    };
    if workspace != "/workspace" && workspace != format!("/workspace/{label}") {
        return Err("engagement workspace mismatch".into());
    }
    if let Some(config) = config {
        let Some(config) = config.as_object() else {
            return Err("run config invalid".into());
        };
        let configurable = match config.get("configurable") {
            Some(value) => value
                .as_object()
                .ok_or_else(|| "run config invalid".to_string())?,
            None => config,
        };
        for (key, expected) in [
            ("engagement_name", label),
            ("kg_engagement", graph_label),
            ("workspace_path", workspace),
        ] {
            if configurable
                .get(key)
                .is_some_and(|found| found.as_str() != Some(expected))
            {
                return Err("run config and engagement state mismatch".into());
            }
        }
    }
    Ok(OwnedScope {
        engagement_name: label.to_owned(),
        graph_label: graph_label.to_owned(),
        workspace: workspace.to_owned(),
    })
}

fn result_for(node: &Node, rule_index_by_id: &Map<String, Value>) -> Value {
    let rule_id = stable_rule_id(node);
    let rule_index = rule_index_by_id
        .get(&rule_id)
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let message = node_description(node, &node_title(node));
    let mut result = json!({
        "ruleId": rule_id,
        "ruleIndex": rule_index,
        "level": sarif_level(node.props.get("severity"), node.props.get("cvss_score")),
        "message": {"text": message},
        "locations": [location_for(node)],
        "partialFingerprints": partial_fingerprints(node),
    });
    let tags = result_tags(node);
    if !tags.is_empty() {
        result["properties"] = json!({"tags": tags});
    }
    result
}

fn sarif_level(severity: Option<&Value>, cvss_score: Option<&Value>) -> &'static str {
    if let Some(Value::String(severity)) = severity {
        match severity.trim().to_ascii_lowercase().as_str() {
            "critical" | "high" => return "error",
            "medium" => return "warning",
            "low" | "info" | "informational" => return "note",
            _ => {}
        }
    }
    let score = cvss_score.and_then(|value| match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.parse().ok(),
        Value::Bool(_) | Value::Null => None,
        other => python_str(other).parse().ok(),
    });
    match score {
        Some(score) if score >= 7.0 => "error",
        Some(score) if score >= 4.0 => "warning",
        _ => "note",
    }
}

fn node_title(node: &Node) -> String {
    prop_or_empty(&node.props, "title")
        .map(python_str)
        .or_else(|| (!node.label.is_empty()).then(|| node.label.clone()))
        .unwrap_or_else(|| node.id.clone())
}

fn node_description(node: &Node, title: &str) -> String {
    prop_or_empty(&node.props, "description")
        .or_else(|| prop_or_empty(&node.props, "summary"))
        .map(python_str)
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| title.to_owned())
}

fn stable_rule_id(node: &Node) -> String {
    match node.props.get("cwe") {
        Some(Value::Array(values)) if !values.is_empty() => {
            let first = python_str(&values[0]);
            let first = first.trim();
            if !first.is_empty() {
                return normalize_rule_id(first);
            }
        }
        Some(Value::String(cwe)) if !cwe.trim().is_empty() => {
            return normalize_rule_id(cwe.trim());
        }
        _ => {}
    }
    let title = node_title(node);
    let title = title.trim();
    if !title.is_empty() {
        let normalized = normalize_rule_id(title);
        if !normalized.is_empty() {
            return normalized;
        }
        return node.id.clone();
    }
    node.id.clone()
}

fn normalize_rule_id(text: &str) -> String {
    let clipped: String = RULE_ID_SAFE
        .replace_all(text, "-")
        .trim_matches('-')
        .chars()
        .take(120)
        .collect();
    if clipped.is_empty() {
        "rule".into()
    } else {
        clipped
    }
}

fn location_for(node: &Node) -> Value {
    let uri = ["file", "url"]
        .into_iter()
        .find_map(|key| match node.props.get(key) {
            Some(Value::String(value)) if !value.trim().is_empty() => Some(value.trim().to_owned()),
            _ => None,
        })
        .unwrap_or_else(|| format!("workspace/findings/{}.md", node.id));
    let mut physical = json!({"artifactLocation": {"uri": uri}});
    let line = match node.props.get("line") {
        Some(Value::Number(number)) => number.as_i64().filter(|line| *line > 0),
        Some(other) => python_str(other)
            .parse::<i64>()
            .ok()
            .filter(|line| *line > 0),
        None => None,
    };
    if let Some(line) = line {
        physical["region"] = json!({"startLine": line});
    }
    json!({"physicalLocation": physical})
}

fn result_tags(node: &Node) -> Vec<String> {
    let mut tags = Vec::new();
    if let Some(Value::String(severity)) = node.props.get("severity") {
        let severity = severity.trim();
        if !severity.is_empty() {
            tags.push(format!("severity:{}", severity.to_ascii_lowercase()));
        }
    }
    push_tag_values(&mut tags, node.props.get("cwe"));
    push_tag_values(&mut tags, node.props.get("mitre"));
    if let Some(Value::String(vector)) = node.props.get("cvss_vector") {
        let vector = vector.trim();
        if !vector.is_empty() {
            tags.push(vector.to_owned());
        }
    }
    tags
}

fn push_tag_values(tags: &mut Vec<String>, value: Option<&Value>) {
    match value {
        Some(Value::Array(values)) => {
            for entry in values {
                let text = python_str(entry);
                let text = text.trim();
                if !text.is_empty() {
                    tags.push(text.to_owned());
                }
            }
        }
        Some(Value::String(text)) if !text.trim().is_empty() => tags.push(text.trim().to_owned()),
        _ => {}
    }
}

fn partial_fingerprints(node: &Node) -> Value {
    let cwe_text = match node.props.get("cwe") {
        Some(Value::Array(values)) => values.iter().map(python_str).collect::<Vec<_>>().join(","),
        Some(value) if python_truthy(value) => python_str(value),
        _ => String::new(),
    };
    let prop = |key: &str| node.props.get(key).map(python_str).unwrap_or_default();
    let location = prop_or_empty(&node.props, "file")
        .or_else(|| prop_or_empty(&node.props, "url"))
        .map(python_str)
        .unwrap_or_default();
    let raw = [
        node.id.as_str(),
        &node_title(node),
        &prop("severity"),
        &location,
        &cwe_text,
        &prop("cvss_vector"),
    ]
    .join("|");
    json!({
        "decepticonFindingId": node.id,
        "decepticonStableHash": format!("{:x}", Sha256::digest(raw.as_bytes())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use crate::engagement_backend::EngagementBackend;
    use crate::reporting::kg::tests::{clear_report_env, env_lock};
    use quantum_agent_harness::prelude::{
        FilesystemBackend, GenericFakeChatModel, ModelInfo, messages,
    };
    use serde_json::json;

    use crate::agent::{AgentBuild, build_agent};

    fn props(pairs: &[(&str, Value)]) -> Map<String, Value> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect()
    }

    fn seeded_graph() -> KnowledgeGraph {
        let mut graph = KnowledgeGraph::default();
        let mut ssrf = Node::make(
            "Vulnerability",
            "SSRF in /proxy",
            "ssrf",
            props(&[
                ("severity", json!("critical")),
                ("cvss_score", json!(9.8)),
                (
                    "cvss_vector",
                    json!("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:C/C:H/I:H/A:H"),
                ),
                (
                    "summary",
                    json!("Server fetches arbitrary URLs allowing IMDS access."),
                ),
                (
                    "description",
                    json!("Detailed description of SSRF exploit chain."),
                ),
                ("cwe", json!(["CWE-918"])),
                ("mitre", json!(["T1190"])),
                ("url", json!("/proxy")),
                ("file", json!("src/proxy/handler.py")),
                ("line", json!(42)),
            ]),
        );
        ssrf.created_at = 1.0;
        let mut redirect = Node::make(
            "Finding",
            "Open redirect on /login",
            "redirect",
            props(&[
                ("severity", json!("medium")),
                ("cvss_score", json!(5.4)),
                ("url", json!("/login?next=//attacker")),
                ("summary", json!("Next-param redirects off-site.")),
            ]),
        );
        redirect.created_at = 2.0;
        let cve = Node::make(
            "CVE",
            "CVE-2024-1234",
            "CVE-2024-1234",
            props(&[("score", json!(9.8))]),
        );
        graph.nodes.insert(ssrf.id.clone(), ssrf);
        graph.nodes.insert(redirect.id.clone(), redirect);
        graph.nodes.insert(cve.id.clone(), cve);
        graph
    }

    fn owned_state() -> Value {
        json!({
            "engagement_name": "owned-run",
            "workspace_path": "/workspace"
        })
    }

    fn backend_for(root: &std::path::Path) -> BackendRef {
        Arc::new(EngagementBackend::new(
            Arc::new(FilesystemBackend::new(root, true)),
            false,
        ))
    }

    async fn invoke_report(root: &std::path::Path, output_path: &str, state: Value) -> String {
        let backend = backend_for(root);
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "report_sarif",
                        json!({
                            "engagement_id": "display",
                            "output_path": output_path
                        }),
                        "sarif-call",
                    )],
                ),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Export the report.".into(),
            backend: backend.clone(),
            subagents: vec![],
            tools: vec![tool(backend)],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .unwrap();
        let mut input = state;
        input["messages"] = json!([{"role": "user", "content": "Write the SARIF report"}]);
        match Arc::new(graph).invoke(input).await {
            Ok(output) => {
                let message = output.value["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|message| {
                        message.get("tool_call_id").and_then(Value::as_str) == Some("sarif-call")
                    })
                    .unwrap();
                messages::content_text(message)
            }
            Err(Fail::Py(_, message)) => message,
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn renderer_emits_python_sarif_shape() {
        let payload: Value = serde_json::from_str(&render_sarif(&seeded_graph(), "eng-1")).unwrap();
        assert_eq!(payload["version"], SARIF_VERSION);
        assert_eq!(payload["$schema"], SARIF_SCHEMA);
        assert_eq!(payload["runs"][0]["tool"]["driver"]["name"], DRIVER_NAME);
        assert_eq!(
            payload["runs"][0]["tool"]["driver"]["informationUri"],
            DRIVER_INFORMATION_URI
        );
        assert_eq!(payload["runs"][0]["automationDetails"]["id"], "eng-1/sarif");
        assert_eq!(payload["runs"][0]["results"].as_array().unwrap().len(), 2);
        let text = render_sarif(&seeded_graph(), "eng-1");
        assert!(text.contains("\n  \"version\": \"2.1.0\""));
        assert!(!text.contains("CVE-2024-1234"));
        assert_ne!(
            payload["$schema"].as_str(),
            Some("https://docs.oasis-open.org/sarif/sarif/v2.1.0/sarif-v2.1.0.json")
        );
    }

    #[test]
    fn renderer_maps_severity_location_and_rule_ids() {
        let graph = seeded_graph();
        let payload: Value = serde_json::from_str(&render_sarif(&graph, "eng-1")).unwrap();
        let ssrf = payload["runs"][0]["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|result| result["message"]["text"].as_str().unwrap().contains("SSRF"))
            .unwrap();
        assert_eq!(ssrf["ruleId"], "CWE-918");
        assert_eq!(ssrf["level"], "error");
        assert_eq!(
            ssrf["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "src/proxy/handler.py"
        );
        assert_eq!(
            ssrf["locations"][0]["physicalLocation"]["region"]["startLine"],
            42
        );
        let tags = ssrf["properties"]["tags"].as_array().unwrap();
        assert!(tags.iter().any(|tag| tag == "severity:critical"));
        assert!(tags.iter().any(|tag| tag == "CWE-918"));
        assert!(tags.iter().any(|tag| tag == "T1190"));
        let redirect = payload["runs"][0]["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|result| result["ruleId"] != "CWE-918")
            .unwrap();
        assert_eq!(
            redirect["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "/login?next=//attacker"
        );
        assert_eq!(sarif_level(Some(&json!("low")), Some(&json!(9.9))), "note");
        assert_eq!(sarif_level(None, Some(&json!(7.0))), "error");
        assert_eq!(sarif_level(None, Some(&json!(4.0))), "warning");
        assert_eq!(sarif_level(Some(&json!("weird")), None), "note");
    }

    #[test]
    fn fingerprints_stay_stable_and_missing_location_uses_finding_path() {
        let graph = seeded_graph();
        let node = graph.by_kind("Vulnerability")[0];
        let first = partial_fingerprints(node);
        let second = partial_fingerprints(node);
        assert_eq!(first, second);
        assert_eq!(first["decepticonStableHash"].as_str().unwrap().len(), 64);

        let mut graph = KnowledgeGraph::default();
        let node = Node::make(
            "Vulnerability",
            "abstract issue",
            "abstract",
            props(&[("severity", json!("low"))]),
        );
        let id = node.id.clone();
        graph.nodes.insert(id.clone(), node);
        let payload: Value = serde_json::from_str(&render_sarif(&graph, "Engagement")).unwrap();
        assert_eq!(
            payload["runs"][0]["results"][0]["locations"][0]["physicalLocation"]["artifactLocation"]
                ["uri"],
            format!("workspace/findings/{id}.md")
        );
    }

    #[test]
    fn fingerprints_fall_through_falsy_file_to_url() {
        for (label, file, url, expected) in [
            (
                "falsy-empty",
                json!(""),
                "/keep-url",
                "9aae6fc249087366ed24d92199dd2005377094bdd5eb91c67819dd9d665041d8",
            ),
            (
                "falsy-zero",
                json!(0),
                "/u",
                "eb564fea94e0ae026e95ff1ad195ac4e3efe56720d8fde264b514db8444f4138",
            ),
            (
                "falsy-false",
                json!(false),
                "/u",
                "8bc55348cd473bf893eca64d89622a2036e1a917cc45bb1167c3ec835b329177",
            ),
            (
                "null-file",
                json!(null),
                "/from-url",
                "18f3ae28b7ed841143a8270e5280d32d7ffd5ba9e80f60bff5f049311636f505",
            ),
        ] {
            let mut graph = KnowledgeGraph::default();
            let node = Node::make(
                "Vulnerability",
                label,
                label,
                props(&[
                    ("file", file),
                    ("url", json!(url)),
                    ("severity", json!("low")),
                ]),
            );
            graph.nodes.insert(node.id.clone(), node);
            let payload: Value = serde_json::from_str(&render_sarif(&graph, "eng-1")).unwrap();
            let result = &payload["runs"][0]["results"][0];
            assert_eq!(
                result["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
                url
            );
            assert_eq!(
                result["partialFingerprints"]["decepticonStableHash"],
                expected
            );
        }
    }

    #[tokio::test]
    async fn scoped_write_keeps_python_success_fields_and_replaces_prior_report() {
        let root = tempfile::tempdir().unwrap();
        let backend = backend_for(root.path());
        let graph = seeded_graph();
        let first = render_sarif_scoped(
            "eng-X",
            "/workspace/out/decepticon.sarif",
            &owned_state(),
            None,
            &backend,
            Some(&graph),
        )
        .await
        .unwrap();
        let written = root.path().join("workspace/out/decepticon.sarif");
        let body = std::fs::read(&written).unwrap();
        assert_eq!(first["engagement_id"], "eng-X");
        assert_eq!(first["path"], "/workspace/out/decepticon.sarif");
        assert_eq!(first["bytes"], body.len());
        assert_eq!(first["results"], 2);
        let payload: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["version"], SARIF_VERSION);

        let mut updated = graph.clone();
        let extra = Node::make(
            "Vulnerability",
            "Second fixture",
            "second",
            props(&[("file", json!("other.py")), ("line", json!(2))]),
        );
        updated.nodes.insert(extra.id.clone(), extra);
        let second = render_sarif_scoped(
            "eng-X",
            "/workspace/out/decepticon.sarif",
            &owned_state(),
            None,
            &backend,
            Some(&updated),
        )
        .await
        .unwrap();
        assert_eq!(second["results"], 3);
        assert_ne!(std::fs::read(&written).unwrap(), body);
    }

    #[tokio::test]
    async fn scoped_write_creates_parent_directories_in_labeled_workspace() {
        let root = tempfile::tempdir().unwrap();
        let backend = backend_for(root.path());
        let state = json!({
            "engagement_name": "owned-run",
            "kg_engagement": "analyst-graph",
            "workspace_path": "/workspace/owned-run"
        });
        render_sarif_scoped(
            "display-name",
            "/workspace/nested/deeper/decepticon.sarif",
            &state,
            Some(&json!({"configurable": {
                "engagement_name": "owned-run",
                "kg_engagement": "analyst-graph",
                "workspace_path": "/workspace/owned-run"
            }})),
            &backend,
            Some(&seeded_graph()),
        )
        .await
        .unwrap();
        assert!(
            root.path()
                .join("workspace/owned-run/nested/deeper/decepticon.sarif")
                .exists()
        );
    }

    #[tokio::test]
    async fn invalid_scope_and_config_mismatch_refuse_before_write() {
        let root = tempfile::tempdir().unwrap();
        let backend = backend_for(root.path());
        let graph = seeded_graph();
        for state in [
            json!({}),
            json!({"engagement_name": "owned-run", "workspace_path": "/workspace/foreign"}),
            json!({"engagement_name": "../bad", "workspace_path": "/workspace"}),
            json!({"engagement_name": "owned-run", "kg_engagement": " invalid ", "workspace_path": "/workspace"}),
            json!({"engagement_name": "owned-run", "workspace_path": "/workspace/org/eng"}),
        ] {
            let error = render_sarif_scoped(
                "display",
                "/workspace/out.sarif",
                &state,
                None,
                &backend,
                Some(&graph),
            )
            .await
            .unwrap_err();
            assert!(!error.is_empty(), "{state}");
            assert!(!root.path().join("workspace/out.sarif").exists());
        }
        let error = render_sarif_scoped(
            "display",
            "/workspace/out.sarif",
            &json!({
                "engagement_name": "owned-run",
                "kg_engagement": "analyst-graph",
                "workspace_path": "/workspace/owned-run"
            }),
            Some(&json!({"configurable": {"kg_engagement": "foreign-graph"}})),
            &backend,
            Some(&graph),
        )
        .await
        .unwrap_err();
        assert_eq!(error, "run config and engagement state mismatch");
        assert!(!root.path().join("workspace/owned-run/out.sarif").exists());
    }

    #[tokio::test]
    async fn roe_lock_and_size_limit_refuse_before_upload() {
        let root = tempfile::tempdir().unwrap();
        let roe = root.path().join("workspace/owned-run/plan/roe.json");
        std::fs::create_dir_all(roe.parent().unwrap()).unwrap();
        std::fs::write(&roe, b"operator-confirmed").unwrap();
        let backend = backend_for(root.path());
        let state = json!({
            "engagement_name": "owned-run",
            "workspace_path": "/workspace/owned-run"
        });
        for path in [
            "/workspace/plan/roe.json",
            "/workspace/plan/./roe.json",
            r"/workspace/plan\./roe.json",
        ] {
            let error = render_sarif_scoped(
                "display",
                path,
                &state,
                None,
                &backend,
                Some(&seeded_graph()),
            )
            .await
            .unwrap_err();
            assert_eq!(error, LOCKED_ROE_ERROR);
            assert_eq!(std::fs::read(&roe).unwrap(), b"operator-confirmed");
        }

        let mut graph = KnowledgeGraph::default();
        let node = Node::make(
            "Vulnerability",
            "Large fixture",
            "large",
            props(&[("description", json!("x".repeat(MAX_OUTPUT_BYTES)))]),
        );
        graph.nodes.insert(node.id.clone(), node);
        let error = render_sarif_scoped(
            "display",
            "/workspace/out.sarif",
            &owned_state(),
            None,
            &backend,
            Some(&graph),
        )
        .await
        .unwrap_err();
        assert_eq!(error, "SARIF output exceeds 1 MiB");
        assert!(!root.path().join("workspace/out.sarif").exists());

        let escape = render_sarif_scoped(
            "display",
            "/workspace/../etc/passwd",
            &owned_state(),
            None,
            &backend,
            Some(&seeded_graph()),
        )
        .await
        .unwrap_err();
        assert!(
            escape.contains("traversal") || escape.contains("invalid") || escape.contains("Path"),
            "{escape}"
        );
        assert!(!root.path().join("etc/passwd").exists());
    }

    #[tokio::test]
    async fn unattached_tool_writes_through_the_agent_graph() {
        {
            let _guard = env_lock();
            clear_report_env();
        }
        let root = tempfile::tempdir().unwrap();
        let backend = backend_for(root.path());
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "report_sarif",
                        json!({
                            "engagement_id": "eng-X",
                            "output_path": "/workspace/out/decepticon.sarif"
                        }),
                        "sarif-1",
                    )],
                ),
                json!("Wrote SARIF."),
            ])),
            role: "analyst".into(),
            system_prompt: "Export the report.".into(),
            backend: backend.clone(),
            subagents: vec![],
            tools: vec![tool(backend)],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .unwrap();
        let state = Arc::new(graph)
            .invoke(json!({
                "messages": [{"role": "user", "content": "Write the SARIF report"}],
                "engagement_name": "owned-run",
                "workspace_path": "/workspace"
            }))
            .await
            .unwrap()
            .value;
        let message = state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("sarif-1"))
            .unwrap();
        let text = messages::content_text(message);
        let payload = text
            .lines()
            .find(|line| line.starts_with('{'))
            .unwrap_or(text.as_str());
        let info: Value = serde_json::from_str(payload).unwrap();
        assert_eq!(info["engagement_id"], "eng-X");
        assert_eq!(info["path"], "/workspace/out/decepticon.sarif");
        assert!(root.path().join("workspace/out/decepticon.sarif").exists());
        let schema = tool(backend_for(root.path()));
        let properties = schema.args_schema()["properties"].as_object().unwrap();
        assert!(properties.contains_key("engagement_id"));
        assert!(properties.contains_key("output_path"));
        assert!(!properties.contains_key("state"));
        assert!(!properties.contains_key("config"));
    }

    #[tokio::test]
    async fn tool_refuses_foreign_workspace_and_roe_from_run_state() {
        let root = tempfile::tempdir().unwrap();
        let foreign = invoke_report(
            root.path(),
            "/workspace/out.sarif",
            json!({
                "engagement_name": "owned-run",
                "workspace_path": "/workspace/foreign"
            }),
        )
        .await;
        assert!(
            foreign.contains("engagement workspace mismatch"),
            "{foreign}"
        );
        assert!(!root.path().join("workspace/out.sarif").exists());

        let nested = invoke_report(
            root.path(),
            "/workspace/out.sarif",
            json!({
                "engagement_name": "owned-run",
                "workspace_path": "/workspace/owned-run/drafts"
            }),
        )
        .await;
        assert!(nested.contains("engagement workspace mismatch"), "{nested}");

        let roe = root.path().join("workspace/owned-run/plan/roe.json");
        std::fs::create_dir_all(roe.parent().unwrap()).unwrap();
        std::fs::write(&roe, b"operator-confirmed").unwrap();
        let locked = invoke_report(
            root.path(),
            "/workspace/plan/./roe.json",
            json!({
                "engagement_name": "owned-run",
                "kg_engagement": "analyst-graph",
                "workspace_path": "/workspace/owned-run"
            }),
        )
        .await;
        assert!(locked.contains(LOCKED_ROE_ERROR), "{locked}");
        assert_eq!(std::fs::read(&roe).unwrap(), b"operator-confirmed");
    }

    fn enhanced_workspace() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn write_finding(workspace: &Path, name: &str, body: &str) {
        let findings = workspace.join("findings");
        std::fs::create_dir_all(&findings).unwrap();
        std::fs::write(findings.join(name), body).unwrap();
    }

    fn enhanced_tool_json(text: &str) -> Value {
        let start = text.find('{').expect("enhanced tool json");
        let end = text.rfind('}').expect("enhanced tool json");
        serde_json::from_str(&text[start..=end]).expect("enhanced tool json")
    }

    async fn invoke_enhanced(args: Value, workspace: Option<&str>) -> Result<String, String> {
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "generate_enhanced_sarif",
                        args,
                        "enhanced-1",
                    )],
                ),
                json!("Wrote enhanced SARIF."),
            ])),
            role: "analyst".into(),
            system_prompt: "Write the enhanced SARIF report.".into(),
            backend: Arc::new(quantum_agent_harness::prelude::StateBackend) as BackendRef,
            subagents: vec![],
            tools: vec![enhanced_tool()],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .expect("graph");
        let mut state = json!({"messages":[{"role":"user","content":"Write enhanced SARIF"}]});
        if let Some(workspace) = workspace {
            state["workspace_path"] = json!(workspace);
        }
        match Arc::new(graph).invoke(state).await {
            Ok(output) => {
                let message = output.value["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|message| {
                        message.get("tool_call_id").and_then(Value::as_str) == Some("enhanced-1")
                    })
                    .unwrap();
                Ok(messages::content_text(message))
            }
            Err(Fail::Py(kind, message)) => Err(format!("{kind}: {message}")),
            Err(error) => Err(error.to_string()),
        }
    }

    #[test]
    fn enhanced_tool_name_and_schema_match_python() {
        let tool = enhanced_tool();
        assert_eq!(tool.name(), "generate_enhanced_sarif");
        let schema = tool.args_schema();
        assert_eq!(schema["properties"]["output_path"]["type"], "string");
        assert_eq!(schema["properties"]["output_path"]["default"], "");
        assert!(schema.get("required").is_none() || schema["required"] == json!([]));
        assert!(schema["properties"].get("workspace_path").is_none());
    }

    #[test]
    fn enhanced_tool_stays_unattached_on_live_roles() {
        let backend: BackendRef = Arc::new(quantum_agent_harness::prelude::StateBackend);
        for role in [
            "analyst",
            "recon",
            "exploit",
            "finding_reporter",
            "finding_verifier",
            "verifier",
            "detector",
        ] {
            for inventory in [
                crate::roles::standard_tools(role, &[], &[], &[], &backend),
                crate::roles::tools_for_role(role, &[], &[], &[], &backend),
            ] {
                assert!(
                    inventory
                        .iter()
                        .all(|tool| tool.name() != "generate_enhanced_sarif"),
                    "{role} attached generate_enhanced_sarif"
                );
            }
        }
    }

    #[tokio::test]
    async fn enhanced_unbound_workspace_returns_retest_json() {
        let text = invoke_enhanced(json!({}), None).await.unwrap();
        let payload = enhanced_tool_json(&text);
        assert_eq!(
            payload["error"],
            "no engagement workspace is bound to this tool call; the run state carries workspace_path and EngagementContextMiddleware binds it per call"
        );
    }

    #[tokio::test]
    async fn enhanced_tool_writes_python_contract_fields() {
        let root = enhanced_workspace();
        write_finding(
            root.path(),
            "vuln-b.json",
            r#"{
                "id": "VULN-1",
                "title": "XSS",
                "description": "한글 finding",
                "severity": "high",
                "cvss": {"score": 8.1, "vector": "CVSS:3.1/AV:N"},
                "cwe_ids": ["CWE-79", "CWE-89", "CWE-999", "CWE-79"],
                "code_locations": [
                    {"file": "app.py", "start_line": 10, "end_line": 12, "fix_after": "safe()"},
                    {"file": "b.py", "start_line": 3}
                ]
            }"#,
        );
        write_finding(
            root.path(),
            "vuln-a.json",
            r#"{"id":"VULN-0","title":"low","description":"note","severity":"info"}"#,
        );
        write_finding(
            root.path(),
            "vuln-del.json",
            r#"{"id":"gone","deleted":true}"#,
        );
        write_finding(root.path(), "vuln-bad.json", "{not json");
        std::fs::write(
            root.path().join("coverage.json"),
            r#"{"entries":[
                {"risk_area":"auth","surface":"login","outcome":"no_issue_found"},
                {"risk_area":"x","surface":"s","outcome":"reported"},
                {"risk_area":"y","surface":"s","outcome":"not_applicable"}
            ]}"#,
        )
        .unwrap();
        let output = root.path().join("out.sarif");
        let text = invoke_enhanced(
            json!({"output_path": output.to_str().unwrap()}),
            root.path().to_str(),
        )
        .await
        .unwrap();
        let payload = enhanced_tool_json(&text);
        assert_eq!(payload["generated"], true);
        assert_eq!(payload["findings"], 2);
        assert_eq!(payload["coverage_results"], 2);
        assert_eq!(payload["has_git_provenance"], false);
        let raw = std::fs::read_to_string(&output).unwrap();
        assert!(!raw.contains("한글"));
        assert!(raw.contains("\\ud55c\\uae00"));
        let sarif: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            sarif["$schema"],
            "https://raw.githubusercontent.com/oasis-tcs/sarif-spec/main/sarif-2.1/schema/sarif-schema-2.1.0.json"
        );
        let rules = sarif["runs"][0]["tool"]["driver"]["rules"]
            .as_array()
            .unwrap();
        assert_eq!(rules[0]["id"], "VULN-0");
        assert_eq!(rules[1]["id"], "VULN-1");
        assert_eq!(rules[1]["properties"]["security-severity"], "8.1");
        let tags = rules[1]["properties"]["tags"].as_array().unwrap();
        assert_eq!(tags[0], "security");
        assert!(tags.iter().any(|tag| tag == "tampering"));
        assert_eq!(
            tags.iter()
                .filter(|tag| tag.as_str().unwrap().starts_with("cwe/"))
                .cloned()
                .collect::<Vec<_>>(),
            vec![
                json!("cwe/CWE-79"),
                json!("cwe/CWE-89"),
                json!("cwe/CWE-999"),
                json!("cwe/CWE-79")
            ]
        );
        let result = &sarif["runs"][0]["results"][1];
        assert_eq!(result["level"], "error");
        assert_eq!(
            result["partialFingerprints"]["primaryLocationLineHash"],
            "50685f49beebed42"
        );
        assert_eq!(result["fixes"].as_array().unwrap().len(), 1);
        assert_eq!(sarif["runs"][0]["results"][2]["kind"], "pass");
        assert_eq!(sarif["runs"][0]["results"][3]["kind"], "notApplicable");
        assert_eq!(sarif["runs"][0]["versionControlProvenance"], json!([]));
        assert_eq!(
            sarif["runs"][0]["tool"]["driver"]["informationUri"],
            "https://github.com/BitterSecurity/Decepticon"
        );
    }

    #[test]
    fn enhanced_path_function_matches_raise_and_skip_cases() {
        let root = enhanced_workspace();
        write_finding(root.path(), "vuln-1.json", r#"{"cvss": null}"#);
        let err =
            generate_enhanced_sarif(root.path(), root.path().join("o.sarif").to_str().unwrap())
                .unwrap_err();
        assert_eq!(err.kind, "AttributeError");

        write_finding(root.path(), "vuln-1.json", r#"{"description": 12}"#);
        let err =
            generate_enhanced_sarif(root.path(), root.path().join("o.sarif").to_str().unwrap())
                .unwrap_err();
        assert_eq!(err.kind, "TypeError");

        write_finding(root.path(), "vuln-1.json", r#"{"description": {"a": 1}}"#);
        let err =
            generate_enhanced_sarif(root.path(), root.path().join("o.sarif").to_str().unwrap())
                .unwrap_err();
        assert_eq!(err.kind, "KeyError");

        write_finding(
            root.path(),
            "vuln-1.json",
            r#"{"description": ["aa", "bb"]}"#,
        );
        generate_enhanced_sarif(root.path(), root.path().join("o.sarif").to_str().unwrap())
            .unwrap();
        let sarif: Value =
            serde_json::from_str(&std::fs::read_to_string(root.path().join("o.sarif")).unwrap())
                .unwrap();
        assert_eq!(
            sarif["runs"][0]["results"][0]["message"]["text"],
            json!(["aa", "bb"])
        );

        write_finding(
            root.path(),
            "vuln-1.json",
            r#"{"id":"N","cvss":{"score": NaN}}"#,
        );
        generate_enhanced_sarif(root.path(), root.path().join("o.sarif").to_str().unwrap())
            .unwrap();
        let sarif: Value =
            serde_json::from_str(&std::fs::read_to_string(root.path().join("o.sarif")).unwrap())
                .unwrap_or_else(|_| {
                    let raw = std::fs::read_to_string(root.path().join("o.sarif")).unwrap();
                    assert!(raw.contains("\"nan\""));
                    json!({"runs":[{"tool":{"driver":{"rules":[{"properties":{"security-severity":"nan"}}]}}}]})
                });
        assert_eq!(
            sarif["runs"][0]["tool"]["driver"]["rules"][0]["properties"]["security-severity"],
            "nan"
        );

        write_finding(root.path(), "vuln-a.json", "[1]");
        write_finding(root.path(), "vuln-b.json", r#"{"id":"good"}"#);
        std::fs::remove_file(root.path().join("findings/vuln-1.json")).unwrap();
        let payload: Value = serde_json::from_str(
            &generate_enhanced_sarif(root.path(), root.path().join("o.sarif").to_str().unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(payload["findings"], 1);

        std::fs::write(
            root.path().join("coverage.json"),
            r#"{"entries":[{"outcome":"ruled_out","risk_area":"a","surface":"s"}, "bad", {"outcome":"ruled_out","risk_area":"b","surface":"s"}]}"#,
        )
        .unwrap();
        let payload: Value = serde_json::from_str(
            &generate_enhanced_sarif(root.path(), root.path().join("o.sarif").to_str().unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(payload["coverage_results"], 1);
    }

    #[test]
    fn report_sarif_schema_uri_stays_oasis() {
        assert_eq!(
            SARIF_SCHEMA,
            "https://docs.oasis-open.org/sarif/sarif/v2.1.0/errata01/os/schemas/sarif-schema-2.1.0.json"
        );
    }

    #[test]
    fn deeply_nested_json_is_refused() {
        let nested = |levels: usize| "[".repeat(levels) + &"]".repeat(levels);
        assert!(parse_py_json(&nested(100)).is_ok());
        assert!(parse_py_json(&nested(100_000)).is_err());
    }
}
