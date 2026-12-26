//! Elicitation forms (`langgraph_api.api.mcp._forms`): a JSON schema turned into the flat form
//! schema MCP elicitation allows, and the answers checked against it.
//!
//! - A form is one flat object of at most 100 fields and 1 MiB: text fields (`minLength`,
//!   `maxLength`, `format` of `email`/`uri`/`date`/`date-time`), numbers, booleans, single choices
//!   (`enum` with optional `enumNames`, or titled `oneOf` consts) and multi-selects (arrays of a
//!   string `enum` or of titled `anyOf` consts).
//! - Local `$defs` references are resolved (the target's `title` dropped), `null` alternatives of
//!   a field are dropped, a string `const` becomes a one-value `enum`, annotations a form cannot
//!   carry (`$comment`, `examples`, `x-*`, …) are removed.
//! - A non-object schema is wrapped as the one required field `response`.
//! - An answer is the form's content without `null` values of its fields, each multi-select
//!   answer once per choice, valid against the form (no other fields).

use serde_json::{Map, Value, json};

use crate::mcp_elicitation::py_repr;

pub const WRAPPED_FIELD: &str = "response";
const MAX_FORM_FIELDS: usize = 100;
const MAX_FORM_BYTES: usize = 1024 * 1024;
const STRING_FORMATS: [&str; 4] = ["email", "uri", "date", "date-time"];
const DEFS_PREFIX: &str = "#/$defs/";
const ROOT_KEYS: [&str; 3] = ["type", "properties", "required"];
const DROPPED_ROOT_KEYS: [&str; 5] = ["$schema", "$defs", "title", "description", "additionalProperties"];
const DROPPED_KEYS: [&str; 7] = ["$defs", "$schema", "examples", "$comment", "deprecated", "readOnly", "writeOnly"];
const ANNOTATIONS: [&str; 3] = ["title", "description", "default"];

/// `UnsupportedSchema` (`too_large`: `FormTooLarge`).
#[derive(Debug, Clone, PartialEq)]
pub struct Unsupported {
    pub message: String,
    pub too_large: bool,
}

fn unsupported(message: impl Into<String>) -> Unsupported {
    Unsupported { message: message.into(), too_large: false }
}

type Res<T> = Result<T, Unsupported>;

/// Python truthiness of a JSON value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `Definitions`: a schema's `$defs`.
struct Definitions<'a> {
    schemas: Option<&'a Map<String, Value>>,
}

impl<'a> Definitions<'a> {
    fn of(source: &'a Map<String, Value>) -> Self {
        Definitions { schemas: source.get("$defs").and_then(Value::as_object) }
    }

    fn resolved(&self, node: &Map<String, Value>) -> Res<Map<String, Value>> {
        // {"allOf": [{"$ref": str} as reference], **siblings}
        if let Some(Value::Array(all)) = node.get("allOf")
            && let [Value::Object(reference)] = all.as_slice()
            && reference.get("$ref").is_some_and(Value::is_string)
        {
            let mut merged = reference.clone();
            for (k, v) in node {
                if k != "allOf" {
                    merged.insert(k.clone(), v.clone());
                }
            }
            return self.resolved(&merged);
        }
        match node.get("$ref") {
            Some(Value::String(r)) if r.starts_with(DEFS_PREFIX) => {
                let Some(Value::Object(target)) = self.schemas.and_then(|s| s.get(&r[DEFS_PREFIX.len()..])) else {
                    return Err(unsupported("Form schemas may only use known $defs"));
                };
                let mut out: Map<String, Value> = target.iter().filter(|(k, _)| *k != "title").map(|(k, v)| (k.clone(), v.clone())).collect();
                for (k, v) in node {
                    if k != "$ref" {
                        out.insert(k.clone(), v.clone());
                    }
                }
                Ok(out)
            }
            Some(_) => Err(unsupported("Form schemas may only use local $defs")),
            None => Ok(node.clone()),
        }
    }
}

/// `FormSize.plus`: the running size of a form's encoded parts.
fn plus(used: usize, value: &Value) -> Res<usize> {
    let n = serde_json::to_vec(value).map(|b| b.len()).unwrap_or(usize::MAX);
    if used.saturating_add(n) > MAX_FORM_BYTES {
        return Err(Unsupported { message: format!("A form can't be over {MAX_FORM_BYTES} bytes"), too_large: true });
    }
    Ok(used + n)
}

