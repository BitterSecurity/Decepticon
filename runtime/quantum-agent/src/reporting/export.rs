//! Engagement markdown export.
//!
//! Ports Python `export_engagement_markdown`. The Knowledge Graph Summary
//! section is omitted because `_state.py` has no `get_graph`.

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{TimeZone, Utc};
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};

const UNBOUND: &str = "no engagement workspace is bound to this tool call; the run state carries workspace_path and EngagementContextMiddleware binds it per call";
const EXPORT_DOC: &str = "Export the engagement as a Markdown narrative report.\n\nWHEN TO USE: When the operator needs a human-readable report of the\nfull engagement timeline, findings, and reasoning traces.\n\nGenerates a structured Markdown document with:\n- Executive summary (from plan documents)\n- Timeline of actions and findings\n- Knowledge graph summary (hosts, services, vulnerabilities)\n- Evidence references\n- Recommendations\n\nArgs:\n    output_path: Where to write the .md file. Defaults to workspace/export/<slug>-report.md";
const PLAN_DOCS: [&str; 4] = [
    "roe.json",
    "conops.json",
    "threat-profile.json",
    "opplan.json",
];

thread_local! {
    static CLOCK: Cell<Option<i64>> = const { Cell::new(None) };
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExportError {
    pub kind: &'static str,
    pub message: String,
}

#[derive(Debug, Clone)]
pub(crate) enum Json {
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
    pub(crate) fn get<'a>(&'a self, key: &str) -> Option<&'a Json> {
        match self {
            Json::Object(fields) => fields
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    pub(crate) fn type_name(&self) -> &'static str {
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

pub fn export_engagement_markdown(
    workspace: &Path,
    output_path: &str,
) -> Result<String, ExportError> {
    let slug = workspace
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("engagement");
    let mut output = output_path.to_owned();
    if output.is_empty() {
        let export_dir = workspace.join("export");
        mkdir_p(&export_dir)?;
        output = export_dir
            .join(format!("{slug}-report.md"))
            .to_string_lossy()
            .into_owned();
    }

    let mut sections = Vec::new();
    sections.push(format!("# Engagement Report: {slug}"));
    sections.push(format!("\n*Generated: {}*\n", generated_stamp()));

    let plan_dir = workspace.join("plan");
    if path_exists(&plan_dir) {
        sections.push("## Engagement Plan\n".into());
        for doc_name in PLAN_DOCS {
            let doc_path = plan_dir.join(doc_name);
            if !path_exists(&doc_path) {
                continue;
            }
            let Some(text) = read_text_or_skip(&doc_path)? else {
                continue;
            };
            let Ok(data) = parse_json(&text) else {
                continue;
            };
            sections.push(format!("### {doc_name}\n"));
            let dumped = dump(&data, true);
            let fence: String = dumped.chars().take(2000).collect();
            sections.push(format!("```json\n{fence}\n```\n"));
        }
    }

    let findings_dir = workspace.join("findings");
    if path_exists(&findings_dir) {
        sections.push("## Findings\n".into());
        if findings_dir.is_dir() {
            let mut files: Vec<PathBuf> = fs::read_dir(&findings_dir)
                .map(|entries| {
                    entries
                        .filter_map(|entry| entry.ok())
                        .map(|entry| entry.path())
                        .filter(|path| {
                            path.file_name()
                                .and_then(|name| name.to_str())
                                .is_some_and(|name| name.ends_with(".json"))
                        })
                        .collect()
                })
                .unwrap_or_default();
            files.sort();
            for fpath in files {
                let Some(text) = read_text_or_skip(&fpath)? else {
                    continue;
                };
                let Ok(finding) = parse_json(&text) else {
                    continue;
                };
                let Json::Object(_) = finding else {
                    return Err(ExportError {
                        kind: "AttributeError",
                        message: format!("'{}' object has no attribute 'get'", finding.type_name()),
                    });
                };
                let stem = fpath
                    .file_stem()
                    .and_then(|name| name.to_str())
                    .unwrap_or("");
                let title = finding
                    .get("title")
                    .map(python_str)
                    .unwrap_or_else(|| stem.to_owned());
                let severity = match finding.get("severity") {
                    None => "UNKNOWN".to_owned(),
                    Some(Json::String(text)) => text.to_uppercase(),
                    Some(other) => {
                        return Err(ExportError {
                            kind: "AttributeError",
                            message: format!(
                                "'{}' object has no attribute 'upper'",
                                other.type_name()
                            ),
                        });
                    }
                };
                let desc = finding
                    .get("description")
                    .map(python_str)
                    .unwrap_or_default();
                sections.push(format!("### {title} [{severity}]\n"));
                sections.push(format!("{desc}\n"));
            }
        }
    }

    let evidence_dir = workspace.join("evidence");
    if path_exists(&evidence_dir) {
        sections.push("## Evidence\n".into());
        let mut entries: Vec<PathBuf> = fs::read_dir(&evidence_dir)
            .map_err(|error| os_error(&evidence_dir, error))?
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .collect();
        entries.sort();
        for epath in entries {
            let size = fs::metadata(&epath)
                .map_err(|error| os_error(&epath, error))?
                .len();
            let name = epath
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            sections.push(format!("- `{name}` ({size} bytes)"));
        }
        sections.push(String::new());
    }

    let report = sections.join("\n");
    let out = Path::new(&output);
    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
    {
        mkdir_p(parent)?;
    }
    if out.is_dir() {
        return Err(ExportError {
            kind: "IsADirectoryError",
            message: format!("[Errno 21] Is a directory: '{}'", out.display()),
        });
    }
    fs::write(out, report.as_bytes()).map_err(|error| os_error(out, error))?;

    Ok(dump_tool(&Json::Object(vec![
        ("exported".into(), Json::Bool(true)),
        ("path".into(), Json::String(output)),
        ("sections".into(), Json::Int(sections.len().to_string())),
        ("size_bytes".into(), Json::Int(report.len().to_string())),
    ])))
}

pub fn tools() -> Vec<ToolRef> {
    vec![export_tool()]
}

fn export_tool() -> ToolRef {
    tool_fn(
        "export_engagement_markdown",
        EXPORT_DOC,
        json!({
            "type": "object",
            "properties": {
                "output_path": {"type": "string", "default": ""}
            }
        }),
        |args, runtime: ToolRuntime| async move {
            let Some(workspace) = bound_workspace(&runtime.state) else {
                return Ok::<_, Fail>(Value::String(unbound_json()));
            };
            let output_path = optional_str(&args, "export_engagement_markdown", "output_path", "")?;
            match export_engagement_markdown(workspace, output_path) {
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
    dump_tool(&Json::Object(vec![(
        "error".into(),
        Json::String(UNBOUND.into()),
    )]))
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
        Some(value) => Err(Fail::Py(
            "ValidationError",
            format!(
                "1 validation error for {tool}\n{name}\n  Input should be a valid string [type=string_type, input_value={}, input_type={}]",
                fail_input(value),
                fail_type(value)
            ),
        )),
    }
}

fn fail_input(value: &Value) -> String {
    match value {
        Value::String(text) => format!("'{text}'"),
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        other => other.to_string(),
    }
}

fn fail_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_i64() || number.is_u64() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn generated_stamp() -> String {
    let secs = CLOCK.with(Cell::get).unwrap_or_else(now_secs);
    Utc.timestamp_opt(secs, 0)
        .single()
        .map(|stamp| stamp.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| "1970-01-01 00:00:00 UTC".into())
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn path_exists(path: &Path) -> bool {
    fs::metadata(path).is_ok()
}

pub(crate) fn mkdir_p(path: &Path) -> Result<(), ExportError> {
    if path_exists(path) {
        if path.is_dir() {
            return Ok(());
        }
        return Err(ExportError {
            kind: "FileExistsError",
            message: format!("[Errno 17] File exists: '{}'", path.display()),
        });
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && parent != path
    {
        if path_exists(parent) && !parent.is_dir() {
            return Err(ExportError {
                kind: "NotADirectoryError",
                message: format!("[Errno 20] Not a directory: '{}'", path.display()),
            });
        }
        if !path_exists(parent) {
            mkdir_p(parent)?;
        }
    }
    fs::create_dir(path).map_err(|error| {
        if path_exists(path) && path.is_dir() {
            return ExportError {
                kind: "OSError",
                message: error.to_string(),
            };
        }
        os_error(path, error)
    })?;
    Ok(())
}

fn read_text_or_skip(path: &Path) -> Result<Option<String>, ExportError> {
    match fs::read(path) {
        Ok(bytes) => decode_utf8(&bytes).map(Some),
        Err(_) => Ok(None),
    }
}

pub(crate) fn decode_utf8(bytes: &[u8]) -> Result<String, ExportError> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok(text.to_owned()),
        Err(error) => {
            let pos = error.valid_up_to();
            let byte = bytes.get(pos).copied().unwrap_or(0);
            let reason = if error.error_len().is_none() {
                "unexpected end of data"
            } else if matches!(byte, 0xC2..=0xF4) {
                "invalid continuation byte"
            } else {
                "invalid start byte"
            };
            Err(ExportError {
                kind: "UnicodeDecodeError",
                message: format!(
                    "'utf-8' codec can't decode byte 0x{byte:02x} in position {pos}: {reason}"
                ),
            })
        }
    }
}

pub(crate) fn os_error(path: &Path, error: std::io::Error) -> ExportError {
    let display = path.display();
    match error.raw_os_error() {
        Some(2) => ExportError {
            kind: "FileNotFoundError",
            message: format!("[Errno 2] No such file or directory: '{display}'"),
        },
        Some(17) => ExportError {
            kind: "FileExistsError",
            message: format!("[Errno 17] File exists: '{display}'"),
        },
        Some(20) => ExportError {
            kind: "NotADirectoryError",
            message: format!("[Errno 20] Not a directory: '{display}'"),
        },
        Some(21) => ExportError {
            kind: "IsADirectoryError",
            message: format!("[Errno 21] Is a directory: '{display}'"),
        },
        _ => match error.kind() {
            std::io::ErrorKind::NotFound => ExportError {
                kind: "FileNotFoundError",
                message: format!("[Errno 2] No such file or directory: '{display}'"),
            },
            std::io::ErrorKind::AlreadyExists => ExportError {
                kind: "FileExistsError",
                message: format!("[Errno 17] File exists: '{display}'"),
            },
            std::io::ErrorKind::NotADirectory => ExportError {
                kind: "NotADirectoryError",
                message: format!("[Errno 20] Not a directory: '{display}'"),
            },
            std::io::ErrorKind::IsADirectory => ExportError {
                kind: "IsADirectoryError",
                message: format!("[Errno 21] Is a directory: '{display}'"),
            },
            _ if path.is_dir() => ExportError {
                kind: "IsADirectoryError",
                message: format!("[Errno 21] Is a directory: '{display}'"),
            },
            _ => ExportError {
                kind: "OSError",
                message: error.to_string(),
            },
        },
    }
}

fn python_str(value: &Json) -> String {
    match value {
        Json::String(text) => text.clone(),
        other => python_repr(other),
    }
}

fn python_repr(value: &Json) -> String {
    match value {
        Json::Null => "None".into(),
        Json::Bool(true) => "True".into(),
        Json::Bool(false) => "False".into(),
        Json::Int(digits) => digits.clone(),
        Json::Float(number) => python_float(*number),
        Json::NaN => "nan".into(),
        Json::Inf => "inf".into(),
        Json::NegInf => "-inf".into(),
        Json::String(text) => python_repr_str(text),
        Json::Array(items) => {
            let inner = items.iter().map(python_repr).collect::<Vec<_>>().join(", ");
            format!("[{inner}]")
        }
        Json::Object(fields) => {
            let inner = fields
                .iter()
                .map(|(key, value)| format!("{}: {}", python_repr_str(key), python_repr(value)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{{{inner}}}")
        }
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

pub(crate) fn dump(value: &Json, ensure_ascii: bool) -> String {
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

pub(crate) fn write_string(out: &mut String, text: &str, ensure_ascii: bool) {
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

pub(crate) fn parse_json(text: &str) -> Result<Json, String> {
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
        self.error_at(message, self.index)
    }

    /// The text of Python's `JSONDecodeError` for the byte at `index`.
    fn error_at(&self, message: &str, index: usize) -> String {
        let (line, column) = line_col(self.source, index);
        let before = self.source.bytes().take(index);
        let chars = before.filter(|byte| byte & 0xC0 != 0x80).count();
        format!("{message}: line {line} column {column} (char {chars})")
    }

    /// Takes `expected`, or reports the byte that stands in its place.
    fn expect(&mut self, expected: u8, message: &str) -> Result<(), String> {
        if self.peek() != Some(expected) {
            return Err(self.error(message));
        }
        self.index += 1;
        Ok(())
    }

    /// Takes `close` and gives `true`, or takes a comma before another item.
    fn closes(&mut self, close: u8, trailing: &str) -> Result<bool, String> {
        self.skip_ws();
        if self.peek() == Some(close) {
            self.index += 1;
            return Ok(true);
        }
        let comma = self.index;
        self.expect(b',', "Expecting ',' delimiter")?;
        self.skip_ws();
        if self.peek() == Some(close) {
            return Err(self.error_at(trailing, comma));
        }
        Ok(false)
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
            if self.closes(b']', "Illegal trailing comma before end of array")? {
                return Ok(Json::Array(items));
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
            self.expect(b':', "Expecting ':' delimiter")?;
            let value = self.parse_value()?;
            if let Some((_, existing)) = fields.iter_mut().find(|(name, _)| name == &key) {
                *existing = value;
            } else {
                fields.push((key, value));
            }
            if self.closes(b'}', "Illegal trailing comma before end of object")? {
                return Ok(Json::Object(fields));
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        let opening = self.index;
        let unterminated = self.error_at("Unterminated string starting at", opening);
        self.expect(b'"', "Expecting value")?;
        let mut out = String::new();
        loop {
            let byte = self.bump().map_err(|_| unterminated.clone())?;
            match byte {
                b'"' => return Ok(out),
                b'\\' if self.peek().is_none() => return Err(unterminated),
                b'\\' => out.push(self.parse_escape()?),
                0x00..=0x1F => {
                    return Err(self.error_at("Invalid control character at", self.index - 1));
                }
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
        let escape = self.index - 1;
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
            _ => Err(self.error_at("Invalid \\escape", escape)),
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
        let start = self.index - 1;
        let invalid = |parser: &Self| parser.error_at("Invalid \\uXXXX escape", start);
        let mut value = 0u16;
        for _ in 0..4 {
            let byte = self.bump().map_err(|_| invalid(self))?;
            let digit = match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                b'A'..=b'F' => byte - b'A' + 10,
                _ => return Err(invalid(self)),
            };
            value = (value << 4) | u16::from(digit);
        }
        Ok(value)
    }

    /// Moves past the digits at `index`, if there are any.
    fn digits_at(&mut self, index: usize) -> bool {
        let digits = self.bytes.iter().skip(index);
        let count = digits.take_while(|byte| byte.is_ascii_digit()).count();
        if count > 0 {
            self.index = index + count;
        }
        count > 0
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
            _ => return Err(self.error_at("Expecting value", start)),
        }
        // A point or exponent without digits is not part of the number.
        let point = self.peek() == Some(b'.') && self.digits_at(self.index + 1);
        let signed = matches!(self.bytes.get(self.index + 1), Some(b'+' | b'-'));
        let exponent = self.index + 1 + usize::from(signed);
        let exponent = matches!(self.peek(), Some(b'e' | b'E')) && self.digits_at(exponent);
        let is_float = point || exponent;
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
    use std::sync::{Arc, Mutex};

    const FROZEN: i64 = 1_798_329_600;
    static CWD: Mutex<()> = Mutex::new(());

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

    fn workspace(name: &str) -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(name);
        fs::create_dir(&path).unwrap();
        (root, path)
    }

    fn report_of(raw: &str) -> (String, PathBuf) {
        let value: Value = serde_json::from_str(raw).unwrap();
        let path = PathBuf::from(value["path"].as_str().unwrap());
        (fs::read_to_string(&path).unwrap(), path)
    }

    #[test]
    fn empty_workspace_writes_default_report() {
        let _clock = Freeze::new();
        let (_root, ws) = workspace("empty-ws");
        let raw = export_engagement_markdown(&ws, "").unwrap();
        assert_eq!(
            raw,
            format!(
                "{{\n  \"exported\": true,\n  \"path\": \"{}\",\n  \"sections\": 2,\n  \"size_bytes\": 68\n}}",
                ws.join("export/empty-ws-report.md").display()
            )
        );
        let (text, _) = report_of(&raw);
        assert_eq!(
            text,
            "# Engagement Report: empty-ws\n\n*Generated: 2026-12-27 00:00:00 UTC*\n"
        );
    }

    #[test]
    fn missing_workspace_is_created_by_default_mkdir() {
        let _clock = Freeze::new();
        let root = tempfile::tempdir().unwrap();
        let ws = root.path().join("missing-parent").join("ws");
        let raw = export_engagement_markdown(&ws, "").unwrap();
        let value: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["exported"], true);
        assert!(ws.join("export/ws-report.md").is_file());
    }

    #[test]
    fn unicode_fixture_matches_named_bytes() {
        let _clock = Freeze::new();
        let (_root, ws) = workspace("uni");
        fs::create_dir(ws.join("findings")).unwrap();
        fs::write(
            ws.join("findings/a.json"),
            "{\"title\":\"주입\",\"severity\":\"high\",\"description\":\"한글\"}",
        )
        .unwrap();
        let raw = export_engagement_markdown(&ws, "").unwrap();
        let value: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["sections"], 5);
        assert_eq!(value["size_bytes"], 103);
        let (text, _) = report_of(&raw);
        assert_eq!(text.chars().count(), 95);
        assert!(text.contains(" UTC"));
        assert_eq!(
            text,
            "# Engagement Report: uni\n\n*Generated: 2026-12-27 00:00:00 UTC*\n\n## Findings\n\n### 주입 [HIGH]\n\n한글\n"
        );
        assert!(!text.contains("Knowledge Graph Summary"));
    }

    #[test]
    fn full_fixture_skips_invalid_plan_and_keeps_order() {
        let _clock = Freeze::new();
        let (_root, ws) = workspace("full-ws");
        fs::create_dir(ws.join("plan")).unwrap();
        fs::create_dir(ws.join("findings")).unwrap();
        fs::create_dir(ws.join("evidence")).unwrap();
        fs::write(ws.join("plan/roe.json"), "{\"z\":1,\"a\":2,\"u\":\"주입\"}").unwrap();
        fs::write(ws.join("plan/conops.json"), "{").unwrap();
        fs::write(
            ws.join("plan/threat-profile.json"),
            format!("{{\"note\":\"{}\"}}", "Z".repeat(2500)),
        )
        .unwrap();
        fs::write(ws.join("plan/opplan.json"), "[]").unwrap();
        fs::write(ws.join("plan/extra.json"), "{\"ignore\":true}").unwrap();
        fs::write(
            ws.join("findings/C.json"),
            "{\"title\":\"C\",\"severity\":\"low\",\"description\":\"c\"}",
        )
        .unwrap();
        fs::write(
            ws.join("findings/a.json"),
            "{\"title\":\"주입\",\"severity\":\"high\",\"description\":\"한글\"}",
        )
        .unwrap();
        fs::write(ws.join("findings/b.json"), "{}").unwrap();
        fs::write(
            ws.join("findings/tomb.json"),
            "{\"title\":\"gone\",\"severity\":\"low\",\"description\":\"x\",\"deleted\":true}",
        )
        .unwrap();
        fs::write(ws.join("findings/bad.json"), "{").unwrap();
        fs::create_dir(ws.join("findings/sub")).unwrap();
        fs::write(
            ws.join("findings/sub/nested.json"),
            "{\"title\":\"nested\"}",
        )
        .unwrap();
        fs::write(ws.join("findings/upper.JSON"), "{\"title\":\"upper\"}").unwrap();
        fs::write(ws.join("evidence/a.txt"), "ab").unwrap();
        fs::write(ws.join("evidence/.secret"), "s").unwrap();
        fs::create_dir(ws.join("evidence/sub")).unwrap();
        let raw = export_engagement_markdown(&ws, "").unwrap();
        let (text, _) = report_of(&raw);
        assert!(!text.contains("Knowledge Graph Summary"));
        assert!(!text.contains("extra.json"));
        assert!(!text.contains("conops.json"));
        assert!(text.contains("\"z\": 1"));
        assert!(text.contains("\"u\": \"\\uc8fc\\uc785\""));
        let fence = text
            .split("### threat-profile.json\n\n```json\n")
            .nth(1)
            .unwrap()
            .split("\n```")
            .next()
            .unwrap();
        assert_eq!(fence.chars().count(), 2000);
        assert!(text.contains("```json\n[]\n```"));
        let headings: Vec<_> = text
            .lines()
            .filter(|line| line.starts_with("### "))
            .collect();
        assert_eq!(
            headings,
            [
                "### roe.json",
                "### threat-profile.json",
                "### opplan.json",
                "### C [LOW]",
                "### 주입 [HIGH]",
                "### b [UNKNOWN]",
                "### gone [LOW]"
            ]
        );
        assert!(text.contains("- `.secret` (1 bytes)"));
        assert!(text.contains("- `a.txt` (2 bytes)"));
        let sub_size = fs::metadata(ws.join("evidence/sub")).unwrap().len();
        assert!(text.contains(&format!("- `sub` ({sub_size} bytes)")));
        assert!(!text.contains("nested"));
    }

    #[test]
    fn empty_dirs_still_write_headings() {
        let _clock = Freeze::new();
        let (_root, ws) = workspace("ws");
        fs::create_dir(ws.join("plan")).unwrap();
        fs::create_dir(ws.join("findings")).unwrap();
        fs::create_dir(ws.join("evidence")).unwrap();
        let raw = export_engagement_markdown(&ws, "").unwrap();
        let value: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["sections"], 6);
        assert_eq!(value["size_bytes"], 109);
        let (text, _) = report_of(&raw);
        assert_eq!(
            text,
            "# Engagement Report: ws\n\n*Generated: 2026-12-27 00:00:00 UTC*\n\n## Engagement Plan\n\n## Findings\n\n## Evidence\n\n"
        );
    }

    #[test]
    fn field_shapes_follow_python_str() {
        let _clock = Freeze::new();
        let cases = [
            ("{}", "### other [UNKNOWN]\n\n"),
            (
                "{\"title\":null,\"severity\":\"low\",\"description\":\"d\"}",
                "### None [LOW]\n\nd\n",
            ),
            (
                "{\"title\":1,\"severity\":\"low\",\"description\":\"d\"}",
                "### 1 [LOW]\n\nd\n",
            ),
            (
                "{\"title\":[\"x\"],\"severity\":\"low\",\"description\":\"d\"}",
                "### ['x'] [LOW]\n\nd\n",
            ),
            (
                "{\"title\":{\"k\":1},\"severity\":\"low\",\"description\":\"d\"}",
                "### {'k': 1} [LOW]\n\nd\n",
            ),
            (
                "{\"title\":\"t\",\"severity\":\"\",\"description\":\"d\"}",
                "### t []\n\nd\n",
            ),
            (
                "{\"title\":\"t\",\"severity\":\"low\"}",
                "### t [LOW]\n\n\n",
            ),
            (
                "{\"title\":\"t\",\"severity\":\"low\",\"description\":\"\"}",
                "### t [LOW]\n\n\n",
            ),
            (
                "{\"title\":\"t\",\"severity\":\"low\",\"description\":null}",
                "### t [LOW]\n\nNone\n",
            ),
            (
                "{\"title\":\"t\",\"severity\":\"low\",\"description\":[\"x\"]}",
                "### t [LOW]\n\n['x']\n",
            ),
            (
                "{\"title\":\"t\",\"severity\":\"low\",\"description\":{\"k\":1}}",
                "### t [LOW]\n\n{'k': 1}\n",
            ),
        ];
        for (payload, expected) in cases {
            let (_root, ws) = workspace("ws");
            fs::create_dir(ws.join("findings")).unwrap();
            let name = if payload == "{}" {
                "other.json"
            } else {
                "a.json"
            };
            fs::write(ws.join("findings").join(name), payload).unwrap();
            let raw = export_engagement_markdown(&ws, "").unwrap();
            let (text, _) = report_of(&raw);
            assert!(text.contains(expected), "{payload}\n{text}");
        }
    }

    #[test]
    fn dangling_section_symlinks_omit_headings() {
        let _clock = Freeze::new();
        for name in ["plan", "findings", "evidence"] {
            let (root, ws) = workspace("ws");
            std::os::unix::fs::symlink(root.path().join("missing"), ws.join(name)).unwrap();
            let raw = export_engagement_markdown(&ws, "").unwrap();
            let value: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(value["sections"], 2, "{name}");
            let (text, _) = report_of(&raw);
            assert!(!text.contains("## "), "{name}\n{text}");
        }
    }

    #[test]
    fn section_symlinks_to_real_dirs_are_listed() {
        let _clock = Freeze::new();
        let (root, ws) = workspace("ws");
        let real_findings = root.path().join("real-findings");
        fs::create_dir(&real_findings).unwrap();
        fs::write(
            real_findings.join("a.json"),
            "{\"title\":\"linked\",\"severity\":\"low\",\"description\":\"d\"}",
        )
        .unwrap();
        std::os::unix::fs::symlink(&real_findings, ws.join("findings")).unwrap();
        let raw = export_engagement_markdown(&ws, "").unwrap();
        let (text, _) = report_of(&raw);
        assert!(text.contains("### linked [LOW]"));

        let (_root2, ws2) = workspace("ws2");
        let real_evidence = root.path().join("real-evidence");
        fs::create_dir(&real_evidence).unwrap();
        fs::write(real_evidence.join("a.txt"), "ab").unwrap();
        std::os::unix::fs::symlink(&real_evidence, ws2.join("evidence")).unwrap();
        let raw = export_engagement_markdown(&ws2, "").unwrap();
        let (text, _) = report_of(&raw);
        assert!(text.contains("- `a.txt` (2 bytes)"));
    }

    #[test]
    fn plan_and_finding_odd_paths_are_skipped() {
        let _clock = Freeze::new();
        let (_root, ws) = workspace("ws");
        fs::write(ws.join("plan"), "not-a-dir").unwrap();
        fs::write(ws.join("findings"), "not-a-dir").unwrap();
        let raw = export_engagement_markdown(&ws, "").unwrap();
        let (text, _) = report_of(&raw);
        assert!(text.contains("## Engagement Plan\n"));
        assert!(text.contains("## Findings\n"));
        assert!(!text.contains("### "));

        let (_root, ws) = workspace("ws2");
        fs::create_dir(ws.join("plan")).unwrap();
        fs::create_dir(ws.join("plan/roe.json")).unwrap();
        std::os::unix::fs::symlink(ws.join("missing"), ws.join("plan/conops.json")).unwrap();
        fs::create_dir(ws.join("findings")).unwrap();
        fs::create_dir(ws.join("findings/a.json")).unwrap();
        std::os::unix::fs::symlink(ws.join("missing"), ws.join("findings/b.json")).unwrap();
        let raw = export_engagement_markdown(&ws, "").unwrap();
        let (text, _) = report_of(&raw);
        assert!(text.contains("## Engagement Plan\n"));
        assert!(!text.contains("### roe.json"));
        assert!(!text.contains("### a "));
    }

    #[test]
    fn custom_paths_follow_python_resolution() {
        let _clock = Freeze::new();
        let _guard = CWD.lock().unwrap();
        let (root, ws) = workspace("ws");
        let outside = root.path().join("outside.md");
        let raw = export_engagement_markdown(&ws, outside.to_str().unwrap()).unwrap();
        let value: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["path"], outside.to_str().unwrap());
        assert!(outside.is_file());
        assert!(!ws.join("export").exists());

        let cwd = std::env::current_dir().unwrap();
        std::env::set_current_dir(root.path()).unwrap();
        let raw = export_engagement_markdown(&ws, "reports/out.md").unwrap();
        std::env::set_current_dir(&cwd).unwrap();
        let value: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["path"], "reports/out.md");
        assert!(root.path().join("reports/out.md").is_file());
        assert!(!ws.join("export").exists());

        std::env::set_current_dir(root.path()).unwrap();
        let raw = export_engagement_markdown(&ws, " ").unwrap();
        std::env::set_current_dir(&cwd).unwrap();
        assert!(root.path().join(" ").is_file());
        let value: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["path"], " ");

        let nested = root.path().join("newparent").join("n.md");
        export_engagement_markdown(&ws, nested.to_str().unwrap()).unwrap();
        assert!(nested.is_file());

        let custom = ws.join("export");
        fs::create_dir_all(&custom).unwrap();
        let target = custom.join("custom.md");
        fs::write(&target, "OLD").unwrap();
        export_engagement_markdown(&ws, target.to_str().unwrap()).unwrap();
        assert!(
            fs::read_to_string(&target)
                .unwrap()
                .starts_with("# Engagement Report:")
        );

        fs::create_dir(root.path().join("dotdot")).unwrap();
        let dotted = root.path().join("dotdot").join("..").join("dotdot-out.md");
        let raw = export_engagement_markdown(&ws, dotted.to_str().unwrap()).unwrap();
        let value: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["path"], dotted.to_str().unwrap());
        assert!(root.path().join("dotdot-out.md").is_file());
    }

    #[test]
    fn raise_paths_match_python() {
        let _clock = Freeze::new();
        let root = tempfile::tempdir().unwrap();
        let ws_file = root.path().join("wsfile");
        fs::write(&ws_file, "x").unwrap();
        let error = export_engagement_markdown(&ws_file, "").unwrap_err();
        assert_eq!(error.kind, "NotADirectoryError");
        assert!(error.message.contains("[Errno 20] Not a directory:"));
        assert!(error.message.contains("export"));

        let (_root, ws) = workspace("ws");
        fs::write(ws.join("export"), "file").unwrap();
        let error = export_engagement_markdown(&ws, "").unwrap_err();
        assert_eq!(error.kind, "FileExistsError");

        let (_root, ws) = workspace("ev");
        fs::write(ws.join("evidence"), "file").unwrap();
        let error = export_engagement_markdown(&ws, "").unwrap_err();
        assert_eq!(error.kind, "NotADirectoryError");

        let (_root, ws) = workspace("dang");
        fs::create_dir(ws.join("evidence")).unwrap();
        std::os::unix::fs::symlink(ws.join("missing"), ws.join("evidence/dangling")).unwrap();
        let error = export_engagement_markdown(&ws, "").unwrap_err();
        assert_eq!(error.kind, "FileNotFoundError");
        assert!(ws.join("export").is_dir());
        assert!(!ws.join("export/dang-report.md").exists());

        let (_root, ws) = workspace("list");
        fs::create_dir(ws.join("findings")).unwrap();
        fs::write(ws.join("findings/a.json"), "[]").unwrap();
        let error = export_engagement_markdown(&ws, "").unwrap_err();
        assert_eq!(error.kind, "AttributeError");
        assert_eq!(error.message, "'list' object has no attribute 'get'");
        assert!(ws.join("export").is_dir());
        assert_eq!(fs::read_dir(ws.join("export")).unwrap().count(), 0);

        for (payload, message) in [
            (
                "{\"severity\":null}",
                "'NoneType' object has no attribute 'upper'",
            ),
            ("{\"severity\":3}", "'int' object has no attribute 'upper'"),
            (
                "{\"severity\":true}",
                "'bool' object has no attribute 'upper'",
            ),
            (
                "{\"severity\":[]}",
                "'list' object has no attribute 'upper'",
            ),
            (
                "{\"severity\":1.5}",
                "'float' object has no attribute 'upper'",
            ),
        ] {
            let (_root, ws) = workspace("sev");
            fs::create_dir(ws.join("findings")).unwrap();
            fs::write(ws.join("findings/a.json"), payload).unwrap();
            let error = export_engagement_markdown(&ws, "").unwrap_err();
            assert_eq!(error.kind, "AttributeError");
            assert_eq!(error.message, message);
        }

        let (_root, ws) = workspace("utf");
        fs::create_dir(ws.join("findings")).unwrap();
        fs::write(ws.join("findings/a.json"), [0xff]).unwrap();
        let error = export_engagement_markdown(&ws, "").unwrap_err();
        assert_eq!(error.kind, "UnicodeDecodeError");
        assert_eq!(
            error.message,
            "'utf-8' codec can't decode byte 0xff in position 0: invalid start byte"
        );

        let (_root, ws) = workspace("planutf");
        fs::create_dir(ws.join("plan")).unwrap();
        fs::write(ws.join("plan/roe.json"), [0xff]).unwrap();
        let error = export_engagement_markdown(&ws, "").unwrap_err();
        assert_eq!(error.kind, "UnicodeDecodeError");

        let (_root, ws) = workspace("dir-out");
        let dir_out = ws.join("already");
        fs::create_dir(&dir_out).unwrap();
        let error = export_engagement_markdown(&ws, dir_out.to_str().unwrap()).unwrap_err();
        assert_eq!(error.kind, "IsADirectoryError");
        assert!(!ws.join("export").exists());

        let (_root, ws) = workspace("parent-file");
        let parent = ws.join("pf");
        fs::write(&parent, "p").unwrap();
        let error =
            export_engagement_markdown(&ws, parent.join("out.md").to_str().unwrap()).unwrap_err();
        assert_eq!(error.kind, "FileExistsError");
    }

    #[test]
    fn tools_export_python_name_schema_and_stay_unattached() {
        let exported = tools();
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0].name(), "export_engagement_markdown");
        assert_eq!(exported[0].description(), EXPORT_DOC);
        assert_eq!(
            exported[0].args_schema()["properties"]["output_path"]["default"],
            ""
        );
        assert!(
            exported[0].args_schema()["properties"]
                .get("workspace_path")
                .is_none()
        );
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
                assert!(
                    inventory
                        .iter()
                        .all(|tool| tool.name() != "export_engagement_markdown"),
                    "{role} attached export_engagement_markdown"
                );
            }
        }
    }

    fn untrusted_payload(text: &str) -> String {
        text.strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .unwrap_or(text)
            .to_owned()
    }

    async fn invoke_text(args: Value, workspace: Option<&str>) -> Result<String, String> {
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "export_engagement_markdown",
                        args,
                        "exp-1",
                    )],
                ),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Use export tools as data.".into(),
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
        let mut state = json!({"messages":[{"role":"user","content":"Export"}]});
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
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("exp-1"))
            .unwrap();
        Ok(untrusted_payload(&messages::content_text(message)))
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unbound_wrapper_returns_unbound_json() {
        let text = invoke_text(json!({}), None).await.unwrap();
        assert!(text.contains(UNBOUND));
        assert!(!text.contains("/workspace"));
        let empty = invoke_text(json!({}), Some("")).await.unwrap();
        assert!(empty.contains(UNBOUND));
        assert!(!empty.contains("/workspace"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn bound_wrapper_output_equals_path_function() {
        let _clock = Freeze::new();
        let (_root, ws) = workspace("uni");
        fs::create_dir(ws.join("findings")).unwrap();
        fs::write(
            ws.join("findings/a.json"),
            "{\"title\":\"주입\",\"severity\":\"high\",\"description\":\"한글\"}",
        )
        .unwrap();
        let text = invoke_text(json!({}), Some(ws.to_str().unwrap()))
            .await
            .unwrap();
        let expected = export_engagement_markdown(&ws, "").unwrap();
        // The wrapper writes the same default path; bytes already match after the first call.
        assert_eq!(text, expected);
        assert_eq!(
            fs::read(ws.join("export/uni-report.md")).unwrap().len(),
            103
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
