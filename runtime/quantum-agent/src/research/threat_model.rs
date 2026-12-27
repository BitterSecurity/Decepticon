//! Unattached Quantum port of the Python threat-model file store.
//!
//! Role inventories do not register these tools. Each call binds
//! `workspace_path` from run state and reads or writes `threat_models/`.

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use quantum_agent_harness::prelude::{Fail, ToolRef, messages, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::{ToolOutput, ToolRuntime};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::python_tool::MAX_JSON_DEPTH;
use crate::python_url::SplitUrl;

const TOO_DEEP: &str = "maximum recursion depth exceeded while decoding a JSON value";
const UNBOUND: &str = "no engagement workspace is bound to this tool call; the run state carries workspace_path and EngagementContextMiddleware binds it per call";
const PYDANTIC_MISSING: &str = "https://errors.pydantic.dev/2.13/v/missing";
const PYDANTIC_STRING: &str = "https://errors.pydantic.dev/2.13/v/string_type";
const MAX_SIZE: usize = 512 * 1024;
const MIN_LENGTH: usize = 400;
const MAX_AMENDMENTS: usize = 40;
const REQUIRED_SECTIONS: [&str; 4] = [
    "Overview",
    "Trust Boundaries",
    "Attack Surface",
    "Severity Calibration",
];
const GET_DOC: &str = "Retrieve the shared threat model for a target.\n\nWHEN TO USE: Before starting any testing on a target. Read the shared\nthreat model to understand trust boundaries, attack surface, and\nseverity calibration agreed by the team.";
const SAVE_DOC: &str = "Save or replace the shared threat model for a target.\n\nWHEN TO USE: After initial reconnaissance, create the canonical threat\nmodel that all agents will reference. Must include 4 sections:\nOverview, Trust Boundaries, Attack Surface, Severity Calibration.\n\nArgs:\n    target: The target identifier\n    content: The threat model text (min 400 chars, must contain all 4 required sections)";
const AMEND_DOC: &str = "Append an amendment to the existing threat model.\n\nWHEN TO USE: When new information surfaces during testing that changes\nthe threat model (new trust boundary, attack surface expansion, etc.).\nAmendments are append-only and attributed.";

/// Schemes for which Python's `urlparse` cuts `;params` off the path.
const PARAMS_SCHEMES: [&str; 16] = [
    "", "ftp", "hdl", "prospero", "http", "imap", "https", "shttp", "rtsp", "rtsps", "rtspu",
    "sip", "sips", "mms", "sftp", "tel",
];

static MODEL_LOCK: Mutex<()> = Mutex::new(());

thread_local! {
    static FROZEN_TIME: Cell<Option<f64>> = const { Cell::new(None) };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreatModelError {
    pub kind: &'static str,
    pub message: String,
}

impl ThreatModelError {
    fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum StoreJson {
    Null,
    Bool(bool),
    Int(String),
    Float(f64),
    Nan,
    Inf,
    NegInf,
    String(String),
    Array(Vec<StoreJson>),
    Object(Vec<(String, StoreJson)>),
}

impl StoreJson {
    fn type_name(&self) -> &'static str {
        match self {
            Self::Null => "NoneType",
            Self::Bool(_) => "bool",
            Self::Int(_) => "int",
            Self::Float(_) | Self::Nan | Self::Inf | Self::NegInf => "float",
            Self::String(_) => "str",
            Self::Array(_) => "list",
            Self::Object(_) => "dict",
        }
    }
}

fn python_isspace(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{001C}'..='\u{001F}')
}

fn python_strip(value: &str) -> &str {
    value.trim_matches(python_isspace)
}

fn now_seconds() -> f64 {
    if let Some(frozen) = FROZEN_TIME.get() {
        return frozen;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

fn with_lock<T>(body: impl FnOnce() -> T) -> T {
    let _guard = MODEL_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    body()
}

fn models_dir(workspace: &Path) -> PathBuf {
    workspace.join("threat_models")
}

fn hostinfo(netloc: &str) -> (&str, Option<&str>) {
    let hostinfo = netloc
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(netloc);
    if let Some((_, bracketed)) = hostinfo.split_once('[') {
        let (hostname, rest) = bracketed.split_once(']').unwrap_or((bracketed, ""));
        let port = rest.split_once(':').map(|(_, port)| port).unwrap_or("");
        (hostname, if port.is_empty() { None } else { Some(port) })
    } else {
        match hostinfo.split_once(':') {
            Some((hostname, port)) if !port.is_empty() => (hostname, Some(port)),
            Some((hostname, _)) => (hostname, None),
            None => (hostinfo, None),
        }
    }
}

fn python_hostname(hostname: &str) -> Option<String> {
    if hostname.is_empty() {
        return None;
    }
    let (host, zone) = hostname.split_once('%').unwrap_or((hostname, ""));
    if zone.is_empty() && !hostname.contains('%') {
        Some(host.to_lowercase())
    } else {
        Some(format!("{}%{}", host.to_lowercase(), zone))
    }
}

fn python_port(port: Option<&str>) -> Result<Option<u16>, ThreatModelError> {
    let Some(port) = port else {
        return Ok(None);
    };
    if port.is_empty() {
        return Ok(None);
    }
    if port.as_bytes().iter().all(u8::is_ascii_digit) {
        let value: u32 = port.parse().unwrap_or(u32::MAX);
        if value > 65535 {
            return Err(ThreatModelError::new(
                "ValueError",
                "Port out of range 0-65535",
            ));
        }
        Ok(Some(value as u16))
    } else {
        Err(ThreatModelError::new(
            "ValueError",
            format!("Port could not be cast to integer value as '{port}'"),
        ))
    }
}

fn urlparse(url: &str) -> Result<(String, Option<String>, Option<u16>, String), ThreatModelError> {
    let SplitUrl {
        scheme,
        netloc,
        mut path,
        ..
    } = SplitUrl::parse(url).map_err(|error| match error {
        Fail::Py(kind, message) => ThreatModelError::new(kind, message),
        other => ThreatModelError::new("ValueError", format!("{other:?}")),
    })?;
    if PARAMS_SCHEMES.contains(&scheme.as_str()) {
        let last_segment = path.rfind('/').unwrap_or(0);
        if let Some(params) = path[last_segment..].find(';') {
            path.truncate(last_segment + params);
        }
    }
    let (hostname, port) = hostinfo(&netloc);
    let hostname = python_hostname(hostname);
    Ok((scheme, hostname, python_port(port)?, path))
}

pub fn normalize_target(target: &str) -> Result<String, ThreatModelError> {
    static CREDS: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static SCP: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static GIT: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let creds = CREDS.get_or_init(|| Regex::new(r"://[^@]+@").expect("creds"));
    let scp = SCP.get_or_init(|| Regex::new(r"^git@([^:]+):(.+?)(\.git)?$").expect("scp"));
    let git = GIT.get_or_init(|| Regex::new(r"\.git$").expect("git"));
    let mut target = python_strip(target).to_string();
    target = creds.replace_all(&target, "://").into_owned();
    if let Some(captures) = scp.captures(&target) {
        target = format!("https://{}/{}", &captures[1], &captures[2]);
    }
    target = git.replace(&target, "").into_owned();
    let (scheme, hostname, port, path) = urlparse(&target)?;
    if !scheme.is_empty()
        && let Some(host) = hostname
    {
        let port = match port {
            Some(port) if port != 80 && port != 443 && port != 0 => format!(":{port}"),
            _ => String::new(),
        };
        return Ok(format!(
            "{}{port}{}",
            host.to_lowercase(),
            path.trim_end_matches('/')
        ));
    }
    let path = if target.is_empty() {
        Path::new(".")
    } else {
        Path::new(&target)
    };
    if path.exists() {
        return Ok(path
            .canonicalize()
            .unwrap_or_else(|_| {
                std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .join(path)
            })
            .to_string_lossy()
            .into_owned());
    }
    Ok(target.to_lowercase().trim_matches('/').to_string())
}

fn model_file(workspace: &Path, target: &str) -> Result<PathBuf, ThreatModelError> {
    static SAFE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let safe = SAFE.get_or_init(|| Regex::new(r"[^a-zA-Z0-9._-]").expect("safe"));
    let key = normalize_target(target)?;
    let name: String = safe.replace_all(&key, "_").chars().take(200).collect();
    Ok(models_dir(workspace).join(format!("{name}.json")))
}

fn dump_string(value: &str, ensure_ascii: bool) -> String {
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if ensure_ascii && (c as u32) > 0x7E => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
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

fn dump_store(value: &StoreJson, ensure_ascii: bool, indent: usize, level: usize) -> String {
    match value {
        StoreJson::Null => "null".into(),
        StoreJson::Bool(true) => "true".into(),
        StoreJson::Bool(false) => "false".into(),
        StoreJson::Int(digits) => digits.clone(),
        StoreJson::Float(number) => python_float(*number),
        StoreJson::Nan => "NaN".into(),
        StoreJson::Inf => "Infinity".into(),
        StoreJson::NegInf => "-Infinity".into(),
        StoreJson::String(text) => dump_string(text, ensure_ascii),
        StoreJson::Array(items) => {
            if items.is_empty() {
                return "[]".into();
            }
            let pad = " ".repeat(indent * (level + 1));
            let close = " ".repeat(indent * level);
            let mut out = String::from("[\n");
            for (index, item) in items.iter().enumerate() {
                out.push_str(&pad);
                out.push_str(&dump_store(item, ensure_ascii, indent, level + 1));
                if index + 1 != items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&close);
            out.push(']');
            out
        }
        StoreJson::Object(fields) => {
            if fields.is_empty() {
                return "{}".into();
            }
            let pad = " ".repeat(indent * (level + 1));
            let close = " ".repeat(indent * level);
            let mut out = String::from("{\n");
            for (index, (key, item)) in fields.iter().enumerate() {
                out.push_str(&pad);
                out.push_str(&dump_string(key, ensure_ascii));
                out.push_str(": ");
                out.push_str(&dump_store(item, ensure_ascii, indent, level + 1));
                if index + 1 != fields.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&close);
            out.push('}');
            out
        }
    }
}

fn dumps(value: &Value, ensure_ascii: bool) -> String {
    dump_value(value, ensure_ascii, 2, 0)
}

fn dumps_store(value: &StoreJson, ensure_ascii: bool) -> String {
    dump_store(value, ensure_ascii, 2, 0)
}

fn dump_value(value: &Value, ensure_ascii: bool, indent: usize, level: usize) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(true) => "true".into(),
        Value::Bool(false) => "false".into(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => dump_string(text, ensure_ascii),
        Value::Array(items) => {
            if items.is_empty() {
                return "[]".into();
            }
            let pad = " ".repeat(indent * (level + 1));
            let close = " ".repeat(indent * level);
            let mut out = String::from("[\n");
            for (index, item) in items.iter().enumerate() {
                out.push_str(&pad);
                out.push_str(&dump_value(item, ensure_ascii, indent, level + 1));
                if index + 1 != items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&close);
            out.push(']');
            out
        }
        Value::Object(map) => {
            if map.is_empty() {
                return "{}".into();
            }
            let pad = " ".repeat(indent * (level + 1));
            let close = " ".repeat(indent * level);
            let mut out = String::from("{\n");
            for (index, (key, item)) in map.iter().enumerate() {
                out.push_str(&pad);
                out.push_str(&dump_string(key, ensure_ascii));
                out.push_str(": ");
                out.push_str(&dump_value(item, ensure_ascii, indent, level + 1));
                if index + 1 != map.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&close);
            out.push('}');
            out
        }
    }
}

fn error_json(message: impl AsRef<str>) -> String {
    dumps(&json!({"error": message.as_ref()}), false)
}

fn decode_utf8(bytes: &[u8]) -> Result<String, ThreatModelError> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok(text.to_string()),
        Err(error) => {
            let index = error.valid_up_to();
            let byte = bytes[index];
            Err(ThreatModelError::new(
                "UnicodeDecodeError",
                format!(
                    "'utf-8' codec can't decode byte 0x{byte:02x} in position {index}: invalid start byte"
                ),
            ))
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

    fn error_at(&self, message: &str, index: usize) -> String {
        let (line, column) = line_col(self.source, index);
        format!("{message}: line {line} column {column} (char {index})")
    }

    fn parse_value(&mut self) -> Result<StoreJson, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'n') => self.parse_literal(b"null", StoreJson::Null),
            Some(b't') => self.parse_literal(b"true", StoreJson::Bool(true)),
            Some(b'f') => self.parse_literal(b"false", StoreJson::Bool(false)),
            Some(b'N') => self.parse_literal(b"NaN", StoreJson::Nan),
            Some(b'I') => self.parse_literal(b"Infinity", StoreJson::Inf),
            Some(b'"') => Ok(StoreJson::String(self.parse_string()?)),
            Some(b'[') => self.parse_array(),
            Some(b'{') => self.parse_object(),
            Some(b'-') if self.starts_with(b"-Infinity") => {
                self.parse_literal(b"-Infinity", StoreJson::NegInf)
            }
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(_) | None => Err(self.error("Expecting value")),
        }
    }

    /// A value inside an array or object. Too deep a model file would overflow
    /// the stack, so it fails like Python's `RecursionError`.
    fn parse_nested(&mut self) -> Result<StoreJson, String> {
        self.depth += 1;
        if self.depth > MAX_JSON_DEPTH {
            return Err(TOO_DEEP.into());
        }
        let value = self.parse_value()?;
        self.depth -= 1;
        Ok(value)
    }

    fn starts_with(&self, token: &[u8]) -> bool {
        self.bytes[self.index..].starts_with(token)
    }

    fn parse_literal(&mut self, token: &[u8], value: StoreJson) -> Result<StoreJson, String> {
        if self.starts_with(token) {
            self.index += token.len();
            Ok(value)
        } else {
            Err(self.error("Expecting value"))
        }
    }

    fn parse_array(&mut self) -> Result<StoreJson, String> {
        self.bump()?;
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.bump()?;
            return Ok(StoreJson::Array(items));
        }
        loop {
            items.push(self.parse_nested()?);
            self.skip_ws();
            match self.bump()? {
                b',' => {
                    let comma = self.index - 1;
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        return Err(
                            self.error_at("Illegal trailing comma before end of array", comma)
                        );
                    }
                }
                b']' => return Ok(StoreJson::Array(items)),
                _ => return Err(self.error("Expecting ',' delimiter")),
            }
        }
    }

    fn parse_object(&mut self) -> Result<StoreJson, String> {
        self.bump()?;
        self.skip_ws();
        let mut fields = Vec::new();
        if self.peek() == Some(b'}') {
            self.bump()?;
            return Ok(StoreJson::Object(fields));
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
            let value = self.parse_nested()?;
            if let Some((_, slot)) = fields.iter_mut().find(|(name, _)| name == &key) {
                *slot = value;
            } else {
                fields.push((key, value));
            }
            self.skip_ws();
            match self.bump()? {
                b',' => {
                    let comma = self.index - 1;
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        return Err(
                            self.error_at("Illegal trailing comma before end of object", comma)
                        );
                    }
                }
                b'}' => return Ok(StoreJson::Object(fields)),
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
                    let width = match byte {
                        0x00..=0x7F => 1,
                        0xC2..=0xDF => 2,
                        0xE0..=0xEF => 3,
                        0xF0..=0xF4 => 4,
                        _ => return Err(self.error("Expecting value")),
                    };
                    if start + width > self.bytes.len() {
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
        } else {
            char::from_u32(unit as u32).ok_or_else(|| self.error("Invalid \\uXXXX escape"))
        }
    }

    fn parse_number(&mut self) -> Result<StoreJson, String> {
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
            let value = token
                .parse::<f64>()
                .map_err(|_| self.error("Expecting value"))?;
            if value.is_nan() {
                Ok(StoreJson::Nan)
            } else if value.is_infinite() {
                if value.is_sign_negative() {
                    Ok(StoreJson::NegInf)
                } else {
                    Ok(StoreJson::Inf)
                }
            } else {
                Ok(StoreJson::Float(value))
            }
        } else {
            Ok(StoreJson::Int(token.to_string()))
        }
    }
}

