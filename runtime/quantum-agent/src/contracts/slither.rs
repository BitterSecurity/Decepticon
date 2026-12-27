//! Slither `--json` output to engagement-scoped graph observations.
//!
//! Each finding becomes one `Vulnerability` node keyed by Slither's stable id,
//! with an `AFFECTS` edge to every element it names.

use indexmap::IndexMap;
use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};

use crate::python_json::{dumps_ascii, loads};
use crate::python_text::splitlines;
use crate::python_tool::{python_error, strip, truthy};
use crate::python_value::{python_repr_str, string, text, value_prefix};
use crate::research::kg_graph::{CONFIG_ERROR, UNAVAILABLE_ERROR};
use crate::research::kg_record::{CONNECT_FAILED, IngestWriter, MISSING_ENV};

const PROVENANCE: &str = "slither_ingest";

type Object = Map<String, Value>;

fn severity(impact: &str) -> &'static str {
    match impact {
        "High" => "high",
        "Low" => "low",
        "Informational" | "Optimization" => "info",
        _ => "medium",
    }
}

fn node_kind(element_type: &str) -> &'static str {
    match element_type {
        "contract" => "Contract",
        "function" | "modifier" => "Function",
        "variable" => "StateVar",
        "pragma" => "Pragma",
        "event" => "Event",
        "custom_error" => "CustomError",
        "enum" => "Enum",
        "struct" => "Struct",
        "file" => "SourceFile",
        _ => "CodeLocation",
    }
}

#[derive(Default)]
struct Observations {
    by_key: IndexMap<String, Value>,
    findings: usize,
}

impl Observations {
    /// Adds a node, or merges non-null properties into the one with this key.
    fn upsert(&mut self, kind: &str, key: &str, label: &str, props: Value) {
        let node = self.by_key.entry(key.to_owned()).or_insert_with(
            || json!({"kind": kind, "key": key, "label": label, "props": {}, "edges_out": []}),
        );
        if let Value::Object(props) = props {
            for (name, value) in props {
                if !value.is_null() {
                    node["props"][name] = flattened(value);
                }
            }
        }
        if node["label"] == "" {
            node["label"] = json!(label);
        }
    }

    fn edge(&mut self, from: &str, to: &str, kind: &str, props: Value) {
        if let Some(Value::Array(edges)) = self
            .by_key
            .get_mut(from)
            .and_then(|node| node.get_mut("edges_out"))
        {
            edges.push(json!({"to_key": to, "kind": kind, "weight": 1.0, "props": props}));
        }
    }
}

/// Neo4j stores scalars and lists of scalars; the rest becomes Python JSON text.
fn flattened(value: Value) -> Value {
    let scalar = |value: &Value| !(value.is_null() || value.is_array() || value.is_object());
    match &value {
        Value::Array(items) if items.iter().all(scalar) => value,
        Value::Array(_) | Value::Object(_) => Value::String(dumps_ascii(&value)),
        _ => value,
    }
}

fn file_key(filename: &str) -> String {
    format!("slither::file::{filename}")
}

fn element_key(kind: &str, filename: &str, name: &str, start: &Value) -> String {
    format!("slither::el::{kind}::{filename}::{name}::{}", text(start))
}

fn field<'a>(map: &'a Object, key: &str) -> &'a Value {
    map.get(key).unwrap_or(&Value::Null)
}

fn text_field<'a>(map: &'a Object, key: &str) -> Option<&'a str> {
    field(map, key).as_str()
}

/// Python `map.get(key) or default`.
fn given(map: &Object, key: &str, default: &str) -> Value {
    map.get(key)
        .filter(|value| truthy(value))
        .cloned()
        .unwrap_or_else(|| json!(default))
}

/// The contract that owns `element`, found through nested parents.
fn parent_contract(element: &Object) -> Option<&str> {
    let mut item = element;
    loop {
        item = field(item, "type_specific_fields")
            .as_object()
            .and_then(|fields| field(fields, "parent").as_object())?;
        if field(item, "type") == "contract" {
            return text_field(item, "name");
        }
    }
}

