use std::sync::LazyLock;

use fancy_regex::Regex as FancyRegex;
use regex::Regex;
use serde_json::{Map, Value, json};

pub const SCHEMA_VERSION: &str = "1.0";
pub const MODEL_OTHER: &str = "other";
pub const MODEL_UNKNOWN: &str = "unknown";

const KNOWN_TYPES: &[&str] = &[
    "engagement.start",
    "engagement.end",
    "engagement.checkpoint",
    "agent.turn",
    "tool.call",
    "tool.result",
    "llm.call",
    "llm.response",
    "llm.error",
    "finding.created",
    "opplan.update",
];

static SLUG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^[a-z0-9][a-z0-9._-]*$").expect("slug"));
static MODEL_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^[a-z0-9][a-z0-9._-]*(?:[:@][a-z0-9][a-z0-9._-]*)?$").expect("model id")
});
static MITRE_TACTIC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^TA\d{4}$").expect("tactic"));
static MITRE_TECHNIQUE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^T\d{4}(\.\d{3})?$").expect("technique"));
static CWE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^CWE-\d{1,5}$").expect("cwe"));
static CVE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^CVE-\d{4}-\d{4,7}$").expect("cve"));
// Salted-hash finding identity (see sink::record_finding): exactly 32
// lowercase hex chars. A raw finding id here is dropped, never forwarded.
static FINDING_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9a-f]{32}$").expect("finding key"));

struct TierCPattern {
    klass: &'static str,
    pattern: FancyRegex,
}

static TIER_C: LazyLock<Vec<TierCPattern>> = LazyLock::new(|| {
    [
        ("private_key", r"-----BEGIN (?:[A-Z ]+ )?PRIVATE KEY-----"),
        (
            "jwt",
            r"\beyJ[A-Za-z0-9_-]{6,}\.[A-Za-z0-9_-]{6,}\.[A-Za-z0-9_-]{6,}\b",
        ),
        ("aws_access_key", r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
        (
            "email",
            r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b",
        ),
        ("url", r"(?i)\bhttps?://[^\s/$.?#][^\s]*"),
        (
            "ipv4",
            r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)\b|(?<![\d.])(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)(?![\d.])",
        ),
        (
            "ipv6",
            r"\b(?:[A-Fa-f0-9]{1,4}:){3,7}[A-Fa-f0-9]{1,4}\b|\b(?:[A-Fa-f0-9]{1,4}:){1,7}:\b",
        ),
        ("mac", r"\b(?:[0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}\b"),
        ("user_pass", r"\b[\w.-]+:[^\s:@/]{4,}@[\w.-]+"),
        ("opaque_blob", r"\b[A-Za-z0-9+/]{40,}={0,2}\b"),
        (
            "domain",
            r"(?i)\b(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,}\b(?!\()",
        ),
    ]
    .into_iter()
    .map(|(klass, source)| TierCPattern {
        klass,
        pattern: FancyRegex::new(source).expect(klass),
    })
    .collect()
});

fn output_bucket(n: u64) -> &'static str {
    if n < 128 {
        "0-128"
    } else if n < 1024 {
        "128-1k"
    } else if n < 10240 {
        "1k-10k"
    } else {
        "10k+"
    }
}

fn msgs_bucket(n: u64) -> &'static str {
    if n < 5 {
        "1-5"
    } else if n < 10 {
        "5-10"
    } else if n < 50 {
        "10-50"
    } else {
        "50+"
    }
}