fn parse_json(text: &str) -> Result<StoreJson, ThreatModelError> {
    if text.starts_with('\u{feff}') {
        return Err(ThreatModelError::new(
            "JSONDecodeError",
            "Unexpected UTF-8 BOM (decode using utf-8-sig): line 1 column 1 (char 0)",
        ));
    }
    let mut parser = Parser {
        bytes: text.as_bytes(),
        index: 0,
        depth: 0,
        source: text,
    };
    parser.skip_ws();
    let value = parser.parse_value().map_err(|message| {
        let kind = if message == TOO_DEEP {
            "RecursionError"
        } else {
            "JSONDecodeError"
        };
        ThreatModelError::new(kind, message)
    })?;
    parser.skip_ws();
    if parser.index != parser.bytes.len() {
        return Err(ThreatModelError::new(
            "JSONDecodeError",
            parser.error("Extra data"),
        ));
    }
    Ok(value)
}

fn read_model(path: &Path) -> Result<StoreJson, ThreatModelError> {
    let bytes = fs::read(path).map_err(|error| io_error(path, error))?;
    let text = decode_utf8(&bytes)?;
    parse_json(&text)
}

fn io_error(path: &Path, error: std::io::Error) -> ThreatModelError {
    let display = path.display();
    if error.kind() == std::io::ErrorKind::IsADirectory || (path.exists() && path.is_dir()) {
        ThreatModelError::new(
            "IsADirectoryError",
            format!("[Errno 21] Is a directory: '{display}'"),
        )
    } else {
        ThreatModelError::new("OSError", format!("{error}"))
    }
}

