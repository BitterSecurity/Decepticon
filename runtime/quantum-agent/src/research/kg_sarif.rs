//! SARIF reports as vulnerability, code location and source file nodes.

use std::sync::LazyLock;

use indexmap::IndexMap;
use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};

use super::kg_graph::{GraphTool, Step, Store, graph_tool, neo4j_store};
use crate::python_call::Args;
use crate::python_file::{caught, python_path, read_text};
use crate::python_json::{dumps_ascii, loads};
use crate::python_text::prefix;
use crate::python_tool::{object, python_error, truthy, type_name};
use crate::python_value::{
    first_given, float, given, iterate_or_empty, or_null, python_repr, string, text,
};
use crate::reporting::kg::KnowledgeGraph;

static EMPTY: LazyLock<Map<String, Value>> = LazyLock::new(Map::new);

/// Python `(map.get(key) or {})`, about to be read with `.get`.
fn section<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a Map<String, Value>, Fail> {
    given(map, key).map_or(Ok(&*EMPTY), object)
}

fn score_severity(score: f64) -> &'static str {
    if score >= 9.0 {
        "critical"
    } else if score >= 7.0 {
        "high"
    } else if score >= 4.0 {
        "medium"
    } else if score >= 0.1 {
        "low"
    } else {
        "info"
    }
}

fn tag_severity(tag: &Value) -> Option<&'static str> {
    match tag.as_str()?.to_uppercase().as_str() {
        "CRITICAL" => Some("critical"),
        "HIGH" => Some("high"),
        "MEDIUM" => Some("medium"),
        "LOW" => Some("low"),
        "INFO" => Some("info"),
        _ => None,
    }
}

fn level_severity(level: &str) -> &'static str {
    match level {
        "none" | "note" => "info",
        "error" => "high",
        _ => "medium",
    }
}

/// Severity from the security score, then the rule's tags, then the level.
fn severity(
    result: &Map<String, Value>,
    rule_props: &Map<String, Value>,
) -> Result<&'static str, Fail> {
    const SCORE: &str = "security-severity";
    let score = match given(section(result, "properties")?, SCORE) {
        Some(score) => Some(score),
        None => rule_props.get(SCORE),
    };
    if let Some(score) = score.and_then(float) {
        return Ok(score_severity(score));
    }
    let tags = iterate_or_empty(given(rule_props, "tags"))?;
    if let Some(severity) = tags.iter().find_map(tag_severity) {
        return Ok(severity);
    }
    let Some(level) = given(result, "level") else {
        return Ok("medium");
    };
    Ok(level_severity(&string(level, "lower")?.to_lowercase()))
}

/// Rules by id. Python uses the id as a dict key, so lists and maps fail.
#[derive(Default)]
struct Rules(IndexMap<String, Map<String, Value>>);

fn rule_key(id: &Value) -> Result<String, Fail> {
    match id {
        Value::Array(_) | Value::Object(_) => Err(python_error(
            "TypeError",
            format!("unhashable type: '{}'", type_name(id)),
        )),
        other => Ok(dumps_ascii(other)),
    }
}

impl Rules {
    fn read(tool: &Map<String, Value>) -> Result<Self, Fail> {
        let mut rules = Self::default();
        for rule in iterate_or_empty(given(section(tool, "driver")?, "rules"))? {
            rules.add(&rule, true)?;
        }
        for extension in iterate_or_empty(given(tool, "extensions"))? {
            for rule in iterate_or_empty(given(object(&extension)?, "rules"))? {
                rules.add(&rule, false)?;
            }
        }
        Ok(rules)
    }

    fn add(&mut self, rule: &Value, replace: bool) -> Result<(), Fail> {
        let rule = object(rule)?;
        let Some(id) = given(rule, "id") else {
            return Ok(());
        };
        let key = rule_key(id)?;
        if replace || !self.0.contains_key(&key) {
            self.0.insert(key, rule.clone());
        }
        Ok(())
    }
}

struct Location {
    uri: Value,
    start: Value,
    end: Value,
}