struct Element<'a> {
    kind: &'a str,
    name: &'a str,
    filename: &'a str,
    contract: Option<&'a str>,
    fields: &'a Object,
    source: &'a Object,
}

impl<'a> Element<'a> {
    fn parse(element: &'a Object, empty: &'a Object) -> Option<Self> {
        let source = field(element, "source_mapping")
            .as_object()
            .unwrap_or(empty);
        // The absolute path comes last because it shows the host's layout.
        let filename = [
            "filename_relative",
            "filename_short",
            "filename_used",
            "filename_absolute",
        ]
        .iter()
        .map(|key| field(source, key))
        .find(|value| truthy(value))
        .and_then(Value::as_str)
        .unwrap_or("");
        Some(Self {
            kind: text_field(element, "type")?,
            name: text_field(element, "name").unwrap_or(""),
            filename,
            contract: parent_contract(element),
            fields: field(element, "type_specific_fields")
                .as_object()
                .unwrap_or(empty),
            source,
        })
    }

    /// The element's node key, label and properties.
    fn node(&self) -> (String, String, Value) {
        if self.kind == "file" {
            return (
                file_key(self.filename),
                self.filename.into(),
                json!({"element_type": self.kind, "path": self.filename}),
            );
        }
        let start = field(self.source, "start");
        let signature = text_field(self.fields, "signature");
        let label = match signature {
            Some(signature) if !signature.is_empty() => signature.into(),
            _ if !self.name.is_empty() => format!("{}:{}", self.kind, self.name),
            _ => self.kind.into(),
        };
        let lines = field(self.source, "lines")
            .as_array()
            .filter(|lines| !lines.is_empty());
        let some = |text: &'a str| Some(text).filter(|text| !text.is_empty());
        let props = json!({
            "element_type": self.kind,
            "name": some(self.name),
            "signature": signature,
            "directive": text_field(self.fields, "directive"),
            "filename": some(self.filename),
            "parent_contract": self.contract,
            "lines": lines,
            "first_line": lines.map(|lines| &lines[0]),
            "src_start": start,
            "src_length": field(self.source, "length"),
        });
        let key = element_key(self.kind, self.filename, self.name, start);
        (key, label, props)
    }

    fn record(&self, observations: &mut Observations, vulnerability: &str) {
        if self.kind == "file" && self.filename.is_empty() {
            return;
        }
        let (key, label, props) = self.node();
        observations.upsert(node_kind(self.kind), &key, &label, props);
        let props = json!({"element_type": self.kind});
        observations.edge(vulnerability, &key, "AFFECTS", props);
        if self.kind != "file" && !self.filename.is_empty() {
            let file = file_key(self.filename);
            let props = json!({"path": self.filename, "element_type": "file"});
            observations.upsert("SourceFile", &file, self.filename, props);
            let reason = json!({"reason": "source_file"});
            observations.edge(&key, &file, "DEFINED_IN", reason);
        }
        if !matches!(self.kind, "contract" | "file" | "pragma")
            && let Some(contract) = self.contract.filter(|name| !name.is_empty())
        {
            let owner = element_key("contract", self.filename, contract, &Value::Null);
            let filename = Some(self.filename).filter(|name| !name.is_empty());
            let props = json!({"element_type": "contract", "name": contract, "filename": filename});
            observations.upsert("Contract", &owner, contract, props);
            let reason = json!({"reason": "owning_contract"});
            observations.edge(&key, &owner, "DEFINED_IN", reason);
        }
    }
}

/// Python `str.title()`, except for a few digraphs with their own title form.
fn title(text: &str) -> String {
    let mut out = String::new();
    let mut in_word = false;
    for ch in text.chars() {
        let cased = ch.is_uppercase() || ch.is_lowercase();
        if in_word {
            out.extend(ch.to_lowercase());
        } else {
            let mut upper = ch.to_uppercase();
            out.extend(upper.next());
            out.extend(upper.flat_map(char::to_lowercase));
        }
        in_word = cased;
    }
    out
}

