use std::collections::HashMap;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};

const OAUTH_AUDIT_DOC: &str = "Audit an OAuth / OIDC callback URL for canonical RFC issues.\n\nFlags missing/predictable state, missing nonce, implicit flow,\nPKCE absence, open redirect_uri, scope over-request, etc.";
const PYDANTIC_MISSING: &str = "https://errors.pydantic.dev/2.13/v/missing";
const PYDANTIC_STRING: &str = "https://errors.pydantic.dev/2.13/v/string_type";
const PYDANTIC_BOOL_TYPE: &str = "https://errors.pydantic.dev/2.13/v/bool_type";
const PYDANTIC_BOOL_PARSING: &str = "https://errors.pydantic.dev/2.13/v/bool_parsing";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthFinding {
    pub id: String,
    pub severity: String,
    pub title: String,
    pub detail: String,
    pub recommendation: String,
}

pub fn analyze_oauth_callback(
    callback_url: &str,
    initial_request_url: Option<&str>,
    public_client: bool,
) -> Vec<OAuthFinding> {
    let mut findings = Vec::new();
    let params = query_params(callback_url);
    let single = first_values(&params);

    let initial_params = initial_request_url
        .filter(|url| !url.is_empty())
        .map(query_params)
        .unwrap_or_default();
    let initial_single = first_values(&initial_params);

    let response_type = initial_single
        .get("response_type")
        .cloned()
        .filter(|value| !value.is_empty())
        .or_else(|| single.get("response_type").cloned())
        .unwrap_or_default();
    if response_type == "token" {
        findings.push(finding(
            "oauth.implicit-flow",
            "high",
            "Implicit flow in use",
            "response_type=token delivers the access token in the URL fragment, exposing it to history and referrers. Deprecated by RFC 9700.",
            "Use authorization code + PKCE instead.",
        ));
    }

    let state = single.get("state").cloned().unwrap_or_default();
    if state.is_empty() {
        findings.push(finding(
            "oauth.state-missing",
            "high",
            "Callback has no state parameter",
            "CSRF protection requires state. RFC 6749 §10.12.",
            "Always generate and validate a per-session state value.",
        ));
    } else {
        let entropy = shannon_entropy(&state);
        if state.chars().count() < 32 {
            findings.push(finding(
                "oauth.state-short",
                "medium",
                "state parameter is too short",
                &format!(
                    "state={} ({} chars). Below the RFC 6819 recommended 128-bit equivalent.",
                    python_repr_str(&state),
                    state.chars().count()
                ),
                "",
            ));
        }
        if entropy < 2.5 {
            findings.push(finding(
                "oauth.state-low-entropy",
                "medium",
                "state parameter has low Shannon entropy",
                &format!("entropy={entropy:.2} bits/char — may be predictable."),
                "",
            ));
        }
        if let Some(initial_state) = initial_single
            .get("state")
            .filter(|value| !value.is_empty())
            && initial_state != &state
        {
            findings.push(finding(
                "oauth.state-mismatch",
                "critical",
                "state returned by AS does not match initial value",
                &format!(
                    "initial={} callback={}. Authorisation server is not echoing the client's state.",
                    python_repr_str(initial_state),
                    python_repr_str(&state)
                ),
                "",
            ));
        }
    }

    let scope = initial_single
        .get("scope")
        .cloned()
        .filter(|value| !value.is_empty())
        .or_else(|| single.get("scope").cloned())
        .unwrap_or_default();
    if scope.split_whitespace().any(|part| part == "openid") {
        let nonce = initial_single.get("nonce").cloned().unwrap_or_default();
        if nonce.is_empty() {
            findings.push(finding(
                "oidc.nonce-missing",
                "high",
                "OIDC flow without nonce",
                "nonce is required for OIDC implicit / hybrid flows (OIDC Core §3.1.2).",
                "Generate a per-request nonce and verify it in the ID token.",
            ));
        }
    }

    let code = single.get("code").cloned().unwrap_or_default();
    let fragment = url_fragment(callback_url);
    if !code.is_empty() && !fragment.is_empty() && fragment.contains("code=") {
        findings.push(finding(
            "oauth.code-in-fragment",
            "high",
            "Authorization code delivered in URL fragment",
            "Fragments are leaked via document.location and browser history.",
            "Use response_mode=query or form_post.",
        ));
    }

    if public_client {
        let code_challenge = initial_single
            .get("code_challenge")
            .cloned()
            .unwrap_or_default();
        if code_challenge.is_empty() {
            findings.push(finding(
                "oauth.pkce-missing",
                "high",
                "Public client without PKCE",
                "RFC 9700 requires PKCE for all OAuth clients, especially public ones.",
                "Send code_challenge + code_challenge_method=S256.",
            ));
        } else {
            let method = initial_single
                .get("code_challenge_method")
                .cloned()
                .unwrap_or_else(|| "plain".into());
            if method.to_lowercase() == "plain" {
                findings.push(finding(
                    "oauth.pkce-plain",
                    "medium",
                    "PKCE using plain method",
                    "code_challenge_method=plain is weaker than S256 and forbidden for public clients.",
                    "",
                ));
            }
        }
    }

    if let Some(redirect_uri) = initial_single
        .get("redirect_uri")
        .filter(|value| !value.is_empty())
    {
        if ["%252e%252e", "%2e%2e", "../", "..%2f"]
            .iter()
            .any(|frag| redirect_uri.contains(frag))
        {
            findings.push(finding(
                "oauth.redirect-uri-traversal",
                "high",
                "redirect_uri contains path traversal",
                &format!("redirect_uri={}", python_repr_str(redirect_uri)),
                "Validate redirect_uri against an exact-match allowlist.",
            ));
        }
        if redirect_uri.contains('@') {
            findings.push(finding(
                "oauth.redirect-uri-userinfo",
                "medium",
                "redirect_uri contains userinfo component",
                &format!(
                    "redirect_uri={} — URL parser confusion candidate.",
                    python_repr_str(redirect_uri)
                ),
                "",
            ));
        }
    }

    if !scope.is_empty()
        && scope
            .split_whitespace()
            .any(|part| matches!(part, "*" | "all" | "admin"))
    {
        findings.push(finding(
            "oauth.scope-wildcard",
            "medium",
            "Scope contains wildcard / admin token",
            &format!(
                "scope={} — least-privilege violation.",
                python_repr_str(&scope)
            ),
            "",
        ));
    }

    findings
}

