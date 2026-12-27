//! Recording nodes and their outgoing edges with fixed provenance.
//!
//! Ports `KGStore.record_observations`. The graph tools of
//! [`crate::research::kg_graph`] save their nodes through the same rows and Cypher.

use indexmap::IndexMap;
use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};

use super::driver::Statement;
use super::store::{KgClient, check_engagement, safe_label, safe_relation};
use crate::python_json::dumps_ascii;
use crate::python_tool::{now_seconds, python_error, truthy};
use crate::python_value::{float, int, python_repr_str, text};

/// Properties a caller cannot set.
const PROVENANCE: [&str; 5] = [
    "engagement",
    "firstseen",
    "lastupdated",
    "created_by",
    "source_episode_id",
];

/// Who wrote a batch, in which engagement and when.
pub(crate) struct Origin<'a> {
    pub engagement: &'a str,
    pub created_by: &'a str,
    pub episode: &'a str,
    pub now: i64,
}

fn primitive(value: &Value) -> bool {
    matches!(value, Value::String(_) | Value::Number(_) | Value::Bool(_))
}

/// Keeps what Neo4j can store and turns nested values into JSON text.
fn flatten(props: Option<&Value>) -> Map<String, Value> {
    let flat = |value: &Value| match value {
        Value::Array(items) if items.iter().all(primitive) => value.clone(),
        Value::Array(_) | Value::Object(_) => Value::String(dumps_ascii(value)),
        _ => value.clone(),
    };
    let props = props.and_then(Value::as_object).into_iter().flatten();
    let mut flat: Map<String, Value> = props
        .map(|(key, value)| (key.clone(), flat(value)))
        .collect();
    for reserved in PROVENANCE {
        flat.shift_remove(reserved);
    }
    flat
}

