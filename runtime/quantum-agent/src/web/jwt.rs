use std::cell::Cell;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};

const JWT_PARSE_DOC: &str = "Parse a JWT and surface known header / claim findings.\n\nReturns a JSON object with the decoded header, claims, and any\nsecurity findings (alg=none, no-exp, jku/kid injection, etc.).";
const PYDANTIC_MISSING: &str = "https://errors.pydantic.dev/2.13/v/missing";
const PYDANTIC_STRING: &str = "https://errors.pydantic.dev/2.13/v/string_type";

thread_local! {
    static CLOCK: Cell<Option<i64>> = const { Cell::new(None) };
}

#[derive(Debug, Clone, PartialEq)]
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

    fn is_none(&self) -> bool {
        matches!(self, Json::Null)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedJwt {
    pub header: JsonDump,
    pub claims: JsonDump,
    pub findings: Vec<String>,
    pub expired: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct JsonDump(Json);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseRaise {
    Attribute { type_name: &'static str },
    TypeError { left: &'static str },
}

impl ParseRaise {
    fn kind(&self) -> &'static str {
        match self {
            Self::Attribute { .. } => "AttributeError",
            Self::TypeError { .. } => "TypeError",
        }
    }

    fn message(&self) -> String {
        match self {
            Self::Attribute { type_name } => {
                format!("'{type_name}' object has no attribute 'get'")
            }
            Self::TypeError { left } => {
                format!("'<' not supported between instances of '{left}' and 'int'")
            }
        }
    }
}

pub fn parse_token(token: &str) -> Result<ParsedJwt, ParseRaise> {
    let token = token.trim();
    let mut findings = Vec::new();
    let mut parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        findings.push(format!(
            "malformed: expected 3 segments, got {}",
            parts.len()
        ));
        parts.resize(3, "");
        parts.truncate(3);
    }

    let header_data = match decode_json_segment(parts[0], b"{}") {
        Ok(value) => value,
        Err(()) => {
            findings.push("header not valid base64url JSON".into());
            Json::Object(Vec::new())
        }
    };
    let claim_data = match decode_json_segment(parts[1], b"{}") {
        Ok(value) => value,
        Err(()) => {
            findings.push("body not valid base64url JSON".into());
            Json::Object(Vec::new())
        }
    };
    if !parts[2].is_empty() && b64url_decode(parts[2]).is_err() {
        findings.push("signature not valid base64url".into());
    }

    if !matches!(header_data, Json::Object(_)) {
        return Err(ParseRaise::Attribute {
            type_name: header_data.type_name(),
        });
    }
    if !matches!(claim_data, Json::Object(_)) {
        return Err(ParseRaise::Attribute {
            type_name: claim_data.type_name(),
        });
    }

    let header = header_dump(&header_data);
    let claims = claims_dump(&claim_data);
    let alg = header
        .get("alg")
        .cloned()
        .unwrap_or(Json::String("none".into()));
    let kid = header.get("kid").cloned().unwrap_or(Json::Null);
    let jku = header.get("jku").cloned().unwrap_or(Json::Null);
    let x5u = header.get("x5u").cloned().unwrap_or(Json::Null);
    let exp = claims.get("exp").cloned().unwrap_or(Json::Null);

    let alg_s = python_str(&alg);
    let kid_s = finding_text(&kid);
    let jku_s = finding_text(&jku);
    let x5u_s = finding_text(&x5u);

    if alg_s.to_lowercase() == "none" {
        findings.push("alg=none — server MAY accept unsigned tokens (CVE class)".into());
    }
    if alg_s.to_lowercase() == "hs256" && !jku_s.is_empty() {
        findings.push("alg=HS256 with jku header — key confusion candidate".into());
    }
    if !kid_s.is_empty() && (kid_s.contains("../") || kid_s.to_lowercase().contains("%2f")) {
        findings.push("kid contains path traversal — file read / SQLi candidate".into());
    }
    if !jku_s.is_empty() {
        findings.push("jku points at an attacker-influenced host — key confusion".into());
    }
    if !x5u_s.is_empty() {
        findings.push("x5u points at an attacker-influenced host — key confusion".into());
    }
    let expired = expired_claim(&exp)?;
    if expired {
        findings.push("token already expired — test whether server enforces exp".into());
    }
    if exp.is_none() {
        findings.push("no exp claim — server MAY accept forever-valid tokens".into());
    }

    Ok(ParsedJwt {
        header: JsonDump(header),
        claims: JsonDump(claims),
        findings,
        expired,
    })
}

pub fn jwt_parse(token: &str) -> Result<String, ParseRaise> {
    let parsed = parse_token(token)?;
    Ok(dump_success(&parsed))
}

pub fn tool() -> ToolRef {
    tool_fn(
        "jwt_parse",
        JWT_PARSE_DOC,
        json!({"type":"object","properties":{"token":{"type":"string"}},"required":["token"]}),
        |args, _runtime: ToolRuntime| async move {
            let token = required_token(&args)?;
            match jwt_parse(token) {
                Ok(payload) => Ok::<_, Fail>(Value::String(payload)),
                Err(error) => Err(Fail::Py(error.kind(), error.message())),
            }
        },
    )
    .into_ref()
}

fn required_token(args: &Map<String, Value>) -> Result<&str, Fail> {
    match args.get("token") {
        Some(Value::String(value)) => Ok(value),
        Some(value) => Err(Fail::Py(
            "ValidationError",
            format!(
                "1 validation error for jwt_parse\ntoken\n  Input should be a valid string [type=string_type, input_value={}, input_type={}]\n    For further information visit {PYDANTIC_STRING}",
                pydantic_value(value),
                pydantic_type(value)
            ),
        )),
        None => Err(Fail::Py(
            "ValidationError",
            format!(
                "1 validation error for jwt_parse\ntoken\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit {PYDANTIC_MISSING}",
                pydantic_map(args)
            ),
        )),
    }
}

fn decode_json_segment(segment: &str, empty: &[u8]) -> Result<Json, ()> {
    let raw = if segment.is_empty() {
        empty.to_vec()
    } else {
        b64url_decode(segment)?
    };
    let text = String::from_utf8_lossy(&raw);
    parse_json(&text).map_err(|_| ())
}

fn b64url_decode(input: &str) -> Result<Vec<u8>, ()> {
    let pad = (4 - (input.len() % 4)) % 4;
    let mut padded = String::with_capacity(input.len() + pad);
    padded.push_str(input);
    for _ in 0..pad {
        padded.push('=');
    }
    let mut filtered = Vec::with_capacity(padded.len());
    for byte in padded.bytes() {
        let mapped = match byte {
            b'-' => b'+',
            b'_' => b'/',
            other => other,
        };
        if mapped.is_ascii_alphanumeric() || mapped == b'+' || mapped == b'/' || mapped == b'=' {
            filtered.push(mapped);
        }
    }
    base64::engine::general_purpose::STANDARD
        .decode(filtered)
        .map_err(|_| ())
}

fn header_dump(data: &Json) -> Json {
    let mut fields = vec![
        (
            "alg".into(),
            data.get("alg")
                .cloned()
                .unwrap_or_else(|| Json::String("none".into())),
        ),
        (
            "typ".into(),
            data.get("typ")
                .cloned()
                .unwrap_or_else(|| Json::String("JWT".into())),
        ),
    ];
    for key in ["kid", "jku", "x5u"] {
        if let Some(value) = data.get(key)
            && !value.is_none()
        {
            fields.push((key.into(), value.clone()));
        }
    }
    if let Json::Object(items) = data {
        for (key, value) in items {
            if !matches!(key.as_str(), "alg" | "typ" | "kid" | "jku" | "x5u") {
                fields.push((key.clone(), value.clone()));
            }
        }
    }
    Json::Object(fields)
}

fn claims_dump(data: &Json) -> Json {
    let mut fields = Vec::new();
    for key in ["iss", "sub", "aud", "exp", "nbf", "iat", "jti"] {
        if let Some(value) = data.get(key)
            && !value.is_none()
        {
            fields.push((key.into(), value.clone()));
        }
    }
    if let Json::Object(items) = data {
        for (key, value) in items {
            if !matches!(
                key.as_str(),
                "iss" | "sub" | "aud" | "exp" | "nbf" | "iat" | "jti"
            ) {
                fields.push((key.clone(), value.clone()));
            }
        }
    }
    Json::Object(fields)
}

fn finding_text(value: &Json) -> String {
    if value.is_none() {
        String::new()
    } else {
        python_str(value)
    }
}

fn expired_claim(exp: &Json) -> Result<bool, ParseRaise> {
    if exp.is_none() {
        return Ok(false);
    }
    let now = now_secs();
    let less = match exp {
        Json::Bool(true) => 1.0 < now as f64,
        Json::Bool(false) => 0.0 < now as f64,
        Json::Int(digits) => digits
            .parse::<i128>()
            .map(|value| value < i128::from(now))
            .unwrap_or_else(|_| digits.starts_with('-')),
        Json::Float(value) => *value < now as f64,
        Json::NaN => false,
        Json::Inf => false,
        Json::NegInf => true,
        other => {
            return Err(ParseRaise::TypeError {
                left: other.type_name(),
            });
        }
    };
    Ok(less)
}

fn now_secs() -> i64 {
    CLOCK.with(Cell::get).unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or(0)
    })
}

