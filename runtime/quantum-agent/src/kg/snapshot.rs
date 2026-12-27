//! A comparable copy of one engagement graph.
//!
//! Ports `KGStore.snapshot` and the snapshot id of `runtime/cart.py`.

use indexmap::IndexMap;
use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::store::KgClient;
use crate::python_json::{dumps_ascii, loads};
use crate::python_tool::{list, now_seconds, truthy};
use crate::python_value::text;

const NODES: &str = "MATCH (n) WHERE n.engagement = $engagement \
RETURN labels(n) AS labels, n.label AS label, n.key AS key,        \
coalesce(n.props_json, '{}') AS props_json";

const EDGES: &str = "MATCH (s)-[r]->(d) \
WHERE s.engagement = $engagement AND d.engagement = $engagement   \
AND r.engagement = $engagement \
RETURN s.key AS src_key, d.key AS dst_key, type(r) AS kind,        \
labels(s) AS src_labels, labels(d) AS dst_labels,        \
s.label AS src_label, d.label AS dst_label,        \
coalesce(r.props_json, '{}') AS props_json";

/// What identifies a node across snapshots: its lower-case kind and its label.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SnapshotNodeKey {
    pub kind: String,
    pub label: String,
}

/// An edge between two nodes with its lower-case kind.
pub type SnapshotEdgeKey = (SnapshotNodeKey, SnapshotNodeKey, String);

#[derive(Clone, Debug)]
pub struct EngagementSnapshot {
    pub snapshot_id: String,
    pub captured_at: f64,
    pub nodes: IndexMap<SnapshotNodeKey, Map<String, Value>>,
    pub edges: IndexMap<SnapshotEdgeKey, Map<String, Value>>,
}

/// Python `str(record[name] or "")`.
fn text_of(row: &Value, name: &str) -> String {
    let value = Some(&row[name]).filter(|value| truthy(value));
    value.map(text).unwrap_or_default()
}

fn stored_props(row: &Value) -> Map<String, Value> {
    match row["props_json"].as_str().map(loads) {
        Some(Ok(Value::Object(props))) => props,
        _ => Map::new(),
    }
}

fn snapshot_id(
    nodes: &IndexMap<SnapshotNodeKey, Map<String, Value>>,
    edges: &IndexMap<SnapshotEdgeKey, Map<String, Value>>,
) -> String {
    let mut nodes: Vec<_> = nodes.keys().collect();
    nodes.sort();
    let mut edges: Vec<_> = edges.keys().collect();
    edges.sort();
    let nodes = nodes.iter().map(|node| json!([node.kind, node.label]));
    let edges = edges
        .iter()
        .map(|(src, dst, kind)| json!([src.kind, src.label, dst.kind, dst.label, kind]));
    let payload = json!({
        "edges": edges.collect::<Vec<_>>(),
        "nodes": nodes.collect::<Vec<_>>(),
    });
    format!("sha256:{:x}", Sha256::digest(dumps_ascii(&payload)))
}

impl KgClient {
    /// The nodes and edges of an engagement, with an id made from their names.
    pub async fn snapshot(&self, engagement: &str) -> Result<EngagementSnapshot, Fail> {
        let mut nodes = IndexMap::new();
        let mut by_key = IndexMap::new();
        for row in self.execute_read(NODES, json!({}), engagement).await? {
            let labels = list(Some(&row["labels"]))?;
            let Some(kind) = labels.iter().find(|label| truthy(label)) else {
                continue;
            };
            let node = SnapshotNodeKey {
                kind: text(kind).to_lowercase(),
                label: text_of(&row, "label"),
            };
            let key = text_of(&row, "key");
            if !key.is_empty() {
                by_key.insert(key, node.clone());
            }
            nodes.insert(node, stored_props(&row));
        }
        let mut edges = IndexMap::new();
        for row in self.execute_read(EDGES, json!({}), engagement).await? {
            let end = |name: &str| by_key.get(&text_of(&row, name)).cloned();
            let kind = text_of(&row, "kind").to_lowercase();
            if let (Some(src), Some(dst), false) = (end("src_key"), end("dst_key"), kind.is_empty())
            {
                edges.insert((src, dst, kind), stored_props(&row));
            }
        }
        Ok(EngagementSnapshot {
            snapshot_id: snapshot_id(&nodes, &edges),
            captured_at: now_seconds(),
            nodes,
            edges,
        })
    }
}