fn filled(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

/// The checked parameter row of one observed node.
pub(crate) fn node_row(observation: &Map<String, Value>) -> Result<Value, Fail> {
    let kind = safe_label(observation.get("kind").unwrap_or(&json!("")))?;
    let Some(key) = filled(observation.get("key")) else {
        let kind = python_repr_str(&kind);
        return Err(python_error(
            "ValueError",
            format!("observation kind={kind} missing mandatory 'key' (deterministic dedup)"),
        ));
    };
    let label = observation.get("label").filter(|label| truthy(label));
    let label = label.map_or_else(|| key.to_owned(), text);
    let props = flatten(observation.get("props"));
    Ok(json!({"kind": kind, "key": key, "label": label, "props": props}))
}

/// The row of one outgoing edge, or none for an edge without a target.
fn edge_row(src: &Value, edge: &Value) -> Result<Option<Value>, Fail> {
    let Some(edge) = edge.as_object() else {
        return Ok(None);
    };
    let Some(target) = filled(edge.get("to_key")) else {
        return Ok(None);
    };
    let empty = json!("");
    let kind = edge.get("kind").filter(|kind| truthy(kind));
    let kind = safe_relation(kind.unwrap_or(&empty))?;
    // JSON has no NaN or infinity, which Python would send as they are.
    let weight = edge.get("weight").and_then(float);
    let weight = weight.filter(|weight| weight.is_finite()).unwrap_or(1.0);
    let mut props = flatten(edge.get("props"));
    props.shift_remove("weight");
    Ok(Some(json!({
        "src_key": src,
        "dst_key": target,
        "kind": kind,
        "weight": weight,
        "props": props,
    })))
}

fn origin_params(rows: Vec<Value>, origin: &Origin) -> Value {
    json!({
        "rows": rows,
        "engagement": origin.engagement,
        "now": origin.now,
        "created_by": origin.created_by,
        "source_episode_id": origin.episode,
    })
}

pub(crate) fn node_statement(kind: &str, rows: Vec<Value>, origin: &Origin) -> Statement {
    let cypher = format!(
        "UNWIND $rows AS row \
         MERGE (n:{kind} {{key: row.key, engagement: $engagement}}) \
         ON CREATE SET n.firstseen = $now, n._jc = true \
         ON MATCH SET n._jc = false \
         SET n.label = row.label,     \
         n.lastupdated = $now,     \
         n.created_by = $created_by,     \
         n.source_episode_id = $source_episode_id,     \
         n += row.props \
         WITH n, n._jc AS just_created \
         REMOVE n._jc \
         RETURN sum(CASE WHEN just_created THEN 1 ELSE 0 END) AS created,        \
         sum(CASE WHEN just_created THEN 0 ELSE 1 END) AS merged"
    );
    Statement::new(cypher, origin_params(rows, origin))
}

fn edge_statement(kind: &str, rows: Vec<Value>, origin: &Origin) -> Statement {
    let cypher = format!(
        "UNWIND $rows AS row \
         MATCH (s {{key: row.src_key, engagement: $engagement}}) \
         MATCH (d {{key: row.dst_key, engagement: $engagement}}) \
         MERGE (s)-[r:{kind}]->(d) \
         ON CREATE SET r.firstseen = $now, r.engagement = $engagement \
         SET r.lastupdated = $now,     \
         r.engagement = $engagement,     \
         r.created_by = $created_by,     \
         r.source_episode_id = $source_episode_id,     \
         r.weight = row.weight,     \
         r += row.props \
         RETURN count(r) AS written"
    );
    Statement::new(cypher, origin_params(rows, origin))
}

pub(crate) type Rows = IndexMap<String, Vec<Value>>;

/// Groups rows by kind, because Cypher takes no parameter for a label.
pub(crate) fn group(rows: Vec<Value>) -> Rows {
    let mut grouped = Rows::new();
    for row in rows {
        let kind = row["kind"].as_str().unwrap_or_default().to_owned();
        grouped.entry(kind).or_default().push(row);
    }
    grouped
}

fn read_rows(observations: &[&Map<String, Value>]) -> Result<(Rows, Rows), Fail> {
    let (mut nodes, mut edges) = (Vec::new(), Vec::new());
    for observation in observations {
        let node = node_row(observation)?;
        let out = observation.get("edges_out").filter(|out| truthy(out));
        for edge in out.map_or(Ok(Vec::new()), crate::python_value::iterate)? {
            edges.extend(edge_row(&node["key"], &edge)?);
        }
        nodes.push(node);
    }
    Ok((group(nodes), group(edges)))
}

fn check_origin(engagement: &str, created_by: &str, episode: &str) -> Result<(), Fail> {
    check_engagement(engagement)?;
    for (value, message) in [
        (
            created_by,
            "created_by must be a non-empty string (agent role)",
        ),
        (
            episode,
            "source_episode_id must be a non-empty string (tool_call_id)",
        ),
    ] {
        if value.is_empty() {
            return Err(python_error("ValueError", message));
        }
    }
    Ok(())
}

/// Python `sum(int(row[name] or 0) for row in rows)`.
fn total(rows: &[Vec<Value>], name: &str) -> Result<i64, Fail> {
    let counts = rows.iter().flatten().map(|row| &row[name]);
    counts.filter(|count| truthy(count)).map(int).sum()
}

impl KgClient {
    /// Writes nodes and their edges in one transaction.
    pub async fn record_observations(
        &self,
        observations: &[Value],
        engagement: &str,
        created_by: &str,
        source_episode_id: &str,
    ) -> Result<Value, Fail> {
        check_origin(engagement, created_by, source_episode_id)?;
        let observations: Vec<_> = observations.iter().filter_map(Value::as_object).collect();
        if observations.is_empty() {
            let revision = self.revision(engagement).await?;
            return Ok(json!({"created": 0, "merged": 0, "edges": 0, "revision": revision}));
        }
        let origin = Origin {
            engagement,
            created_by,
            episode: source_episode_id,
            now: now_seconds() as i64,
        };
        let (nodes, edges) = read_rows(&observations)?;
        let split = nodes.len();
        let nodes = nodes
            .into_iter()
            .map(|(kind, rows)| node_statement(&kind, rows, &origin));
        let edges = edges
            .into_iter()
            .map(|(kind, rows)| edge_statement(&kind, rows, &origin));
        let written = self
            .transaction(nodes.chain(edges).collect(), engagement)
            .await?;
        let (nodes, edges) = written.split_at(split.min(written.len()));
        Ok(json!({
            "created": total(nodes, "created")?,
            "merged": total(nodes, "merged")?,
            "edges": total(edges, "written")?,
            "revision": format!("rev-{engagement}-{}", origin.now),
        }))
    }
}