/// `FormSchema`.
#[derive(Clone)]
pub struct FormSchema {
    pub schema: Value,
    validator: std::sync::Arc<jsonschema::Validator>,
    pub wrapped: bool,
}

impl PartialEq for FormSchema {
    fn eq(&self, other: &Self) -> bool {
        self.schema == other.schema && self.wrapped == other.wrapped
    }
}

impl std::fmt::Debug for FormSchema {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FormSchema").field("schema", &self.schema).field("wrapped", &self.wrapped).finish()
    }
}

fn validator(schema: &Value) -> Res<jsonschema::Validator> {
    jsonschema::options().should_validate_formats(true).build(schema).map_err(|_| unsupported("Invalid form schema"))
}

impl FormSchema {
    /// `FormSchema.of`: an object schema.
    pub fn of(source: &Map<String, Value>) -> Res<Self> {
        if source.get("type").and_then(Value::as_str) != Some("object") {
            return Err(unsupported("A form schema must describe an object"));
        }
        Self::built(form_root(source, &Definitions::of(source))?)
    }

    /// `FormSchema.wrapping`: any schema, a non-object one as the field `response`.
    pub fn wrapping(source: &Map<String, Value>) -> Res<Self> {
        if source.get("type").and_then(Value::as_str) == Some("object") {
            return Self::of(source);
        }
        let mut one = Map::new();
        one.insert(WRAPPED_FIELD.into(), Value::Object(source.clone()));
        let schema = json!({"type": "object", "properties": form_fields(&one, &Definitions::of(source))?, "required": [WRAPPED_FIELD]});
        let mut f = Self::built(schema)?;
        f.wrapped = true;
        Ok(f)
    }

    fn built(schema: Value) -> Res<Self> {
        plus(0, &schema)?;
        check_fields(&schema)?;
        let mut closed = schema.clone();
        if let Value::Object(m) = &mut closed {
            m.insert("additionalProperties".into(), json!(false));
        }
        let v = validator(&closed)?;
        Ok(FormSchema { schema, validator: std::sync::Arc::new(v), wrapped: false })
    }

    fn fields(&self) -> Option<&Map<String, Value>> {
        self.schema.get("properties").and_then(Value::as_object)
    }

    /// `parse`: the answer to the form, or `None` when it does not fit.
    pub fn parse(&self, content: Option<&Map<String, Value>>) -> Option<Map<String, Value>> {
        let content = content?;
        let fields = self.fields();
        let answer: Map<String, Value> = content
            .iter()
            .filter(|(k, v)| !v.is_null() || !fields.is_some_and(|f| f.contains_key(*k)))
            .map(|(k, v)| (k.clone(), each_once(v)))
            .collect();
        let answer_v = Value::Object(answer);
        if !self.validator.is_valid(&answer_v) {
            return None;
        }
        match answer_v {
            Value::Object(m) => Some(m),
            _ => None,
        }
    }

    /// `value`: the resume value of an answer.
    pub fn value(&self, content: &Map<String, Value>) -> Value {
        if self.wrapped { content.get(WRAPPED_FIELD).cloned().unwrap_or(Value::Null) } else { Value::Object(content.clone()) }
    }
}

/// `_each_once`: a list of strings without repeats.
fn each_once(v: &Value) -> Value {
    match v {
        Value::Array(a) if a.iter().all(Value::is_string) => {
            let mut seen = std::collections::HashSet::new();
            Value::Array(a.iter().filter(|x| seen.insert(x.as_str().unwrap_or_default().to_string())).cloned().collect())
        }
        _ => v.clone(),
    }
}

fn check_fields(schema: &Value) -> Res<()> {
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return Err(unsupported("A form schema must be one flat object"));
    };
    for (name, prop) in properties {
        check_field(name, prop)?;
    }
    let ok = match schema.get("required") {
        None => true,
        Some(Value::Array(r)) => r.iter().all(|k| k.as_str().is_some_and(|k| properties.contains_key(k))),
        Some(_) => false,
    };
    if !ok {
        return Err(unsupported("A form can only require its own fields"));
    }
    Ok(())
}

fn check_field(name: &str, prop: &Value) -> Res<()> {
    let Some(p) = prop.as_object().filter(|p| is_form_field(p)) else {
        return Err(unsupported(format!("A form can't ask for field {}", py_repr(name))));
    };
    if let Some(d) = p.get("default")
        && !validator(prop)?.is_valid(d)
    {
        return Err(unsupported(format!("Field {} has an invalid default", py_repr(name))));
    }
    Ok(())
}

