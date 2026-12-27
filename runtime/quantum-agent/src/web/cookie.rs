use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};
use unicode_general_category::{GeneralCategory, get_general_category};

const COOKIE_AUDIT_DOC: &str = "Classify a cookie and flag framework + entropy + transport issues.";
const PYDANTIC_MISSING: &str = "https://errors.pydantic.dev/2.13/v/missing";
const PYDANTIC_STRING: &str = "https://errors.pydantic.dev/2.13/v/string_type";
const PYDANTIC_BOOL_TYPE: &str = "https://errors.pydantic.dev/2.13/v/bool_type";
const PYDANTIC_BOOL_PARSING: &str = "https://errors.pydantic.dev/2.13/v/bool_parsing";

const FRAMEWORK_BY_NAME: &[(&str, &str)] = &[
    ("sessionid", "Django"),
    ("csrftoken", "Django"),
    ("session", "Flask"),
    ("_session_id", "Rails"),
    ("_rails_session", "Rails"),
    ("rack.session", "Rack"),
    ("connect.sid", "Express (connect)"),
    ("express.sid", "Express"),
    ("laravel_session", "Laravel"),
    ("xsrf-token", "Angular"),
    ("asp.net_sessionid", "ASP.NET"),
    (".aspxauth", "ASP.NET Forms"),
    ("phpsessid", "PHP"),
    ("jsessionid", "Java Servlet"),
    ("ci_session", "CodeIgniter"),
    ("symfony", "Symfony"),
    ("yii_csrf_token", "Yii2"),
    ("dmg_session", "Spring Security"),
    ("remember_token", "Devise / custom"),
];

const EXTRA_DIGITS: &[u32] = &[
    0xB2, 0xB3, 0xB9, 0x1369, 0x136A, 0x136B, 0x136C, 0x136D, 0x136E, 0x136F, 0x1370, 0x1371,
    0x19DA, 0x2070, 0x2074, 0x2075, 0x2076, 0x2077, 0x2078, 0x2079, 0x2080, 0x2081, 0x2082, 0x2083,
    0x2084, 0x2085, 0x2086, 0x2087, 0x2088, 0x2089, 0x2460, 0x2461, 0x2462, 0x2463, 0x2464, 0x2465,
    0x2466, 0x2467, 0x2468, 0x2474, 0x2475, 0x2476, 0x2477, 0x2478, 0x2479, 0x247A, 0x247B, 0x247C,
    0x2488, 0x2489, 0x248A, 0x248B, 0x248C, 0x248D, 0x248E, 0x248F, 0x2490, 0x24EA, 0x24F5, 0x24F6,
    0x24F7, 0x24F8, 0x24F9, 0x24FA, 0x24FB, 0x24FC, 0x24FD, 0x24FF, 0x2776, 0x2777, 0x2778, 0x2779,
    0x277A, 0x277B, 0x277C, 0x277D, 0x277E, 0x2780, 0x2781, 0x2782, 0x2783, 0x2784, 0x2785, 0x2786,
    0x2787, 0x2788, 0x278A, 0x278B, 0x278C, 0x278D, 0x278E, 0x278F, 0x2790, 0x2791, 0x2792,
    0x10A40, 0x10A41, 0x10A42, 0x10A43, 0x10E60, 0x10E61, 0x10E62, 0x10E63, 0x10E64, 0x10E65,
    0x10E66, 0x10E67, 0x10E68, 0x11052, 0x11053, 0x11054, 0x11055, 0x11056, 0x11057, 0x11058,
    0x11059, 0x1105A, 0x1F100, 0x1F101, 0x1F102, 0x1F103, 0x1F104, 0x1F105, 0x1F106, 0x1F107,
    0x1F108, 0x1F109, 0x1F10A,
];

