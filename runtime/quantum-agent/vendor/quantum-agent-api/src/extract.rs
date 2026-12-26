//! `threads.search(extract={alias: path})` (`langgraph_api.utils.extract`): values picked out of
//! each thread with `column.key[index].key` paths, returned as `extracted`.

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::error::{ApiError, ApiResult};

const EXTRACTABLE: [&str; 4] = ["config", "interrupts", "metadata", "values"];
const THREAD_FIELDS: [&str; 11] =
    ["thread_id", "created_at", "updated_at", "state_updated_at", "metadata", "config", "status", "values", "interrupts", "run_priority", "fairness_group"];
const MAX_PATHS: usize = 10;

fn is_ident(s: &str) -> bool {
    let mut c = s.chars();
    matches!(c.next(), Some(ch) if ch == '_' || ch.is_ascii_alphabetic()) && c.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

/// `validate_extract`; `None` when the body has no (or an empty) `extract`.
pub fn parse(v: Option<&Value>) -> ApiResult<Option<IndexMap<String, String>>> {
    let Some(m) = v.and_then(Value::as_object).filter(|m| !m.is_empty()) else { return Ok(None) };
    if m.len() > MAX_PATHS {
        // the request schema's `maxProperties` answers first
        let inst = Value::Object(m.clone());
        return Err(ApiError::unprocessable(crate::jsonfmt::schema_error(
            &format!("{} has more than {MAX_PATHS} properties", crate::jsonfmt::sorted_compact(&inst)),
            "maxProperties",
            "schema[\"properties\"][\"extract\"]",
            "[\"extract\"]",
            &inst,
        )));
    }
    let mut reserved: Vec<&str> = m.keys().map(String::as_str).filter(|k| THREAD_FIELDS.contains(k)).collect();
    if !reserved.is_empty() {
        reserved.sort();
        let list = reserved.iter().map(|k| format!("'{k}'")).collect::<Vec<_>>().join(", ");
        return Err(ApiError::unprocessable(format!("Extract keys cannot use reserved field names: [{list}]")));
    }
    let mut out = IndexMap::new();
    for (alias, path) in m {
        if !is_ident(alias) {
            return Err(ApiError::unprocessable(format!("Extract key '{alias}' must be a valid identifier (letters, digits, underscores)")));
        }
        let Some(path) = path.as_str().filter(|p| !p.is_empty()) else {
            return Err(ApiError::unprocessable(format!("Extract path for '{alias}' must be a non-empty string")));
        };
        let root = path.split('.').next().unwrap_or_default().split('[').next().unwrap_or_default();
        if !EXTRACTABLE.contains(&root) {
            return Err(ApiError::unprocessable(format!("Extract path '{path}' must start with one of: {}", EXTRACTABLE.join(", "))));
        }
        out.insert(alias.clone(), path.to_string());
    }
    Ok(Some(out))
}

/// `extract_path_value` over a thread's API shape; `null` when the path does not resolve.
pub fn path_value(thread: &Value, path: &str) -> Value {
    let parts: Vec<&str> = path.split(['.', '[']).collect();
    let Some(root) = parts.first().filter(|r| EXTRACTABLE.contains(r)) else { return Value::Null };
    let mut cur = thread.get(*root).cloned().unwrap_or(Value::Null);
    for part in &parts[1..] {
        if cur.is_null() {
            return Value::Null;
        }
        if part.is_empty() {
            continue;
        }
        if part.starts_with('_') {
            return Value::Null;
        }
        if let Some(idx) = part.strip_suffix(']') {
            let Ok(i) = idx.parse::<i64>() else { return Value::Null };
            let Value::Array(a) = &cur else { return Value::Null };
            let at = if i < 0 { a.len() as i64 + i } else { i };
            if at < 0 || at as usize >= a.len() {
                return Value::Null;
            }
            let next = a[at as usize].clone();
            cur = next;
        } else {
            cur = match &cur {
                Value::Object(m) => m.get(*part).cloned().unwrap_or(Value::Null),
                _ => return Value::Null,
            };
        }
    }
    cur
}

/// `{alias: value}` for one thread.
pub fn apply(ex: &IndexMap<String, String>, thread: &Value) -> Value {
    Value::Object(ex.iter().map(|(a, p)| (a.clone(), path_value(thread, p))).collect::<Map<String, Value>>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn paths() {
        let t = json!({"values": {"messages": [{"content": "a"}, {"content": "b"}]}, "metadata": {"k": {"x": 1}}});
        assert_eq!(path_value(&t, "values.messages[-1].content"), json!("b"));
        assert_eq!(path_value(&t, "values.messages[0].content"), json!("a"));
        assert_eq!(path_value(&t, "values.messages[5].content"), Value::Null);
        assert_eq!(path_value(&t, "metadata.k.x"), json!(1));
        assert_eq!(path_value(&t, "metadata._k"), Value::Null);
        assert!(parse(Some(&json!({"status": "values.x"}))).is_err());
        assert!(parse(Some(&json!({"a": "nope.x"}))).is_err());
        assert!(parse(Some(&json!({"1a": "values.x"}))).is_err());
        assert!(parse(Some(&json!({"a": ""}))).is_err());
    }
}