fn finding_label(check: &str, description: &Value) -> Result<String, Fail> {
    let description = string(description, "strip")?;
    if description.is_empty() {
        return Ok(format!("[slither:{check}] {check}"));
    }
    let first = splitlines(strip(description))
        .first()
        .copied()
        .ok_or_else(|| python_error("IndexError", "list index out of range"))?;
    let first: String = first.chars().take(80).collect();
    Ok(format!("[slither:{check}] {first}"))
}

fn record_finding(observations: &mut Observations, finding: &Object) -> Result<(), Fail> {
    let check = given(finding, "check", "unknown");
    let Some(check) = check.as_str() else {
        return Ok(());
    };
    let Some(id) = text_field(finding, "id").filter(|id| !id.is_empty()) else {
        return Err(python_error(
            "ValueError",
            format!(
                "slither finding for check={} is missing the stable 'id' field; upgrade slither to a version that emits per-finding sha3-256 ids (any release since 2020).",
                python_repr_str(check)
            ),
        ));
    };
    let impact = given(finding, "impact", "Medium")
        .as_str()
        .map_or_else(|| "Medium".into(), title);
    let description = given(finding, "description", "");
    let label = finding_label(check, &description)?;
    let extra = field(finding, "additional_fields")
        .as_object()
        .filter(|extra| !extra.is_empty())
        .map(|extra| dumps_ascii(&Value::Object(extra.clone())));
    let key = format!("slither::vuln::{check}::{id}");
    let props = json!({
        "scanner": "slither",
        "rule_id": check,
        "slither_id": id,
        "severity": severity(&impact),
        "impact": impact,
        "confidence": given(finding, "confidence", "Medium"),
        "description": description,
        "markdown": value_prefix(&given(finding, "markdown", ""), 2000)?,
        "first_markdown_element": given(finding, "first_markdown_element", ""),
        "additional_fields": extra,
    });
    observations.upsert("Vulnerability", &key, &label, props);
    observations.findings += 1;
    let empty = Object::new();
    for element in field(finding, "elements").as_array().into_iter().flatten() {
        if let Some(element) = element
            .as_object()
            .and_then(|element| Element::parse(element, &empty))
        {
            element.record(observations, &key);
        }
    }
    Ok(())
}

/// The graph observations for a Slither payload and its finding count. A payload
/// that is not JSON, or a run that failed, gives none.
fn observations(data: &str) -> Result<(Vec<Value>, usize), Fail> {
    let payload = match loads(data) {
        Ok(payload) => payload,
        Err(error) if error.is_decode_error() => return Ok((Vec::new(), 0)),
        Err(error) => return Err(error.into()),
    };
    let mut observations = Observations::default();
    if payload["success"] != false {
        // `upgradeability-check` sits beside `detectors` with another schema.
        for finding in payload["results"]["detectors"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Value::Object(finding) = finding {
                record_finding(&mut observations, finding)?;
            }
        }
    }
    let nodes = observations.by_key.into_values().collect();
    Ok((nodes, observations.findings))
}

/// Writes one Slither payload to the engagement graph in a single batch and
/// returns the number of findings.
pub(crate) async fn ingest_slither_json(
    data: &str,
    engagement: &str,
    writer: &dyn IngestWriter,
) -> Result<usize, Fail> {
    let (observations, findings) = observations(data)?;
    if observations.is_empty() {
        return Ok(0);
    }
    writer
        .record_parsed(&observations, engagement, PROVENANCE, PROVENANCE)
        .await
        .map_err(|message| {
            let kind = if message.starts_with(MISSING_ENV) {
                CONFIG_ERROR
            } else if message.starts_with(CONNECT_FAILED) {
                UNAVAILABLE_ERROR
            } else {
                "RuntimeError"
            };
            python_error(kind, message)
        })?;
    Ok(findings)
}