#[derive(Debug, Clone, PartialEq)]
pub struct CookieAnalysis {
    pub name: String,
    pub value: String,
    pub framework: Option<String>,
    pub format: String,
    pub decoded: Option<JsonOwned>,
    pub shannon_entropy: f64,
    pub char_classes: CharClasses,
    pub findings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CharClasses {
    pub lower: usize,
    pub upper: usize,
    pub digit: usize,
    pub base64: usize,
    pub hex: usize,
    pub other: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct JsonOwned(Json);

pub fn analyze_cookie(
    name: &str,
    value: &str,
    secure: bool,
    http_only: bool,
    same_site: Option<&str>,
) -> CookieAnalysis {
    let mut analysis = CookieAnalysis {
        name: name.to_owned(),
        value: value.to_owned(),
        framework: framework(name),
        format: "opaque".into(),
        decoded: None,
        shannon_entropy: shannon_entropy(value),
        char_classes: classify(value),
        findings: Vec::new(),
    };

    if let Some((header, body)) = try_jwt(value) {
        analysis.format = "jwt".into();
        analysis.decoded = Some(JsonOwned(Json::Object(vec![
            ("header".into(), header),
            ("body".into(), body),
        ])));
        analysis
            .findings
            .push("cookie is a JWT — run parse_token for deep analysis".into());
    } else if let Some(decoded) = try_b64_json(value) {
        analysis.format = "base64-json".into();
        analysis.decoded = Some(JsonOwned(decoded));
        analysis
            .findings
            .push("cookie is base64-encoded JSON — signed-cookie candidate".into());
    } else if b64_token(value) && value.chars().count() >= 16 {
        analysis.format = "base64-opaque".into();
    }

    if analysis.shannon_entropy < 3.0 && analysis.format == "opaque" {
        analysis.findings.push(format!(
            "low Shannon entropy ({}) — predictable session ID candidate",
            python_fixed(analysis.shannon_entropy, 2)
        ));
    }
    let length = value.chars().count();
    if length < 12 {
        analysis
            .findings
            .push(format!("cookie value too short ({length} chars)"));
    }
    if !secure {
        analysis
            .findings
            .push("Secure flag not set — cookie can be sent over plain HTTP".into());
    }
    if !http_only && analysis.framework.is_some() {
        analysis
            .findings
            .push("HttpOnly not set on a session cookie — XSS can steal it".into());
    }
    if same_site.is_none_or(|site| site.to_lowercase() == "none") {
        analysis.findings.push(
            "SameSite not set or None — cookie MAY be sent on cross-site requests (CSRF risk)"
                .into(),
        );
    }
    analysis
}

pub fn cookie_audit(
    name: &str,
    value: &str,
    secure: bool,
    http_only: bool,
    same_site: &str,
) -> String {
    let analysis = analyze_cookie(
        name,
        value,
        secure,
        http_only,
        if same_site.is_empty() {
            None
        } else {
            Some(same_site)
        },
    );
    dump_analysis(&analysis)
}

pub fn tool() -> ToolRef {
    tool_fn(
        "cookie_audit",
        COOKIE_AUDIT_DOC,
        json!({
            "type": "object"
        }),
        |args, _runtime: ToolRuntime| async move {
            match parse_args(&args) {
                Ok((name, value, secure, http_only, same_site)) => Ok::<_, Fail>(Value::String(
                    cookie_audit(&name, &value, secure, http_only, &same_site),
                )),
                Err(Fail::Py(_, message)) => Ok(Value::String(message)),
                Err(other) => Err(other),
            }
        },
    )
    .into_ref()
}

fn dump_analysis(analysis: &CookieAnalysis) -> String {
    let truncated = truncate_chars(&analysis.value, 120);
    let decoded = analysis
        .decoded
        .as_ref()
        .map(|item| item.0.clone())
        .unwrap_or(Json::Null);
    let framework = match &analysis.framework {
        Some(name) => Json::String(name.clone()),
        None => Json::Null,
    };
    dump(&Json::Object(vec![
        ("name".into(), Json::String(analysis.name.clone())),
        ("value".into(), Json::String(truncated)),
        ("framework".into(), framework),
        ("format".into(), Json::String(analysis.format.clone())),
        ("decoded".into(), decoded),
        (
            "shannon_entropy".into(),
            Json::Float(python_round(analysis.shannon_entropy, 3)),
        ),
        (
            "char_classes".into(),
            Json::Object(vec![
                (
                    "lower".into(),
                    Json::Int(analysis.char_classes.lower.to_string()),
                ),
                (
                    "upper".into(),
                    Json::Int(analysis.char_classes.upper.to_string()),
                ),
                (
                    "digit".into(),
                    Json::Int(analysis.char_classes.digit.to_string()),
                ),
                (
                    "base64".into(),
                    Json::Int(analysis.char_classes.base64.to_string()),
                ),
                (
                    "hex".into(),
                    Json::Int(analysis.char_classes.hex.to_string()),
                ),
                (
                    "other".into(),
                    Json::Int(analysis.char_classes.other.to_string()),
                ),
            ]),
        ),
        (
            "findings".into(),
            Json::Array(
                analysis
                    .findings
                    .iter()
                    .cloned()
                    .map(Json::String)
                    .collect(),
            ),
        ),
    ]))
}

fn truncate_chars(value: &str, limit: usize) -> String {
    if value.chars().count() > limit {
        let mut out: String = value.chars().take(limit).collect();
        out.push_str("...");
        out
    } else {
        value.to_owned()
    }
}

fn framework(name: &str) -> Option<String> {
    let key = name.to_lowercase();
    FRAMEWORK_BY_NAME
        .iter()
        .find(|(candidate, _)| *candidate == key)
        .map(|(_, framework)| (*framework).to_owned())
}

fn shannon_entropy(value: &str) -> f64 {
    if value.is_empty() {
        return 0.0;
    }
    let mut freq: Vec<(char, usize)> = Vec::new();
    let mut length = 0usize;
    for ch in value.chars() {
        length += 1;
        if let Some((_, count)) = freq.iter_mut().find(|(seen, _)| *seen == ch) {
            *count += 1;
        } else {
            freq.push((ch, 1));
        }
    }
    let mut entropy = 0.0;
    for (_, count) in freq {
        let p = count as f64 / length as f64;
        entropy -= p * p.log2();
    }
    entropy
}

fn classify(value: &str) -> CharClasses {
    let mut classes = CharClasses {
        lower: 0,
        upper: 0,
        digit: 0,
        base64: 0,
        hex: 0,
        other: 0,
    };
    for ch in value.chars() {
        if ch.is_ascii_hexdigit() {
            classes.hex += 1;
        }
        if ch.is_lowercase() {
            classes.lower += 1;
        } else if ch.is_uppercase() {
            classes.upper += 1;
        } else if python_isdigit(ch) {
            classes.digit += 1;
        } else if matches!(ch, '+' | '/' | '=' | '-' | '_') {
            classes.base64 += 1;
        } else {
            classes.other += 1;
        }
    }
    classes
}

fn python_isdigit(ch: char) -> bool {
    ch.is_ascii_digit()
        || matches!(get_general_category(ch), GeneralCategory::DecimalNumber)
        || EXTRA_DIGITS.binary_search(&(ch as u32)).is_ok()
}

fn b64_token(value: &str) -> bool {
    let body = value.strip_suffix('\n').unwrap_or(value);
    if body.is_empty() || body.ends_with('\n') {
        return false;
    }
    let bytes = body.as_bytes();
    let mut index = 0;
    while index < bytes.len() && is_b64_alphabet(bytes[index]) {
        index += 1;
    }
    if index == 0 {
        return false;
    }
    let pad = &bytes[index..];
    pad.len() <= 2 && pad.iter().all(|byte| *byte == b'=')
}

fn is_b64_alphabet(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'_' | b'-')
}

fn try_b64_json(value: &str) -> Option<Json> {
    if !b64_token(value) {
        return None;
    }
    let raw = b64_decode(value.strip_suffix('\n').unwrap_or(value)).ok()?;
    let text = String::from_utf8_lossy(&raw);
    let parsed = parse_json(&text).ok()?;
    if matches!(parsed, Json::Null) {
        None
    } else {
        Some(parsed)
    }
}

fn try_jwt(value: &str) -> Option<(Json, Json)> {
    if value.chars().filter(|ch| *ch == '.').count() != 2 {
        return None;
    }
    let mut parts = value.split('.');
    let header_b64 = parts.next()?;
    let body_b64 = parts.next()?;
    let _sig = parts.next()?;
    let header = parse_json(&b64_utf8(header_b64).ok()?).ok()?;
    let body = parse_json(&b64_utf8(body_b64).ok()?).ok()?;
    Some((header, body))
}

fn b64_utf8(segment: &str) -> Result<String, ()> {
    let raw = b64_decode(segment)?;
    String::from_utf8(raw).map_err(|_| ())
}

fn b64_decode(input: &str) -> Result<Vec<u8>, ()> {
    if !input.is_ascii() {
        return Err(());
    }
    let pad = (4 - (input.len() % 4)) % 4;
    let mut filtered = Vec::with_capacity(input.len() + pad);
    for byte in input.bytes().chain(std::iter::repeat_n(b'=', pad)) {
        let mapped = match byte {
            b'-' => b'+',
            b'_' => b'/',
            other => other,
        };
        if mapped.is_ascii_alphanumeric() || mapped == b'+' || mapped == b'/' || mapped == b'=' {
            filtered.push(mapped);
        }
    }
    decode_base64(&filtered)
}

fn b64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_base64(input: &[u8]) -> Result<Vec<u8>, ()> {
    let mut out = Vec::new();
    let mut quad = [0u8; 4];
    let mut qlen = 0usize;
    let mut index = 0usize;
    while index < input.len() {
        let byte = input[index];
        if byte == b'=' {
            match qlen {
                0 => {
                    if input[index..].iter().all(|item| *item == b'=') {
                        return Ok(out);
                    }
                }
                1 => {}
                2 => {
                    if input.get(index + 1) == Some(&b'=') {
                        out.push((quad[0] << 2) | (quad[1] >> 4));
                        return Ok(out);
                    }
                }
                3 => {
                    out.push((quad[0] << 2) | (quad[1] >> 4));
                    out.push(((quad[1] & 0x0f) << 4) | (quad[2] >> 2));
                    return Ok(out);
                }
                _ => return Err(()),
            }
        } else {
            quad[qlen] = b64_value(byte).ok_or(())?;
            qlen += 1;
            if qlen == 4 {
                out.push((quad[0] << 2) | (quad[1] >> 4));
                out.push(((quad[1] & 0x0f) << 4) | (quad[2] >> 2));
                out.push(((quad[2] & 0x03) << 6) | quad[3]);
                qlen = 0;
            }
        }
        index += 1;
    }
    if qlen == 0 { Ok(out) } else { Err(()) }
}

fn python_round(value: f64, digits: i32) -> f64 {
    let factor = 10f64.powi(digits);
    (value * factor).round_ties_even() / factor
}

fn python_fixed(value: f64, digits: usize) -> String {
    format!("{:.*}", digits, python_round(value, digits as i32))
}

fn parse_args(args: &Map<String, Value>) -> Result<(String, String, bool, bool, String), Fail> {
    let mut errors = Vec::new();
    let name = match args.get("name") {
        Some(Value::String(value)) => Some(value.clone()),
        Some(value) => {
            errors.push(field_error(
                "name",
                "Input should be a valid string",
                "string_type",
                &truncate_input_value(&pydantic_value(value)),
                pydantic_type(value),
                PYDANTIC_STRING,
            ));
            None
        }
        None => {
            errors.push(field_error(
                "name",
                "Field required",
                "missing",
                &truncate_input_value(&pydantic_map(args)),
                "dict",
                PYDANTIC_MISSING,
            ));
            None
        }
    };
    let value = match args.get("value") {
        Some(Value::String(text)) => Some(text.clone()),
        Some(item) => {
            errors.push(field_error(
                "value",
                "Input should be a valid string",
                "string_type",
                &truncate_input_value(&pydantic_value(item)),
                pydantic_type(item),
                PYDANTIC_STRING,
            ));
            None
        }
        None => {
            errors.push(field_error(
                "value",
                "Field required",
                "missing",
                &truncate_input_value(&pydantic_map(args)),
                "dict",
                PYDANTIC_MISSING,
            ));
            None
        }
    };
    let secure = parse_bool_field(args, "secure", &mut errors);
    let http_only = parse_bool_field(args, "http_only", &mut errors);
    let same_site = match args.get("same_site") {
        None => Some(String::new()),
        Some(Value::String(text)) => Some(text.clone()),
        Some(item) => {
            errors.push(field_error(
                "same_site",
                "Input should be a valid string",
                "string_type",
                &truncate_input_value(&pydantic_value(item)),
                pydantic_type(item),
                PYDANTIC_STRING,
            ));
            None
        }
    };
    if !errors.is_empty() {
        let header = if errors.len() == 1 {
            "1 validation error for cookie_audit".to_string()
        } else {
            format!("{} validation errors for cookie_audit", errors.len())
        };
        return Err(Fail::Py(
            "ValidationError",
            format!("{header}\n{}", errors.join("\n")),
        ));
    }
    Ok((
        name.expect("validated name"),
        value.expect("validated value"),
        secure.expect("validated secure"),
        http_only.expect("validated http_only"),
        same_site.expect("validated same_site"),
    ))
}

fn parse_bool_field(
    args: &Map<String, Value>,
    field: &str,
    errors: &mut Vec<String>,
) -> Option<bool> {
    match args.get(field) {
        None => Some(false),
        Some(item) => match coerce_bool(item) {
            Ok(flag) => Some(flag),
            Err(kind) => {
                let (message, type_name, url) = match kind {
                    BoolError::Type => (
                        "Input should be a valid boolean",
                        "bool_type",
                        PYDANTIC_BOOL_TYPE,
                    ),
                    BoolError::Parsing => (
                        "Input should be a valid boolean, unable to interpret input",
                        "bool_parsing",
                        PYDANTIC_BOOL_PARSING,
                    ),
                };
                errors.push(field_error(
                    field,
                    message,
                    type_name,
                    &truncate_input_value(&pydantic_value(item)),
                    pydantic_type(item),
                    url,
                ));
                None
            }
        },
    }
}

fn field_error(
    field: &str,
    message: &str,
    type_name: &str,
    input_value: &str,
    input_type: &str,
    url: &str,
) -> String {
    format!(
        "{field}\n  {message} [type={type_name}, input_value={input_value}, input_type={input_type}]\n    For further information visit {url}"
    )
}

enum BoolError {
    Type,
    Parsing,
}

fn coerce_bool(value: &Value) -> Result<bool, BoolError> {
    match value {
        Value::Bool(flag) => Ok(*flag),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                return match int {
                    0 => Ok(false),
                    1 => Ok(true),
                    _ => Err(BoolError::Parsing),
                };
            }
            if let Some(uint) = number.as_u64() {
                return match uint {
                    0 => Ok(false),
                    1 => Ok(true),
                    _ => Err(BoolError::Parsing),
                };
            }
            match number.as_f64() {
                Some(0.0) => Ok(false),
                Some(1.0) => Ok(true),
                _ => Err(BoolError::Type),
            }
        }
        Value::String(text) => match text.to_ascii_lowercase().as_str() {
            "true" | "t" | "yes" | "y" | "on" | "1" => Ok(true),
            "false" | "f" | "no" | "n" | "off" | "0" => Ok(false),
            _ => Err(BoolError::Parsing),
        },
        _ => Err(BoolError::Type),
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

fn truncate_input_value(text: &str) -> String {
    if text.len() <= 50 {
        return text.to_owned();
    }
    let mut head = 25.min(text.len());
    while head > 0 && !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len().saturating_sub(24);
    while tail < text.len() && !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!("{}...{}", &text[..head], &text[tail..])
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
            ch if python_printable(ch) => out.push(ch),
            ch => push_python_escape(&mut out, ch),
        }
    }
    out.push(quote);
    out
}

