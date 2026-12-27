//! Deterministic finding duplicate checks.
//!
//! Ports Python `finding_dedupe.py`. Matching uses CVE identity, exact title,
//! description word overlap, same-surface notes, and shared CVE pairs. The
//! functions do not call a model.

use std::fs;
use std::path::{Path, PathBuf};

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};

const UNBOUND: &str = "no engagement workspace is bound to this tool call; the run state carries workspace_path and EngagementContextMiddleware binds it per call";
const CHECK_DOC: &str = "Check if a finding is likely a duplicate of an existing one.\n\nWHEN TO USE: Before filing a new finding, check if it duplicates one\nalready filed. Uses deterministic matching for dependency CVEs and\nheuristic root-cause matching for dynamic findings.\n\nArgs:\n    title: The finding title\n    description: The finding description\n    cve_ids: Comma-separated CVE IDs\n    finding_class: dynamic or dependency_cve\n    target_surface: The endpoint/surface being tested";
const DEDUPE_DOC: &str = "Scan all findings for potential duplicates.\n\nWHEN TO USE: Before finishing an engagement, scan for duplicates\nthat may have been filed by parallel agents.";

#[derive(Debug, Clone, PartialEq)]
pub struct DedupeError {
    pub kind: &'static str,
    pub message: String,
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
}

pub fn check_duplicate(
    workspace: &Path,
    title: &str,
    description: &str,
    cve_ids: &str,
    finding_class: &str,
    target_surface: &str,
) -> Result<String, DedupeError> {
    Ok(dump(&check_duplicate_value(
        workspace,
        title,
        description,
        cve_ids,
        finding_class,
        target_surface,
    )?))
}

pub fn dedupe_all_findings(workspace: &Path) -> Result<String, DedupeError> {
    Ok(dump(&dedupe_all_findings_value(workspace)?))
}

pub fn tools() -> Vec<ToolRef> {
    vec![check_duplicate_tool(), dedupe_all_findings_tool()]
}

fn check_duplicate_tool() -> ToolRef {
    tool_fn(
        "check_duplicate",
        CHECK_DOC,
        json!({
            "type": "object",
            "properties": {
                "title": {"type": "string"},
                "description": {"type": "string"},
                "cve_ids": {"type": "string", "default": ""},
                "finding_class": {"type": "string", "default": "dynamic"},
                "target_surface": {"type": "string", "default": ""}
            },
            "required": ["title", "description"]
        }),
        |args, runtime: ToolRuntime| async move {
            let Some(workspace) = bound_workspace(&runtime.state) else {
                return Ok::<_, Fail>(Value::String(unbound_json()));
            };
            let title = required_str(&args, "check_duplicate", "title")?;
            let description = required_str(&args, "check_duplicate", "description")?;
            let cve_ids = optional_str(&args, "check_duplicate", "cve_ids", "")?;
            let finding_class = optional_str(&args, "check_duplicate", "finding_class", "dynamic")?;
            let target_surface = optional_str(&args, "check_duplicate", "target_surface", "")?;
            match check_duplicate(
                workspace,
                title,
                description,
                cve_ids,
                finding_class,
                target_surface,
            ) {
                Ok(payload) => Ok(Value::String(payload)),
                Err(error) => Err(Fail::Py(error.kind, error.message)),
            }
        },
    )
    .into_ref()
}