pub fn oauth_audit(callback_url: &str, initial_request_url: &str, public_client: bool) -> String {
    let findings = analyze_oauth_callback(
        callback_url,
        if initial_request_url.is_empty() {
            None
        } else {
            Some(initial_request_url)
        },
        public_client,
    );
    dump_findings(&findings)
}

pub fn tool() -> ToolRef {
    tool_fn(
        "oauth_audit",
        OAUTH_AUDIT_DOC,
        json!({
            "type": "object",
            "properties": {
                "callback_url": {"type": "string"},
                "initial_request_url": {"type": "string", "default": ""},
                "public_client": {"type": "boolean", "default": false}
            },
            "required": ["callback_url"]
        }),
        |args, _runtime: ToolRuntime| async move {
            let (callback_url, initial_request_url, public_client) = parse_args(&args)?;
            Ok::<_, Fail>(Value::String(oauth_audit(
                &callback_url,
                &initial_request_url,
                public_client,
            )))
        },
    )
    .into_ref()
}

fn finding(
    id: &str,
    severity: &str,
    title: &str,
    detail: &str,
    recommendation: &str,
) -> OAuthFinding {
    OAuthFinding {
        id: id.into(),
        severity: severity.into(),
        title: title.into(),
        detail: detail.into(),
        recommendation: recommendation.into(),
    }
}