fn python_printable(ch: char) -> bool {
    ch == ' '
        || !matches!(
            get_general_category(ch),
            GeneralCategory::Control
                | GeneralCategory::Format
                | GeneralCategory::Surrogate
                | GeneralCategory::PrivateUse
                | GeneralCategory::Unassigned
                | GeneralCategory::SpaceSeparator
                | GeneralCategory::LineSeparator
                | GeneralCategory::ParagraphSeparator
        )
}

fn push_python_escape(out: &mut String, ch: char) {
    let code = ch as u32;
    if code <= 0xff {
        out.push_str(&format!("\\x{code:02x}"));
    } else if code <= 0xffff {
        out.push_str(&format!("\\u{code:04x}"));
    } else {
        out.push_str(&format!("\\U{code:08x}"));
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles;
    use crate::sandbox::public_web::PublicWebSandbox;
    use crate::{AgentBuild, build_agent};
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use sha2::{Digest, Sha256};
    use std::sync::Arc;

    fn sha(text: &str) -> String {
        format!("{:x}", Sha256::digest(text.as_bytes()))
    }

    fn assert_dump(
        name: &str,
        value: &str,
        secure: bool,
        http_only: bool,
        same_site: &str,
        expected_sha: &str,
        expected_len: usize,
    ) {
        let dump = cookie_audit(name, value, secure, http_only, same_site);
        assert_eq!(dump.len(), expected_len, "{dump}");
        assert_eq!(sha(&dump), expected_sha, "{dump}");
        assert!(!dump.ends_with('\n'));
        assert!(dump.starts_with("{\n  \"name\":"));
    }

    #[test]
    fn named_fixture_hashes_match_python() {
        assert_dump(
            "sessionid",
            "abcdefghij1234567890abcdef",
            false,
            false,
            "",
            "1f5eec851f6b8e7d61ea082a792bc3919ec9d8e28c6868f182e7ddcc7c1e3f15",
            530,
        );
        assert_dump(
            "sessionid",
            "abcdefghij1234567890abcdef",
            true,
            true,
            "Strict",
            "ce93c65eaded9b37b8381ff1c44e1c8455f08e2f87b7ed6f4508096a79c62a1a",
            307,
        );
        assert_dump(
            "session",
            "aaaa",
            false,
            false,
            "",
            "eb91a42bdf22823949607ccc6a47b75c4e0ea5897c665e1c78c4243da84e55ea",
            604,
        );
        assert_dump(
            "session",
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJhZG1pbiJ9.ZGVmNDU2",
            true,
            true,
            "Strict",
            "9871358367af4b6ded6152723cbe82a87fce84966ecbc617ce7890f181f92605",
            467,
        );
        assert_dump(
            "app",
            "eyJ1c2VyIjogImJvYiJ9",
            true,
            true,
            "Strict",
            "a58e6d8a665b3e15fd509624da4cfc592cd6eb0c5b282f60e0d0bf1d87a6fc1d",
            373,
        );
        assert_dump(
            "session",
            "deadBEEF1234",
            true,
            true,
            "Strict",
            "79869b32361779dc05a50bc7794868fb74c75ba894e5c2e8111a8353ba73faac",
            281,
        );
        assert_dump(
            "x",
            "",
            false,
            false,
            "",
            "fd2195d32286bf7960a7d19c53f3d2a0ad821645fa2e8bd2872e0071ca113d65",
            526,
        );
    }

    #[test]
    fn edge_dumps_match_python() {
        assert_dump(
            "id",
            "abcdefghijkl",
            false,
            false,
            "None",
            "61ec56f879c92a25e5486368148d3c137a8460ac6dfa87ea66fab28c3f0fbbb8",
            431,
        );
        assert_dump(
            "id",
            "abcdefghijkl",
            false,
            false,
            "Lax",
            "bb8c549b86938503da162b31ac527c13121ca2aad6b99ed5073f0e524277f7d9",
            341,
        );
        assert_dump(
            "n",
            &"A".repeat(130),
            true,
            true,
            "Strict",
            "90072522988302d0a9f6b02d3d2c9dd8cd220b20fb2b77995b57e5c349b5c905",
            391,
        );
        assert_dump(
            "n",
            &"한".repeat(130),
            true,
            false,
            "",
            "eaf69686283b77f8936e1713bccb4049cd1b9b93a231099a4b373fb5001122ce",
            785,
        );
        assert_dump(
            "cook\"ie",
            "ab\ncd\\ef\"ghijklmnop",
            false,
            false,
            "",
            "a661866c6da2f1f501c15608f408c0ebae950c23e10653971b9b5795189296f5",
            447,
        );
        assert_dump(
            "session",
            "e30.bnVsbA.sig",
            false,
            false,
            "",
            "b5065dc4795b197d220b1dce1fa1b7be6ff2123b50e94ec6238cc345bccab8cf",
            599,
        );
        assert_dump(
            "app",
            "bnVsbA",
            true,
            true,
            "Strict",
            "fe93d22597b8f0a460defb08fa4032ff3086b54fd005a00a208eb46b2ed25ac0",
            380,
        );
        assert_dump(
            "app",
            "TmFO",
            true,
            true,
            "Strict",
            "e0b96701d63c8f9d3a4fe350c41393cdeb3bf15dd7509cf3ab2978cc427554d8",
            374,
        );
        assert_dump(
            "app",
            "MTIzNDU2Nzg5MDEyMzQ1Njc4OTA",
            true,
            true,
            "Strict",
            "9689a52ab26aada03b14034d51cc2f8c28117e187fde93938a4ff8abc1f1ecb4",
            377,
        );
        assert_dump(
            "app",
            "MWUy",
            true,
            true,
            "Strict",
            "b331582e89d3a9a75fd42955b2c4e6cff09d67ec626c18551bd8375bd6c43282",
            376,
        );
        assert_dump(
            "app",
            "LTAuMA",
            true,
            true,
            "Strict",
            "60fc3fafd9583640373d40812371de2d31d138b95d2734ffbc76682e10526733",
            379,
        );
        assert_dump(
            "x",
            "éééééééééééé",
            false,
            false,
            "",
            "18deb0a11874130f9c1976c57457e65b67fe7ac1195851323cefa78b89e661fb",
            511,
        );
        assert_dump(
            "x",
            "١٢٣٤٥٦٧٨٩٠١٢",
            false,
            false,
            "",
            "6a58a97fb842cebf31f8be7c04a782ffa220c64816d4d8aa07394af3e381377f",
            442,
        );
        assert_dump(
            "x",
            &"²".repeat(12),
            false,
            false,
            "",
            "fcf97017e50ed29575d367e9d3768c2db196524d3c6e443ebd3db43725b1ad3a",
            511,
        );
        assert_dump(
            "x",
            &"½".repeat(12),
            false,
            false,
            "",
            "d27f6b079a02fcaa0a6c62c3905b81da81c0927f5b84ac515e6da9a15b15cb46",
            511,
        );
        assert_dump(
            "x",
            "AAAAAAAAAAAAAAAA",
            false,
            false,
            "",
            "8ed1fe9040b7f14386cbe9f7e39d92ed79cd4e2587ad889aaee14284b7451199",
            440,
        );
        assert_dump(
            "app",
            "eyJ1c2VyIjoiYm9iIn0",
            false,
            false,
            "",
            "368b77037cc6914aea2495782f42fe33e87381b194d7914f81f0f32544a2ee8d",
            528,
        );
        assert_dump(
            "session",
            "eyJ1c2VyIjoiYm9iIn0=",
            false,
            false,
            "Lax",
            "1b296d1b3041a88cea651a32ab913d4150946e80c019ca2762915aea8227dfa6",
            511,
        );
        assert_dump(
            "session",
            "abcdefghijkl",
            true,
            true,
            "Strict",
            "f6dba470395ed76bd16bdca96894e7e82e2204af2c0d2a45d345435428dcb124",
            281,
        );
        assert_dump(
            "PHPSESSID",
            "abcdefghijkl",
            false,
            false,
            "",
            "7791301d9a505bb9aa16dbf90c04cb99bee29d21ef20d9cac29200f0efcddf15",
            504,
        );
        assert_dump(
            "s",
            "eyJ1c2VyIjoiYm9iIn0=\n",
            false,
            false,
            "",
            "71f7620d399426292c5c72d2e152384fae3328844002d901cd55f1643e311fda",
            529,
        );
        assert_dump(
            "sessionid",
            &"a".repeat(30),
            false,
            false,
            "",
            "955072d0892c572d8b8b353b04b6e20010a8e0162d45f307002ecc62db98a4cf",
            531,
        );
    }

    fn validation_message(args: Value) -> String {
        match parse_args(args.as_object().expect("object")) {
            Ok(_) => panic!("expected ValidationError"),
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "ValidationError");
                message
            }
            Err(other) => panic!("expected ValidationError, got {other:?}"),
        }
    }

    #[test]
    fn pydantic_errors_match_python() {
        assert_eq!(
            validation_message(json!({})),
            "2 validation errors for cookie_audit\nname\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing\nvalue\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing"
        );
        assert_eq!(
            validation_message(json!({"name": "a"})),
            "1 validation error for cookie_audit\nvalue\n  Field required [type=missing, input_value={'name': 'a'}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing"
        );
        assert_eq!(
            validation_message(json!({"name": 1, "value": "b"})),
            "1 validation error for cookie_audit\nname\n  Input should be a valid string [type=string_type, input_value=1, input_type=int]\n    For further information visit https://errors.pydantic.dev/2.13/v/string_type"
        );
        assert_eq!(
            validation_message(json!({"name": "a", "value": "b", "secure": "maybe"})),
            "1 validation error for cookie_audit\nsecure\n  Input should be a valid boolean, unable to interpret input [type=bool_parsing, input_value='maybe', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.13/v/bool_parsing"
        );
        assert_eq!(
            validation_message(json!({"name": "a", "value": "b", "same_site": true})),
            "1 validation error for cookie_audit\nsame_site\n  Input should be a valid string [type=string_type, input_value=True, input_type=bool]\n    For further information visit https://errors.pydantic.dev/2.13/v/string_type"
        );
        assert_eq!(
            validation_message(json!({"name": ["Z".repeat(80)], "value": "b"})),
            "1 validation error for cookie_audit\nname\n  Input should be a valid string [type=string_type, input_value=['ZZZZZZZZZZZZZZZZZZZZZZZ...ZZZZZZZZZZZZZZZZZZZZZZ'], input_type=list]\n    For further information visit https://errors.pydantic.dev/2.13/v/string_type"
        );
        let parsed = parse_args(
            json!({"name": "a", "value": "b", "secure": "true"})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        assert!(parsed.2);
    }

    #[test]
    fn tool_name_and_unattached_inventories() {
        assert_eq!(tool().name(), "cookie_audit");
        let roster = roles::builtin_roster();
        assert_eq!(roster.specs.len(), 23);
        let backend: BackendRef = Arc::new(StateBackend);
        for spec in roster.specs {
            for tools in [
                roles::standard_tools(&spec.name, &[], &[], &[], &backend),
                roles::tools_for_role(&spec.name, &[], &[], &[], &backend),
            ] {
                assert!(
                    tools.iter().all(|item| item.name() != "cookie_audit"),
                    "{} attached cookie_audit",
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
                    &[messages::ToolCall::new("cookie_audit", args, "cookie-1")],
                ),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Use cookie_audit as data.".into(),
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
            .invoke(json!({"messages":[{"role":"user","content":"Audit"}]}))
            .await
        {
            Ok(result) => {
                let message = result.value["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|message| {
                        message.get("tool_call_id").and_then(Value::as_str) == Some("cookie-1")
                    })
                    .unwrap();
                messages::content_text(message)
            }
            Err(error) => format!("{error:?}"),
        }
    }

    fn untrusted_payload(text: &str) -> String {
        text.split_once("<untrusted_tool_output>\n")
            .and_then(|(_, rest)| rest.rsplit_once("\n</untrusted_tool_output>"))
            .map(|(payload, _)| payload.to_owned())
            .unwrap_or_else(|| text.to_owned())
    }

    #[tokio::test]
    async fn unattached_tool_path_matches_python_dump() {
        let text = untrusted_payload(
            &invoke_tool(json!({
                "name": "sessionid",
                "value": "abcdefghij1234567890abcdef",
                "nope": 1
            }))
            .await,
        );
        assert_eq!(
            text,
            cookie_audit("sessionid", "abcdefghij1234567890abcdef", false, false, "")
        );
        let missing = untrusted_payload(&invoke_tool(json!({})).await);
        assert_eq!(
            missing,
            "2 validation errors for cookie_audit\nname\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing\nvalue\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing"
        );
    }

    #[tokio::test]
    async fn graph_path_matches_python_invoke_validation() {
        let cases = [
            (
                json!({"name": "a", "value": "b", "secure": " true"}),
                "1 validation error for cookie_audit\nsecure\n  Input should be a valid boolean, unable to interpret input [type=bool_parsing, input_value=' true', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.13/v/bool_parsing",
            ),
            (
                json!({"name": "a", "value": "b", "secure": "true "}),
                "1 validation error for cookie_audit\nsecure\n  Input should be a valid boolean, unable to interpret input [type=bool_parsing, input_value='true ', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.13/v/bool_parsing",
            ),
            (
                json!({"name": "a", "value": "b", "secure": " false"}),
                "1 validation error for cookie_audit\nsecure\n  Input should be a valid boolean, unable to interpret input [type=bool_parsing, input_value=' false', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.13/v/bool_parsing",
            ),
            (
                json!({"name": "a", "value": "b", "secure": "\ttrue"}),
                "1 validation error for cookie_audit\nsecure\n  Input should be a valid boolean, unable to interpret input [type=bool_parsing, input_value='\\ttrue', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.13/v/bool_parsing",
            ),
            (
                json!({"name": "a", "value": "b", "secure": " TRUE"}),
                "1 validation error for cookie_audit\nsecure\n  Input should be a valid boolean, unable to interpret input [type=bool_parsing, input_value=' TRUE', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.13/v/bool_parsing",
            ),
            (
                json!({"name": "a", "value": "b", "http_only": " yes"}),
                "1 validation error for cookie_audit\nhttp_only\n  Input should be a valid boolean, unable to interpret input [type=bool_parsing, input_value=' yes', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.13/v/bool_parsing",
            ),
            (
                json!({"name": "a"}),
                "1 validation error for cookie_audit\nvalue\n  Field required [type=missing, input_value={'name': 'a'}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing",
            ),
            (
                json!({"name": 1, "value": "b"}),
                "1 validation error for cookie_audit\nname\n  Input should be a valid string [type=string_type, input_value=1, input_type=int]\n    For further information visit https://errors.pydantic.dev/2.13/v/string_type",
            ),
            (
                json!({"name": "a", "value": "b", "secure": "maybe"}),
                "1 validation error for cookie_audit\nsecure\n  Input should be a valid boolean, unable to interpret input [type=bool_parsing, input_value='maybe', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.13/v/bool_parsing",
            ),
            (
                json!({"name": "a", "value": "b", "same_site": true}),
                "1 validation error for cookie_audit\nsame_site\n  Input should be a valid string [type=string_type, input_value=True, input_type=bool]\n    For further information visit https://errors.pydantic.dev/2.13/v/string_type",
            ),
            (
                json!({"nope": 1}),
                "2 validation errors for cookie_audit\nname\n  Field required [type=missing, input_value={'nope': 1}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing\nvalue\n  Field required [type=missing, input_value={'nope': 1}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing",
            ),
            (
                json!({"value": "b", "náme": "a"}),
                "1 validation error for cookie_audit\nname\n  Field required [type=missing, input_value={'value': 'b', 'náme': 'a'}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing",
            ),
            (
                json!({"value": "b", "foo": "bar"}),
                "1 validation error for cookie_audit\nname\n  Field required [type=missing, input_value={'value': 'b', 'foo': 'bar'}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing",
            ),
            (
                json!({"name": "a", "value": "b", "secure": "\u{00a0}true"}),
                "1 validation error for cookie_audit\nsecure\n  Input should be a valid boolean, unable to interpret input [type=bool_parsing, input_value='\\xa0true', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.13/v/bool_parsing",
            ),
            (
                json!({"name": "a", "value": "b", "secure": "\u{0085}true"}),
                "1 validation error for cookie_audit\nsecure\n  Input should be a valid boolean, unable to interpret input [type=bool_parsing, input_value='\\x85true', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.13/v/bool_parsing",
            ),
            (
                json!({"name": "a", "value": "b", "secure": "\u{2028}true"}),
                "1 validation error for cookie_audit\nsecure\n  Input should be a valid boolean, unable to interpret input [type=bool_parsing, input_value='\\u2028true', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.13/v/bool_parsing",
            ),
            (
                json!({"name": "a", "value": "b", "secure": "\u{200b}true"}),
                "1 validation error for cookie_audit\nsecure\n  Input should be a valid boolean, unable to interpret input [type=bool_parsing, input_value='\\u200btrue', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.13/v/bool_parsing",
            ),
            (
                json!({"name": "\u{00a0}"}),
                "1 validation error for cookie_audit\nvalue\n  Field required [type=missing, input_value={'name': '\\xa0'}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing",
            ),
            (
                json!({"name": "a", "value": "b", "secure": "\u{feff}true"}),
                "1 validation error for cookie_audit\nsecure\n  Input should be a valid boolean, unable to interpret input [type=bool_parsing, input_value='\\ufefftrue', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.13/v/bool_parsing",
            ),
            (
                json!({"name": "a", "value": "b", "secure": "true\u{200b}"}),
                "1 validation error for cookie_audit\nsecure\n  Input should be a valid boolean, unable to interpret input [type=bool_parsing, input_value='true\\u200b', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.13/v/bool_parsing",
            ),
        ];
        for (args, expected) in cases {
            let text = untrusted_payload(&invoke_tool(args.clone()).await);
            assert_eq!(text, expected, "{args}");
        }
        let accepted = untrusted_payload(
            &invoke_tool(json!({
                "name": "sessionid",
                "value": "abcdefghij1234567890abcdef",
                "secure": "true"
            }))
            .await,
        );
        assert_eq!(
            accepted,
            cookie_audit("sessionid", "abcdefghij1234567890abcdef", true, false, "")
        );
        for value in [
            "eyJhbGciOiJIUzI1NiJ9. eyJzdWIiOiJhZG1pbiJ9.sig",
            "eyJhbGciOiJIUzI1NiJ9.\teyJzdWIiOiJhZG1pbiJ9.sig",
            "eyJhbGciOiJIUzI1NiJ9.\neyJzdWIiOiJhZG1pbiJ9.sig",
        ] {
            let text =
                untrusted_payload(&invoke_tool(json!({"name": "sessionid", "value": value})).await);
            assert_eq!(
                text,
                cookie_audit("sessionid", value, false, false, ""),
                "{value:?}"
            );
            assert!(text.contains("\"format\": \"jwt\""), "{text}");
        }
    }

    #[test]
    fn json_nesting_is_limited() {
        let limit = crate::python_tool::MAX_JSON_DEPTH;
        let nested = |depth: usize| "[".repeat(depth) + &"]".repeat(depth);
        assert!(parse_json(&nested(limit)).is_ok());
        assert!(parse_json(&nested(limit + 1)).is_err());
        assert!(parse_json(&"{\"a\":".repeat(200_000)).is_err());
    }
}
