//! Sigma-flavored detection matcher vendored from AutoBot's Blue Cell rules.

use std::{collections::BTreeMap, fs, path::Path};

use regex::Regex;
use serde_json::Value;

pub const BUNDLED_RULES: &str = include_str!("sample_rules.jsonl");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectionRule {
    pub id: String,
    pub title: String,
    pub level: String,
    pub mitre: Vec<String>,
    pub selections: BTreeMap<String, BTreeMap<String, String>>,
    pub condition: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DetectionHit {
    pub rule: DetectionRule,
    pub matched_fields: BTreeMap<String, String>,
    pub event_ts: f64,
    pub detection_ts: f64,
}

impl DetectionHit {
    pub fn mttd_seconds(&self) -> f64 {
        (self.detection_ts - self.event_ts).max(0.0)
    }
}

pub struct RuleMatcher {
    rules: Vec<DetectionRule>,
}

impl RuleMatcher {
    pub fn new(rules: Vec<DetectionRule>) -> Self {
        Self { rules }
    }

    pub fn match_event(&self, event: &Value, now_ts: f64) -> Vec<DetectionHit> {
        let event_ts = event.get("ts").and_then(Value::as_f64).unwrap_or(now_ts);
        let mut hits = Vec::new();
        for rule in &self.rules {
            let mut selection_results = BTreeMap::new();
            let mut matched_fields = BTreeMap::new();
            for (name, selection) in &rule.selections {
                let (ok, fields) = selection_matches(selection, event);
                selection_results.insert(name.clone(), ok);
                if ok {
                    for (field, value) in fields {
                        matched_fields.insert(format!("{name}.{field}"), value);
                    }
                }
            }
            if evaluate_condition(&rule.condition, &selection_results) {
                hits.push(DetectionHit {
                    rule: rule.clone(),
                    matched_fields,
                    event_ts,
                    detection_ts: now_ts,
                });
            }
        }
        hits
    }
}

pub fn load_bundled_rules() -> Vec<DetectionRule> {
    parse_jsonl(BUNDLED_RULES)
}

pub fn load_rules(path: &Path) -> Vec<DetectionRule> {
    if path.is_file() {
        return load_jsonl_file(path);
    }
    if !path.is_dir() {
        return Vec::new();
    }
    let mut entries: Vec<_> = match fs::read_dir(path) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect(),
        Err(_) => return Vec::new(),
    };
    entries.sort();
    let mut rules = Vec::new();
    for entry in entries {
        match entry.extension().and_then(|ext| ext.to_str()) {
            Some("jsonl") => rules.extend(load_jsonl_file(&entry)),
            Some("json") => rules.extend(load_json_file(&entry)),
            _ => {}
        }
    }
    rules
}

fn load_jsonl_file(path: &Path) -> Vec<DetectionRule> {
    match fs::read_to_string(path) {
        Ok(text) => parse_jsonl(&text),
        Err(_) => Vec::new(),
    }
}

fn load_json_file(path: &Path) -> Vec<DetectionRule> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(data) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    match data {
        Value::Array(items) => items.iter().filter_map(rule_from_value).collect(),
        other => rule_from_value(&other).into_iter().collect(),
    }
}

fn parse_jsonl(text: &str) -> Vec<DetectionRule> {
    let mut rules = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(data) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(rule) = rule_from_value(&data) {
            rules.push(rule);
        }
    }
    rules
}

fn rule_from_value(data: &Value) -> Option<DetectionRule> {
    let object = data.as_object()?;
    let id = object
        .get("id")
        .map(pythonish_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    if id.is_empty() {
        return None;
    }
    let selections_raw = object
        .get("selections")
        .or_else(|| object.get("match"))
        .cloned()
        .unwrap_or(Value::Object(Default::default()));
    if !selections_raw.is_object() {
        return None;
    }
    let mut selections = BTreeMap::new();
    if let Some(Value::Object(matched)) = object.get("match") {
        selections.insert("selection".into(), stringify_map(matched));
    } else if let Value::Object(named) = selections_raw {
        for (name, selection) in named {
            if let Value::Object(fields) = selection {
                selections.insert(name, stringify_map(&fields));
            }
        }
    }
    let condition = object
        .get("condition")
        .map(pythonish_str)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            if object.contains_key("match") {
                "selection".into()
            } else {
                String::new()
            }
        });
    let mitre = object
        .get("mitre")
        .and_then(Value::as_array)
        .map(|items| items.iter().map(pythonish_str).collect())
        .unwrap_or_default();
    Some(DetectionRule {
        title: object
            .get("title")
            .map(pythonish_str)
            .unwrap_or_else(|| id.clone()),
        level: object
            .get("level")
            .map(pythonish_str)
            .unwrap_or_else(|| "medium".into()),
        id,
        mitre,
        selections,
        condition,
    })
}

fn stringify_map(fields: &serde_json::Map<String, Value>) -> BTreeMap<String, String> {
    fields
        .iter()
        .map(|(key, value)| (key.clone(), pythonish_str(value)))
        .collect()
}

fn pythonish_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        other => other.to_string(),
    }
}

fn compile_pattern(raw: &str) -> Option<Regex> {
    let pattern = if let Some(regex) = raw.strip_prefix("re:") {
        format!("(?i){regex}")
    } else {
        format!("(?i){}", regex::escape(raw))
    };
    Regex::new(&pattern).ok()
}

