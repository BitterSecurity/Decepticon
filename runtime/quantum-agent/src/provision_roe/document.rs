//! The checks on a reviewed rules-of-engagement document. The installed bytes
//! stay as the operator wrote them.

use serde_json::{Map, Value};

use crate::python_json::loads_bytes;
use crate::python_tool::strip;
use crate::research::roe_gate::parse_time;

const MAX_BYTES: usize = 1_048_576;
const PERMISSIONS: [&str; 2] = ["allow_cloud_metadata", "allow_sensitive_tlds"];
const WINDOWS: [&str; 2] = ["authorized_windows", "blackout_windows"];
const LIMITS: [&str; 2] = ["max_concurrent_connections", "min_inter_request_delay_ms"];
const ENGAGEMENT_TYPES: [&str; 5] = [
    "external",
    "internal",
    "hybrid",
    "assumed-breach",
    "physical",
];

type Check = fn(&Value, &str, &mut Vec<String>);

/// A member, whether it must be present, and how it is checked.
type Member = (&'static str, bool, Check);

const ROE: [Member; 17] = [
    ("engagement_name", true, text),
    ("client", true, text),
    ("start_date", true, text),
    ("end_date", true, text),
    ("engagement_type", true, engagement_type),
    ("testing_window", true, text),
    ("in_scope", false, scope),
    ("out_of_scope", false, scope),
    ("prohibited_actions", false, texts),
    ("permitted_actions", false, texts),
    ("escalation_contacts", false, contacts),
    ("incident_procedure", false, text),
    ("authorization_reference", false, text),
    ("data_handling", false, text),
    ("cleanup_required", false, boolean),
    ("version", false, text),
    ("last_updated", false, text),
];

const SCOPE_ENTRY: [Member; 3] = [
    ("target", true, text),
    ("type", true, text),
    ("notes", false, text),
];

const CONTACT: [Member; 4] = [
    ("name", true, text),
    ("role", true, text),
    ("channel", true, text),
    ("available", false, text),
];

/// Checks the document in `payload`, or says why it cannot be installed.
pub(super) fn check(payload: &[u8]) -> Result<(), String> {
    if payload.len() > MAX_BYTES {
        return Err("RoE exceeds the 1 MiB document limit.".into());
    }
    let document =
        loads_bytes(payload).map_err(|_| "Invalid RoE: malformed JSON document.".to_owned())?;
    let mut issues = Vec::new();
    object(&document, "", "RoE", &ROE, &mut issues);
    if !issues.is_empty() {
        return Err(format!("Invalid RoE: {}", issues.join("; ")));
    }
    if let Some(Value::Object(block)) = document.get("machine_enforcement") {
        check_enforcement(block).map_err(|message| format!("Invalid RoE: {message}"))?;
    }
    let is_blank = |value: &Value, name: &str| {
        let text = value.get(name).and_then(Value::as_str);
        strip(text.unwrap_or_default()).is_empty()
    };
    if is_blank(&document, "engagement_name") || is_blank(&document, "authorization_reference") {
        return Err("RoE requires a non-empty engagement_name and authorization_reference.".into());
    }
    let targets = document.get("in_scope").and_then(Value::as_array);
    match targets {
        Some(targets) if !targets.is_empty() && !targets.iter().any(|t| is_blank(t, "target")) => {
            Ok(())
        }
        _ => Err("RoE requires at least one non-empty in_scope target.".into()),
    }
}

fn issue(issues: &mut Vec<String>, path: &str, message: &str) {
    let path = if path.is_empty() { "document" } else { path };
    issues.push(format!("{path}: {message}"));
}

fn object(value: &Value, path: &str, model: &str, members: &[Member], issues: &mut Vec<String>) {
    let Some(map) = value.as_object() else {
        let message = format!("Input should be a valid dictionary or instance of {model}");
        return issue(issues, path, &message);
    };
    for (name, required, check) in members {
        let path = if path.is_empty() {
            (*name).to_owned()
        } else {
            format!("{path}.{name}")
        };
        match map.get(*name) {
            Some(value) => check(value, &path, issues),
            None if *required => issue(issues, &path, "Field required"),
            None => {}
        }
    }
}

fn list(value: &Value, path: &str, issues: &mut Vec<String>, check: Check) {
    let Some(items) = value.as_array() else {
        return issue(issues, path, "Input should be a valid list");
    };
    for (index, item) in items.iter().enumerate() {
        check(item, &format!("{path}.{index}"), issues);
    }
}

fn text(value: &Value, path: &str, issues: &mut Vec<String>) {
    if !value.is_string() {
        issue(issues, path, "Input should be a valid string");
    }
}

fn texts(value: &Value, path: &str, issues: &mut Vec<String>) {
    list(value, path, issues, text);
}

fn scope(value: &Value, path: &str, issues: &mut Vec<String>) {
    list(value, path, issues, |entry, path, issues| {
        object(entry, path, "ScopeEntry", &SCOPE_ENTRY, issues);
    });
}

fn contacts(value: &Value, path: &str, issues: &mut Vec<String>) {
    list(value, path, issues, |entry, path, issues| {
        object(entry, path, "EscalationContact", &CONTACT, issues);
    });
}

fn engagement_type(value: &Value, path: &str, issues: &mut Vec<String>) {
    if !value
        .as_str()
        .is_some_and(|name| ENGAGEMENT_TYPES.contains(&name))
    {
        let message =
            "Input should be 'external', 'internal', 'hybrid', 'assumed-breach' or 'physical'";
        issue(issues, path, message);
    }
}

/// Pydantic also takes the usual words and numbers for a boolean.
fn boolean(value: &Value, path: &str, issues: &mut Vec<String>) {
    const WORDS: [&str; 12] = [
        "0", "off", "f", "false", "n", "no", "1", "on", "t", "true", "y", "yes",
    ];
    let known = match value {
        Value::Bool(_) => Some(true),
        Value::Number(number) => {
            let number = number.as_f64().filter(|number| number.fract() == 0.0);
            number.map(|number| number == 0.0 || number == 1.0)
        }
        Value::String(word) => Some(WORDS.contains(&word.to_lowercase().as_str())),
        _ => None,
    };
    match known {
        Some(true) => {}
        Some(false) => {
            let message = "Input should be a valid boolean, unable to interpret input";
            issue(issues, path, message);
        }
        None => issue(issues, path, "Input should be a valid boolean"),
    }
}

/// Permission flags and time windows must be exact: a value that is read
/// loosely could allow more than the operator meant.
fn check_enforcement(block: &Map<String, Value>) -> Result<(), String> {
    for name in PERMISSIONS {
        if block.get(name).is_some_and(|flag| !flag.is_boolean()) {
            return Err(format!("machine_enforcement.{name} must be a JSON boolean"));
        }
    }
    for name in LIMITS {
        let number = block.get(name).and_then(Value::as_number);
        if number.is_some_and(|number| number.as_f64().is_some_and(f64::is_infinite)) {
            return Err(format!(
                "machine_enforcement.{name} must be a finite number"
            ));
        }
    }
    let mut parsed = Vec::new();
    for name in WINDOWS {
        if let Some(windows) = block.get(name) {
            parsed.push((name, read_windows(name, windows)?));
        }
    }
    for (name, windows) in parsed {
        if let Some(index) = windows.iter().position(|(start, end)| end <= start) {
            return Err(format!(
                "machine_enforcement.{name}[{index}] end must be later than start"
            ));
        }
    }
    Ok(())
}

type Window = (
    chrono::DateTime<chrono::FixedOffset>,
    chrono::DateTime<chrono::FixedOffset>,
);

fn read_windows(name: &str, windows: &Value) -> Result<Vec<Window>, String> {
    let path = format!("machine_enforcement.{name}");
    let windows = windows
        .as_array()
        .ok_or_else(|| format!("{path} must be a list of time intervals"))?;
    let windows = windows.iter().enumerate();
    windows
        .map(|(index, window)| {
            read_window(window).ok_or_else(|| {
                format!(
                    "{path}[{index}] requires ISO datetime start and end with explicit UTC offsets"
                )
            })
        })
        .collect()
}

fn read_window(window: &Value) -> Option<Window> {
    let (start, end) = match window {
        Value::Object(window) => (window.get("start")?, window.get("end")?),
        Value::Array(pair) if pair.len() == 2 => (&pair[0], &pair[1]),
        _ => return None,
    };
    Some((python_time(start)?, python_time(end)?))
}

/// A time that Python can also express in UTC.
fn python_time(value: &Value) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    use chrono::Datelike;
    parse_time(value).filter(|time| (1..=9999).contains(&time.naive_utc().year()))
}