fn shannon_entropy(s: &str) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut freq: Vec<(char, usize)> = Vec::new();
    let mut length = 0usize;
    for ch in s.chars() {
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

fn url_query(url: &str) -> &str {
    let before_fragment = url.split_once('#').map(|(head, _)| head).unwrap_or(url);
    before_fragment
        .split_once('?')
        .map(|(_, query)| query)
        .unwrap_or("")
}

fn url_fragment(url: &str) -> &str {
    url.split_once('#')
        .map(|(_, fragment)| fragment)
        .unwrap_or("")
}

fn query_params(url: &str) -> Vec<(String, Vec<String>)> {
    let mut params = parse_qs(url_query(url));
    for (key, values) in parse_qs(url_fragment(url)) {
        if let Some((_, existing)) = params.iter_mut().find(|(name, _)| name == &key) {
            existing.extend(values);
        } else {
            params.push((key, values));
        }
    }
    params
}

fn first_values(params: &[(String, Vec<String>)]) -> HashMap<String, String> {
    params
        .iter()
        .map(|(key, values)| (key.clone(), values.first().cloned().unwrap_or_default()))
        .collect()
}

fn parse_qs(query: &str) -> Vec<(String, Vec<String>)> {
    let mut params: Vec<(String, Vec<String>)> = Vec::new();
    if query.is_empty() {
        return params;
    }
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_key, raw_value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = unquote_plus(raw_key);
        let value = unquote_plus(raw_value);
        if let Some((_, values)) = params.iter_mut().find(|(name, _)| name == &key) {
            values.push(value);
        } else {
            params.push((key, vec![value]));
        }
    }
    params
}

fn unquote_plus(input: &str) -> String {
    unquote(&input.replace('+', " "))
}