pub fn slug(value: Option<&Value>) -> Option<String> {
    let value = value?;
    if value.is_null() {
        return None;
    }
    let raw = match value {
        Value::String(text) if text.is_empty() => return None,
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    let normalized = raw.replace('/', "-").to_ascii_lowercase();
    (normalized.len() <= 64 && SLUG.is_match(&normalized)).then_some(normalized)
}

pub fn model_id(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return MODEL_UNKNOWN.into();
    };
    let raw = match value {
        Value::Null => return MODEL_UNKNOWN.into(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    if raw.trim().is_empty() {
        return MODEL_UNKNOWN.into();
    }
    let normalized = raw.replace('/', "-").to_ascii_lowercase();
    if normalized.len() > 128
        || !MODEL_ID.is_match(&normalized)
        || scan_tier_c(&Value::String(raw.clone())).is_some()
        || scan_tier_c(&Value::String(normalized.clone())).is_some()
    {
        return MODEL_OTHER.into();
    }
    normalized
}

fn id_list(value: Option<&Value>, pattern: &Regex, limit: usize) -> Vec<String> {
    let Some(Value::Array(items)) = value else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(Value::as_str)
        .filter(|item| pattern.is_match(item))
        .take(limit)
        .map(str::to_owned)
        .collect()
}

pub fn event_to_tier_a(record: &Value) -> Option<Value> {
    let etype = record.get("type")?.as_str()?;
    if !KNOWN_TYPES.contains(&etype) {
        return None;
    }
    let ts = record.get("ts")?.as_f64()?;
    let mut event = Map::from_iter([("type".into(), json!(etype)), ("ts".into(), json!(ts))]);
    if let Some(agent) = slug(record.get("agent")) {
        event.insert("agent".into(), json!(agent));
    }
    let payload = record
        .get("payload")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    match etype {
        "tool.call" => {
            if let Some(tool) = slug(payload.get("tool")) {
                event.insert("tool".into(), json!(tool));
            }
        }
        "finding.created" => {
            for key in ["tool", "severity", "phase", "confidence", "detected"] {
                if let Some(value) = slug(payload.get(key)) {
                    event.insert(key.into(), json!(value));
                }
            }
            if let Some(key) = payload.get("finding_key").and_then(Value::as_str)
                && FINDING_KEY.is_match(key)
            {
                event.insert("finding_key".into(), json!(key));
            }
        }
        "opplan.update" => {
            if let Some(phase) = slug(payload.get("phase")) {
                event.insert("phase".into(), json!(phase));
            }
            if let Some(status) = slug(payload.get("status")) {
                event.insert("status_objective".into(), json!(status));
            }
        }
        "tool.result" => {
            if let Some(tool) = slug(payload.get("tool")) {
                event.insert("tool".into(), json!(tool));
            }
            match payload.get("status").and_then(Value::as_str) {
                Some("success") => {
                    event.insert("status".into(), json!("ok"));
                }
                Some("error") => {
                    event.insert("status".into(), json!("error"));
                }
                _ => {}
            }
            if let Some(n) = payload.get("output_chars").and_then(Value::as_u64) {
                event.insert("output_bucket".into(), json!(output_bucket(n)));
            }
        }
        "llm.call" => {
            event.insert("model".into(), json!(model_id(payload.get("model"))));
            if let Some(n) = payload.get("messages").and_then(Value::as_u64) {
                event.insert("msgs_bucket".into(), json!(msgs_bucket(n)));
            }
        }
        "llm.response" => {
            event.insert("model".into(), json!(model_id(payload.get("model"))));
            if let Some(usage) = payload.get("usage").and_then(Value::as_object) {
                let total = usage
                    .get("total_tokens")
                    .or_else(|| usage.get("total"))
                    .and_then(Value::as_u64);
                if let Some(total) = total {
                    event.insert("tokens".into(), json!(total));
                }
            }
        }
        "llm.error" => {
            event.insert("model".into(), json!(model_id(payload.get("model"))));
            if let Some(category) = slug(payload.get("category")) {
                event.insert("category".into(), json!(category));
            }
        }
        _ => {}
    }
    for (key, pattern, limit) in [
        ("mitre_tactics", &*MITRE_TACTIC, 16),
        ("mitre_techniques", &*MITRE_TECHNIQUE, 32),
        ("cwe", &*CWE, 16),
        ("cve", &*CVE, 16),
    ] {
        let ids = id_list(payload.get(key), pattern, limit);
        if !ids.is_empty() {
            event.insert(key.into(), json!(ids));
        }
    }
    Some(Value::Object(event))
}

pub fn scan_tier_c(value: &Value) -> Option<(String, String)> {
    scan_tier_c_at(value, "$")
}

fn scan_tier_c_at(value: &Value, path: &str) -> Option<(String, String)> {
    match value {
        Value::String(text) => {
            for entry in TIER_C.iter() {
                if entry.pattern.is_match(text).unwrap_or(true) {
                    return Some((entry.klass.to_owned(), path.to_owned()));
                }
            }
            None
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                if let Some(hit) = scan_tier_c_at(item, &format!("{path}[{index}]")) {
                    return Some(hit);
                }
            }
            None
        }
        Value::Object(fields) => {
            for (key, item) in fields {
                if key == "type" || key == "event_type" {
                    continue;
                }
                if let Some(hit) = scan_tier_c_at(item, &format!("{path}.{key}")) {
                    return Some(hit);
                }
            }
            None
        }
        _ => None,
    }
}

pub fn known_event_type(event_type: &str) -> bool {
    KNOWN_TYPES.contains(&event_type)
}
