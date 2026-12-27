use std::fs;
use std::path::{Path, PathBuf};

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};

const UNBOUND: &str = "no engagement workspace is bound to this tool call; the run state carries workspace_path and EngagementContextMiddleware binds it per call";
const SEVERITY_ORDER: [&str; 5] = ["none", "low", "medium", "high", "critical"];
const EVALUATE_DOC: &str = "Evaluate findings against a severity threshold for CI gating.\n\nWHEN TO USE: At the end of a CI/CD scan to determine if the pipeline\nshould pass or fail based on finding severity.\n\nArgs:\n    fail_on: Minimum severity to trigger failure.\n             One of: low, medium, high, critical.\n             Unknown severities always trigger.\n\nReturns:\n    JSON with exit_code (0=clean, 1=could not evaluate, 2=fail),\n    findings above threshold, severity breakdown, and errors.";
const SUMMARY_DOC: &str = "Generate a compact CI-friendly summary of scan results.";

#[derive(Debug, Clone, PartialEq)]
pub struct GateError {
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

pub fn ci_evaluate(workspace: &Path, fail_on: &str) -> Result<String, GateError> {
    let threshold_rank = severity_rank_text(fail_on);
    let (findings, mut errors) = load_findings(workspace);
    if threshold_rank == SEVERITY_ORDER.len() {
        errors.insert(
            0,
            format!(
                "invalid fail_on: expected one of {}",
                SEVERITY_ORDER.join(", ")
            ),
        );
    }
    let mut counts = Counts::default();
    let mut blocking = Vec::new();
    for finding in &findings {
        let severity = finding
            .get("severity")
            .cloned()
            .unwrap_or_else(|| Json::String("unknown".into()));
        counts.add(severity.clone())?;
        if severity_rank(&severity)? >= threshold_rank {
            blocking.push(Json::Object(vec![
                (
                    "id".into(),
                    finding.get("id").cloned().unwrap_or(Json::Null),
                ),
                (
                    "title".into(),
                    finding.get("title").cloned().unwrap_or(Json::Null),
                ),
                ("severity".into(), severity),
                ("cvss_score".into(), cvss_score(finding)?),
            ]));
        }
    }
    let (exit_code, verdict) = if !errors.is_empty() {
        (1, "ERROR")
    } else if !blocking.is_empty() {
        (2, "FAIL")
    } else {
        (0, "PASS")
    };
    let mut summary = format!(
        "{verdict}: {} finding(s) at or above '{fail_on}' severity",
        blocking.len()
    );
    if !errors.is_empty() {
        summary.push_str(&format!(
            "; gate could not be evaluated ({} error(s))",
            errors.len()
        ));
    }
    Ok(dump(&Json::Object(vec![
        ("exit_code".into(), Json::Int(exit_code.to_string())),
        ("pass".into(), Json::Bool(exit_code == 0)),
        ("fail_on".into(), Json::String(fail_on.into())),
        (
            "threshold_rank".into(),
            Json::Int(threshold_rank.to_string()),
        ),
        (
            "total_findings".into(),
            Json::Int(findings.len().to_string()),
        ),
        (
            "above_threshold".into(),
            Json::Int(blocking.len().to_string()),
        ),
        ("severity_counts".into(), counts.dump_object()),
        ("blocking_findings".into(), Json::Array(blocking)),
        ("errors".into(), error_list(errors)),
        ("summary".into(), Json::String(summary)),
    ])))
}

pub fn ci_summary(workspace: &Path) -> Result<String, GateError> {
    let (findings, errors) = load_findings(workspace);
    let mut counts = Counts::default();
    for finding in &findings {
        let severity = finding
            .get("severity")
            .cloned()
            .unwrap_or_else(|| Json::String("unknown".into()));
        counts.add(severity)?;
    }
    Ok(dump(&Json::Object(vec![
        (
            "total_findings".into(),
            Json::Int(findings.len().to_string()),
        ),
        ("severity_counts".into(), counts.dump_object()),
        (
            "coverage_entries".into(),
            Json::Int(coverage_entries(workspace).to_string()),
        ),
        (
            "critical".into(),
            Json::Int(counts.get_str("critical").to_string()),
        ),
        ("high".into(), Json::Int(counts.get_str("high").to_string())),
        (
            "medium".into(),
            Json::Int(counts.get_str("medium").to_string()),
        ),
        ("low".into(), Json::Int(counts.get_str("low").to_string())),
        ("errors".into(), error_list(errors)),
    ])))
}

pub fn tools() -> Vec<ToolRef> {
    vec![ci_evaluate_tool(), ci_summary_tool()]
}

fn ci_evaluate_tool() -> ToolRef {
    tool_fn(
        "ci_evaluate",
        EVALUATE_DOC,
        json!({
            "type": "object",
            "properties": {
                "fail_on": {"type": "string", "default": "high"}
            }
        }),
        |args, runtime: ToolRuntime| async move {
            let Some(workspace) = bound_workspace(&runtime.state) else {
                return Ok::<_, Fail>(Value::String(unbound_json()));
            };
            let fail_on = fail_on_arg(&args)?;
            match ci_evaluate(workspace, fail_on) {
                Ok(payload) => Ok(Value::String(payload)),
                Err(error) => Err(Fail::Py(error.kind, error.message)),
            }
        },
    )
    .into_ref()
}

fn ci_summary_tool() -> ToolRef {
    tool_fn(
        "ci_summary",
        SUMMARY_DOC,
        json!({
            "type": "object",
            "properties": {}
        }),
        |_args, runtime: ToolRuntime| async move {
            let Some(workspace) = bound_workspace(&runtime.state) else {
                return Ok::<_, Fail>(Value::String(unbound_json()));
            };
            match ci_summary(workspace) {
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

fn fail_on_arg(args: &Map<String, Value>) -> Result<&str, Fail> {
    match args.get("fail_on") {
        None => Ok("high"),
        Some(Value::String(value)) => Ok(value),
        Some(value) => Err(Fail::Py(
            "ValidationError",
            format!(
                "1 validation error for ci_evaluate\nfail_on\n  Input should be a valid string [type=string_type, input_value={}, input_type={}]",
                fail_on_input(value),
                fail_on_type(value)
            ),
        )),
    }
}

fn fail_on_input(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => format!("'{text}'"),
        other => other.to_string(),
    }
}

fn fail_on_type(value: &Value) -> &'static str {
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

fn unbound_json() -> String {
    dump(&Json::Object(vec![(
        "error".into(),
        Json::String(UNBOUND.into()),
    )]))
}

/// Returns the live findings and one error per finding that could not be read.
/// An unreadable finding has an unknown severity, so it is never treated as absent.
fn load_findings(workspace: &Path) -> (Vec<Json>, Vec<String>) {
    let dir = workspace.join("findings");
    if !dir.exists() {
        return (Vec::new(), Vec::new());
    }
    let listed = fs::read_dir(&dir).and_then(|entries| {
        entries
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<PathBuf>>>()
    });
    let Ok(mut paths) = listed else {
        return (
            Vec::new(),
            vec!["findings directory could not be read".into()],
        );
    };
    paths.sort();
    let mut findings = Vec::new();
    let mut errors = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if !is_vuln_json(&name) {
            continue;
        }
        match read_finding(&path) {
            Some(finding) if finding.get("deleted").is_some_and(python_truthy) => {}
            Some(finding) => findings.push(finding),
            None => errors.push(format!("unreadable finding: {name}")),
        }
    }
    (findings, errors)
}

fn read_finding(path: &Path) -> Option<Json> {
    let text = String::from_utf8(fs::read(path).ok()?).ok()?;
    parse_json(&text)
        .ok()
        .filter(|value| matches!(value, Json::Object(_)))
}

fn error_list(errors: Vec<String>) -> Json {
    Json::Array(errors.into_iter().map(Json::String).collect())
}

fn is_vuln_json(name: &str) -> bool {
    name.starts_with("vuln-") && name.ends_with(".json")
}

fn coverage_entries(workspace: &Path) -> usize {
    let path = workspace.join("coverage.json");
    if !path.exists() {
        return 0;
    }
    let Ok(bytes) = fs::read(&path) else {
        return 0;
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return 0;
    };
    let Ok(value) = parse_json(&text) else {
        return 0;
    };
    let Json::Object(_) = value else {
        return 0;
    };
    match value.get("entries") {
        None => 0,
        Some(Json::Array(items)) => items.len(),
        Some(Json::Object(fields)) => fields.len(),
        Some(Json::String(text)) => text.chars().count(),
        Some(_) => 0,
    }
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

fn severity_rank(value: &Json) -> Result<usize, GateError> {
    match value {
        Json::String(text) => Ok(severity_rank_text(text)),
        other => Err(attr_error(other, "lower")),
    }
}

fn severity_rank_text(text: &str) -> usize {
    let lowered = text.to_lowercase();
    SEVERITY_ORDER
        .iter()
        .position(|name| *name == lowered)
        .unwrap_or(SEVERITY_ORDER.len())
}

fn cvss_score(finding: &Json) -> Result<Json, GateError> {
    match finding.get("cvss") {
        None => Ok(Json::Null),
        Some(Json::Object(_)) => Ok(finding
            .get("cvss")
            .and_then(|cvss| cvss.get("score"))
            .cloned()
            .unwrap_or(Json::Null)),
        Some(other) => Err(attr_error(other, "get")),
    }
}

fn attr_error(value: &Json, attr: &str) -> GateError {
    GateError {
        kind: "AttributeError",
        message: format!("'{}' object has no attribute '{attr}'", value.type_name()),
    }
}

fn type_error_unhashable(value: &Json) -> GateError {
    GateError {
        kind: "TypeError",
        message: format!("unhashable type: '{}'", value.type_name()),
    }
}

#[derive(Default)]
struct Counts {
    rows: Vec<(Json, u64)>,
}

impl Counts {
    fn add(&mut self, key: Json) -> Result<(), GateError> {
        if matches!(key, Json::Array(_) | Json::Object(_)) {
            return Err(type_error_unhashable(&key));
        }
        if let Some((_, count)) = self.rows.iter_mut().find(|(seen, _)| py_key_eq(seen, &key)) {
            *count += 1;
        } else {
            self.rows.push((key, 1));
        }
        Ok(())
    }

    fn get_str(&self, name: &str) -> u64 {
        self.rows
            .iter()
            .find(|(key, _)| matches!(key, Json::String(text) if text == name))
            .map(|(_, count)| *count)
            .unwrap_or(0)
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
        _ => left_eq_non_numeric(left, right),
    }
}

fn left_eq_non_numeric(left: &Json, right: &Json) -> bool {
    match (left, right) {
        (Json::Null, Json::Null) => true,
        (Json::String(left), Json::String(right)) => left == right,
        _ => false,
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
    if !number.is_finite() {
        return false;
    }
    if number.fract() != 0.0 {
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

    const NAMES: [&str; 2] = ["ci_evaluate", "ci_summary"];

    fn workspace_with(files: &[(&str, &str)]) -> tempfile::TempDir {
        let workspace = tempfile::tempdir().unwrap();
        let findings = workspace.path().join("findings");
        fs::create_dir(&findings).unwrap();
        for (name, body) in files {
            fs::write(findings.join(name), body).unwrap();
        }
        workspace
    }

    #[test]
    fn empty_workspace_matches_python() {
        let workspace = tempfile::tempdir().unwrap();
        assert_eq!(
            ci_evaluate(workspace.path(), "high").unwrap(),
            "{\n  \"exit_code\": 0,\n  \"pass\": true,\n  \"fail_on\": \"high\",\n  \"threshold_rank\": 3,\n  \"total_findings\": 0,\n  \"above_threshold\": 0,\n  \"severity_counts\": {},\n  \"blocking_findings\": [],\n  \"errors\": [],\n  \"summary\": \"PASS: 0 finding(s) at or above 'high' severity\"\n}"
        );
        assert_eq!(
            ci_summary(workspace.path()).unwrap(),
            "{\n  \"total_findings\": 0,\n  \"severity_counts\": {},\n  \"coverage_entries\": 0,\n  \"critical\": 0,\n  \"high\": 0,\n  \"medium\": 0,\n  \"low\": 0,\n  \"errors\": []\n}"
        );
    }

    #[test]
    fn mixed_findings_match_python_order_and_counts() {
        let workspace = workspace_with(&[
            (
                "vuln-b.json",
                r#"{"id":"B","title":"b","severity":"CRITICAL","cvss":{"score":9.1}}"#,
            ),
            (
                "vuln-a.json",
                r#"{"id":"A","title":"café","severity":"low"}"#,
            ),
            (
                "vuln-c.json",
                r#"{"id":"C","title":"c","severity":"medium","cvss":{}}"#,
            ),
            ("vuln-d.json", r#"{"severity":"high","cvss":{"score":8.2}}"#),
            ("notes.json", r#"{"severity":"critical"}"#),
        ]);
        fs::write(
            workspace.path().join("coverage.json"),
            r#"{"entries":[{"id":1},{"id":2}]}"#,
        )
        .unwrap();
        assert_eq!(
            ci_evaluate(workspace.path(), "high").unwrap(),
            "{\n  \"exit_code\": 2,\n  \"pass\": false,\n  \"fail_on\": \"high\",\n  \"threshold_rank\": 3,\n  \"total_findings\": 4,\n  \"above_threshold\": 2,\n  \"severity_counts\": {\n    \"low\": 1,\n    \"CRITICAL\": 1,\n    \"medium\": 1,\n    \"high\": 1\n  },\n  \"blocking_findings\": [\n    {\n      \"id\": \"B\",\n      \"title\": \"b\",\n      \"severity\": \"CRITICAL\",\n      \"cvss_score\": 9.1\n    },\n    {\n      \"id\": null,\n      \"title\": null,\n      \"severity\": \"high\",\n      \"cvss_score\": 8.2\n    }\n  ],\n  \"errors\": [],\n  \"summary\": \"FAIL: 2 finding(s) at or above 'high' severity\"\n}"
        );
        assert_eq!(
            ci_summary(workspace.path()).unwrap(),
            "{\n  \"total_findings\": 4,\n  \"severity_counts\": {\n    \"low\": 1,\n    \"CRITICAL\": 1,\n    \"medium\": 1,\n    \"high\": 1\n  },\n  \"coverage_entries\": 2,\n  \"critical\": 0,\n  \"high\": 1,\n  \"medium\": 1,\n  \"low\": 1,\n  \"errors\": []\n}"
        );
    }

    #[test]
    fn invalid_threshold_never_passes() {
        let critical = workspace_with(&[("vuln-a.json", r#"{"severity":"critical"}"#)]);
        assert!(
            ci_evaluate(critical.path(), "unknown")
                .unwrap()
                .contains("\"threshold_rank\": 5")
        );
        assert!(
            ci_evaluate(critical.path(), "unknown")
                .unwrap()
                .contains("\"exit_code\": 1,\n  \"pass\": false")
        );
        let missing = workspace_with(&[("vuln-a.json", "{}")]);
        let unknown = ci_evaluate(missing.path(), "unknown").unwrap();
        assert!(unknown.contains("\"pass\": false"));
        assert!(unknown.contains("\"severity\": \"unknown\""));
        let empty = ci_evaluate(missing.path(), "").unwrap();
        assert!(empty.contains("\"fail_on\": \"\""));
        assert!(empty.contains("\"threshold_rank\": 5"));
        let high = workspace_with(&[("vuln-a.json", r#"{"severity":"high"}"#)]);
        let upper = ci_evaluate(high.path(), "HIGH").unwrap();
        assert!(upper.contains("\"fail_on\": \"HIGH\""));
        assert!(upper.contains("\"threshold_rank\": 3"));
    }

    #[test]
    fn deleted_truthiness_and_low_string_cvss_match_python() {
        let workspace = workspace_with(&[
            ("vuln-1.json", r#"{"severity":"low","deleted":false}"#),
            ("vuln-2.json", r#"{"severity":"low","deleted":""}"#),
            ("vuln-3.json", r#"{"severity":"low","deleted":0}"#),
            ("vuln-4.json", r#"{"severity":"low","deleted":[]}"#),
            ("vuln-5.json", r#"{"severity":"low","deleted":{}}"#),
            ("vuln-6.json", r#"{"severity":"low","deleted":null}"#),
            ("vuln-7.json", r#"{"severity":"low"}"#),
            ("vuln-8.json", r#"{"severity":"low","deleted":true}"#),
            ("vuln-9.json", r#"{"severity":"low","deleted":1}"#),
            ("vuln-10.json", r#"{"severity":"low","deleted":"yes"}"#),
        ]);
        assert!(
            ci_summary(workspace.path())
                .unwrap()
                .contains("\"total_findings\": 7")
        );
        let low = workspace_with(&[("vuln-a.json", r#"{"severity":"low","cvss":"9.1"}"#)]);
        assert!(
            ci_evaluate(low.path(), "high")
                .unwrap()
                .contains("\"pass\": true")
        );
    }

    #[test]
    fn python_key_equality_keeps_first_spelling() {
        let first = workspace_with(&[
            ("vuln-a.json", r#"{"severity":true}"#),
            ("vuln-b.json", r#"{"severity":1}"#),
        ]);
        assert!(ci_summary(first.path()).unwrap().contains("\"true\": 2"));
        let second = workspace_with(&[
            ("vuln-a.json", r#"{"severity":1}"#),
            ("vuln-b.json", r#"{"severity":true}"#),
        ]);
        assert!(ci_summary(second.path()).unwrap().contains("\"1\": 2"));
        let floats = workspace_with(&[
            ("vuln-a.json", r#"{"severity":1}"#),
            ("vuln-b.json", r#"{"severity":1.0}"#),
        ]);
        assert!(ci_summary(floats.path()).unwrap().contains("\"1\": 2"));
        let zeros = workspace_with(&[
            ("vuln-a.json", r#"{"severity":false}"#),
            ("vuln-b.json", r#"{"severity":0}"#),
        ]);
        assert!(ci_summary(zeros.path()).unwrap().contains("\"false\": 2"));
    }

    #[test]
    fn nan_and_infinity_stay_loaded_and_dump_bare() {
        let workspace = workspace_with(&[(
            "vuln-a.json",
            r#"{"id":"A","title": NaN, "severity":"high", "cvss":{"score": Infinity}}"#,
        )]);
        let text = ci_evaluate(workspace.path(), "high").unwrap();
        assert!(text.contains("\"title\": NaN"));
        assert!(text.contains("\"cvss_score\": Infinity"));
        assert!(serde_json::from_str::<Value>(&text).is_err());
        let nans = workspace_with(&[
            ("vuln-a.json", r#"{"severity": NaN}"#),
            ("vuln-b.json", r#"{"severity": NaN}"#),
        ]);
        assert!(ci_summary(nans.path()).unwrap().contains("\"NaN\": 2"));
        let inf = workspace_with(&[("vuln-a.json", r#"{"severity": Infinity}"#)]);
        assert_eq!(
            ci_evaluate(inf.path(), "high").unwrap_err().message,
            "'float' object has no attribute 'lower'"
        );
        assert!(ci_summary(inf.path()).unwrap().contains("\"Infinity\": 1"));
    }

    #[test]
    fn raise_cases_match_python_exceptions() {
        let high_cvss = workspace_with(&[("vuln-a.json", r#"{"severity":"high","cvss":"x"}"#)]);
        let error = ci_evaluate(high_cvss.path(), "high").unwrap_err();
        assert_eq!(error.kind, "AttributeError");
        assert_eq!(error.message, "'str' object has no attribute 'get'");
        let null_cvss = workspace_with(&[("vuln-a.json", r#"{"severity":"high","cvss":null}"#)]);
        assert_eq!(
            ci_evaluate(null_cvss.path(), "high").unwrap_err().message,
            "'NoneType' object has no attribute 'get'"
        );
        let bool_cvss = workspace_with(&[("vuln-a.json", r#"{"severity":"high","cvss":true}"#)]);
        assert_eq!(
            ci_evaluate(bool_cvss.path(), "high").unwrap_err().message,
            "'bool' object has no attribute 'get'"
        );
        let null_sev = workspace_with(&[("vuln-a.json", r#"{"severity":null}"#)]);
        assert_eq!(
            ci_evaluate(null_sev.path(), "high").unwrap_err().message,
            "'NoneType' object has no attribute 'lower'"
        );
        assert!(ci_summary(null_sev.path()).unwrap().contains("\"null\": 1"));
        let list_sev = workspace_with(&[("vuln-a.json", r#"{"severity":[1]}"#)]);
        let list_error = ci_evaluate(list_sev.path(), "high").unwrap_err();
        assert_eq!(list_error.kind, "TypeError");
        assert_eq!(list_error.message, "unhashable type: 'list'");
        assert_eq!(
            ci_summary(list_sev.path()).unwrap_err().message,
            "unhashable type: 'list'"
        );
        let dict_sev = workspace_with(&[("vuln-a.json", r#"{"severity":{"a":1}}"#)]);
        assert_eq!(
            ci_summary(dict_sev.path()).unwrap_err().message,
            "unhashable type: 'dict'"
        );
        let int_sev = workspace_with(&[("vuln-a.json", r#"{"severity":1}"#)]);
        assert_eq!(
            ci_evaluate(int_sev.path(), "high").unwrap_err().message,
            "'int' object has no attribute 'lower'"
        );
        assert!(ci_summary(int_sev.path()).unwrap().contains("\"1\": 1"));
    }

    #[test]
    fn unreadable_finding_never_passes() {
        for body in [r#"{"severity":"critical""#, "[]", ""] {
            let workspace = workspace_with(&[
                ("vuln-a.json", r#"{"id":"A","severity":"high"}"#),
                ("vuln-b.json", body),
            ]);
            let result: Value =
                serde_json::from_str(&ci_evaluate(workspace.path(), "high").unwrap()).unwrap();
            assert_eq!(result["exit_code"], 1);
            assert_eq!(result["pass"], false);
            assert_eq!(result["errors"], json!(["unreadable finding: vuln-b.json"]));
            assert_eq!(result["blocking_findings"][0]["id"], "A");
            assert_eq!(
                result["summary"],
                "ERROR: 1 finding(s) at or above 'high' severity; gate could not be evaluated (1 error(s))"
            );
        }
    }

    #[test]
    fn load_rules_skip_and_follow_python_paths() {
        let workspace = tempfile::tempdir().unwrap();
        fs::write(workspace.path().join("findings"), "x").unwrap();
        assert!(
            ci_summary(workspace.path())
                .unwrap()
                .contains("\"errors\": [\n    \"findings directory could not be read\"\n  ]")
        );
        let nested = workspace_with(&[("vuln-a.json", r#"{"severity":"low"}"#)]);
        fs::create_dir(nested.path().join("findings/sub")).unwrap();
        fs::write(
            nested.path().join("findings/sub/vuln-1.json"),
            r#"{"severity":"critical"}"#,
        )
        .unwrap();
        fs::create_dir(nested.path().join("findings/vuln-dir.json")).unwrap();
        fs::write(
            nested.path().join("findings/vuln.json"),
            r#"{"severity":"critical"}"#,
        )
        .unwrap();
        fs::write(
            nested.path().join("findings/vuln-bom.json"),
            "\u{feff}{\"severity\":\"critical\"}",
        )
        .unwrap();
        fs::write(
            nested.path().join("findings/vuln-badutf.json"),
            [0xff, 0xfe],
        )
        .unwrap();
        let summary = ci_summary(nested.path()).unwrap();
        assert!(summary.contains("\"total_findings\": 1"));
        assert!(summary.contains(
            "\"errors\": [\n    \"unreadable finding: vuln-badutf.json\",\n    \"unreadable finding: vuln-bom.json\",\n    \"unreadable finding: vuln-dir.json\"\n  ]"
        ));
        #[cfg(unix)]
        {
            let linked = tempfile::tempdir().unwrap();
            let real = linked.path().join("real-findings");
            fs::create_dir(&real).unwrap();
            fs::write(real.join("vuln-a.json"), r#"{"severity":"high"}"#).unwrap();
            std::os::unix::fs::symlink(&real, linked.path().join("findings")).unwrap();
            assert!(ci_summary(linked.path()).unwrap().contains("\"high\": 1"));
            let file_link = workspace_with(&[]);
            let target = file_link.path().join("target.json");
            fs::write(&target, r#"{"severity":"medium"}"#).unwrap();
            std::os::unix::fs::symlink(&target, file_link.path().join("findings/vuln-link.json"))
                .unwrap();
            assert!(
                ci_summary(file_link.path())
                    .unwrap()
                    .contains("\"medium\": 1")
            );
        }
    }

    #[test]
    fn coverage_shapes_match_python() {
        let workspace = tempfile::tempdir().unwrap();
        for (body, expected) in [
            (r#"{"entries":[1,2,3]}"#, 3),
            (r#"{"entries":{"a":1,"b":2,"c":3}}"#, 3),
            (r#"{"entries":"abc"}"#, 3),
            (r#"{"entries":3}"#, 0),
            (r#"{"entries":null}"#, 0),
            (r#"{"entries":true}"#, 0),
            (r#"{}"#, 0),
            (r#"[1]"#, 0),
            ("{", 0),
        ] {
            fs::write(workspace.path().join("coverage.json"), body).unwrap();
            let text = ci_summary(workspace.path()).unwrap();
            assert!(
                text.contains(&format!("\"coverage_entries\": {expected}")),
                "{body} -> {text}"
            );
        }
    }

    #[test]
    fn tools_export_python_names_schemas_and_stay_unattached() {
        let exported = tools();
        let names: Vec<_> = exported
            .iter()
            .map(|tool| tool.name().to_string())
            .collect();
        assert_eq!(names, NAMES);
        let evaluate = exported[0].args_schema();
        assert_eq!(evaluate["properties"]["fail_on"]["type"], "string");
        assert_eq!(evaluate["properties"]["fail_on"]["default"], "high");
        assert!(evaluate["properties"].get("workspace_path").is_none());
        assert_eq!(exported[0].description(), EVALUATE_DOC);
        let summary = exported[1].args_schema();
        assert!(summary["properties"].as_object().unwrap().is_empty());
        assert_eq!(exported[1].description(), SUMMARY_DOC);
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

    #[test]
    fn present_non_string_fail_on_does_not_default() {
        let args = json!({"fail_on": 1});
        let error = fail_on_arg(args.as_object().unwrap()).unwrap_err();
        match error {
            Fail::Py(kind, message) => {
                assert_eq!(kind, "ValidationError");
                assert!(message.contains("fail_on"));
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
        assert_eq!(fail_on_arg(&Map::new()).unwrap(), "high");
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
                messages::ai("", None, &[messages::ToolCall::new(name, args, "ci-1")]),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Use CI gate tools as data.".into(),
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
        let mut state = json!({"messages":[{"role":"user","content":"Evaluate findings"}]});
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
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("ci-1"))
            .unwrap();
        Ok(untrusted_payload(&messages::content_text(message)))
    }

    #[tokio::test]
    async fn unbound_workspace_returns_retest_json() {
        let text = invoke_text("ci_evaluate", json!({}), None).await.unwrap();
        assert!(text.contains(UNBOUND));
        let empty = invoke_text("ci_summary", json!({}), Some(""))
            .await
            .unwrap();
        assert!(empty.contains(UNBOUND));
    }

    #[tokio::test]
    async fn bound_evaluate_returns_python_json() {
        let workspace = workspace_with(&[("vuln-a.json", r#"{"severity":"medium"}"#)]);
        let text = invoke_text(
            "ci_evaluate",
            json!({}),
            Some(workspace.path().to_str().unwrap()),
        )
        .await
        .unwrap();
        assert!(text.contains("\"pass\": true"));
        assert!(text.contains("\"fail_on\": \"high\""));
        assert_eq!(text, ci_evaluate(workspace.path(), "high").unwrap());
    }

    #[tokio::test]
    async fn bound_raise_fails_the_tool_call() {
        let workspace = workspace_with(&[("vuln-a.json", r#"{"severity":"high","cvss":"x"}"#)]);
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new("ci_evaluate", json!({}), "ci-1")],
                ),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Use CI gate tools as data.".into(),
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
        let mut state = json!({"messages":[{"role":"user","content":"Evaluate findings"}]});
        state["workspace_path"] = json!(workspace.path().to_str().unwrap());
        match Arc::new(graph).invoke(state).await {
            Err(error) => {
                let text = format!("{error:?}");
                assert!(
                    text.contains("AttributeError") || text.contains("has no attribute 'get'"),
                    "{text}"
                );
            }
            Ok(output) => {
                let message = output.value["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|message| {
                        message.get("tool_call_id").and_then(Value::as_str) == Some("ci-1")
                    })
                    .unwrap();
                assert_eq!(message["status"], "error");
                let text = messages::content_text(message);
                assert!(
                    text.contains("AttributeError") || text.contains("has no attribute 'get'"),
                    "{text}"
                );
            }
        }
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