fn keys_within(p: &Map<String, Value>, extra: &[&str]) -> bool {
    p.keys().all(|k| ANNOTATIONS.contains(&k.as_str()) || extra.contains(&k.as_str()))
}

fn is_form_field(p: &Map<String, Value>) -> bool {
    let ty = p.get("type").and_then(Value::as_str);
    match ty {
        Some("string") if p.contains_key("oneOf") => keys_within(p, &["type", "oneOf"]) && is_titled_choices(&p["oneOf"]),
        Some("string") if p.contains_key("enum") => {
            let choices = &p["enum"];
            let names = p.get("enumNames").unwrap_or(choices);
            keys_within(p, &["type", "enum", "enumNames"]) && is_named_choice(choices, names)
        }
        Some("string") => keys_within(p, &["type", "minLength", "maxLength", "format"]) && has_form_format(p),
        Some("number" | "integer") => keys_within(p, &["type", "minimum", "maximum"]),
        Some("boolean") => keys_within(p, &["type"]),
        Some("array") if p.contains_key("items") => keys_within(p, &["type", "items", "minItems", "maxItems"]) && is_multi_select(&p["items"]),
        _ => false,
    }
}

fn has_form_format(p: &Map<String, Value>) -> bool {
    match p.get("format") {
        None => true,
        Some(Value::String(f)) => STRING_FORMATS.contains(&f.as_str()),
        Some(_) => false,
    }
}

fn is_named_choice(choices: &Value, names: &Value) -> bool {
    match (choices, names) {
        (Value::Array(c), Value::Array(n)) => is_string_enum(choices) && n.len() == c.len() && n.iter().all(Value::is_string),
        _ => false,
    }
}

fn is_multi_select(items: &Value) -> bool {
    let Some(m) = items.as_object() else { return false };
    if m.len() == 2 && m.get("type").and_then(Value::as_str) == Some("string") && m.contains_key("enum") {
        return is_string_enum(&m["enum"]);
    }
    if m.len() == 1 && m.contains_key("anyOf") {
        return is_titled_choices(&m["anyOf"]);
    }
    false
}

fn is_string_enum(values: &Value) -> bool {
    let Some(a) = values.as_array() else { return false };
    let mut seen = std::collections::HashSet::new();
    !a.is_empty() && a.iter().all(|v| v.as_str().is_some_and(|s| seen.insert(s)))
}

fn is_titled_choices(choices: &Value) -> bool {
    let Some(a) = choices.as_array() else { return false };
    let consts: Vec<Value> = a
        .iter()
        .filter_map(Value::as_object)
        .filter(|c| c.len() == 2 && c.contains_key("const") && c.get("title").is_some_and(Value::is_string))
        .map(|c| c["const"].clone())
        .collect();
    consts.len() == a.len() && is_string_enum(&Value::Array(consts))
}

fn form_root(schema: &Map<String, Value>, defs: &Definitions) -> Res<Value> {
    let properties = schema.get("properties").and_then(Value::as_object);
    let extra = schema.keys().any(|k| !ROOT_KEYS.contains(&k.as_str()) && !DROPPED_ROOT_KEYS.contains(&k.as_str()));
    let Some(properties) = properties.filter(|_| !extra && !schema.get("additionalProperties").is_some_and(truthy)) else {
        return Err(unsupported("A form schema must be one flat object"));
    };
    if properties.is_empty() || properties.len() > MAX_FORM_FIELDS {
        return Err(unsupported(format!("A form needs 1 to {MAX_FORM_FIELDS} fields")));
    }
    let mut out = Map::new();
    for (k, v) in schema {
        if ROOT_KEYS.contains(&k.as_str()) {
            out.insert(k.clone(), v.clone());
        }
    }
    out.insert("properties".into(), form_fields(properties, defs)?);
    Ok(Value::Object(out))
}

fn form_fields(properties: &Map<String, Value>, defs: &Definitions) -> Res<Value> {
    let mut fields = Map::new();
    let mut size = 0;
    for (name, prop) in properties {
        let f = form_field(prop, defs)?;
        let mut one = Map::new();
        one.insert(name.clone(), f.clone());
        size = plus(size, &Value::Object(one))?;
        fields.insert(name.clone(), f);
    }
    Ok(Value::Object(fields))
}

