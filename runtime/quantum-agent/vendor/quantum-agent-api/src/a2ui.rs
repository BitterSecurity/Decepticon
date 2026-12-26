//! A2UI v0.9 extension negotiation and schema validation (`langgraph_api.api.a2ui`,
//! langgraph-api 0.18.3).
//!
//! The JSON Schemas in `a2ui_schemas/` are vendored, as upstream vendors them, from
//! [`a2ui-project/a2ui`](https://github.com/a2ui-project/a2ui) commit
//! `19919ef4c8ad3185867f70386fa4669284d7714c` under that project's Apache-2.0 license (see
//! `a2ui_schemas/README.md`). Catalog references (`catalog.json#…`) of the server-to-client
//! schema are relaxed to `{"type": "object"}` so custom catalog component bodies stay opaque
//! while the v0.9 message envelopes stay strict. Validation is the same library as upstream's
//! (`jsonschema_rs` wraps the `jsonschema` crate), with formats validated.
//!
//! Configuration (read once, like upstream's module constants): `A2A_A2UI_ENABLED` (the default
//! when an assistant has no boolean `metadata.a2a.a2ui`) and `A2A_A2UI_TOOL_CALL_RESULTS` (the
//! comma-separated tool names whose JSON results become A2UI parts).

use std::collections::HashSet;
use std::sync::LazyLock;

use serde_json::{Map, Value, json};

pub const A2UI_EXTENSION_URI: &str = "https://a2ui.org/a2a-extension/a2ui/v0.9";
pub const A2UI_MIME_TYPE: &str = "application/json+a2ui";
const COMPAT_A2UI_MIME_TYPE: &str = "application/a2ui+json";

/// `A2UIValidationError`: A2UI metadata or a payload does not match v0.9.
#[derive(Debug, Clone, PartialEq)]
pub struct A2uiError(pub String);

impl std::fmt::Display for A2uiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which way an A2UI payload travels (selects the message schema).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Client,
    Server,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Direction::Client => "client",
            Direction::Server => "server",
        }
    }
}

fn load(src: &str) -> Value {
    serde_json::from_str(src).expect("vendored A2UI schema")
}

/// `_relax_catalog_refs`.
pub fn relax_catalog_refs(value: &Value) -> Value {
    match value {
        Value::Object(m) => {
            if m.get("$ref").and_then(Value::as_str).is_some_and(|r| r.starts_with("catalog.json#")) {
                return json!({"type": "object"});
            }
            Value::Object(m.iter().map(|(k, v)| (k.clone(), relax_catalog_refs(v))).collect())
        }
        Value::Array(a) => Value::Array(a.iter().map(relax_catalog_refs).collect()),
        v => v.clone(),
    }
}

fn validator(schema: &Value) -> jsonschema::Validator {
    jsonschema::options().should_validate_formats(true).build(schema).expect("valid A2UI schema")
}

static CLIENT_MESSAGE: LazyLock<jsonschema::Validator> = LazyLock::new(|| validator(&load(include_str!("a2ui_schemas/client_to_server.json"))));
static SERVER_MESSAGE: LazyLock<jsonschema::Validator> =
    LazyLock::new(|| validator(&relax_catalog_refs(&load(include_str!("a2ui_schemas/server_to_client.json")))));
static CLIENT_CAPABILITIES: LazyLock<jsonschema::Validator> = LazyLock::new(|| validator(&load(include_str!("a2ui_schemas/client_capabilities.json"))));
static CLIENT_DATA_MODEL: LazyLock<jsonschema::Validator> = LazyLock::new(|| validator(&load(include_str!("a2ui_schemas/client_data_model.json"))));

/// Python's `env(name, cast=bool)` (Starlette): `true`/`1` and `false`/`0`, case-insensitive.
fn env_bool(name: &str) -> bool {
    matches!(std::env::var(name).ok().map(|v| v.to_ascii_lowercase()).as_deref(), Some("true" | "1"))
}

/// `_parse_tool_names`.
pub fn parse_tool_names(v: &str) -> HashSet<String> {
    v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
}

static ENABLED: LazyLock<bool> = LazyLock::new(|| env_bool("A2A_A2UI_ENABLED"));
static TOOL_CALL_RESULTS: LazyLock<HashSet<String>> = LazyLock::new(|| parse_tool_names(&std::env::var("A2A_A2UI_TOOL_CALL_RESULTS").unwrap_or_default()));

/// `A2A_A2UI_ENABLED`.
pub fn enabled_by_default() -> bool {
    *ENABLED
}

/// `A2A_A2UI_TOOL_CALL_RESULTS`.
pub fn tool_call_results() -> &'static HashSet<String> {
    &TOOL_CALL_RESULTS
}

/// Build every validator now (instead of on the first A2UI request).
pub fn warm_up() {
    LazyLock::force(&CLIENT_MESSAGE);
    LazyLock::force(&SERVER_MESSAGE);
    LazyLock::force(&CLIENT_CAPABILITIES);
    LazyLock::force(&CLIENT_DATA_MODEL);
}