pub(crate) fn unquote(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (from_hex(bytes[index + 1]), from_hex(bytes[index + 2]))
        {
            out.push((high << 4) | low);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn from_hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn dump_findings(findings: &[OAuthFinding]) -> String {
    if findings.is_empty() {
        return "[]".into();
    }
    let mut out = String::from("[\n");
    for (index, finding) in findings.iter().enumerate() {
        out.push_str("  {\n");
        write_field(&mut out, "id", &finding.id, true);
        write_field(&mut out, "severity", &finding.severity, true);
        write_field(&mut out, "title", &finding.title, true);
        write_field(&mut out, "detail", &finding.detail, true);
        write_field(&mut out, "recommendation", &finding.recommendation, false);
        out.push_str("  }");
        if index + 1 != findings.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push(']');
    out
}

fn write_field(out: &mut String, key: &str, value: &str, comma: bool) {
    out.push_str("    \"");
    out.push_str(key);
    out.push_str("\": ");
    write_json_string(out, value);
    if comma {
        out.push(',');
    }
    out.push('\n');
}

fn write_json_string(out: &mut String, text: &str) {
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

fn parse_args(args: &Map<String, Value>) -> Result<(String, String, bool), Fail> {
    let mut errors = Vec::new();
    let callback_url = match args.get("callback_url") {
        Some(Value::String(value)) => Some(value.clone()),
        Some(value) => {
            errors.push(field_error(
                "callback_url",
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
                "callback_url",
                "Field required",
                "missing",
                &truncate_input_value(&pydantic_map(args)),
                "dict",
                PYDANTIC_MISSING,
            ));
            None
        }
    };
    let initial_request_url = match args.get("initial_request_url") {
        None => Some(String::new()),
        Some(Value::String(value)) => Some(value.clone()),
        Some(value) => {
            errors.push(field_error(
                "initial_request_url",
                "Input should be a valid string",
                "string_type",
                &truncate_input_value(&pydantic_value(value)),
                pydantic_type(value),
                PYDANTIC_STRING,
            ));
            None
        }
    };
    let public_client = match args.get("public_client") {
        None => Some(false),
        Some(value) => match coerce_bool(value) {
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
                    "public_client",
                    message,
                    type_name,
                    &truncate_input_value(&pydantic_value(value)),
                    pydantic_type(value),
                    url,
                ));
                None
            }
        },
    };
    if !errors.is_empty() {
        let header = if errors.len() == 1 {
            "1 validation error for oauth_audit".to_string()
        } else {
            format!("{} validation errors for oauth_audit", errors.len())
        };
        return Err(Fail::Py(
            "ValidationError",
            format!("{header}\n{}", errors.join("\n")),
        ));
    }
    Ok((
        callback_url.expect("validated callback_url"),
        initial_request_url.expect("validated initial_request_url"),
        public_client.expect("validated public_client"),
    ))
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

    const GOOD_STATE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";

    fn sha(text: &str) -> String {
        format!("{:x}", Sha256::digest(text.as_bytes()))
    }

    fn assert_dump(
        callback: &str,
        initial: &str,
        public_client: bool,
        expected_sha: &str,
        expected_len: usize,
    ) {
        let dump = oauth_audit(callback, initial, public_client);
        assert_eq!(dump.len(), expected_len, "{dump}");
        assert_eq!(sha(&dump), expected_sha, "{dump}");
        assert!(!dump.ends_with('\n'));
        if dump != "[]" {
            assert!(dump.contains("\n  {\n    \"id\":"));
        }
    }

    #[test]
    fn named_fixture_hashes_match_python() {
        assert_dump(
            "https://app.example/cb?code=xyz",
            "",
            false,
            "7fa8c651c1b32f5cae942dccb6f1f8f638f276c3dfb0b1f24e04b226fdd694da",
            263,
        );
        assert_dump(
            "https://app.example/cb?code=xyz&state=abc",
            "",
            false,
            "ec23a82a5e6296b3c282f723d3d3982ee76ed2864fe2cad6dbf93896609c956e",
            446,
        );
        assert_dump(
            "https://app.example/cb?code=xyz",
            "",
            true,
            "0894415d01f6eee2f39a5b8a1b39340eb20e7460b5334e6b01716fcc065a835a",
            532,
        );
        assert_eq!(
            oauth_audit(
                &format!("https://app/cb?code=abc&state={GOOD_STATE}"),
                "",
                false
            ),
            "[]"
        );
    }

    #[test]
    fn detection_dumps_match_python() {
        assert_dump(
            "https://app.example.com/cb#access_token=xyz&state=abcd1234567890xyz",
            "https://auth.example.com/authorize?response_type=token&state=abcd1234567890xyz",
            false,
            "882816fab1c53f6bc107c815b1c0c9c8d4c3a05260d69cfd37deac5e4a31e151",
            556,
        );
        assert_dump(
            &format!("https://app/cb?code=abc&state={GOOD_STATE}"),
            "https://as/authorize?response_type=code&scope=openid+profile",
            false,
            "c2e17cac5ae53ff03ed61b1377622bcd046e2ff7f6f6ccc97d89c2ad2d8060a1",
            280,
        );
        assert_dump(
            &format!("https://app/cb#code=abc&state={GOOD_STATE}"),
            "",
            false,
            "5f96123fd4809c8245c36967b1239ec3a80b86b0da971ff0fae9922863b89658",
            275,
        );
        assert_dump(
            &format!("https://app/cb?code=abc&state={GOOD_STATE}"),
            "https://as/authorize?response_type=code&code_challenge=XYZ&code_challenge_method=plain",
            true,
            "e9bf50e1f5316a997241bc8db4f0bd1669432b6827f2c54f62d09e8ac478782e",
            231,
        );
        assert_dump(
            &format!("https://app/cb?code=abc&state={GOOD_STATE}"),
            "https://as/authorize?redirect_uri=https://app/../../evil",
            false,
            "f923b50831e4e9558e7eec565060ca4e4a1772986ac2909e4ca9f880bcd80121",
            265,
        );
        assert_dump(
            &format!("https://app/cb?code=abc&state={GOOD_STATE}"),
            "https://as/authorize?redirect_uri=https://app@evil.example/cb",
            false,
            "fee2fa99970844ec5d047e4f491e9c8513baf4778a1333d6ed7460f653b3e784",
            256,
        );
        assert_dump(
            "https://app.example.com/cb?code=abc&state=abcdefghij12345",
            "https://auth.example.com/authorize?redirect_uri=https://app.com/..%2f..%2fevil",
            false,
            "0c2e99680e1dcfda5c33b344ad7c74098feeee3320c9a87e5de3a3cb8920a29e",
            509,
        );
        assert_dump(
            "https://app.example.com/cb?code=abc&state=SERVER_RETURNED_abcdefghij",
            "https://auth.example.com/authorize?response_type=code&state=CLIENT_SENT_0123456789",
            false,
            "1f3a9d8e952d5bcb4f33007ba38378682656f1fcc670fb3b6bd9f41e1f9e3430",
            560,
        );
        assert_dump(
            "https://app.example.com/cb?code=abc&state=abcdefghij12345",
            "https://auth.example.com/authorize?response_type=code&scope=* admin",
            false,
            "b3ddddd0795e1be2b72865bb32f6e74aa3515c18f9a140d9f03397d799527cdf",
            454,
        );
        assert_dump(
            "https://app/cb?code=abc&state=ab'cd",
            "",
            false,
            "5b2348b9e0b6c49cf11cd782aa3e76e709882e3b6af183a89779d8715c4de400",
            450,
        );
        assert_dump(
            "https://app/cb?code=abc&state=한글상태값",
            "",
            false,
            "65e9bb369d67563e8b61628dfc0d0e262c12270f3f72ba032a12b386a3c3253a",
            458,
        );
        assert_eq!(
            oauth_audit(
                &format!("https://app/cb?code=abc&state={GOOD_STATE}"),
                "https://as/authorize?response_type=code&scope=openid&nonce=n-9f3a2b",
                false
            ),
            "[]"
        );
        assert_eq!(
            oauth_audit(
                &format!("https://app/cb?code=abc&state={GOOD_STATE}"),
                "https://as/authorize?response_type=code&code_challenge=XYZ&code_challenge_method=S256",
                true
            ),
            "[]"
        );
        assert_dump(
            &format!("https://app/cb?code=abc&state={}", "a".repeat(40)),
            "",
            false,
            "051bac4cfb8b72b977074aa9779a7ed3b2ae9cd68334880f3d14422c14c110e5",
            219,
        );
        assert_dump(
            "https://app/cb?code=abc&state=ab12cd",
            "",
            false,
            "2797ac2de1b0bfa43fdadb6573f75df25c1ed26e9a04d18aa620a9734f9df419",
            232,
        );
        assert_dump(
            &format!("https://app/cb?code=abc;state={GOOD_STATE}"),
            "",
            false,
            "7fa8c651c1b32f5cae942dccb6f1f8f638f276c3dfb0b1f24e04b226fdd694da",
            263,
        );
        assert_dump(
            &format!("https://app/cb?state=short&state={GOOD_STATE}"),
            "",
            false,
            "0bfbcf0710c39fe0177f7cbcbd7a01ad4785766e1812071d2ddac0de3dd38fcf",
            448,
        );
        assert_dump(
            "https://app/cb?code=abc&state=",
            "",
            false,
            "7fa8c651c1b32f5cae942dccb6f1f8f638f276c3dfb0b1f24e04b226fdd694da",
            263,
        );
        assert_eq!(
            oauth_audit(
                "https://app/cb?code=abc&state=%30%31%32%33%34%35%36%37%38%39%61%62%63%64%65%66%30%31%32%33%34%35%36%37%38%39%61%62%63%64%65%66",
                "",
                false
            ),
            "[]"
        );
        assert_dump(
            &format!("https://app/cb?code=abc&state={GOOD_STATE}&response_type=token"),
            "",
            false,
            "c31fe652be435b2621c1080604be244fe1136b1b6779617cd605f0b331afb7c1",
            314,
        );
        assert_dump(
            &format!("https://app/cb?code=abc&state={GOOD_STATE}&scope=openid"),
            "",
            false,
            "c2e17cac5ae53ff03ed61b1377622bcd046e2ff7f6f6ccc97d89c2ad2d8060a1",
            280,
        );
        assert_dump(
            &format!("https://app/cb?code=abc&state={GOOD_STATE}"),
            "https://as/authorize?response_type=code&code_challenge=XYZ",
            true,
            "e9bf50e1f5316a997241bc8db4f0bd1669432b6827f2c54f62d09e8ac478782e",
            231,
        );
        assert_dump(
            "",
            "",
            false,
            "7fa8c651c1b32f5cae942dccb6f1f8f638f276c3dfb0b1f24e04b226fdd694da",
            263,
        );
    }

    #[test]
    fn pydantic_validation_matches_python() {
        match parse_args(&Map::new()).unwrap_err() {
            Fail::Py(kind, message) => {
                assert_eq!(kind, "ValidationError");
                assert_eq!(
                    message,
                    "1 validation error for oauth_audit\ncallback_url\n  Field required [type=missing, input_value={}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing"
                );
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
        let mut none_callback = Map::new();
        none_callback.insert("callback_url".into(), Value::Null);
        match parse_args(&none_callback).unwrap_err() {
            Fail::Py(_, message) => assert!(message.contains(
                "Input should be a valid string [type=string_type, input_value=None, input_type=NoneType]"
            )),
            other => panic!("expected ValidationError, got {other:?}"),
        }
        let mut public_none = Map::new();
        public_none.insert(
            "callback_url".into(),
            Value::String("https://app.example/cb?code=xyz".into()),
        );
        public_none.insert("public_client".into(), Value::Null);
        match parse_args(&public_none).unwrap_err() {
            Fail::Py(_, message) => assert_eq!(
                message,
                "1 validation error for oauth_audit\npublic_client\n  Input should be a valid boolean [type=bool_type, input_value=None, input_type=NoneType]\n    For further information visit https://errors.pydantic.dev/2.13/v/bool_type"
            ),
            other => panic!("expected ValidationError, got {other:?}"),
        }
        let mut maybe = Map::new();
        maybe.insert(
            "callback_url".into(),
            Value::String("https://app.example/cb?code=xyz".into()),
        );
        maybe.insert("public_client".into(), Value::String("maybe".into()));
        match parse_args(&maybe).unwrap_err() {
            Fail::Py(_, message) => assert!(message.contains("type=bool_parsing")),
            other => panic!("expected ValidationError, got {other:?}"),
        }
        let mut coerced = Map::new();
        coerced.insert(
            "callback_url".into(),
            Value::String("https://app.example/cb?code=xyz".into()),
        );
        coerced.insert("public_client".into(), Value::String("true".into()));
        let (_, _, public_client) = parse_args(&coerced).unwrap();
        assert!(public_client);
        let mut multi = Map::new();
        multi.insert("public_client".into(), Value::Null);
        match parse_args(&multi).unwrap_err() {
            Fail::Py(_, message) => assert_eq!(
                message,
                "2 validation errors for oauth_audit\ncallback_url\n  Field required [type=missing, input_value={'public_client': None}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.13/v/missing\npublic_client\n  Input should be a valid boolean [type=bool_type, input_value=None, input_type=NoneType]\n    For further information visit https://errors.pydantic.dev/2.13/v/bool_type"
            ),
            other => panic!("expected ValidationError, got {other:?}"),
        }
    }

    #[test]
    fn tool_name_and_unattached_inventories() {
        assert_eq!(tool().name(), "oauth_audit");
        let roster = roles::builtin_roster();
        assert_eq!(roster.specs.len(), 23);
        let backend: BackendRef = Arc::new(StateBackend);
        for spec in roster.specs {
            for tools in [
                roles::standard_tools(&spec.name, &[], &[], &[], &backend),
                roles::tools_for_role(&spec.name, &[], &[], &[], &backend),
            ] {
                assert!(
                    tools.iter().all(|item| item.name() != "oauth_audit"),
                    "{} attached oauth_audit",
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
                    &[messages::ToolCall::new("oauth_audit", args, "oauth-1")],
                ),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Use oauth_audit as data.".into(),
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
                        message.get("tool_call_id").and_then(Value::as_str) == Some("oauth-1")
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
        let text = untrusted_payload(
            &invoke_tool(json!({"callback_url": "https://app.example/cb?code=xyz", "nope": 1}))
                .await,
        );
        assert_eq!(
            text,
            oauth_audit("https://app.example/cb?code=xyz", "", false)
        );
        let missing = invoke_tool(json!({})).await;
        assert!(
            missing.contains("Error invoking tool 'oauth_audit'")
                && missing.contains("callback_url")
                && missing.to_lowercase().contains("required"),
            "{missing}"
        );
    }
}