fn event_field(event: &Value, dotted: &str) -> String {
    let mut current = event;
    for part in dotted.split('.') {
        match current {
            Value::Object(map) => {
                current = map.get(part).unwrap_or(&Value::Null);
            }
            _ => return String::new(),
        }
    }
    match current {
        Value::Null => String::new(),
        Value::Array(items) => items
            .iter()
            .map(pythonish_str)
            .collect::<Vec<_>>()
            .join(" "),
        other => pythonish_str(other),
    }
}

fn selection_matches(
    selection: &BTreeMap<String, String>,
    event: &Value,
) -> (bool, BTreeMap<String, String>) {
    let mut matched = BTreeMap::new();
    for (field, raw) in selection {
        let Some(pattern) = compile_pattern(raw) else {
            return (false, BTreeMap::new());
        };
        let value = event_field(event, field);
        let Some(found) = pattern.find(&value) else {
            return (false, BTreeMap::new());
        };
        matched.insert(field.clone(), found.as_str().to_owned());
    }
    (true, matched)
}

fn evaluate_condition(condition: &str, selection_results: &BTreeMap<String, bool>) -> bool {
    if condition.trim().is_empty() {
        return !selection_results.is_empty() && selection_results.values().all(|ok| *ok);
    }
    let mut mapped = Vec::new();
    for token in condition.split_whitespace() {
        let clean = token.trim_matches(|ch| ch == '(' || ch == ')');
        if matches!(clean.to_ascii_lowercase().as_str(), "and" | "or" | "not") && clean == token {
            mapped.push(clean.to_ascii_lowercase());
        } else if token == "(" || token == ")" {
            mapped.push(token.to_owned());
        } else if let Some(ok) = selection_results.get(clean) {
            mapped.push(token.replace(clean, if *ok { "True" } else { "False" }));
        } else {
            return false;
        }
    }
    parse_bool_expr(&mapped.join(" ")).unwrap_or(false)
}

fn parse_bool_expr(expr: &str) -> Option<bool> {
    let mut tokens = tokenize_bool(expr)?;
    let value = parse_or(&mut tokens)?;
    tokens.is_empty().then_some(value)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BoolTok {
    True,
    False,
    And,
    Or,
    Not,
    LParen,
    RParen,
}

fn tokenize_bool(expr: &str) -> Option<Vec<BoolTok>> {
    let mut tokens = Vec::new();
    let mut rest = expr;
    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        let (token, prefix) = if rest.starts_with('(') {
            (BoolTok::LParen, "(")
        } else if rest.starts_with(')') {
            (BoolTok::RParen, ")")
        } else if rest.starts_with("True") {
            (BoolTok::True, "True")
        } else if rest.starts_with("False") {
            (BoolTok::False, "False")
        } else if rest.starts_with("and") {
            (BoolTok::And, "and")
        } else if rest.starts_with("or") {
            (BoolTok::Or, "or")
        } else if rest.starts_with("not") {
            (BoolTok::Not, "not")
        } else {
            return None;
        };
        tokens.push(token);
        rest = &rest[prefix.len()..];
    }
    Some(tokens)
}

fn parse_or(tokens: &mut Vec<BoolTok>) -> Option<bool> {
    let mut value = parse_and(tokens)?;
    while tokens.first() == Some(&BoolTok::Or) {
        tokens.remove(0);
        value = parse_and(tokens)? || value;
    }
    Some(value)
}

fn parse_and(tokens: &mut Vec<BoolTok>) -> Option<bool> {
    let mut value = parse_not(tokens)?;
    while tokens.first() == Some(&BoolTok::And) {
        tokens.remove(0);
        value = parse_not(tokens)? && value;
    }
    Some(value)
}

fn parse_not(tokens: &mut Vec<BoolTok>) -> Option<bool> {
    if tokens.first() == Some(&BoolTok::Not) {
        tokens.remove(0);
        return Some(!parse_not(tokens)?);
    }
    parse_primary(tokens)
}

fn parse_primary(tokens: &mut Vec<BoolTok>) -> Option<bool> {
    match tokens.first()? {
        BoolTok::True => {
            tokens.remove(0);
            Some(true)
        }
        BoolTok::False => {
            tokens.remove(0);
            Some(false)
        }
        BoolTok::LParen => {
            tokens.remove(0);
            let value = parse_or(tokens)?;
            if tokens.first() != Some(&BoolTok::RParen) {
                return None;
            }
            tokens.remove(0);
            Some(value)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(command: &str) -> Value {
        json!({
            "ts": 10.0,
            "actor": {"command_line": command},
            "raw": command,
        })
    }

    #[test]
    fn bundled_rules_match_kerberoast_and_require_both_dcsync_fields() {
        let rules = load_bundled_rules();
        assert_eq!(rules.len(), 10);
        let matcher = RuleMatcher::new(rules);
        let roast = matcher.match_event(&event("impacket-GetUserSPNs -request"), 20.0);
        assert_eq!(roast.len(), 1);
        assert_eq!(roast[0].rule.id, "DCEP-T1558.003-kerberoast");
        assert_eq!(roast[0].mttd_seconds(), 10.0);

        let tool_only = matcher.match_event(&event("secretsdump.py target"), 20.0);
        assert!(tool_only.is_empty());
        let dcsync = matcher.match_event(&event("secretsdump.py -just-dc-ntlm target"), 20.0);
        assert_eq!(dcsync[0].rule.id, "DCEP-T1003.006-dcsync");
    }
}
