//! Local Neo4j MERGE for Blue Cell detections. Occupied KG modules stay read-only.

use neo4rs::{BoltType, ConfigBuilder, Graph, query};
use serde_json::{Map, Value};

use crate::reporting::kg::{Edge, KnowledgeGraph, Node};

pub fn neo4j_missing_vars() -> Vec<&'static str> {
    let mut missing = Vec::new();
    for key in [
        "DECEPTICON_NEO4J_URI",
        "DECEPTICON_NEO4J_USER",
        "DECEPTICON_NEO4J_PASSWORD",
    ] {
        let empty = std::env::var(key)
            .ok()
            .map(|value| value.trim().is_empty())
            .unwrap_or(true);
        if empty {
            missing.push(key);
        }
    }
    missing
}

pub async fn persist_scan(engagement: &str, graph: &KnowledgeGraph) -> Result<(), String> {
    let missing = neo4j_missing_vars();
    if !missing.is_empty() {
        return Err(format!(
            "KGStore missing required env vars: {}",
            missing.join(", ")
        ));
    }
    let client = connect().await?;
    let now = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
    for node in graph.nodes.values() {
        if matches!(node.kind.as_str(), "DetectionFired" | "DefenseAction") {
            merge_node(&client, engagement, node, now).await?;
        }
    }
    for edge in graph.edges.values() {
        if matches!(edge.kind.as_str(), "USES_RULE" | "DETECTED") {
            merge_edge(&client, engagement, graph, edge, now).await?;
        }
    }
    Ok(())
}

async fn connect() -> Result<Graph, String> {
    let uri = env_trim("DECEPTICON_NEO4J_URI");
    let user = env_trim("DECEPTICON_NEO4J_USER");
    let password = env_trim("DECEPTICON_NEO4J_PASSWORD");
    let database = {
        let value = env_trim("DECEPTICON_NEO4J_DATABASE");
        if value.is_empty() {
            "neo4j".into()
        } else {
            value
        }
    };
    let built = ConfigBuilder::default()
        .uri(uri)
        .user(user)
        .password(password)
        .db(database)
        .build()
        .map_err(|error| error.to_string())?;
    Graph::connect(built)
        .await
        .map_err(|error| format!("Neo4j connection failed: {error}"))
}

fn env_trim(key: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_owned())
        .unwrap_or_default()
}

async fn merge_node(graph: &Graph, engagement: &str, node: &Node, now: f64) -> Result<(), String> {
    if !safe_label(&node.kind) {
        return Err(format!("unsupported node kind {}", node.kind));
    }
    let key = node
        .props
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{} is missing key", node.kind))?;
    let mut props = flatten_props(&node.props);
    props.remove("key");
    let cypher = format!(
        "MERGE (n:{} {{key: $key, engagement: $engagement}}) \
         ON CREATE SET n.firstseen = $now \
         SET n.label = $label, n.lastupdated = $now, n.created_by = $created_by, \
             n.source_episode_id = $episode, n += $props, n._legacy_id = $id",
        node.kind
    );
    run(
        graph,
        query(&cypher)
            .param("key", key)
            .param("engagement", engagement)
            .param("now", now)
            .param("label", node.label.as_str())
            .param("created_by", "blue_cell_scan")
            .param("episode", "blue_cell_scan")
            .param("props", bolt_map(&props)?)
            .param("id", node.id.as_str()),
    )
    .await
}

async fn merge_edge(
    client: &Graph,
    engagement: &str,
    graph: &KnowledgeGraph,
    edge: &Edge,
    now: f64,
) -> Result<(), String> {
    if !safe_label(&edge.kind) {
        return Err(format!("unsupported edge kind {}", edge.kind));
    }
    let src = graph
        .nodes
        .get(&edge.src)
        .ok_or_else(|| format!("missing source {}", edge.src))?;
    let dst = graph
        .nodes
        .get(&edge.dst)
        .ok_or_else(|| format!("missing destination {}", edge.dst))?;
    let src_key = src
        .props
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| "source missing key".to_owned())?;
    let dst_key = dst
        .props
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| "destination missing key".to_owned())?;
    let cypher = format!(
        "MATCH (s:{} {{key: $src_key, engagement: $engagement}}) \
         MATCH (d:{} {{key: $dst_key, engagement: $engagement}}) \
         MERGE (s)-[r:{} {{key: $edge_key, engagement: $engagement}}]->(d) \
         ON CREATE SET r.firstseen = $now, r.created_by = $created_by, r.source_episode_id = $episode \
         SET r.lastupdated = $now, r.weight = $weight",
        src.kind, dst.kind, edge.kind
    );
    run(
        client,
        query(&cypher)
            .param("src_key", src_key)
            .param("dst_key", dst_key)
            .param("engagement", engagement)
            .param("edge_key", edge.id.as_str())
            .param("now", now)
            .param("created_by", "blue_cell_scan")
            .param("episode", "blue_cell_scan")
            .param("weight", edge.weight),
    )
    .await
}

async fn run(graph: &Graph, statement: neo4rs::Query) -> Result<(), String> {
    let mut stream = graph
        .execute(statement)
        .await
        .map_err(|error| error.to_string())?;
    while stream
        .next()
        .await
        .map_err(|error| error.to_string())?
        .is_some()
    {}
    Ok(())
}

fn bolt_map(props: &Map<String, Value>) -> Result<BoltType, String> {
    BoltType::try_from(Value::Object(props.clone())).map_err(|error| error.to_string())
}

fn flatten_props(raw: &Map<String, Value>) -> Map<String, Value> {
    raw.iter()
        .map(|(key, value)| {
            let flattened = match value {
                Value::Array(items) if items.iter().all(primitive) => value.clone(),
                Value::Array(_) | Value::Object(_) => Value::String(value.to_string()),
                _ => value.clone(),
            };
            (key.clone(), flattened)
        })
        .collect()
}

fn primitive(value: &Value) -> bool {
    matches!(
        value,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)
    )
}

fn safe_label(label: &str) -> bool {
    !label.is_empty()
        && label
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}