fn dump_success(parsed: &ParsedJwt) -> String {
    let findings = Json::Array(parsed.findings.iter().cloned().map(Json::String).collect());
    dump(&Json::Object(vec![
        ("header".into(), parsed.header.0.clone()),
        ("claims".into(), parsed.claims.0.clone()),
        ("findings".into(), findings),
        ("expired".into(), Json::Bool(parsed.expired)),
    ]))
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
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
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

fn parse_json(text: &str) -> Result<Json, String> {
    if text.starts_with('\u{feff}') {
        return Err("bom".into());
    }
    let mut parser = Parser {
        bytes: text.as_bytes(),
        index: 0,
        depth: 0,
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
        format!("{message} at {}", self.index)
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
            Some(_) | None => Err(self.error("Expecting value")),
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

fn utf8_width(byte: u8) -> Result<usize, ()> {
    match byte {
        0x00..=0x7F => Ok(1),
        0xC2..=0xDF => Ok(2),
        0xE0..=0xEF => Ok(3),
        0xF0..=0xF4 => Ok(4),
        _ => Err(()),
    }
}

fn pydantic_map(args: &Map<String, Value>) -> String {
    if args.is_empty() {
        return "{}".into();
    }
    let mut parts = Vec::new();
    for (key, value) in args {
        parts.push(format!(
            "{}: {}",
            python_repr_str(key),
            pydantic_value(value)
        ));
    }
    format!("{{{}}}", parts.join(", "))
}

fn pydantic_value(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => python_repr_str(text),
        Value::Array(items) => {
            let inner = items
                .iter()
                .map(pydantic_value)
                .collect::<Vec<_>>()
                .join(", ");
            format!("[{inner}]")
        }
        Value::Object(fields) => {
            let inner = fields
                .iter()
                .map(|(key, value)| format!("{}: {}", python_repr_str(key), pydantic_value(value)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{{{inner}}}")
        }
    }
}

fn pydantic_type(value: &Value) -> &'static str {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles;
    use crate::sandbox::public_web::PublicWebSandbox;
    use crate::{AgentBuild, build_agent};
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::sync::Arc;

    const ALICE: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJleHAiOjk5OTk5OTk5OTksInN1YiI6ImFsaWNlIn0.UD7M7YH8L4IRMIpJXHHsqo1AUxiF5Fved20V67YlW4s";

    fn sha(text: &str) -> String {
        format!("{:x}", Sha256::digest(text.as_bytes()))
    }

    fn freeze_clock() {
        CLOCK.with(|clock| clock.set(Some(1_700_000_000)));
    }

    fn dump_ok(token: &str) -> String {
        freeze_clock();
        jwt_parse(token).expect("jwt_parse dump")
    }

    fn assert_dump(token: &str, expected_sha: &str, expected_len: usize) {
        let dump = dump_ok(token);
        assert_eq!(dump.len(), expected_len, "{dump}");
        assert_eq!(sha(&dump), expected_sha, "{dump}");
        assert!(!dump.ends_with('\n'));
        assert!(dump.contains("\n  \"header\":"));
    }

    fn b64(raw: &[u8]) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
    }

    fn token(header: &[u8], body: &[u8], sig: &str) -> String {
        format!("{}.{}.{}", b64(header), b64(body), sig)
    }

    #[test]
    fn named_fixture_hashes_match_python() {
        assert_dump(
            ALICE,
            "2e00341e467dad2781b8dac75906ab2f77771c19fb84a093e28b9e083b408f55",
            157,
        );
        assert_dump(
            "eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0.eyJzdWIiOiJib2IifQ.",
            "293b9488482797b13dc3020e9e221759f49eaa759e68d52664a470fb8317a074",
            262,
        );
        assert_dump(
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJjaGFybGllIn0.B7Gq1fQCmB2ESJ61jIJJuuRYzAzrVWy8FTnZ3vgOspg",
            "65659b99095ce410f487caf77e2f067e4a80f7ea05d7a42a69e6996e6afa73c3",
            201,
        );
        assert_dump(
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJleHAiOjEwMCwic3ViIjoiZGFuIn0.7_4e0wG9McQyVZHym8bY5lQeEcO80ixtUHXs4rxWw-Y",
            "a4cce302b6fb2a903a3fa3106993572c81ecfb537c5eba81b4834f37ea433c9e",
            215,
        );
        assert_dump(
            "eyJhbGciOiJIUzI1NiIsImtpZCI6Ii4uLy4uLy4uL2V0Yy9wYXNzd2QiLCJ0eXAiOiJKV1QifQ.eyJzdWIiOiJlIn0.38mZWarmrkXavtrvvK97MdaNp4yom7Tp1xOwtZhFDNo",
            "8873e13fd4e762f5e1fc07ce94307a37544ee9bca093f4ec8e728c1f018f9f0d",
            295,
        );
        assert_dump(
            "eyJhbGciOiJIUzI1NiIsImprdSI6Imh0dHBzOi8vYXR0YWNrZXIuZXhhbXBsZS9qd2tzIiwidHlwIjoiSldUIn0.eyJzdWIiOiJhIn0.F0QxejCpspynTWWULOkwiv23N456pJEhM-m7X0I_gME",
            "523bada8684a325967b709724de7c675a20d104a2bd05046ec7eb302b58fbf07",
            367,
        );
        assert_dump(
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCIsIng1dSI6Imh0dHBzOi8vYXR0YWNrZXIuZXhhbXBsZS9jZXJ0LnBlbSJ9.eyJzdWIiOiJiIn0.mznWOY2f0lBXc2iqhKrY7T1HN2-mJtgQGQkF6yZfvMQ",
            "d261a9784b67e4730b20e5351804ed563a3351a62128aeb529ae94e4280cd682",
            310,
        );
        assert_dump(
            "only-one-segment",
            "cdbac2ed4515e7e95653e1900af810868b204a3c37a13579746abefa7bf28acb",
            326,
        );
        assert_dump(
            "",
            "b7850179c94b5bdf3faefd96ed0740e78b2a51dfa5adbd4dda39409c8f113acc",
            287,
        );
        assert_dump(
            "eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0.eyJub3RlIjoiXHVkNTVjXHVhZTAwIiwic3ViIjoiXHVkMzBjXHVjMTFjIn0.",
            "f168098aaf96b201954ef6931c8794cadfb7ee41f5e4dd3caa2db473ebb4d60d",
            287,
        );
        assert_dump(
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCIsInp6eiI6MSwiYWFhIjoieCJ9.eyJpc3MiOiJpIiwic3ViIjoicyIsImF1ZCI6WyJhIiwiYiJdLCJleHAiOjk5OTk5OTk5OTksIm5iZiI6MSwiaWF0IjoyLCJqdGkiOiJqIiwicm9sZSI6ImFkbWluIn0.",
            "513f7ba4401c54b5a4a01d3822a2eba4bda51a8a098b74303b95caef1c2f5e53",
            305,
        );
        assert_dump(
            "..",
            "9f03eb301bd10c890d2530a8ec63db166597e940949bea85e92a51e8bf9421cd",
            242,
        );
        assert_dump(
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJleHAiOjk5OTk5OTk5OTl9.!!!!",
            "499d9c80ca1e03ebec19cb0dc1dacc96797f8e365d99ff67f0fd4e6084070a3d",
            137,
        );
        assert_dump(
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJleHAiOjk5OTk5OTk5OTl9.a",
            "11215b1950ab571ea0e1282794bd480ea15d9cc3da66a650fd8b7147a5f2d61a",
            176,
        );
        assert_dump(
            "eyJhbGciOm51bGwsInR5cCI6IkpXVCJ9.eyJleHAiOjk5OTk5OTk5OTl9.",
            "c246e50f595d44d096def3ca34a166c36f29a36c49d2ae845471417137095524",
            202,
        );
        assert_dump(
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJleHAiOmZhbHNlfQ.",
            "ad79db00858cabfca99d4be1a1f1ef3e779acab342798dae8008f51deeeb1825",
            199,
        );
    }

    #[test]
    fn alice_dump_matches_python_text() {
        assert_eq!(
            dump_ok(ALICE),
            "{\n  \"header\": {\n    \"alg\": \"HS256\",\n    \"typ\": \"JWT\"\n  },\n  \"claims\": {\n    \"sub\": \"alice\",\n    \"exp\": 9999999999\n  },\n  \"findings\": [],\n  \"expired\": false\n}"
        );
        assert_eq!(dump_ok(&format!("  {ALICE}  ")), dump_ok(ALICE));
        let unicode = dump_ok(
            "eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0.eyJub3RlIjoiXHVkNTVjXHVhZTAwIiwic3ViIjoiXHVkMzBjXHVjMTFjIn0.",
        );
        assert!(unicode.contains("파서"));
        assert!(unicode.contains("한글"));
        assert!(unicode.contains("alg=none — server MAY accept unsigned tokens (CVE class)"));
    }

    #[test]
    fn malformed_and_bearer_and_segments() {
        assert!(dump_ok("aa.bb").contains("malformed: expected 3 segments, got 2"));
        assert!(dump_ok("a.b.c.d").contains("malformed: expected 3 segments, got 4"));
        let bearer = dump_ok(&format!("Bearer {ALICE}"));
        assert!(bearer.contains("header not valid base64url JSON"));
        assert!(bearer.contains("\"sub\": \"alice\""));
    }

    #[test]
    fn deeply_nested_segments_do_not_exhaust_the_stack() {
        for open in ["[", "{\"a\":"] {
            let nested = open.repeat(200_000);
            let reply = dump_ok(&token(br#"{"alg":"HS256"}"#, nested.as_bytes(), "AAAA"));
            assert!(reply.contains("body not valid base64url JSON"), "{reply}");
        }
    }

    #[test]
    fn header_claim_edges_and_base64_slack() {
        let missing_alg = dump_ok(&token(
            br#"{"typ":"JWT"}"#,
            br#"{"sub":"x","exp":9999999999}"#,
            "",
        ));
        assert!(missing_alg.contains("\"alg\": \"none\""));
        let numeric_alg = dump_ok(&token(br#"{"alg":1,"typ":"JWT"}"#, br#"{"sub":"x"}"#, ""));
        assert!(numeric_alg.contains("\"alg\": 1"));
        assert!(!numeric_alg.contains("alg=none"));
        let list_alg = dump_ok(&token(
            br#"{"alg":["none"],"typ":"JWT"}"#,
            br#"{"sub":"x"}"#,
            "",
        ));
        assert!(list_alg.contains("\"alg\": ["));
        let numeric_jku = dump_ok(&token(
            br#"{"alg":"HS256","jku":999,"typ":"JWT"}"#,
            br#"{"sub":"x"}"#,
            "",
        ));
        assert!(numeric_jku.contains("alg=HS256 with jku header"));
        let numeric_kid = dump_ok(&token(
            br#"{"alg":"HS256","kid":1,"typ":"JWT"}"#,
            br#"{"sub":"x"}"#,
            "",
        ));
        assert!(numeric_kid.contains("\"kid\": 1"));
        let extra = dump_ok(
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCIsInp6eiI6MSwiYWFhIjoieCJ9.eyJpc3MiOiJpIiwic3ViIjoicyIsImF1ZCI6WyJhIiwiYiJdLCJleHAiOjk5OTk5OTk5OTksIm5iZiI6MSwiaWF0IjoyLCJqdGkiOiJqIiwicm9sZSI6ImFkbWluIn0.",
        );
        assert!(extra.contains("\"zzz\": 1,\n    \"aaa\": \"x\""));
        let dup = dump_ok(&token(
            br#"{"alg":"HS256","alg":"none"}"#,
            br#"{"sub":"x"}"#,
            "",
        ));
        assert!(dup.contains("\"alg\": \"none\""));
        let exp_null = dump_ok(&token(
            br#"{"alg":"HS256"}"#,
            br#"{"exp":null,"sub":"x"}"#,
            "",
        ));
        assert!(!exp_null.contains("\"exp\""));
        assert!(exp_null.contains("no exp claim"));
        let exp_nan = dump_ok(&token(br#"{"alg":"HS256"}"#, br#"{"exp":NaN}"#, ""));
        assert!(exp_nan.contains("\"exp\": NaN"));
        assert!(exp_nan.contains("\"expired\": false"));
        let exp_inf = dump_ok(&token(br#"{"alg":"HS256"}"#, br#"{"exp":Infinity}"#, ""));
        assert!(exp_inf.contains("\"expired\": false"));
        let exp_ninf = dump_ok(&token(br#"{"alg":"HS256"}"#, br#"{"exp":-Infinity}"#, ""));
        assert!(exp_ninf.contains("\"expired\": true"));
        let yq = dump_ok(&format!(
            "{}.{}.YQ!",
            ALICE.split('.').next().unwrap(),
            ALICE.split('.').nth(1).unwrap()
        ));
        assert!(yq.contains("signature not valid base64url"));
        let plus = dump_ok(&format!(
            "{}.{}.ab+c",
            ALICE.split('.').next().unwrap(),
            ALICE.split('.').nth(1).unwrap()
        ));
        assert!(!plus.contains("signature not valid base64url"));
        let slash = dump_ok(&format!(
            "{}.{}.ab/c",
            ALICE.split('.').next().unwrap(),
            ALICE.split('.').nth(1).unwrap()
        ));
        assert!(!slash.contains("signature not valid base64url"));
        let nan = dump_ok(&token(br#"{"alg":NaN}"#, br#"{"sub":"x"}"#, ""));
        assert!(nan.contains("\"alg\": NaN"));
        let inf = dump_ok(&token(br#"{"alg":Infinity}"#, br#"{"sub":"x"}"#, ""));
        assert!(inf.contains("\"alg\": Infinity"));
        let ninf = dump_ok(&token(br#"{"alg":-Infinity}"#, br#"{"sub":"x"}"#, ""));
        assert!(ninf.contains("\"alg\": -Infinity"));
        let exp_sci = dump_ok(&token(
            br#"{"alg":"HS256"}"#,
            br#"{"exp":1e2,"sub":"x"}"#,
            "",
        ));
        assert!(exp_sci.contains("\"exp\": 100.0"));
        let exp_true = dump_ok(&token(
            br#"{"alg":"HS256","typ":"JWT"}"#,
            br#"{"sub":"x","exp":true}"#,
            "",
        ));
        assert!(exp_true.contains("\"expired\": true"));
        let exp_float = dump_ok(&token(
            br#"{"alg":"HS256","typ":"JWT"}"#,
            br#"{"sub":"x","exp":100.5}"#,
            "",
        ));
        assert!(exp_float.contains("\"expired\": true"));
    }

    #[test]
    fn raise_paths_match_python() {
        assert_eq!(
            jwt_parse(&token(br#"[1]"#, br#"{"sub":"x"}"#, "")).unwrap_err(),
            ParseRaise::Attribute { type_name: "list" }
        );
        assert_eq!(
            jwt_parse(&token(br#"1"#, br#"{"sub":"x"}"#, "")).unwrap_err(),
            ParseRaise::Attribute { type_name: "int" }
        );
        assert_eq!(
            jwt_parse(&token(br#""x""#, br#"{"sub":"x"}"#, "")).unwrap_err(),
            ParseRaise::Attribute { type_name: "str" }
        );
        assert_eq!(
            jwt_parse(&token(br#"null"#, br#"{"sub":"x"}"#, "")).unwrap_err(),
            ParseRaise::Attribute {
                type_name: "NoneType"
            }
        );
        assert_eq!(
            jwt_parse(&token(br#"true"#, br#"{"sub":"x"}"#, "")).unwrap_err(),
            ParseRaise::Attribute { type_name: "bool" }
        );
        assert_eq!(
            jwt_parse(&token(br#"{"alg":"HS256","typ":"JWT"}"#, br#"[1]"#, "")).unwrap_err(),
            ParseRaise::Attribute { type_name: "list" }
        );
        assert_eq!(
            jwt_parse(&token(
                br#"{"alg":"HS256","typ":"JWT"}"#,
                br#"{"exp":"100"}"#,
                ""
            ))
            .unwrap_err(),
            ParseRaise::TypeError { left: "str" }
        );
        assert_eq!(
            jwt_parse(&token(
                br#"{"alg":"HS256","typ":"JWT"}"#,
                br#"{"exp":[100]}"#,
                ""
            ))
            .unwrap_err(),
            ParseRaise::TypeError { left: "list" }
        );
        let missing = required_token(&Map::new()).unwrap_err();
        match missing {
            Fail::Py(kind, message) => {
                assert_eq!(kind, "ValidationError");
                assert_eq!(
                    message,
                    "1 validation error for jwt_parse\ntoken\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing"
                );
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
        for (value, rendered, ty) in [
            (Value::Null, "None", "NoneType"),
            (json!(1), "1", "int"),
            (json!(true), "True", "bool"),
            (json!(["a"]), "['a']", "list"),
            (json!(1.5), "1.5", "float"),
            (json!(false), "False", "bool"),
            (json!({"a": 1}), "{'a': 1}", "dict"),
        ] {
            let mut args = Map::new();
            args.insert("token".into(), value);
            match required_token(&args).unwrap_err() {
                Fail::Py(kind, message) => {
                    assert_eq!(kind, "ValidationError");
                    assert!(message.contains(&format!("input_value={rendered}, input_type={ty}")));
                    assert!(message.contains("https://errors.pydantic.dev/2.13/v/string_type"));
                }
                other => panic!("expected ValidationError, got {other:?}"),
            }
        }
    }

    #[test]
    fn tool_name_and_unattached_inventories() {
        assert_eq!(tool().name(), "jwt_parse");
        let roster = roles::builtin_roster();
        assert_eq!(roster.specs.len(), 23);
        let backend: BackendRef = Arc::new(StateBackend);
        for spec in roster.specs {
            for tools in [
                roles::standard_tools(&spec.name, &[], &[], &[], &backend),
                roles::tools_for_role(&spec.name, &[], &[], &[], &backend),
            ] {
                assert!(
                    tools.iter().all(|item| item.name() != "jwt_parse"),
                    "{} attached jwt_parse",
                    spec.name
                );
            }
        }
    }

    #[tokio::test]
    async fn public_web_tools_stay_search_and_fetch() {
        use openshell_sdk::OpenShellClient;
        let channel = tonic::transport::Channel::from_static("http://127.0.0.1:1").connect_lazy();
        let client =
            OpenShellClient::from_parts(channel, openshell_sdk::auth::EdgeAuthInterceptor::noop());
        let sandbox = Arc::new(PublicWebSandbox::new(client, "workspace".into(), None).unwrap());
        let names: Vec<_> = crate::web::public_web_tools(sandbox)
            .iter()
            .map(|item| item.name().to_string())
            .collect();
        assert_eq!(names, ["web_search", "web_fetch"]);
    }

    async fn invoke_tool(args: Value) -> String {
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new("jwt_parse", args, "jwt-1")],
                ),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Use jwt_parse as data.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: vec![tool()],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .expect("graph");
        match Arc::new(graph)
            .invoke(json!({"messages":[{"role":"user","content":"Parse"}]}))
            .await
        {
            Ok(result) => {
                let message = result.value["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|message| {
                        message.get("tool_call_id").and_then(Value::as_str) == Some("jwt-1")
                    })
                    .unwrap();
                messages::content_text(message)
            }
            Err(error) => format!("{error:?}"),
        }
    }

    fn untrusted_payload(text: &str) -> String {
        text.strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .unwrap_or(text)
            .to_owned()
    }

    #[tokio::test]
    async fn unattached_tool_path_matches_python_dump() {
        let text = untrusted_payload(&invoke_tool(json!({"token": ALICE, "nope": 1})).await);
        assert_eq!(text, dump_ok(ALICE));
        let missing = invoke_tool(json!({})).await;
        assert!(
            missing.contains("ValidationError") || missing.contains("Field required"),
            "{missing}"
        );
        let raised = invoke_tool(json!({"token": token(br#"[1]"#, br#"{"sub":"x"}"#, "")})).await;
        assert!(
            raised.contains("AttributeError") || raised.contains("has no attribute 'get'"),
            "{raised}"
        );
    }
}
