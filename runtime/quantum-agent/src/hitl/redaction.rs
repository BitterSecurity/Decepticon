//! Hides credentials in the tool arguments that an operator is shown.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

const REDACTED: &str = "***REDACTED***";
const SECRET_KEYS: [&str; 4] = ["auth", "authorization", "cookies", "session"];
const SECRET_KEY_PARTS: [&str; 11] = [
    "password",
    "passwd",
    "passphrase",
    "secret",
    "api_key",
    "apikey",
    "access_key",
    "accesskey",
    "private_key",
    "privatekey",
    "credential",
];
// Suffixes, not substrings: `max_tokens` and `author` are not secrets.
const SECRET_KEY_SUFFIXES: [&str; 5] = ["token", "pass", "pwd", "cookie", "_auth"];

/// Best-effort masking of credentials written inside free text such as a shell
/// command. Hosts, ports and paths stay visible because the operator needs them
/// to judge the call. Keep in step with `decepticon/middleware/hitl.py`; both
/// run `fixtures/hitl_redaction_cases.json`.
static SECRET_TEXT_PATTERNS: LazyLock<Vec<(Regex, String)>> = LazyLock::new(|| {
    // A shell or JSON value: quoted (optionally with escaped quotes) or a bare word.
    const VALUE: &str = r#"(?:\\"[^"\r\n]*"|"(?:[^"\\]|\\.)*"|'[^'\r\n]*'|["']?[^\s"';|&]+)"#;
    [
        (
            r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)".to_string(),
            "@@",
        ),
        // Authorization / Cookie headers, up to the closing quote or line end.
        (
            r#"(?i)(\b(?:authorization|cookie)\\?["']?\s*[:=]\s*\\?["']?)[^"'\\\r\n]+"#.to_string(),
            "${1}@@",
        ),
        (r#"(?i)(\bbearer\s+)[^\s"'\\]+"#.to_string(), "${1}@@"),
        // user:password@host, with or without a URL scheme.
        (r#"(\w:)[^\s/"']{1,256}@"#.to_string(), "${1}@@@"),
        // password=..., "api_key": "...", PGPASSWORD=..., --token=...
        (
            [
                r"(?i)((?:pass(?:word|wd|phrase|code)?s?(?:[_-][\w-]{0,32})?|pwd|sess(?:ion)?[_-]?id",
                r"|(?:secret|token|api[_-]?key|access[_-]?key|private[_-]?key|credential)[\w-]{0,32})",
                r#"\\?["']?\s*[:=]\s*)"#,
                VALUE,
            ]
            .concat(),
            "${1}@@",
        ),
        // --password VALUE
        (
            [
                r"(?i)(\s--?(?:[\w-]{0,32}[_-])?(?:password|passwd|passphrase|pass|pw|secret|token",
                r"|api[_-]?key)\s+)",
                VALUE,
            ]
            .concat(),
            "${1}@@",
        ),
        // curl -u user:password, smbclient -U user%password
        (
            r#"((?:\bcurl\b[^|;\r\n]{0,512}?\s-u|\s(?:-U|--user|--proxy-user))[\s=]*["']?[^\s:%"']{1,64}[:%])[^\s"']+"#.to_string(),
            "${1}@@",
        ),
        // `-p` is a port or a path for most tools, so only for password clients.
        (
            [
                r"(\b(?:sshpass|mysql\w*|mariadb[\w-]*|mongo\w*|nxc|netexec|crackmapexec|cme",
                r"|evil-winrm|hydra|medusa)\b[^|;&\r\n]{0,512}?\s-p\s*)",
                VALUE,
            ]
            .concat(),
            "${1}@@",
        ),
        // Pass-the-hash arguments.
        (
            r#"(\s(?:-H|--?hashes|--hash)[\s=]+["']?)[0-9a-fA-F:]{32,65}"#.to_string(),
            "${1}@@",
        ),
        // Self-identifying tokens: JWT, AWS key id, sk- keys, GitHub tokens.
        (
            [
                r"\b(?:eyJ[\w-]{6,}\.[\w-]{6,}\.[\w-]{6,}|(?:AKIA|ASIA)[0-9A-Z]{16}",
                r"|sk-[\w-]{16,}|gh[pousr]_\w{20,})",
            ]
            .concat(),
            "@@",
        ),
    ]
    .into_iter()
    .map(|(pattern, replacement)| {
        (
            Regex::new(&pattern).expect("HITL redaction"),
            replacement.replace("@@", REDACTED),
        )
    })
    .collect()
});

fn is_secret_key(key: &str) -> bool {
    let name = key.to_lowercase().replace('-', "_");
    SECRET_KEYS.contains(&name.as_str())
        || SECRET_KEY_SUFFIXES
            .iter()
            .any(|suffix| name.ends_with(suffix))
        || SECRET_KEY_PARTS.iter().any(|part| name.contains(part))
}

pub(super) fn redact_text(text: &str) -> String {
    SECRET_TEXT_PATTERNS
        .iter()
        .fold(text.to_string(), |text, (pattern, replacement)| {
            pattern
                .replace_all(&text, replacement.as_str())
                .into_owned()
        })
}

pub(super) fn redact(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| {
                    let redacted = if is_secret_key(key) {
                        json!(REDACTED)
                    } else {
                        redact(value)
                    };
                    (key.clone(), redacted)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(redact).collect()),
        Value::String(text) => Value::String(redact_text(text)),
        other => other.clone(),
    }
}