pub fn is_a2ui_mime_type(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str).is_some_and(|s| s == A2UI_MIME_TYPE || s == COMPAT_A2UI_MIME_TYPE)
}

/// `normalize_metadata`: an A2UI `mimeType` becomes `mime_type`.
pub fn normalize_metadata(metadata: &Map<String, Value>, mime_type: &str) -> Map<String, Value> {
    let mut m = metadata.clone();
    if is_a2ui_mime_type(metadata.get("mimeType")) {
        m.insert("mimeType".into(), json!(mime_type));
    }
    m
}

/// `validate_client_metadata`: a message's `a2uiClientCapabilities` / `a2uiClientDataModel`.
pub fn validate_client_metadata(metadata: &Map<String, Value>) -> Result<(), A2uiError> {
    let bad = || A2uiError("Invalid A2UI message metadata".into());
    if let Some(c) = metadata.get("a2uiClientCapabilities").filter(|v| !v.is_null())
        && !CLIENT_CAPABILITIES.is_valid(c)
    {
        return Err(bad());
    }
    if let Some(d) = metadata.get("a2uiClientDataModel").filter(|v| !v.is_null())
        && !CLIENT_DATA_MODEL.is_valid(d)
    {
        return Err(bad());
    }
    Ok(())
}

/// `validate_payload`: one A2UI message or an array of them.
pub fn validate_payload(data: &Value, direction: Direction) -> Result<(), A2uiError> {
    let messages: &[Value] = match data {
        Value::Array(a) => a,
        Value::Object(_) => std::slice::from_ref(data),
        _ => return Err(A2uiError("A2UI DataPart data must be an array or object".into())),
    };
    let v: &jsonschema::Validator = match direction {
        Direction::Client => &CLIENT_MESSAGE,
        Direction::Server => &SERVER_MESSAGE,
    };
    if messages.iter().all(|m| v.is_valid(m)) {
        Ok(())
    } else {
        Err(A2uiError(format!("Invalid A2UI {} message", direction.as_str())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_messages() {
        let create = json!({"version": "v0.9", "createSurface": {"surfaceId": "s", "catalogId": "c", "theme": {"x": 1}}});
        let update = json!({"version": "v0.9", "updateComponents": {"surfaceId": "s", "components": [{"id": "root", "component": "Text"}]}});
        assert_eq!(validate_payload(&json!([create, update]), Direction::Server), Ok(()));
        assert!(validate_payload(&json!({"version": "v0.9", "updateComponents": {"surfaceId": "s", "components": []}}), Direction::Server).is_err());
        assert!(validate_payload(&json!({"version": "v0.8", "deleteSurface": {"surfaceId": "s"}}), Direction::Server).is_err());
        assert_eq!(validate_payload(&json!(3), Direction::Server), Err(A2uiError("A2UI DataPart data must be an array or object".into())));
        assert_eq!(validate_payload(&json!([]), Direction::Server), Ok(()));
    }

    #[test]
    fn client_messages() {
        let action = json!({"version": "v0.9", "action": {"name": "go", "surfaceId": "s", "sourceComponentId": "b", "timestamp": "2026-01-02T03:04:05Z", "context": {}}});
        assert_eq!(validate_payload(&action, Direction::Client), Ok(()));
        let mut bad_time = action.clone();
        bad_time["action"]["timestamp"] = json!("yesterday");
        assert_eq!(validate_payload(&bad_time, Direction::Client), Err(A2uiError("Invalid A2UI client message".into())));
        assert!(validate_payload(&json!({"version": "v0.9", "error": {"code": "VALIDATION_FAILED", "surfaceId": "s", "path": "/", "message": "m"}}), Direction::Client).is_ok());
        assert!(validate_payload(&action, Direction::Server).is_err());
    }

    #[test]
    fn metadata() {
        let ok: Map<String, Value> = serde_json::from_value(json!({"a2uiClientCapabilities": {"v0.9": {"supportedCatalogIds": ["c"]}}, "a2uiClientDataModel": {"version": "v0.9", "surfaces": {}}})).unwrap();
        assert_eq!(validate_client_metadata(&ok), Ok(()));
        let bad: Map<String, Value> = serde_json::from_value(json!({"a2uiClientCapabilities": {"v0.9": {}}})).unwrap();
        assert!(validate_client_metadata(&bad).is_err());
        let inline: Map<String, Value> =
            serde_json::from_value(json!({"a2uiClientCapabilities": {"v0.9": {"supportedCatalogIds": [], "inlineCatalogs": [{"catalogId": "x", "components": {"A": {"type": "object"}}}]}}})).unwrap();
        assert_eq!(validate_client_metadata(&inline), Ok(()));
        let md: Map<String, Value> = serde_json::from_value(json!({"mimeType": "application/a2ui+json", "x": 1})).unwrap();
        assert_eq!(Value::Object(normalize_metadata(&md, A2UI_MIME_TYPE)), json!({"mimeType": "application/json+a2ui", "x": 1}));
        assert_eq!(parse_tool_names(" a, ,b "), HashSet::from(["a".to_string(), "b".to_string()]));
    }
}