fn type_name(value: &Value) -> &'static str {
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

fn python_len(value: &StoreJson) -> Result<usize, ThreatModelError> {
    match value {
        StoreJson::String(text) => Ok(text.chars().count()),
        StoreJson::Array(items) => Ok(items.len()),
        StoreJson::Object(fields) => Ok(fields.len()),
        other => Err(ThreatModelError::new(
            "TypeError",
            format!("object of type '{}' has no len()", other.type_name()),
        )),
    }
}

fn object_get<'a>(fields: &'a [(String, StoreJson)], key: &str) -> Option<&'a StoreJson> {
    fields
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn object_set(fields: &mut Vec<(String, StoreJson)>, key: &str, value: StoreJson) {
    if let Some((_, slot)) = fields.iter_mut().find(|(name, _)| name == key) {
        *slot = value;
    } else {
        fields.push((key.to_string(), value));
    }
}

fn python_repr_list(items: &[&str]) -> String {
    let inner = items
        .iter()
        .map(|item| format!("'{item}'"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{inner}]")
}

pub fn get_threat_model(workspace: &Path, target: &str) -> Result<String, ThreatModelError> {
    let path = model_file(workspace, target)?;
    if !path.exists() {
        return Ok(dumps(
            &json!({
                "exists": false,
                "target": target,
                "normalized": normalize_target(target)?,
            }),
            false,
        ));
    }
    match read_model(&path) {
        Ok(StoreJson::Object(data)) => {
            let mut out = vec![("exists".into(), StoreJson::Bool(true))];
            for (key, value) in data {
                if key == "exists" {
                    out[0].1 = value;
                } else {
                    out.push((key, value));
                }
            }
            Ok(dumps_store(&StoreJson::Object(out), false))
        }
        Ok(other) => Err(ThreatModelError::new(
            "TypeError",
            format!("'{}' object is not a mapping", other.type_name()),
        )),
        Err(error)
            if error.kind == "JSONDecodeError"
                || error.kind == "OSError"
                || error.kind == "IsADirectoryError" =>
        {
            Ok(error_json(error.message))
        }
        Err(error) => Err(error),
    }
}

pub fn save_threat_model(
    workspace: &Path,
    target: &str,
    content: &str,
) -> Result<String, ThreatModelError> {
    let length = content.chars().count();
    if length < MIN_LENGTH {
        return Ok(error_json(format!(
            "content too short ({length} chars, min {MIN_LENGTH})"
        )));
    }
    if content.len() > MAX_SIZE {
        return Ok(error_json(format!("content exceeds {MAX_SIZE} bytes")));
    }
    let lowered = content.to_lowercase();
    let missing: Vec<&str> = REQUIRED_SECTIONS
        .iter()
        .copied()
        .filter(|section| !lowered.contains(&section.to_lowercase()))
        .collect();
    if !missing.is_empty() {
        return Ok(dumps(
            &json!({
                "error": format!("missing required sections: {}", python_repr_list(&missing)),
                "required": REQUIRED_SECTIONS,
            }),
            false,
        ));
    }
    with_lock(|| {
        let path = model_file(workspace, target)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
        }
        let data = StoreJson::Object(vec![
            ("target".into(), StoreJson::String(target.to_string())),
            (
                "normalized_key".into(),
                StoreJson::String(normalize_target(target)?),
            ),
            ("content".into(), StoreJson::String(content.to_string())),
            ("created_at".into(), StoreJson::Float(now_seconds())),
            ("amendments".into(), StoreJson::Array(Vec::new())),
        ]);
        fs::write(&path, dumps_store(&data, true)).map_err(|error| io_error(&path, error))?;
        Ok(dumps(
            &json!({"saved": true, "target": target, "size": length}),
            false,
        ))
    })
}