fn dedupe_all_findings_tool() -> ToolRef {
    tool_fn(
        "dedupe_all_findings",
        DEDUPE_DOC,
        json!({
            "type": "object",
            "properties": {}
        }),
        |_args, runtime: ToolRuntime| async move {
            let Some(workspace) = bound_workspace(&runtime.state) else {
                return Ok::<_, Fail>(Value::String(unbound_json()));
            };
            match dedupe_all_findings(workspace) {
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
    dump(&Json::Object(vec![(
        "error".into(),
        Json::String(UNBOUND.into()),
    )]))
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

fn check_duplicate_value(
    workspace: &Path,
    title: &str,
    description: &str,
    cve_ids: &str,
    finding_class: &str,
    target_surface: &str,
) -> Result<Json, DedupeError> {
    let existing = load_findings(workspace);
    if existing.is_empty() {
        return Ok(object(vec![
            ("is_duplicate", Json::Bool(false)),
            ("reason", Json::String("no existing findings".into())),
        ]));
    }

    let cve_list = parse_cve_ids(cve_ids);
    if finding_class == "dependency_cve"
        && !cve_list.is_empty()
        && let Some(hit) = cve_identity_hit(&existing, &cve_list)?
    {
        return Ok(hit);
    }

    heuristic_hit(&existing, title, description, target_surface)
}

fn parse_cve_ids(cve_ids: &str) -> Vec<String> {
    if cve_ids.is_empty() {
        return Vec::new();
    }
    cve_ids
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn cve_identity_hit(existing: &[Json], cve_list: &[String]) -> Result<Option<Json>, DedupeError> {
    let input: Vec<Json> = unique_json(
        cve_list
            .iter()
            .map(|item| Json::String(item.clone()))
            .collect(),
    );
    for finding in existing {
        if !finding_class_is(finding, "dependency_cve") {
            continue;
        }
        let stored = py_set(finding.get("cve_ids"))?;
        let matched = set_intersection(&input, &stored);
        if matched.is_empty() {
            continue;
        }
        let id = require_id(finding)?;
        return Ok(Some(object(vec![
            ("is_duplicate", Json::Bool(true)),
            ("duplicate_of", id.clone()),
            ("match_type", Json::String("cve_identity".into())),
            ("matched_cves", Json::Array(matched)),
            (
                "recommendation",
                Json::String(format!(
                    "Use update_finding('{}', ...) to add new information",
                    python_str(&id)
                )),
            ),
        ])));
    }
    Ok(None)
}

fn finding_class_is(finding: &Json, expected: &str) -> bool {
    matches!(finding.get("finding_class"), Some(Json::String(value)) if value == expected)
}

fn heuristic_hit(
    existing: &[Json],
    title: &str,
    description: &str,
    target_surface: &str,
) -> Result<Json, DedupeError> {
    let title_lower = title.to_lowercase();
    let desc_words = word_set(&description.to_lowercase());
    for finding in existing {
        if finding_title(finding)?.to_lowercase() == title_lower {
            let id = require_id(finding)?;
            return Ok(object(vec![
                ("is_duplicate", Json::Bool(true)),
                ("duplicate_of", id.clone()),
                ("match_type", Json::String("exact_title".into())),
                (
                    "recommendation",
                    Json::String(format!(
                        "Use update_finding('{}', ...) instead of filing a new finding",
                        python_str(&id)
                    )),
                ),
            ]));
        }

        let existing_description = finding_description(finding)?;
        let existing_words = word_set(&existing_description.to_lowercase());
        if !existing_words.is_empty() && !desc_words.is_empty() {
            let overlap =
                intersection_count(&desc_words, &existing_words) as f64 / desc_words.len() as f64;
            if overlap > 0.7 {
                let id = require_id(finding)?;
                return Ok(object(vec![
                    ("is_duplicate", Json::Bool(true)),
                    ("duplicate_of", id.clone()),
                    ("match_type", Json::String("description_similarity".into())),
                    ("overlap", Json::Float(python_round(overlap, 2))),
                    (
                        "recommendation",
                        Json::String(format!(
                            "Review finding '{}' — descriptions are {}% similar",
                            python_str(&id),
                            (overlap * 100.0) as i64
                        )),
                    ),
                ]));
            }
        }

        if !target_surface.is_empty() && existing_description.contains(target_surface) {
            let id = require_id(finding)?;
            return Ok(object(vec![
                ("is_duplicate", Json::Bool(false)),
                ("potential_related", id),
                ("match_type", Json::String("same_surface".into())),
                (
                    "note",
                    Json::String(
                        "Same surface but possibly different root cause — review before filing"
                            .into(),
                    ),
                ),
            ]));
        }
    }

    Ok(object(vec![
        ("is_duplicate", Json::Bool(false)),
        ("reason", Json::String("no matches found".into())),
        ("existing_count", Json::Int(existing.len().to_string())),
    ]))
}

fn dedupe_all_findings_value(workspace: &Path) -> Result<Json, DedupeError> {
    let findings = load_findings(workspace);
    let mut pairs = Vec::new();
    for i in 0..findings.len() {
        for j in (i + 1)..findings.len() {
            let left = &findings[i];
            let right = &findings[j];
            let left_cves = py_set(left.get("cve_ids"))?;
            let right_cves = py_set(right.get("cve_ids"))?;
            if !left_cves.is_empty() && !right_cves.is_empty() {
                let shared = set_intersection(&left_cves, &right_cves);
                if !shared.is_empty() {
                    pairs.push(object(vec![
                        ("finding_a", require_id(left)?),
                        ("finding_b", require_id(right)?),
                        ("match_type", Json::String("shared_cves".into())),
                        ("shared", Json::Array(shared)),
                    ]));
                    continue;
                }
            }
            if finding_title(left)?.to_lowercase() == finding_title(right)?.to_lowercase() {
                pairs.push(object(vec![
                    ("finding_a", require_id(left)?),
                    ("finding_b", require_id(right)?),
                    ("match_type", Json::String("exact_title".into())),
                ]));
            }
        }
    }
    Ok(object(vec![
        ("total_findings", Json::Int(findings.len().to_string())),
        ("potential_duplicates", Json::Int(pairs.len().to_string())),
        ("pairs", Json::Array(pairs)),
    ]))
}

fn finding_title(finding: &Json) -> Result<String, DedupeError> {
    match finding.get("title") {
        None => Ok(String::new()),
        Some(Json::String(text)) => Ok(text.clone()),
        Some(other) => Err(attr_error(other, "lower")),
    }
}

fn finding_description(finding: &Json) -> Result<String, DedupeError> {
    match finding.get("description") {
        None => Ok(String::new()),
        Some(Json::String(text)) => Ok(text.clone()),
        Some(other) => Err(attr_error(other, "lower")),
    }
}

fn require_id(finding: &Json) -> Result<Json, DedupeError> {
    finding.get("id").cloned().ok_or_else(|| DedupeError {
        kind: "KeyError",
        message: "'id'".into(),
    })
}

fn attr_error(value: &Json, attr: &str) -> DedupeError {
    DedupeError {
        kind: "AttributeError",
        message: format!("'{}' object has no attribute '{attr}'", value.type_name()),
    }
}

fn python_str_isspace(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{001C}'..='\u{001F}')
}

fn word_set(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    for word in text.split(python_str_isspace) {
        if word.is_empty() {
            continue;
        }
        if !words.iter().any(|seen| seen == word) {
            words.push(word.to_string());
        }
    }
    words
}

fn intersection_count(left: &[String], right: &[String]) -> usize {
    left.iter()
        .filter(|word| right.iter().any(|other| other == *word))
        .count()
}

fn py_set(value: Option<&Json>) -> Result<Vec<Json>, DedupeError> {
    let owned;
    let value = match value {
        Some(value) => value,
        None => {
            owned = Json::Array(Vec::new());
            &owned
        }
    };
    let items = iterate(value)?;
    let mut unique = Vec::new();
    for item in items {
        if matches!(item, Json::Array(_) | Json::Object(_)) {
            return Err(DedupeError {
                kind: "TypeError",
                message: format!("unhashable type: '{}'", item.type_name()),
            });
        }
        if !unique.iter().any(|seen| py_eq(seen, &item)) {
            unique.push(item);
        }
    }
    Ok(unique)
}

fn iterate(value: &Json) -> Result<Vec<Json>, DedupeError> {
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
        other => Err(DedupeError {
            kind: "TypeError",
            message: format!("'{}' object is not iterable", other.type_name()),
        }),
    }
}

fn unique_json(items: Vec<Json>) -> Vec<Json> {
    let mut unique = Vec::new();
    for item in items {
        if !unique.iter().any(|seen| py_eq(seen, &item)) {
            unique.push(item);
        }
    }
    unique
}

fn set_intersection(left: &[Json], right: &[Json]) -> Vec<Json> {
    right
        .iter()
        .filter(|item| left.iter().any(|seen| py_eq(seen, item)))
        .cloned()
        .collect()
}

fn py_eq(left: &Json, right: &Json) -> bool {
    if matches!((left, right), (Json::NaN, Json::NaN)) {
        return true;
    }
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

fn dump_compact(value: &Json) -> String {
    match value {
        Json::String(text) => {
            let mut out = String::new();
            write_string(&mut out, text);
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
                    write_string(&mut name, key);
                    format!("{name}: {}", dump_compact(value))
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("{{{inner}}}")
        }
        other => dump(other),
    }
}

fn python_round(value: f64, digits: u32) -> f64 {
    let factor = 10f64.powi(digits as i32);
    let scaled = value * factor;
    let floor = scaled.floor();
    let frac = scaled - floor;
    let rounded = if (frac - 0.5).abs() < 1e-12 {
        if (floor as i64) % 2 == 0 {
            floor
        } else {
            floor + 1.0
        }
    } else if frac > 0.5 {
        floor + 1.0
    } else {
        floor
    };
    rounded / factor
}

fn object(fields: Vec<(&str, Json)>) -> Json {
    Json::Object(
        fields
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

fn load_findings(workspace: &Path) -> Vec<Json> {
    let dir = workspace.join("findings");
    if !dir.exists() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_vuln_json)
        })
        .collect();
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
        if !matches!(value, Json::Object(_)) {
            continue;
        }
        if value.get("deleted").is_some_and(python_truthy) {
            continue;
        }
        findings.push(value);
    }
    findings
}

fn is_vuln_json(name: &str) -> bool {
    name.starts_with("vuln-") && name.ends_with(".json")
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

fn dump(value: &Json) -> String {
    let mut out = String::new();
    write_json(&mut out, value, 0);
    out
}

fn write_json(out: &mut String, value: &Json, indent: usize) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Int(digits) => out.push_str(digits),
        Json::Float(number) => out.push_str(&python_float(*number)),
        Json::NaN => out.push_str("NaN"),
        Json::Inf => out.push_str("Infinity"),
        Json::NegInf => out.push_str("-Infinity"),
        Json::String(text) => write_string(out, text),
        Json::Array(items) => write_array(out, items, indent),
        Json::Object(fields) => write_object(out, fields, indent),
    }
}

fn write_array(out: &mut String, items: &[Json], indent: usize) {
    if items.is_empty() {
        out.push_str("[]");
        return;
    }
    out.push_str("[\n");
    for (index, item) in items.iter().enumerate() {
        pad(out, indent + 1);
        write_json(out, item, indent + 1);
        if index + 1 != items.len() {
            out.push(',');
        }
        out.push('\n');
    }
    pad(out, indent);
    out.push(']');
}

fn write_object(out: &mut String, fields: &[(String, Json)], indent: usize) {
    if fields.is_empty() {
        out.push_str("{}");
        return;
    }
    out.push_str("{\n");
    for (index, (key, value)) in fields.iter().enumerate() {
        pad(out, indent + 1);
        write_string(out, key);
        out.push_str(": ");
        write_json(out, value, indent + 1);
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

fn write_string(out: &mut String, text: &str) {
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
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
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

fn parse_json(text: &str) -> Result<Json, ()> {
    let mut parser = Parser {
        bytes: text.as_bytes(),
        index: 0,
        depth: 0,
    };
    parser.skip_ws();
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.index != parser.bytes.len() {
        return Err(());
    }
    Ok(value)
}

struct Parser<'a> {
    bytes: &'a [u8],
    index: usize,
    depth: usize,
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

    fn bump(&mut self) -> Result<u8, ()> {
        let byte = self.peek().ok_or(())?;
        self.index += 1;
        Ok(byte)
    }

    fn parse_value(&mut self) -> Result<Json, ()> {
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
            _ => Err(()),
        }
    }

    fn parse_nested(&mut self, open: u8) -> Result<Json, ()> {
        self.depth += 1;
        if self.depth > crate::python_tool::MAX_JSON_DEPTH {
            return Err(());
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

    fn parse_literal(&mut self, token: &[u8], value: Json) -> Result<Json, ()> {
        if self.starts_with(token) {
            self.index += token.len();
            Ok(value)
        } else {
            Err(())
        }
    }

    fn parse_array(&mut self) -> Result<Json, ()> {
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
                        return Err(());
                    }
                }
                b']' => return Ok(Json::Array(items)),
                _ => return Err(()),
            }
        }
    }

    fn parse_object(&mut self) -> Result<Json, ()> {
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
                return Err(());
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bump()? != b':' {
                return Err(());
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
                        return Err(());
                    }
                }
                b'}' => return Ok(Json::Object(fields)),
                _ => return Err(()),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, ()> {
        if self.bump()? != b'"' {
            return Err(());
        }
        let mut out = String::new();
        loop {
            let byte = self.bump()?;
            match byte {
                b'"' => return Ok(out),
                b'\\' => out.push(self.parse_escape()?),
                0x00..=0x1F => return Err(()),
                _ => {
                    let start = self.index - 1;
                    let width = utf8_width(byte)?;
                    if self.index - 1 + width > self.bytes.len() {
                        return Err(());
                    }
                    let slice =
                        std::str::from_utf8(&self.bytes[start..start + width]).map_err(|_| ())?;
                    out.push_str(slice);
                    self.index = start + width;
                }
            }
        }
    }

    fn parse_escape(&mut self) -> Result<char, ()> {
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
            _ => Err(()),
        }
    }

    fn parse_unicode_escape(&mut self) -> Result<char, ()> {
        let unit = self.parse_hex_unit()?;
        if (0xD800..=0xDBFF).contains(&unit) {
            if self.bump()? != b'\\' || self.bump()? != b'u' {
                return Err(());
            }
            let low = self.parse_hex_unit()?;
            if !(0xDC00..=0xDFFF).contains(&low) {
                return Err(());
            }
            let scalar = 0x10000 + (((unit - 0xD800) as u32) << 10) + (low - 0xDC00) as u32;
            char::from_u32(scalar).ok_or(())
        } else if (0xDC00..=0xDFFF).contains(&unit) {
            Err(())
        } else {
            char::from_u32(unit as u32).ok_or(())
        }
    }

    fn parse_hex_unit(&mut self) -> Result<u16, ()> {
        let mut value = 0u16;
        for _ in 0..4 {
            let byte = self.bump()?;
            let digit = match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                b'A'..=b'F' => byte - b'A' + 10,
                _ => return Err(()),
            };
            value = (value << 4) | u16::from(digit);
        }
        Ok(value)
    }

    fn parse_number(&mut self) -> Result<Json, ()> {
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
            _ => return Err(()),
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.index += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(());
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
                return Err(());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.index += 1;
            }
        }
        let token = std::str::from_utf8(&self.bytes[start..self.index]).map_err(|_| ())?;
        if is_float {
            let number: f64 = token.parse().map_err(|_| ())?;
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

    const NAMES: [&str; 2] = ["check_duplicate", "dedupe_all_findings"];

    fn workspace_with(files: &[(&str, &str)]) -> tempfile::TempDir {
        let workspace = tempfile::tempdir().unwrap();
        let findings = workspace.path().join("findings");
        fs::create_dir(&findings).unwrap();
        for (name, body) in files {
            fs::write(findings.join(name), body).unwrap();
        }
        workspace
    }

    fn check(workspace: &Path, title: &str, description: &str) -> Result<String, DedupeError> {
        check_duplicate(workspace, title, description, "", "dynamic", "")
    }

    #[test]
    fn missing_findings_dir_matches_python() {
        let workspace = tempfile::tempdir().unwrap();
        assert_eq!(
            check(workspace.path(), "t", "d").unwrap(),
            "{\n  \"is_duplicate\": false,\n  \"reason\": \"no existing findings\"\n}"
        );
        assert_eq!(
            dedupe_all_findings(workspace.path()).unwrap(),
            "{\n  \"total_findings\": 0,\n  \"potential_duplicates\": 0,\n  \"pairs\": []\n}"
        );
    }

    #[test]
    fn deleted_and_invalid_files_are_skipped() {
        let workspace = workspace_with(&[
            (
                "vuln-a.json",
                r#"{"id":"FIND-1","title":"SQL injection","deleted":true}"#,
            ),
            ("vuln-b.json", "{"),
            ("other.json", r#"{"id":"FIND-2","title":"SQL injection"}"#),
            ("vuln-c.json", "[]"),
            ("vuln-d.json", "null"),
            (
                "vuln-e.json",
                r#"{"id":"FIND-3","title":"SQL injection","deleted":"false"}"#,
            ),
            (
                "vuln-f.json",
                r#"{"id":"FIND-4","title":"SQL injection","deleted": NaN}"#,
            ),
        ]);
        assert_eq!(
            check(workspace.path(), "SQL injection", "zzz").unwrap(),
            "{\n  \"is_duplicate\": false,\n  \"reason\": \"no existing findings\"\n}"
        );
    }

    #[test]
    fn deleted_false_and_zero_are_kept() {
        let workspace = workspace_with(&[(
            "vuln-a.json",
            r#"{"id":"FIND-1","title":"Dup","deleted":false}"#,
        )]);
        assert!(
            check(workspace.path(), "Dup", "z")
                .unwrap()
                .contains("\"duplicate_of\": \"FIND-1\"")
        );
        let kept = workspace_with(&[(
            "vuln-a.json",
            r#"{"id":"FIND-1","title":"Dup","deleted":0}"#,
        )]);
        assert!(
            check(kept.path(), "Dup", "z")
                .unwrap()
                .contains("\"match_type\": \"exact_title\"")
        );
    }

    #[test]
    fn exact_title_uses_sorted_path_order() {
        let workspace = workspace_with(&[
            ("vuln-b.json", r#"{"id":"FIND-B","title":"Dup"}"#),
            ("vuln-a.json", r#"{"id":"FIND-A","title":"Dup"}"#),
        ]);
        assert_eq!(
            check(workspace.path(), "dup", "totally different").unwrap(),
            "{\n  \"is_duplicate\": true,\n  \"duplicate_of\": \"FIND-A\",\n  \"match_type\": \"exact_title\",\n  \"recommendation\": \"Use update_finding('FIND-A', ...) instead of filing a new finding\"\n}"
        );
        let numbered = workspace_with(&[
            ("vuln-2.json", r#"{"id":"FIND-2","title":"Dup"}"#),
            ("vuln-10.json", r#"{"id":"FIND-10","title":"Dup"}"#),
        ]);
        assert!(
            check(numbered.path(), "Dup", "z")
                .unwrap()
                .contains("\"duplicate_of\": \"FIND-10\"")
        );
    }

    #[test]
    fn description_overlap_threshold_and_rounding_match_python() {
        let below = workspace_with(&[(
            "vuln-a.json",
            r#"{"id":"FIND-1","title":"Other","description":"a b c d e f g h i j"}"#,
        )]);
        assert_eq!(
            check(below.path(), "New", "a b c d e f g x y z").unwrap(),
            "{\n  \"is_duplicate\": false,\n  \"reason\": \"no matches found\",\n  \"existing_count\": 1\n}"
        );
        let three_quarters = workspace_with(&[(
            "vuln-a.json",
            r#"{"id":"FIND-1","title":"Other","description":"alpha beta gamma extra"}"#,
        )]);
        assert_eq!(
            check(three_quarters.path(), "New", "alpha beta gamma zeta").unwrap(),
            "{\n  \"is_duplicate\": true,\n  \"duplicate_of\": \"FIND-1\",\n  \"match_type\": \"description_similarity\",\n  \"overlap\": 0.75,\n  \"recommendation\": \"Review finding 'FIND-1' — descriptions are 75% similar\"\n}"
        );
        let truncated = workspace_with(&[(
            "vuln-a.json",
            r#"{"id":"FIND-1","title":"Other","description":"a b c d e f g h extra"}"#,
        )]);
        assert_eq!(
            check(truncated.path(), "New", "a b c d e f g h zzz").unwrap(),
            "{\n  \"is_duplicate\": true,\n  \"duplicate_of\": \"FIND-1\",\n  \"match_type\": \"description_similarity\",\n  \"overlap\": 0.89,\n  \"recommendation\": \"Review finding 'FIND-1' — descriptions are 88% similar\"\n}"
        );
    }

    #[test]
    fn mixed_case_descriptions_overlap_like_python() {
        let mixed_new = workspace_with(&[(
            "vuln-a.json",
            r#"{"id":"FIND-1","title":"Other","description":"alpha beta gamma extra"}"#,
        )]);
        assert_eq!(
            check(mixed_new.path(), "New", "Alpha Beta Gamma Zeta").unwrap(),
            "{\n  \"is_duplicate\": true,\n  \"duplicate_of\": \"FIND-1\",\n  \"match_type\": \"description_similarity\",\n  \"overlap\": 0.75,\n  \"recommendation\": \"Review finding 'FIND-1' — descriptions are 75% similar\"\n}"
        );
        let mixed_both = workspace_with(&[(
            "vuln-a.json",
            r#"{"id":"FIND-1","title":"Other","description":"Alpha Beta Gamma Extra"}"#,
        )]);
        assert_eq!(
            check(mixed_both.path(), "New", "ALPHA BETA GAMMA ZETA").unwrap(),
            "{\n  \"is_duplicate\": true,\n  \"duplicate_of\": \"FIND-1\",\n  \"match_type\": \"description_similarity\",\n  \"overlap\": 0.75,\n  \"recommendation\": \"Review finding 'FIND-1' — descriptions are 75% similar\"\n}"
        );
        assert_eq!(
            check(mixed_both.path(), "New", "alpha beta gamma zeta").unwrap(),
            "{\n  \"is_duplicate\": true,\n  \"duplicate_of\": \"FIND-1\",\n  \"match_type\": \"description_similarity\",\n  \"overlap\": 0.75,\n  \"recommendation\": \"Review finding 'FIND-1' — descriptions are 75% similar\"\n}"
        );
    }

    #[test]
    fn python_separator_descriptions_overlap_like_python() {
        let payload = "{\n  \"is_duplicate\": true,\n  \"duplicate_of\": \"FIND-1\",\n  \"match_type\": \"description_similarity\",\n  \"overlap\": 0.75,\n  \"recommendation\": \"Review finding 'FIND-1' — descriptions are 75% similar\"\n}";
        for separator in ['\u{001C}', '\u{001D}', '\u{001E}', '\u{001F}'] {
            let stored = workspace_with(&[(
                "vuln-a.json",
                r#"{"id":"FIND-1","title":"Other","description":"alpha beta gamma extra"}"#,
            )]);
            let new_description = format!("alpha{separator}beta{separator}gamma{separator}zeta");
            assert_eq!(
                check(stored.path(), "New", &new_description).unwrap(),
                payload
            );
            let stored_sep = workspace_with(&[(
                "vuln-a.json",
                &format!(
                    "{{\"id\":\"FIND-1\",\"title\":\"Other\",\"description\":\"alpha\\u{:04x}beta\\u{:04x}gamma\\u{:04x}extra\"}}",
                    separator as u32, separator as u32, separator as u32
                ),
            )]);
            assert_eq!(
                check(stored_sep.path(), "New", "alpha beta gamma zeta").unwrap(),
                payload
            );
        }
        let below = workspace_with(&[(
            "vuln-a.json",
            r#"{"id":"FIND-1","title":"Other","description":"alpha beta gamma extra more"}"#,
        )]);
        assert_eq!(
            check(
                below.path(),
                "New",
                "alpha\u{001C}beta\u{001C}zeta\u{001C}eta\u{001C}theta"
            )
            .unwrap(),
            "{\n  \"is_duplicate\": false,\n  \"reason\": \"no matches found\",\n  \"existing_count\": 1\n}"
        );
    }

    #[test]
    fn same_surface_stops_a_later_title_match() {
        let workspace = workspace_with(&[
            (
                "vuln-a.json",
                r#"{"id":"FIND-A","title":"Other","description":"hit /login here"}"#,
            ),
            (
                "vuln-b.json",
                r#"{"id":"FIND-B","title":"Wanted","description":"zzz"}"#,
            ),
        ]);
        assert_eq!(
            check_duplicate(workspace.path(), "Wanted", "short", "", "dynamic", "/login").unwrap(),
            "{\n  \"is_duplicate\": false,\n  \"potential_related\": \"FIND-A\",\n  \"match_type\": \"same_surface\",\n  \"note\": \"Same surface but possibly different root cause — review before filing\"\n}"
        );
        assert!(
            check_duplicate(workspace.path(), "Wanted", "short", "", "dynamic", "/Login")
                .unwrap()
                .contains("\"duplicate_of\": \"FIND-B\"")
        );
    }

    #[test]
    fn cve_identity_runs_before_title_and_ignores_dynamic() {
        let workspace = workspace_with(&[
            (
                "vuln-a.json",
                r#"{"id":"FIND-A","title":"Same","description":"x"}"#,
            ),
            (
                "vuln-b.json",
                r#"{"id":"FIND-B","title":"Other","finding_class":"dependency_cve","cve_ids":["CVE-1"]}"#,
            ),
        ]);
        let text = check_duplicate(
            workspace.path(),
            "Same",
            "y",
            " CVE-1 , ",
            "dependency_cve",
            "",
        )
        .unwrap();
        assert!(text.contains("\"match_type\": \"cve_identity\""));
        assert!(text.contains("\"duplicate_of\": \"FIND-B\""));
        assert!(text.contains("\"CVE-1\""));
        let dynamic = check_duplicate(
            workspace.path(),
            "Brand new",
            "completely unrelated words here",
            "CVE-1",
            "dynamic",
            "",
        )
        .unwrap();
        assert!(dynamic.contains("\"reason\": \"no matches found\""));
        let empty_cves =
            check_duplicate(workspace.path(), "Same", "y", "", "dependency_cve", "").unwrap();
        assert!(empty_cves.contains("\"match_type\": \"exact_title\""));
    }

    #[test]
    fn stored_string_cve_ids_are_a_character_set() {
        let workspace = workspace_with(&[(
            "vuln-a.json",
            r#"{"id":"FIND-1","title":"Dep","finding_class":"dependency_cve","cve_ids":"CVE-1"}"#,
        )]);
        assert!(
            check_duplicate(workspace.path(), "n", "d", "CVE-1", "dependency_cve", "")
                .unwrap()
                .contains("\"reason\": \"no matches found\"")
        );
    }

    #[test]
    fn earlier_overlap_beats_later_title() {
        let workspace = workspace_with(&[
            (
                "vuln-a.json",
                r#"{"id":"FIND-A","title":"Other","description":"alpha beta gamma delta"}"#,
            ),
            (
                "vuln-b.json",
                r#"{"id":"FIND-B","title":"Wanted","description":"zzz"}"#,
            ),
        ]);
        assert!(
            check(workspace.path(), "Wanted", "alpha beta gamma delta")
                .unwrap()
                .contains("\"duplicate_of\": \"FIND-A\"")
        );
    }

    #[test]
    fn nan_unused_field_still_loads_and_nan_id_dumps_bare() {
        let loaded = workspace_with(&[(
            "vuln-a.json",
            r#"{"id":"FIND-NANFILE","title":"NanFile","description":"n","cvss": NaN}"#,
        )]);
        assert!(
            check(loaded.path(), "NanFile", "zzz")
                .unwrap()
                .contains("\"duplicate_of\": \"FIND-NANFILE\"")
        );
        let nan_id = workspace_with(&[("vuln-a.json", r#"{"id": NaN, "title": "Same"}"#)]);
        assert_eq!(
            check(nan_id.path(), "Same", "y").unwrap(),
            "{\n  \"is_duplicate\": true,\n  \"duplicate_of\": NaN,\n  \"match_type\": \"exact_title\",\n  \"recommendation\": \"Use update_finding('nan', ...) instead of filing a new finding\"\n}"
        );
        let inf_id = workspace_with(&[("vuln-a.json", r#"{"id": Infinity, "title": "Same"}"#)]);
        assert!(
            check(inf_id.path(), "Same", "y")
                .unwrap()
                .contains("\"duplicate_of\": Infinity")
        );
    }

    #[test]
    fn non_duplicate_reports_existing_count() {
        let workspace = workspace_with(&[
            (
                "vuln-a.json",
                r#"{"id":"FIND-1","title":"Alpha","description":"one two three"}"#,
            ),
            (
                "vuln-b.json",
                r#"{"id":"FIND-2","title":"Gamma","description":"nine ten"}"#,
            ),
        ]);
        assert_eq!(
            check(workspace.path(), "Beta", "four five six").unwrap(),
            "{\n  \"is_duplicate\": false,\n  \"reason\": \"no matches found\",\n  \"existing_count\": 2\n}"
        );
    }

    #[test]
    fn dedupe_shared_cves_continue_skips_title_pair() {
        let workspace = workspace_with(&[
            (
                "vuln-a.json",
                r#"{"id":"FIND-1","title":"Same","cve_ids":["CVE-1"]}"#,
            ),
            (
                "vuln-b.json",
                r#"{"id":"FIND-2","title":"Same","cve_ids":["CVE-1"]}"#,
            ),
            (
                "vuln-c.json",
                r#"{"id":"FIND-3","title":"Other","cve_ids":[]}"#,
            ),
            (
                "vuln-d.json",
                r#"{"id":"FIND-4","title":"other","cve_ids":[]}"#,
            ),
        ]);
        let text = dedupe_all_findings(workspace.path()).unwrap();
        assert!(text.contains("\"match_type\": \"shared_cves\""));
        assert!(text.contains("\"finding_a\": \"FIND-1\""));
        assert!(text.contains("\"finding_b\": \"FIND-2\""));
        assert!(text.contains("\"match_type\": \"exact_title\""));
        assert!(text.contains("\"finding_a\": \"FIND-3\""));
        assert_eq!(text.matches("\"match_type\": \"exact_title\"").count(), 1);
        assert!(text.contains("\"potential_duplicates\": 2"));
    }

    #[test]
    fn raise_paths_match_python() {
        let missing_id = workspace_with(&[("vuln-a.json", r#"{"title":"Dup"}"#)]);
        let error = check(missing_id.path(), "Dup", "y").unwrap_err();
        assert_eq!(error.kind, "KeyError");
        assert_eq!(error.message, "'id'");
        let ok = workspace_with(&[("vuln-a.json", r#"{"title":"Other"}"#)]);
        assert!(
            check(ok.path(), "Nope", "zzz")
                .unwrap()
                .contains("no matches found")
        );

        let int_title = workspace_with(&[("vuln-a.json", r#"{"id":"FIND-1","title":1}"#)]);
        let error = check(int_title.path(), "Dup", "y").unwrap_err();
        assert_eq!(error.kind, "AttributeError");
        assert_eq!(error.message, "'int' object has no attribute 'lower'");

        let null_cves = workspace_with(&[(
            "vuln-a.json",
            r#"{"id":"FIND-1","title":"Dep","finding_class":"dependency_cve","cve_ids":null}"#,
        )]);
        let error =
            check_duplicate(null_cves.path(), "n", "d", "CVE-1", "dependency_cve", "").unwrap_err();
        assert_eq!(error.kind, "TypeError");
        assert_eq!(error.message, "'NoneType' object is not iterable");
    }

    #[test]
    fn tools_export_python_names_schemas_and_stay_unattached() {
        let exported = tools();
        let names: Vec<_> = exported
            .iter()
            .map(|tool| tool.name().to_string())
            .collect();
        assert_eq!(names, NAMES);
        let check_schema = exported[0].args_schema();
        assert_eq!(check_schema["properties"]["title"]["type"], "string");
        assert_eq!(check_schema["properties"]["cve_ids"]["default"], "");
        assert_eq!(
            check_schema["properties"]["finding_class"]["default"],
            "dynamic"
        );
        assert!(check_schema["properties"].get("workspace_path").is_none());
        assert_eq!(exported[0].description(), CHECK_DOC);
        let dedupe_schema = exported[1].args_schema();
        assert!(dedupe_schema["properties"].as_object().unwrap().is_empty());
        assert_eq!(exported[1].description(), DEDUPE_DOC);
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
                messages::ai("", None, &[messages::ToolCall::new(name, args, "dedupe-1")]),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Use finding dedupe tools as data.".into(),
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
        let mut state = json!({"messages":[{"role":"user","content":"Check duplicates"}]});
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
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("dedupe-1"))
            .unwrap();
        Ok(untrusted_payload(&messages::content_text(message)))
    }

    #[tokio::test]
    async fn unbound_workspace_returns_retest_json() {
        let text = invoke_text(
            "check_duplicate",
            json!({"title":"t","description":"d"}),
            None,
        )
        .await
        .unwrap();
        assert!(text.contains(UNBOUND));
        let empty = invoke_text("dedupe_all_findings", json!({}), Some(""))
            .await
            .unwrap();
        assert!(empty.contains(UNBOUND));
    }

    #[tokio::test]
    async fn bound_check_returns_python_json() {
        let workspace = workspace_with(&[(
            "vuln-a.json",
            r#"{"id":"FIND-1","title":"SQL injection","description":"login"}"#,
        )]);
        let text = invoke_text(
            "check_duplicate",
            json!({"title":"SQL injection","description":"other"}),
            Some(workspace.path().to_str().unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(
            text,
            check_duplicate(
                workspace.path(),
                "SQL injection",
                "other",
                "",
                "dynamic",
                ""
            )
            .unwrap()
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