fn form_field(prop: &Value, defs: &Definitions) -> Res<Value> {
    let Some(p) = prop.as_object() else { return Ok(prop.clone()) };
    let mut kept: Map<String, Value> =
        without_null(&defs.resolved(p)?, defs)?.into_iter().filter(|(k, _)| !DROPPED_KEYS.contains(&k.as_str()) && !k.starts_with("x-")).collect();
    if kept.get("default").is_some_and(Value::is_null) {
        kept.shift_remove("default");
    }
    if let Some(Value::String(c)) = kept.get("const").cloned() {
        kept.shift_remove("const");
        kept.insert("type".into(), json!("string"));
        kept.insert("enum".into(), json!([c]));
    }
    if kept.get("type").and_then(Value::as_str) == Some("array")
        && let Some(Value::Object(items)) = kept.get("items").cloned()
    {
        kept.shift_remove("uniqueItems");
        kept.insert("items".into(), multi_select_items(defs.resolved(&items)?));
    }
    Ok(Value::Object(kept))
}

fn without_null(prop: &Map<String, Value>, defs: &Definitions) -> Res<Map<String, Value>> {
    let null = json!({"type": "null"});
    for union in ["anyOf", "oneOf"] {
        if let Some(Value::Array(options)) = prop.get(union)
            && options.contains(&null)
        {
            let rest: Vec<&Value> = options.iter().filter(|o| **o != null).collect();
            return match rest.as_slice() {
                [Value::Object(only)] => {
                    let mut out = defs.resolved(only)?;
                    for (k, v) in prop {
                        if k != union {
                            out.insert(k.clone(), v.clone());
                        }
                    }
                    Ok(out)
                }
                _ => Err(unsupported("A form field can't mix several types")),
            };
        }
    }
    if let Some(Value::Array(kinds)) = prop.get("type")
        && kinds.contains(&json!("null"))
    {
        let rest: Vec<&Value> = kinds.iter().filter(|k| k.as_str() != Some("null")).collect();
        if rest.len() != 1 {
            return Err(unsupported("A form field can't mix several types"));
        }
        let mut out = prop.clone();
        out.insert("type".into(), rest[0].clone());
        return Ok(out);
    }
    Ok(prop.clone())
}

fn multi_select_items(items: Map<String, Value>) -> Value {
    if let Some(e) = items.get("enum") {
        return json!({"type": "string", "enum": e});
    }
    if let Some(a) = items.get("anyOf") {
        return json!({"anyOf": a});
    }
    Value::Object(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    #[test]
    fn wraps_and_parses() {
        let f = FormSchema::wrapping(&obj(json!({"type": "string"}))).unwrap();
        assert_eq!(f.schema, json!({"type": "object", "properties": {"response": {"type": "string"}}, "required": ["response"]}));
        assert!(f.wrapped);
        assert_eq!(f.parse(Some(&obj(json!({"response": "x"})))).map(|c| f.value(&c)), Some(json!("x")));
        assert!(f.parse(Some(&obj(json!({"response": 5})))).is_none());
        assert!(f.parse(Some(&obj(json!({"response": "x", "y": "z"})))).is_none());
    }

    #[test]
    fn simplifies_fields() {
        let f = FormSchema::of(&obj(json!({"type": "object", "title": "T", "$defs": {"C": {"title": "C", "type": "string", "enum": ["a", "b"]}},
            "properties": {"c": {"$ref": "#/$defs/C"}, "n": {"anyOf": [{"type": "integer"}, {"type": "null"}], "default": null},
            "k": {"const": "x", "x-ui": 1}, "t": {"type": "array", "items": {"type": "string", "enum": ["a"]}, "uniqueItems": true}}})))
        .unwrap();
        assert_eq!(
            f.schema,
            json!({"type": "object", "properties": {"c": {"type": "string", "enum": ["a", "b"]}, "n": {"type": "integer"},
                "k": {"type": "string", "enum": ["x"]}, "t": {"type": "array", "items": {"type": "string", "enum": ["a"]}}}})
        );
        assert_eq!(FormSchema::of(&obj(json!({"type": "object", "properties": {"o": {"type": "object"}}}))).unwrap_err().message, "A form can't ask for field 'o'");
        assert_eq!(FormSchema::of(&obj(json!({"type": "object", "properties": {}}))).unwrap_err().message, "A form needs 1 to 100 fields");
        assert_eq!(FormSchema::of(&obj(json!({"type": "object", "properties": {"a": {"$ref": "http://x"}}}))).unwrap_err().message, "Form schemas may only use local $defs");
    }
}