pub fn amend_threat_model(
    workspace: &Path,
    target: &str,
    addendum: &str,
    agent_name: &str,
) -> Result<String, ThreatModelError> {
    if python_strip(addendum).is_empty() {
        return Ok(error_json("empty addendum"));
    }
    with_lock(|| {
        let path = model_file(workspace, target)?;
        if !path.exists() {
            return Ok(error_json(
                "no threat model exists for this target; use save_threat_model first",
            ));
        }
        let mut data = read_model(&path)?;
        let amendments = match &data {
            StoreJson::Object(fields) => object_get(fields, "amendments")
                .cloned()
                .unwrap_or(StoreJson::Array(Vec::new())),
            other => {
                return Err(ThreatModelError::new(
                    "AttributeError",
                    format!("'{}' object has no attribute 'get'", other.type_name()),
                ));
            }
        };
        if python_len(&amendments)? >= MAX_AMENDMENTS {
            return Ok(error_json(format!(
                "max amendments ({MAX_AMENDMENTS}) reached; re-save the full model"
            )));
        }
        let StoreJson::Object(fields) = &mut data else {
            return Err(ThreatModelError::new(
                "AttributeError",
                format!("'{}' object has no attribute 'get'", data.type_name()),
            ));
        };
        if object_get(fields, "amendments").is_none() {
            object_set(fields, "amendments", StoreJson::Array(Vec::new()));
        }
        let Some((_, list)) = fields.iter_mut().find(|(name, _)| name == "amendments") else {
            unreachable!("amendments inserted");
        };
        let StoreJson::Array(items) = list else {
            return Err(ThreatModelError::new(
                "AttributeError",
                format!("'{}' object has no attribute 'append'", list.type_name()),
            ));
        };
        items.push(StoreJson::Object(vec![
            ("text".into(), StoreJson::String(addendum.to_string())),
            ("agent".into(), StoreJson::String(agent_name.to_string())),
            ("added_at".into(), StoreJson::Float(now_seconds())),
        ]));
        let total = items.len();
        fs::write(&path, dumps_store(&data, true)).map_err(|error| io_error(&path, error))?;
        Ok(dumps(
            &json!({"amended": true, "total_amendments": total}),
            false,
        ))
    })
}

fn python_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => python_repr_str(text),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(python_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(key, item)| format!("{}: {}", python_repr_str(key), python_repr(item)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn python_repr_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

fn required_str<'a>(
    args: &'a Map<String, Value>,
    name: &str,
    errors: &mut Vec<String>,
) -> Option<&'a str> {
    match args.get(name) {
        Some(Value::String(value)) => Some(value),
        Some(value) => {
            errors.push(format!(
                "{name}\n  Input should be a valid string [type=string_type, input_value={}, input_type={}]\n    For further information visit {PYDANTIC_STRING}",
                python_repr(value),
                type_name(value)
            ));
            None
        }
        None => {
            errors.push(format!(
                "{name}\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit {PYDANTIC_MISSING}",
                python_repr(&Value::Object(args.clone()))
            ));
            None
        }
    }
}

fn optional_str<'a>(
    args: &'a Map<String, Value>,
    name: &str,
    default: &'a str,
    errors: &mut Vec<String>,
) -> Option<&'a str> {
    match args.get(name) {
        None => Some(default),
        Some(Value::String(value)) => Some(value),
        Some(value) => {
            errors.push(format!(
                "{name}\n  Input should be a valid string [type=string_type, input_value={}, input_type={}]\n    For further information visit {PYDANTIC_STRING}",
                python_repr(value),
                type_name(value)
            ));
            None
        }
    }
}

fn validation_error(tool: &str, errors: &[String]) -> Fail {
    let noun = if errors.len() == 1 { "error" } else { "errors" };
    Fail::Py(
        "ValidationError",
        format!(
            "{} validation {noun} for {tool}\n{}",
            errors.len(),
            errors.join("\n")
        ),
    )
}

fn call_get(workspace: &Path, args: &Map<String, Value>) -> Result<String, Fail> {
    let mut errors = Vec::new();
    let target = required_str(args, "target", &mut errors);
    match target {
        Some(target) if errors.is_empty() => {
            get_threat_model(workspace, target).map_err(|error| Fail::Py(error.kind, error.message))
        }
        _ => Err(validation_error("get_threat_model", &errors)),
    }
}

fn call_save(workspace: &Path, args: &Map<String, Value>) -> Result<String, Fail> {
    let mut errors = Vec::new();
    let target = required_str(args, "target", &mut errors);
    let content = required_str(args, "content", &mut errors);
    match (target, content) {
        (Some(target), Some(content)) if errors.is_empty() => {
            save_threat_model(workspace, target, content)
                .map_err(|error| Fail::Py(error.kind, error.message))
        }
        _ => Err(validation_error("save_threat_model", &errors)),
    }
}

fn call_amend(workspace: &Path, args: &Map<String, Value>) -> Result<String, Fail> {
    let mut errors = Vec::new();
    let target = required_str(args, "target", &mut errors);
    let addendum = required_str(args, "addendum", &mut errors);
    let agent_name = optional_str(args, "agent_name", "", &mut errors);
    match (target, addendum, agent_name) {
        (Some(target), Some(addendum), Some(agent_name)) if errors.is_empty() => {
            amend_threat_model(workspace, target, addendum, agent_name)
                .map_err(|error| Fail::Py(error.kind, error.message))
        }
        _ => Err(validation_error("amend_threat_model", &errors)),
    }
}