/// Python `locations[0]`.
fn first_location(locations: &Value) -> Result<&Value, Fail> {
    match locations {
        Value::Array(items) => Ok(&items[0]),
        Value::Object(_) => Err(python_error("KeyError", "0")),
        Value::String(_) => Err(python_error(
            "AttributeError",
            "'str' object has no attribute 'get'",
        )),
        other => Err(python_error(
            "TypeError",
            format!("'{}' object is not subscriptable", type_name(other)),
        )),
    }
}

impl Location {
    fn read(result: &Map<String, Value>) -> Result<Self, Fail> {
        let Some(locations) = given(result, "locations") else {
            return Ok(Self {
                uri: Value::Null,
                start: Value::Null,
                end: Value::Null,
            });
        };
        let physical = section(object(first_location(locations)?)?, "physicalLocation")?;
        let uri = or_null(section(physical, "artifactLocation")?.get("uri"));
        let region = section(physical, "region")?;
        let start = or_null(region.get("startLine"));
        let end = given(region, "endLine").unwrap_or(&start).clone();
        Ok(Self { uri, start, end })
    }

    /// Adds the code location and its file, and points the vulnerability at it.
    fn add(&self, graph: &mut KnowledgeGraph, vuln: &str) -> Result<(), Fail> {
        if !truthy(&self.uri) {
            return Ok(());
        }
        let Some(uri) = self.uri.as_str() else {
            return Err(python_error(
                "ValidationError",
                format!(
                    "1 validation error for Node\nlabel\n  Input should be a valid string [type=string_type, input_value={}, input_type={}]",
                    python_repr(&self.uri),
                    type_name(&self.uri)
                ),
            ));
        };
        let start = text(&self.start);
        let label = if truthy(&self.start) {
            format!("{uri}:{start}")
        } else {
            uri.to_owned()
        };
        let props = json!({"file": uri, "start_line": self.start, "end_line": self.end});
        let location = graph.put("CodeLocation", &label, &format!("{uri}::{start}"), props);
        graph.link(vuln, &location, "DEFINED_IN", 1.0);
        let file = graph.put("SourceFile", uri, uri, json!({}));
        graph.link(&location, &file, "DEFINED_IN", 1.0);
        Ok(())
    }
}

fn message(result: &Map<String, Value>) -> Value {
    match result.get("message") {
        Some(Value::Object(message)) => first_given(message, &["text", "markdown"])
            .cloned()
            .unwrap_or_else(|| json!("")),
        Some(message @ Value::String(_)) => message.clone(),
        _ => json!(""),
    }
}

/// Python `f"{message[:80]}"`.
fn message_start(message: &Value) -> Result<String, Fail> {
    match message {
        Value::String(text) => Ok(prefix(text, 80).into()),
        Value::Array(items) => {
            let start = items.iter().take(80).cloned().collect();
            Ok(python_repr(&Value::Array(start)))
        }
        Value::Object(_) => Err(python_error("KeyError", "slice(None, 80, None)")),
        other => Err(python_error(
            "TypeError",
            format!("'{}' object is not subscriptable", type_name(other)),
        )),
    }
}

/// CWE ids from tags such as `cwe:CWE-89`.
fn cwes(tags: &[Value]) -> Vec<String> {
    tags.iter()
        .filter_map(Value::as_str)
        .filter(|tag| tag.to_lowercase().starts_with("cwe:"))
        .map(|tag| tag.replace("cwe:", "").to_uppercase())
        .collect()
}

fn add_rule_props(props: &mut Value, rule: &Map<String, Value>) -> Result<(), Fail> {
    for (source, name) in [
        ("shortDescription", "short_description"),
        ("fullDescription", "description"),
        ("help", "help"),
    ] {
        if let Some(text) = given(section(rule, source)?, "text") {
            props[name] = text.clone();
        }
    }
    let Some(tags) = given(section(rule, "properties")?, "tags") else {
        return Ok(());
    };
    props["tags"] = tags.clone();
    let cwes = cwes(&iterate_or_empty(Some(tags))?);
    if !cwes.is_empty() {
        props["cwe"] = json!(cwes);
    }
    Ok(())
}