fn bound_workspace(state: &Value) -> Option<&Path> {
    state
        .get("workspace_path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
        .map(Path::new)
}

fn unbound_json() -> String {
    error_json(UNBOUND)
}

fn get_tool() -> ToolRef {
    tool_fn(
        "get_threat_model",
        GET_DOC,
        json!({
            "type": "object",
            "properties": { "target": {"type": "string"} },
            "required": ["target"]
        }),
        |args, runtime: ToolRuntime| async move {
            let text = match bound_workspace(&runtime.state) {
                Some(workspace) => call_get(workspace, &args)?,
                None => unbound_json(),
            };
            Ok(ToolOutput::Many(vec![ToolOutput::Message(messages::tool(
                text,
                &runtime.tool_call_id,
                Some("get_threat_model"),
            ))]))
        },
    )
    .into_ref()
}

fn save_tool() -> ToolRef {
    tool_fn(
        "save_threat_model",
        SAVE_DOC,
        json!({
            "type": "object",
            "properties": {
                "target": {"type": "string"},
                "content": {"type": "string"}
            },
            "required": ["target", "content"]
        }),
        |args, runtime: ToolRuntime| async move {
            let Some(workspace) = bound_workspace(&runtime.state) else {
                return Ok::<_, Fail>(Value::String(unbound_json()));
            };
            call_save(workspace, &args).map(Value::String)
        },
    )
    .into_ref()
}

fn amend_tool() -> ToolRef {
    tool_fn(
        "amend_threat_model",
        AMEND_DOC,
        json!({
            "type": "object",
            "properties": {
                "target": {"type": "string"},
                "addendum": {"type": "string"},
                "agent_name": {"type": "string", "default": ""}
            },
            "required": ["target", "addendum"]
        }),
        |args, runtime: ToolRuntime| async move {
            let Some(workspace) = bound_workspace(&runtime.state) else {
                return Ok::<_, Fail>(Value::String(unbound_json()));
            };
            call_amend(workspace, &args).map(Value::String)
        },
    )
    .into_ref()
}

pub fn tools() -> Vec<ToolRef> {
    vec![get_tool(), save_tool(), amend_tool()]
}

#[cfg(test)]
fn freeze(time: f64) {
    FROZEN_TIME.set(Some(time));
}

#[cfg(test)]
fn unfreeze() {
    FROZEN_TIME.set(None);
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

    const NAMES: [&str; 3] = [
        "get_threat_model",
        "save_threat_model",
        "amend_threat_model",
    ];
    const CONTENT: &str = "Overview: demo target.\nTrust Boundaries: browser and API.\nAttack Surface: HTTP endpoints and auth cookies.\nSeverity Calibration: high for auth bypass, low for info leak.\npadding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-padding-\n";

    fn parse(raw: &str) -> Value {
        serde_json::from_str(raw).expect("threat model json")
    }

    async fn invoke_text(name: &str, args: Value, workspace: Option<&str>) -> Result<String, Fail> {
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai("", None, &[messages::ToolCall::new(name, args, "tm-1")]),
                json!("Recorded."),
            ])),
            role: "analyst".into(),
            system_prompt: "Use threat model tools as data.".into(),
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
        let mut state = json!({"messages":[{"role":"user","content":"Track the model"}]});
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
                        message.get("tool_call_id").and_then(Value::as_str) == Some("tm-1")
                    })
                    .unwrap();
                Ok(messages::content_text(message))
            }
            Err(error) => Err(error),
        }
    }

    fn tool_text(text: &str) -> String {
        text.strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .unwrap_or(text)
            .to_string()
    }

    #[test]
    fn tools_export_three_names_and_python_docs() {
        let exported = tools();
        assert_eq!(
            exported
                .iter()
                .map(|tool| tool.name().to_string())
                .collect::<Vec<_>>(),
            NAMES
        );
        assert_eq!(exported[0].description(), GET_DOC);
        assert_eq!(exported[1].description(), SAVE_DOC);
        assert_eq!(exported[2].description(), AMEND_DOC);
        assert_eq!(exported[0].args_schema()["required"], json!(["target"]));
        assert_eq!(
            exported[1].args_schema()["required"],
            json!(["target", "content"])
        );
        assert_eq!(
            exported[2].args_schema()["required"],
            json!(["target", "addendum"])
        );
        assert_eq!(
            exported[2].args_schema()["properties"]["agent_name"]["default"],
            ""
        );
    }

    #[test]
    fn tools_stay_unattached_on_live_roles() {
        let backend: BackendRef = Arc::new(StateBackend);
        let roster = roles::builtin_roster();
        assert_eq!(roster.specs.len(), 23);
        for spec in roster.specs {
            let inventories = [
                roles::standard_tools(&spec.name, &[], &[], &[], &backend),
                roles::tools_for_role(&spec.name, &[], &[], &[], &backend),
            ];
            for inventory in inventories {
                let names: Vec<_> = inventory
                    .iter()
                    .map(|tool| tool.name().to_string())
                    .collect();
                for name in NAMES {
                    assert!(
                        !names.iter().any(|attached| attached == name),
                        "{} attached {name}",
                        spec.name
                    );
                }
            }
        }
    }

    #[test]
    fn normalize_matches_python_identities() {
        let cases = [
            ("https://Example.COM/app/", "example.com/app"),
            (
                "https://user:pass@Example.COM:8443/app/",
                "example.com:8443/app",
            ),
            ("http://example.com:80/x", "example.com/x"),
            ("https://example.com:443/x", "example.com/x"),
            ("git@github.com:Org/Repo.git", "github.com/Org/Repo"),
            ("https://github.com/Org/Repo.git", "github.com/Org/Repo"),
            ("ssh://git@github.com/Org/Repo.git", "github.com/Org/Repo"),
            ("  HTTPS://Example.COM/Path  ", "example.com/Path"),
            ("Example.COM/Path/", "example.com/path"),
            ("https://[2001:db8::1]/v1/", "2001:db8::1/v1"),
            ("https://example.com:8080", "example.com:8080"),
            ("http://127.0.0.1:9/", "127.0.0.1:9"),
            ("file:///tmp/foo", "file:///tmp/foo"),
            ("git@host:path", "host/path"),
            ("HTTPS://EXAMPLE.COM", "example.com"),
            ("example.com:443/foo", "example.com:443/foo"),
            ("https://Example.COM/app/?q=1#frag", "example.com/app"),
            ("http://[::1]/x", "::1/x"),
            ("file://localhost/tmp/foo", "localhost/tmp/foo"),
        ];
        for (input, expected) in cases {
            assert_eq!(normalize_target(input).unwrap(), expected, "{input}");
        }
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(
            normalize_target("").unwrap(),
            cwd.canonicalize().unwrap().to_string_lossy()
        );
        let error = normalize_target("http://example.com:65536/x").unwrap_err();
        assert_eq!(error.kind, "ValueError");
        assert_eq!(error.message, "Port out of range 0-65535");
        let error = normalize_target("http://example.com:-1/x").unwrap_err();
        assert_eq!(error.kind, "ValueError");
        assert_eq!(
            error.message,
            "Port could not be cast to integer value as '-1'"
        );
    }

    #[test]
    fn save_get_amend_and_validation_errors() {
        let workspace = tempfile::tempdir().unwrap();
        freeze(1_700_000_000.125);
        let missing = get_threat_model(workspace.path(), "https://Example.COM/app/").unwrap();
        assert_eq!(
            missing,
            "{\n  \"exists\": false,\n  \"target\": \"https://Example.COM/app/\",\n  \"normalized\": \"example.com/app\"\n}"
        );
        assert_eq!(
            save_threat_model(workspace.path(), "t1", "too short").unwrap(),
            "{\n  \"error\": \"content too short (9 chars, min 400)\"\n}"
        );
        let short = "x".repeat(399);
        assert_eq!(
            parse(&save_threat_model(workspace.path(), "t1", &short).unwrap())["error"],
            "content too short (399 chars, min 400)"
        );
        let overview_only = format!("Overview only {}", "x".repeat(400));
        assert_eq!(
            save_threat_model(workspace.path(), "t1", &overview_only).unwrap(),
            "{\n  \"error\": \"missing required sections: ['Trust Boundaries', 'Attack Surface', 'Severity Calibration']\",\n  \"required\": [\n    \"Overview\",\n    \"Trust Boundaries\",\n    \"Attack Surface\",\n    \"Severity Calibration\"\n  ]\n}"
        );
        let saved =
            save_threat_model(workspace.path(), "https://Example.COM/app/", CONTENT).unwrap();
        assert_eq!(
            saved,
            "{\n  \"saved\": true,\n  \"target\": \"https://Example.COM/app/\",\n  \"size\": 491\n}"
        );
        let got = get_threat_model(workspace.path(), "https://example.com/app").unwrap();
        let parsed = parse(&got);
        assert_eq!(parsed["exists"], true);
        assert_eq!(parsed["normalized_key"], "example.com/app");
        assert_eq!(parsed["created_at"], 1_700_000_000.125);
        assert_eq!(
            amend_threat_model(workspace.path(), "https://example.com/app", "   ", "").unwrap(),
            "{\n  \"error\": \"empty addendum\"\n}"
        );
        assert_eq!(
            amend_threat_model(workspace.path(), "no-such", "note", "").unwrap(),
            "{\n  \"error\": \"no threat model exists for this target; use save_threat_model first\"\n}"
        );
        assert_eq!(
            amend_threat_model(
                workspace.path(),
                "https://example.com/app",
                "new boundary",
                "recon"
            )
            .unwrap(),
            "{\n  \"amended\": true,\n  \"total_amendments\": 1\n}"
        );
        unfreeze();
    }

    #[test]
    fn corrupt_json_and_wrong_shapes_match_python() {
        let workspace = tempfile::tempdir().unwrap();
        fs::create_dir_all(models_dir(workspace.path())).unwrap();
        let corrupt = model_file(workspace.path(), "corrupt-target").unwrap();
        fs::write(&corrupt, "{not json").unwrap();
        assert_eq!(
            get_threat_model(workspace.path(), "corrupt-target").unwrap(),
            "{\n  \"error\": \"Expecting property name enclosed in double quotes: line 1 column 2 (char 1)\"\n}"
        );
        let error = amend_threat_model(workspace.path(), "corrupt-target", "x", "").unwrap_err();
        assert_eq!(error.kind, "JSONDecodeError");
        let trailing = model_file(workspace.path(), "trailing-comma").unwrap();
        fs::write(&trailing, r#"{"content": 1,}"#).unwrap();
        assert_eq!(
            get_threat_model(workspace.path(), "trailing-comma").unwrap(),
            "{\n  \"error\": \"Illegal trailing comma before end of object: line 1 column 14 (char 13)\"\n}"
        );
        let error = amend_threat_model(workspace.path(), "trailing-comma", "x", "").unwrap_err();
        assert_eq!(error.kind, "JSONDecodeError");
        assert_eq!(
            error.message,
            "Illegal trailing comma before end of object: line 1 column 14 (char 13)"
        );
        let trailing_array = model_file(workspace.path(), "trailing-array").unwrap();
        fs::write(&trailing_array, "[1,]").unwrap();
        assert_eq!(
            get_threat_model(workspace.path(), "trailing-array").unwrap(),
            "{\n  \"error\": \"Illegal trailing comma before end of array: line 1 column 3 (char 2)\"\n}"
        );
        fs::write(&trailing, r#"{"content": 1,"#).unwrap();
        assert_eq!(
            get_threat_model(workspace.path(), "trailing-comma").unwrap(),
            "{\n  \"error\": \"Expecting property name enclosed in double quotes: line 1 column 15 (char 14)\"\n}"
        );
        fs::write(&trailing_array, "[1,").unwrap();
        assert_eq!(
            get_threat_model(workspace.path(), "trailing-array").unwrap(),
            "{\n  \"error\": \"Expecting value: line 1 column 4 (char 3)\"\n}"
        );
        let list = model_file(workspace.path(), "list-target").unwrap();
        fs::write(&list, "[1,2]").unwrap();
        let error = get_threat_model(workspace.path(), "list-target").unwrap_err();
        assert_eq!(error.kind, "TypeError");
        assert_eq!(error.message, "'list' object is not a mapping");
        let error = amend_threat_model(workspace.path(), "list-target", "x", "").unwrap_err();
        assert_eq!(error.kind, "AttributeError");
        assert_eq!(error.message, "'list' object has no attribute 'get'");
        freeze(1_700_000_000.125);
        for (name, raw, dumped) in [
            ("nan-target", r#"{"content": NaN, "amendments": []}"#, "NaN"),
            (
                "inf-target",
                r#"{"content": Infinity, "amendments": []}"#,
                "Infinity",
            ),
            (
                "ninf-target",
                r#"{"content": -Infinity, "amendments": []}"#,
                "-Infinity",
            ),
            (
                "exp-target",
                r#"{"content": 1e999, "amendments": []}"#,
                "Infinity",
            ),
        ] {
            fs::write(model_file(workspace.path(), name).unwrap(), raw).unwrap();
            let got = get_threat_model(workspace.path(), name).unwrap();
            assert!(got.contains(&format!("\"content\": {dumped}")), "{got}");
            assert_eq!(
                amend_threat_model(workspace.path(), name, "note", "").unwrap(),
                "{\n  \"amended\": true,\n  \"total_amendments\": 1\n}"
            );
            let rewritten =
                fs::read_to_string(model_file(workspace.path(), name).unwrap()).unwrap();
            assert!(
                rewritten.contains(&format!("\"content\": {dumped}")),
                "{rewritten}"
            );
        }
        unfreeze();
    }

    #[test]
    fn tool_args_raise_python_validation_errors() {
        let workspace = tempfile::tempdir().unwrap();
        match call_get(workspace.path(), json!({}).as_object().unwrap()) {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "ValidationError");
                assert_eq!(
                    message,
                    "1 validation error for get_threat_model\ntarget\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing"
                );
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
        match call_get(workspace.path(), json!({"target": 1}).as_object().unwrap()) {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "ValidationError");
                assert_eq!(
                    message,
                    "1 validation error for get_threat_model\ntarget\n  Input should be a valid string [type=string_type, input_value=1, input_type=int]\n    For further information visit https://errors.pydantic.dev/2.13/v/string_type"
                );
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
        match call_save(
            workspace.path(),
            json!({"target": "t"}).as_object().unwrap(),
        ) {
            Err(Fail::Py(_, message)) => {
                assert_eq!(
                    message,
                    "1 validation error for save_threat_model\ncontent\n  Field required [type=missing, input_value={'target': 't'}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing"
                );
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
        match call_save(
            workspace.path(),
            json!({"target": "t", "content": 1}).as_object().unwrap(),
        ) {
            Err(Fail::Py(_, message)) => {
                assert!(message.contains(
                    "Input should be a valid string [type=string_type, input_value=1, input_type=int]"
                ));
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
        match call_amend(
            workspace.path(),
            json!({"target": "t"}).as_object().unwrap(),
        ) {
            Err(Fail::Py(_, message)) => {
                assert!(message.contains("addendum\n  Field required"));
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
        match call_amend(
            workspace.path(),
            json!({"target": "t", "addendum": 1}).as_object().unwrap(),
        ) {
            Err(Fail::Py(_, message)) => {
                assert!(message.contains("input_value=1, input_type=int"));
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
        match call_save(workspace.path(), json!({}).as_object().unwrap()) {
            Err(Fail::Py(_, message)) => {
                assert_eq!(
                    message,
                    "2 validation errors for save_threat_model\ntarget\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing\ncontent\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing"
                );
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
        match call_get(
            workspace.path(),
            json!({"target": 1.5}).as_object().unwrap(),
        ) {
            Err(Fail::Py(_, message)) => {
                assert!(message.contains("input_value=1.5, input_type=float"));
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
        match call_get(
            workspace.path(),
            json!({"target": {"a": 1}}).as_object().unwrap(),
        ) {
            Err(Fail::Py(_, message)) => {
                assert!(message.contains("input_value={'a': 1}, input_type=dict"));
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
        match call_amend(
            workspace.path(),
            json!({"target": "t", "addendum": "x", "agent_name": 1})
                .as_object()
                .unwrap(),
        ) {
            Err(Fail::Py(_, message)) => {
                assert!(message.contains("agent_name\n  Input should be a valid string"));
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn tool_refs_bind_workspace_and_round_trip() {
        let workspace = tempfile::tempdir().unwrap();
        let bound = workspace.path().to_str().unwrap();
        freeze(1_700_000_000.5);
        let saved = tool_text(
            &invoke_text(
                "save_threat_model",
                json!({"target": "https://Example.COM/app/", "content": CONTENT}),
                Some(bound),
            )
            .await
            .expect("save"),
        );
        assert_eq!(parse(&saved)["saved"], true);
        let got = tool_text(
            &invoke_text(
                "get_threat_model",
                json!({"target": "HTTPS://EXAMPLE.COM/app/"}),
                Some(bound),
            )
            .await
            .expect("get"),
        );
        assert_eq!(parse(&got)["exists"], true);
        let unbound = tool_text(
            &invoke_text("get_threat_model", json!({"target": "x"}), None)
                .await
                .expect("unbound"),
        );
        assert_eq!(parse(&unbound)["error"], UNBOUND);
        let missing = invoke_text("get_threat_model", json!({}), Some(bound))
            .await
            .expect("missing target still returns a tool message");
        let missing = tool_text(&missing);
        assert_eq!(
            missing,
            "Error invoking tool 'get_threat_model' with kwargs {} with error:\n target: Field required\n Please fix the error and try again."
        );
        fs::create_dir_all(models_dir(workspace.path())).unwrap();
        fs::write(
            model_file(workspace.path(), "trailing-comma").unwrap(),
            r#"{"content": 1,}"#,
        )
        .unwrap();
        let trailing = tool_text(
            &invoke_text(
                "get_threat_model",
                json!({"target": "trailing-comma"}),
                Some(bound),
            )
            .await
            .expect("trailing comma get"),
        );
        assert_eq!(
            trailing,
            "{\n  \"error\": \"Illegal trailing comma before end of object: line 1 column 14 (char 13)\"\n}"
        );
        let amend = invoke_text(
            "amend_threat_model",
            json!({"target": "trailing-comma", "addendum": "note"}),
            Some(bound),
        )
        .await
        .expect_err("trailing comma amend");
        assert_eq!(
            format!("{amend}"),
            "JSONDecodeError: Illegal trailing comma before end of object: line 1 column 14 (char 13)"
        );
        let again = tool_text(
            &invoke_text(
                "get_threat_model",
                json!({"target": "trailing-comma"}),
                Some(bound),
            )
            .await
            .expect("trailing comma get after"),
        );
        assert_eq!(again, trailing);
        let mut exact = CONTENT.to_string();
        exact.push_str(&"B".repeat(512 * 1024 - exact.len()));
        let saved = tool_text(
            &invoke_text(
                "save_threat_model",
                json!({"target": "t-exact", "content": exact}),
                Some(bound),
            )
            .await
            .expect("save exact max"),
        );
        assert_eq!(parse(&saved)["saved"], true);
        let expected = get_threat_model(workspace.path(), "t-exact").unwrap();
        let raw = invoke_text(
            "get_threat_model",
            json!({"target": "t-exact"}),
            Some(bound),
        )
        .await
        .expect("get exact max");
        let got = tool_text(&raw);
        assert!(expected.len() > 80_000);
        assert!(!got.starts_with("Tool result too large"));
        assert_eq!(got, expected);
        unfreeze();
    }

    fn dump_result(dir: &Path, name: &str, result: Result<String, Fail>) {
        let text = match result {
            Ok(text) => text,
            Err(Fail::Py(kind, message)) => format!("{kind}: {message}"),
            Err(other) => format!("{other:?}"),
        };
        fs::write(dir.join(format!("{name}.txt")), text).unwrap();
    }

    #[test]
    fn dump_quantum_cases_when_requested() {
        let Ok(dir) = std::env::var("THREAT_MODEL_DUMP_DIR") else {
            return;
        };
        let workspace = std::env::var("THREAT_MODEL_WORKSPACE").expect("workspace");
        let workspace = Path::new(&workspace);
        let dir = Path::new(&dir);
        fs::create_dir_all(dir).unwrap();
        if let Ok(cwd) = std::env::var("THREAT_MODEL_CWD") {
            std::env::set_current_dir(cwd).unwrap();
        }
        freeze(1_700_000_000.125);
        let dump_get = |name: &str, args: Value| {
            dump_result(dir, name, call_get(workspace, args.as_object().unwrap()));
        };
        let dump_save = |name: &str, args: Value| {
            dump_result(dir, name, call_save(workspace, args.as_object().unwrap()));
        };
        let dump_amend = |name: &str, args: Value| {
            dump_result(dir, name, call_amend(workspace, args.as_object().unwrap()));
        };
        dump_get("get_missing", json!({"target": "https://Example.COM/app/"}));
        dump_save(
            "save_short",
            json!({"target": "t1", "content": "too short"}),
        );
        dump_save(
            "save_short_399",
            json!({"target": "t1", "content": "x".repeat(399)}),
        );
        dump_save(
            "save_missing_sections",
            json!({"target": "t1", "content": format!("Overview only {}", "x".repeat(400))}),
        );
        dump_save(
            "save_missing_two",
            json!({"target": "t1", "content": format!("overview\ntrust boundaries\n{}", "x".repeat(400))}),
        );
        dump_save("save_empty", json!({"target": "t1", "content": ""}));
        dump_save(
            "save_ok",
            json!({"target": "https://Example.COM/app/", "content": CONTENT}),
        );
        dump_get("get_ok", json!({"target": "https://example.com/app"}));
        dump_get(
            "get_ok_alt_case",
            json!({"target": "HTTPS://EXAMPLE.COM/app/"}),
        );
        dump_save(
            "save_unicode",
            json!({"target": "유니코드-target", "content": format!("{CONTENT}한글 메모\n")}),
        );
        dump_get("get_unicode", json!({"target": "유니코드-target"}));
        dump_amend(
            "amend_empty",
            json!({"target": "https://example.com/app", "addendum": "   "}),
        );
        dump_amend(
            "amend_missing_model",
            json!({"target": "no-such", "addendum": "note"}),
        );
        dump_amend(
            "amend_ok",
            json!({"target": "https://example.com/app", "addendum": "new boundary", "agent_name": "recon"}),
        );
        dump_get(
            "get_after_amend",
            json!({"target": "https://example.com/app"}),
        );
        dump_amend(
            "amend_default_agent",
            json!({"target": "https://example.com/app", "addendum": "second"}),
        );
        dump_get("get_missing_args", json!({}));
        dump_save("save_missing_args", json!({"target": "t"}));
        dump_amend("amend_missing_args", json!({"target": "t"}));
        dump_get("get_typed_int", json!({"target": 1}));
        dump_get("get_typed_null", json!({"target": null}));
        dump_get("get_typed_bool", json!({"target": true}));
        dump_get("get_typed_list", json!({"target": ["a"]}));
        dump_save(
            "save_typed_int_content",
            json!({"target": "t", "content": 1}),
        );
        dump_amend("amend_typed_int", json!({"target": "t", "addendum": 1}));
        dump_save("save_both_missing", json!({}));
        dump_amend("amend_both_missing", json!({}));
        dump_save("save_target_int_content_missing", json!({"target": 1}));
        dump_get("get_typed_float", json!({"target": 1.5}));
        dump_save(
            "save_typed_float_content",
            json!({"target": "t", "content": 1.5}),
        );
        dump_amend(
            "amend_agent_int",
            json!({"target": "t", "addendum": "x", "agent_name": 1}),
        );
        dump_get("get_typed_dict", json!({"target": {"a": 1}}));
        let big = format!("{CONTENT}{}", "A".repeat(512 * 1024));
        dump_save("save_oversize", json!({"target": "t-big", "content": big}));
        let mut exact = CONTENT.to_string();
        let need = 512 * 1024 - exact.len();
        exact.push_str(&"B".repeat(need));
        dump_save(
            "save_exact_max",
            json!({"target": "t-exact", "content": exact.clone()}),
        );
        dump_get("get_exact_max", json!({"target": "t-exact"}));
        dump_save(
            "save_over_one",
            json!({"target": "t-over", "content": format!("{exact}C")}),
        );
        let cased = CONTENT
            .replace("Overview", "OVERVIEW")
            .replace("Trust Boundaries", "trust boundaries");
        dump_save(
            "save_section_case",
            json!({"target": "t-case", "content": cased}),
        );
        dump_save(
            "save_replace",
            json!({"target": "https://Example.COM/app/", "content": format!("{CONTENT}replaced\n")}),
        );
        dump_get(
            "get_after_replace",
            json!({"target": "https://example.com/app"}),
        );
        fs::create_dir_all(models_dir(workspace)).unwrap();
        fs::write(
            model_file(workspace, "corrupt-target").unwrap(),
            "{not json",
        )
        .unwrap();
        dump_get("get_corrupt", json!({"target": "corrupt-target"}));
        fs::write(
            model_file(workspace, "trailing-comma").unwrap(),
            r#"{"content": 1,}"#,
        )
        .unwrap();
        dump_get("get_trailing-comma", json!({"target": "trailing-comma"}));
        dump_amend(
            "amend_trailing-comma",
            json!({"target": "trailing-comma", "addendum": "note"}),
        );
        dump_get(
            "get_after_trailing-comma",
            json!({"target": "trailing-comma"}),
        );
        dump_amend(
            "amend_corrupt",
            json!({"target": "corrupt-target", "addendum": "x"}),
        );
        fs::write(model_file(workspace, "list-target").unwrap(), "[1,2]").unwrap();
        dump_get("get_list_json", json!({"target": "list-target"}));
        dump_amend(
            "amend_list_json",
            json!({"target": "list-target", "addendum": "x"}),
        );
        fs::write(
            model_file(workspace, "dict-amend").unwrap(),
            r#"{"amendments": {"a": 1}}"#,
        )
        .unwrap();
        dump_amend(
            "amend_amendments_dict",
            json!({"target": "dict-amend", "addendum": "x"}),
        );
        dump_save(
            "save_cap",
            json!({"target": "cap-target", "content": CONTENT}),
        );
        for i in 0..40 {
            dump_amend(
                &format!("amend_cap_{i}"),
                json!({"target": "cap-target", "addendum": format!("a{i}")}),
            );
        }
        dump_amend(
            "amend_cap_41",
            json!({"target": "cap-target", "addendum": "overflow"}),
        );
        dump_get(
            "get_local_path",
            json!({"target": std::env::current_dir().unwrap().to_str().unwrap()}),
        );
        dump_get("get_relative_existing", json!({"target": "dump_python.py"}));
        dump_get(
            "get_git_scp",
            json!({"target": "git@github.com:Org/Repo.git"}),
        );
        dump_save(
            "save_git_scp",
            json!({"target": "git@github.com:Org/Repo.git", "content": CONTENT}),
        );
        dump_get(
            "get_git_https",
            json!({"target": "https://github.com/Org/Repo"}),
        );
        dump_get(
            "get_creds",
            json!({"target": "https://user:s3cret@Example.COM/app/"}),
        );
        dump_get(
            "get_extra",
            json!({"target": "https://example.com/app", "extra": "nope"}),
        );
        dump_amend(
            "amend_newline",
            json!({"target": "cap-target", "addendum": "\n\t"}),
        );
        dump_save(
            "save_sections_inside_words",
            json!({"target": "t-words", "content": format!("the OverviewTrust BoundariesAttack SurfaceSeverity Calibration {}", "z".repeat(400))}),
        );
        dump_get("get_empty_target", json!({"target": ""}));
        dump_save(
            "save_empty_target",
            json!({"target": "", "content": CONTENT}),
        );
        dump_get("get_ipv6", json!({"target": "https://[2001:db8::1]/v1/"}));
        for (name, raw) in [
            ("nan-target", r#"{"content": NaN, "amendments": []}"#),
            ("inf-target", r#"{"content": Infinity, "amendments": []}"#),
            ("ninf-target", r#"{"content": -Infinity, "amendments": []}"#),
            ("exp-target", r#"{"content": 1e999, "amendments": []}"#),
            ("negexp-target", r#"{"content": -1e999, "amendments": []}"#),
        ] {
            fs::write(model_file(workspace, name).unwrap(), raw).unwrap();
            dump_get(&format!("get_{name}"), json!({"target": name}));
            dump_amend(
                &format!("amend_{name}"),
                json!({"target": name, "addendum": "note"}),
            );
            dump_get(&format!("get_after_{name}"), json!({"target": name}));
        }
        unfreeze();
    }

    #[test]
    fn deeply_nested_json_is_refused() {
        let nested = |levels: usize| "[".repeat(levels) + &"]".repeat(levels);
        assert!(parse_json(&nested(MAX_JSON_DEPTH)).is_ok());
        for levels in [MAX_JSON_DEPTH + 2, 100_000] {
            assert_eq!(
                parse_json(&nested(levels)).unwrap_err().kind,
                "RecursionError"
            );
        }
    }

    #[test]
    fn results_match_recorded_python_results() {
        crate::python_tool::parity::assert_matches(
            include_str!("../../fixtures/parity/threat_model.json"),
            &tools(),
            |name, workspace, args| {
                let text = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("");
                let (workspace, target) = (workspace.unwrap(), text("target"));
                match name {
                    "get_threat_model" => get_threat_model(workspace, target),
                    "save_threat_model" => save_threat_model(workspace, target, text("content")),
                    _ => {
                        amend_threat_model(workspace, target, text("addendum"), text("agent_name"))
                    }
                }
                .map_err(|e| Fail::Py(e.kind, e.message))
            },
        );
    }
}