fn add_result(
    graph: &mut KnowledgeGraph,
    scanner: &Value,
    rules: &Rules,
    result: &Value,
) -> Result<(), Fail> {
    let result = object(result)?;
    let rule_id = given(result, "ruleId")
        .cloned()
        .unwrap_or_else(|| json!("unknown-rule"));
    let rule = rules.0.get(&rule_key(&rule_id)?);
    let rule_props = match rule {
        Some(rule) => section(rule, "properties")?,
        None => &*EMPTY,
    };
    let severity = severity(result, rule_props)?;
    let place = Location::read(result)?;
    let message = message(result);
    let origin = (text(scanner), text(&rule_id));
    let key = format!(
        "{}::{}::{}::{}",
        origin.0,
        origin.1,
        text(&place.uri),
        text(&place.start)
    );
    let label = format!("[{}:{}] {}", origin.0, origin.1, message_start(&message)?);
    let mut props = json!({
        "scanner": scanner,
        "rule_id": rule_id,
        "severity": severity,
        "message": message,
        "file": place.uri,
        "start_line": place.start,
        "end_line": place.end,
    });
    if let Some(rule) = rule {
        add_rule_props(&mut props, rule)?;
    }
    let vuln = graph.put("Vulnerability", &label, &key, props);
    place.add(graph, &vuln)
}

fn ingest(graph: &mut KnowledgeGraph, sarif: &Value, hint: &str) -> Result<usize, Fail> {
    let mut total = 0;
    for run in iterate_or_empty(given(object(sarif)?, "runs"))? {
        let run = object(&run)?;
        let tool = section(run, "tool")?;
        let driver = section(tool, "driver")?;
        let scanner = match given(driver, "name") {
            _ if !hint.is_empty() => json!(hint),
            Some(name) => name.clone(),
            None => json!("unknown"),
        };
        let rules = Rules::read(tool)?;
        for result in iterate_or_empty(given(run, "results"))? {
            add_result(graph, &scanner, &rules, &result)?;
            total += 1;
        }
    }
    Ok(total)
}

/// An unreadable report counts as one without results.
fn ingest_file(graph: &mut KnowledgeGraph, path: &str, hint: &str) -> Result<usize, Fail> {
    match read_text(&python_path(path)).and_then(|text| Ok(loads(&text)?)) {
        Ok(sarif) => ingest(graph, &sarif, hint),
        Err(error) => caught(error, &["JSONDecodeError"]).map(|_| 0),
    }
}

fn step(args: Args) -> Result<Step, Fail> {
    let path = args.required("path")?.to_owned();
    let hint = args.text("scanner_hint", "")?.to_owned();
    Step::change(move |graph| {
        let ingested = ingest_file(graph, &path, &hint)?;
        Ok(json!({"ingested": ingested, "stats": graph.ordered_stats()}))
    })
}

fn tools_with_store(store: &Store) -> Vec<ToolRef> {
    vec![graph_tool(
        store,
        GraphTool {
            name: "kg_ingest_sarif",
            description: r"Ingest a SARIF report (semgrep, bandit, gitleaks, trivy, codeql) into the graph.

WHEN TO USE: After running any SARIF-emitting scanner. Lifts every
``result`` in the file into a Vulnerability node linked to its
CodeLocation and File, so the chain planner can reason about
source-level bugs.

EXAMPLES:
    semgrep --sarif --config=auto /workspace/src > /workspace/semgrep.sarif
    bandit -r /workspace/src -f sarif -o /workspace/bandit.sarif
    gitleaks detect --source /workspace/src --report-format sarif --report-path /workspace/gitleaks.sarif

Args:
    path: Absolute path to the SARIF file (must be inside the sandbox
        workspace or host bind mount).
    scanner_hint: Override the scanner name. Useful when the SARIF
        driver name is anonymised or mislabeled.

Returns:
    JSON with the ingested result count and updated graph stats.",
            parameters: &[("path", None), ("scanner_hint", Some(json!("")))],
            degrades: true,
            prepare: step,
        },
    )]
}

/// The SARIF ingester on the engagement graph. No role registers it.
pub fn tools() -> Vec<ToolRef> {
    tools_with_store(&neo4j_store())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::kg_graph::tests::{assert_replays, assert_runs_in_graph};

    #[tokio::test]
    async fn sarif_ingest_matches_recorded_python_calls() {
        assert_replays("kg_sarif", tools_with_store).await;
        assert_runs_in_graph("kg_sarif", tools_with_store).await;
    }
}
