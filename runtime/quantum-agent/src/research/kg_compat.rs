//! OSINT's legacy graph tool contract on the engagement-scoped Neo4j store.
//!
//! The model may choose values, but never supplies Cypher or an engagement.

use std::sync::Arc;

use neo4rs::{BoltType, ConfigBuilder, Graph, Row, query};
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};
use tokio::sync::{Mutex, OnceCell};

use super::kg_candidate::engagement;
use super::kg_record::{
    CANONICAL_EDGE_KINDS, CANONICAL_KINDS, Neo4jObservationStore, flatten_props, legacy_id,
};

const GUIDANCE: &str = "The knowledge-graph backend is not configured for this run (no reachable Neo4j). Do NOT retry kg_* tools — record this observation to a workspace file instead (e.g. write it into your findings / recon notes).";
pub(super) static KG_TOOL_LOCK: Mutex<()> = Mutex::const_new(());
const NODE_RESERVED: &[&str] = &[
    "engagement",
    "label",
    "firstseen",
    "lastupdated",
    "created_by",
    "source_episode_id",
    "_legacy_id",
];

pub(super) fn unavailable(detail: String) -> Value {
    json!({"error":"knowledge_graph_unavailable","detail":detail,"guidance":GUIDANCE})
}

fn required<'a>(args: &'a Map<String, Value>, name: &str) -> Result<&'a str, String> {
    args.get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{name} must be a string"))
}

fn optional<'a>(
    args: &'a Map<String, Value>,
    name: &str,
    default: &'a str,
) -> Result<&'a str, String> {
    match args.get(name) {
        Some(value) => value
            .as_str()
            .ok_or_else(|| format!("{name} must be a string")),
        None => Ok(default),
    }
}

fn python_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Null => "None".into(),
        Value::Array(values) => format!(
            "[{}]",
            values
                .iter()
                .map(python_repr)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(values) => format!(
            "{{{}}}",
            values
                .iter()
                .map(|(key, value)| format!("{}: {}", python_quote(key), python_repr(value)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Number(_) => value.to_string(),
    }
}

fn python_repr(value: &Value) -> String {
    match value {
        Value::String(value) => python_quote(value),
        _ => python_string(value),
    }
}

fn python_quote(value: &str) -> String {
    let quote = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut result = String::from(quote);
    for character in value.chars() {
        match character {
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            character if character == quote => {
                result.push('\\');
                result.push(character);
            }
            character => result.push(character),
        }
    }
    result.push(quote);
    result
}

fn edge_id(src: &str, kind: &str, dst: &str) -> String {
    let digest = Sha1::digest(format!("{src}->{kind}->{dst}::").as_bytes());
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Clone, Debug)]
enum Operation {
    AddNode {
        kind: String,
        label: String,
        key: String,
        id: String,
        props: Map<String, Value>,
    },
    AddEdge {
        src: String,
        dst: String,
        kind: String,
        id: String,
        weight: f64,
    },
    Query {
        kind: String,
        min_severity: String,
        limit: i64,
    },
    Neighbors {
        id: String,
        direction: String,
        edge_kind: String,
    },
    Stats,
}

fn parse(name: &str, args: &Map<String, Value>) -> Result<Result<Operation, Value>, String> {
    let op = match name {
        "kg_add_node" => {
            let kind = required(args, "kind")?;
            if !CANONICAL_KINDS.contains(&kind) {
                return Ok(Err(
                    json!({"error":format!("unknown kind: {kind}"),"valid":CANONICAL_KINDS}),
                ));
            }
            let label = required(args, "label")?.to_owned();
            let raw = optional(args, "props", "{}")?;
            let props: Value = if raw.is_empty() {
                json!({})
            } else {
                serde_json::from_str(raw)
                    .map_err(|error| format!("props must be valid JSON: {error}"))?
            };
            let Value::Object(props) = props else {
                return Err("props must be a JSON object".into());
            };
            let key = props
                .get("key")
                .map(python_string)
                .unwrap_or_else(|| label.clone());
            let id = legacy_id(kind, &key);
            let stored_key = props
                .get("key")
                .filter(|value| python_truthy(value))
                .map(python_string)
                .unwrap_or_else(|| label.clone());
            if stored_key.is_empty() {
                return Err(format!(
                    "observation kind={kind:?} missing mandatory 'key' (deterministic dedup)"
                ));
            }
            Operation::AddNode {
                kind: kind.into(),
                label,
                key: stored_key,
                id,
                props: flatten_props(Some(&Value::Object(props)), false),
            }
        }
        "kg_add_edge" => {
            let src = required(args, "src")?.to_owned();
            let dst = required(args, "dst")?.to_owned();
            let kind = required(args, "kind")?;
            if !CANONICAL_EDGE_KINDS.contains(&kind) {
                return Ok(Err(
                    json!({"error":format!("unknown edge kind: {kind}"),"valid":CANONICAL_EDGE_KINDS}),
                ));
            }
            let weight = match args.get("weight") {
                None => 1.0,
                Some(value) => value.as_f64().ok_or("weight must be a number")?,
            };
            if !weight.is_finite() {
                return Err("weight must be finite".into());
            }
            let id = edge_id(&src, kind, &dst);
            Operation::AddEdge {
                src,
                dst,
                kind: kind.into(),
                id,
                weight,
            }
        }
        "kg_query" => {
            let kind = optional(args, "kind", "")?;
            let min_severity = optional(args, "min_severity", "")?;
            if !min_severity.is_empty()
                && !["info", "low", "medium", "high", "critical"]
                    .contains(&min_severity.to_ascii_lowercase().as_str())
            {
                return Ok(Err(
                    json!({"error":format!("bad severity: {min_severity}")}),
                ));
            }
            if min_severity.is_empty() && !kind.is_empty() && !CANONICAL_KINDS.contains(&kind) {
                return Ok(Err(json!({"error":format!("unknown kind: {kind}")})));
            }
            let limit = args
                .get("limit")
                .map(Value::as_i64)
                .unwrap_or(Some(25))
                .ok_or("limit must be an integer")?;
            Operation::Query {
                kind: kind.into(),
                min_severity: min_severity.to_ascii_lowercase(),
                limit,
            }
        }
        "kg_neighbors" => {
            let id = required(args, "node_id")?.to_owned();
            let direction = optional(args, "direction", "out")?;
            if !["out", "in", "both"].contains(&direction) {
                return Err("direction must be out/in/both".into());
            }
            let edge_kind = optional(args, "edge_kind", "")?;
            Operation::Neighbors {
                id,
                direction: direction.into(),
                edge_kind: edge_kind.into(),
            }
        }
        "kg_stats" => Operation::Stats,
        _ => return Err(format!("unsupported KG tool: {name}")),
    };
    Ok(Ok(op))
}

trait Store: Send + Sync {
    fn execute<'a>(
        &'a self,
        engagement: &'a str,
        operation: &'a Operation,
    ) -> Fut<'a, Result<Value, String>>;
}

#[derive(Default)]
struct Neo4jStore {
    graph: OnceCell<Graph>,
    health_graph: OnceCell<Graph>,
}

impl Neo4jStore {
    async fn graph(&self) -> Result<&Graph, String> {
        self.graph
            .get_or_try_init(|| async {
                let required = |key: &str| {
                    std::env::var(key)
                        .ok()
                        .filter(|value| !value.trim().is_empty())
                        .ok_or_else(|| format!("missing required {key}"))
                };
                let config = ConfigBuilder::default()
                    .uri(required("DECEPTICON_NEO4J_URI")?)
                    .user(required("DECEPTICON_NEO4J_USER")?)
                    .password(required("DECEPTICON_NEO4J_PASSWORD")?)
                    .db(std::env::var("DECEPTICON_NEO4J_DATABASE")
                        .ok()
                        .filter(|value| !value.trim().is_empty())
                        .unwrap_or_else(|| "neo4j".into()))
                    .build()
                    .map_err(|error| error.to_string())?;
                let graph = Graph::connect(config)
                    .await
                    .map_err(|error| format!("Neo4j connection failed: {error}"))?;
                Neo4jObservationStore::from_graph(graph.clone()).await?;
                Ok(graph)
            })
            .await
    }

    async fn health_graph(&self) -> Result<&Graph, String> {
        self.health_graph
            .get_or_try_init(|| async { connect_for_health(health_connect_config()?).await })
            .await
    }
}

async fn connect_for_health(config: ConnectConfig) -> Result<Graph, String> {
    let (uri, user, password, database) = config;
    let built = ConfigBuilder::default()
        .uri(uri.clone())
        .user(user)
        .password(password)
        .db(database)
        .build()
        .map_err(|error| error.to_string())?;
    let graph = Graph::connect(built)
        .await
        .map_err(|error| map_health_connect_error(&uri, &error.to_string()))?;
    graph
        .run(query("RETURN 1"))
        .await
        .map_err(|error| map_health_connect_error(&uri, &error.to_string()))?;
    Ok(graph)
}

/// The number of nodes of an engagement and the time of its last change.
pub(crate) async fn read_scope(
    config: ConnectConfig,
    engagement: &str,
) -> Result<(i64, f64), String> {
    let uri = config.0.clone();
    let map = |error: String| map_health_connect_error(&uri, &error);
    let graph = connect_for_health(config).await?;
    let nodes = health_count(&graph, HEALTH_NODES, engagement).await;
    let revision = health_revision(&graph, engagement).await;
    Ok((nodes.map_err(map)?, revision.map_err(map)?))
}

fn stripped_env(key: &str, default: &str) -> String {
    let value = std::env::var(key).unwrap_or_else(|_| default.to_owned());
    value.trim().to_owned()
}

/// URI, user, password and database.
pub(crate) type ConnectConfig = (String, String, String, String);

pub(crate) fn health_connect_config() -> Result<ConnectConfig, String> {
    connect_config(|name| std::env::var(name).ok())
}

pub(crate) fn connect_config(
    get: impl Fn(&str) -> Option<String>,
) -> Result<ConnectConfig, String> {
    let stripped = |name: &str| get(name).unwrap_or_default().trim().to_owned();
    let uri = stripped("DECEPTICON_NEO4J_URI");
    let user = stripped("DECEPTICON_NEO4J_USER");
    let password = stripped("DECEPTICON_NEO4J_PASSWORD");
    let database = {
        let value = stripped("DECEPTICON_NEO4J_DATABASE");
        if value.is_empty() {
            "neo4j".to_owned()
        } else {
            value
        }
    };
    let mut missing = Vec::new();
    if uri.is_empty() {
        missing.push("DECEPTICON_NEO4J_URI");
    }
    if user.is_empty() {
        missing.push("DECEPTICON_NEO4J_USER");
    }
    if password.is_empty() {
        missing.push("DECEPTICON_NEO4J_PASSWORD");
    }
    if !missing.is_empty() {
        return Err(format!(
            "KGStore missing required env vars: {}",
            missing.join(", ")
        ));
    }
    Ok((uri, user, password, database))
}

fn map_health_connect_error(uri: &str, error: &str) -> String {
    if !(error.contains("Connection refused") || error.contains("os error 111")) {
        return error.to_owned();
    }
    let Ok(parsed) = url::Url::parse(uri) else {
        return error.to_owned();
    };
    let Some(host) = parsed.host_str() else {
        return error.to_owned();
    };
    if host.parse::<std::net::Ipv4Addr>().is_err() {
        return error.to_owned();
    }
    let port = parsed.port().unwrap_or(7687);
    format!(
        "Couldn't connect to {host}:{port} (resolved to ('{host}:{port}',)):\nFailed to establish connection to ResolvedIPv4Address(('{host}', {port})) (reason [Errno 111] Connection refused)"
    )
}

fn health_engagement(state: &Value) -> &str {
    if let Some(name) = state
        .get("engagement_name")
        .and_then(Value::as_str)
        .filter(|label| !label.is_empty())
    {
        return name;
    }
    if let Some(label) = state
        .get("kg_engagement")
        .and_then(Value::as_str)
        .filter(|label| !label.is_empty())
    {
        return label;
    }
    "legacy"
}

async fn rows(graph: &Graph, statement: neo4rs::Query) -> Result<Vec<Row>, String> {
    let mut stream = graph
        .execute(statement)
        .await
        .map_err(|error| error.to_string())?;
    let mut result = Vec::new();
    while let Some(row) = stream.next().await.map_err(|error| error.to_string())? {
        result.push(row);
    }
    Ok(result)
}

async fn one(graph: &Graph, statement: neo4rs::Query) -> Result<Row, String> {
    rows(graph, statement)
        .await?
        .into_iter()
        .next()
        .ok_or("KG query returned no row".into())
}

fn field<T: serde::de::DeserializeOwned>(row: &Row, key: &str) -> Result<T, String> {
    row.get(key).map_err(|error| format!("KG {key}: {error}"))
}

async fn stats(graph: &Graph, engagement: &str) -> Result<Value, String> {
    let mut value = json!({"nodes":0,"edges":0});
    for row in rows(graph, query("MATCH (n) WHERE n.engagement = $engagement RETURN head(labels(n)) AS kind, count(n) AS count")
        .param("engagement", engagement)).await? {
        let kind: String = field(&row, "kind")?;
        let count: i64 = field(&row, "count")?;
        value["nodes"] = json!(value["nodes"].as_i64().unwrap_or(0) + count);
        value[format!("node.{kind}")] = json!(count);
    }
    for row in rows(graph, query("MATCH (s)-[r]->(d) WHERE s.engagement = $engagement AND r.engagement = $engagement AND d.engagement = $engagement RETURN type(r) AS kind, count(r) AS count")
        .param("engagement", engagement)).await? {
        let kind: String = field(&row, "kind")?;
        let count: i64 = field(&row, "count")?;
        value["edges"] = json!(value["edges"].as_i64().unwrap_or(0) + count);
        value[format!("edge.{kind}")] = json!(count);
    }
    Ok(value)
}

fn node_props(row: &Row) -> Result<Value, String> {
    let mut props: Value = field(row, "props")?;
    let map = props
        .as_object_mut()
        .ok_or("KG node properties were not an object")?;
    for name in NODE_RESERVED {
        map.remove(*name);
    }
    Ok(props)
}

fn edge_weight(row: &Row) -> Result<f64, String> {
    let value: Value = field(row, "weight")?;
    value
        .as_f64()
        .map(python_loaded_weight)
        .ok_or_else(|| "KG edge weight was not numeric".into())
}

fn python_loaded_weight(weight: f64) -> f64 {
    if weight == 0.0 { 1.0 } else { weight }
}

fn python_truthy(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
        Value::Bool(true) => true,
    }
}

fn effective_id(row: &Row, kind_key: &str, key_key: &str, id_key: &str) -> Result<String, String> {
    let kind: String = field(row, kind_key)?;
    let key: String = field(row, key_key)?;
    let stored: Option<String> = field(row, id_key)?;
    Ok(stored
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| legacy_id(&kind, &key)))
}

#[derive(Clone)]
struct NodeRef {
    kind: String,
    key: String,
}

async fn resolve_node(
    graph: &Graph,
    engagement: &str,
    id: &str,
) -> Result<Option<NodeRef>, String> {
    // The Python adapter computes a legacy ID when older nodes lack _legacy_id.
    // Scan only the current engagement, then derive the same ID locally.
    for row in rows(graph, query("MATCH (n) WHERE n.engagement = $engagement RETURN head(labels(n)) AS kind, n.key AS key, n._legacy_id AS id")
        .param("engagement", engagement)).await? {
        if effective_id(&row, "kind", "key", "id")? == id {
            return Ok(Some(NodeRef { kind: field(&row,"kind")?, key: field(&row,"key")? }));
        }
    }
    Ok(None)
}

impl Store for Neo4jStore {
    fn execute<'a>(
        &'a self,
        engagement: &'a str,
        operation: &'a Operation,
    ) -> Fut<'a, Result<Value, String>> {
        Box::pin(async move {
            let graph = self.graph().await?;
            match operation {
                Operation::AddNode {
                    kind,
                    label,
                    key,
                    id,
                    props,
                } => {
                    let cypher = format!(
                        "MERGE (n:{kind} {{key: $key, engagement: $engagement}}) ON CREATE SET n.firstseen = $now SET n.label = $label, n.lastupdated = $now, n.created_by = 'legacy_shim', n.source_episode_id = 'legacy', n += $props, n._legacy_id = $id RETURN n._legacy_id AS id, n.label AS label"
                    );
                    let props = BoltType::try_from(Value::Object(props.clone()))
                        .map_err(|error| error.to_string())?;
                    let row = one(
                        graph,
                        query(&cypher)
                            .param("key", key.as_str())
                            .param("engagement", engagement)
                            .param("now", chrono::Utc::now().timestamp_millis() as f64 / 1000.0)
                            .param("label", label.as_str())
                            .param("props", props)
                            .param("id", id.as_str()),
                    )
                    .await?;
                    Ok(
                        json!({"id":field::<String>(&row,"id")?,"kind":kind,"label":label,"stats":stats(graph, engagement).await?}),
                    )
                }
                Operation::AddEdge {
                    src,
                    dst,
                    kind,
                    id,
                    weight,
                } => {
                    let source = resolve_node(graph, engagement, src).await?;
                    let destination = resolve_node(graph, engagement, dst).await?;
                    if source.is_none() || destination.is_none() {
                        return Ok(
                            json!({"error":"src or dst not in graph","src_present":source.is_some(),"dst_present":destination.is_some()}),
                        );
                    }
                    let source = source.expect("checked above");
                    let destination = destination.expect("checked above");
                    let cypher = format!(
                        "MATCH (s) WHERE s.engagement = $engagement AND s.key = $src_key AND $src_kind IN labels(s) MATCH (d) WHERE d.engagement = $engagement AND d.key = $dst_key AND $dst_kind IN labels(d) MERGE (s)-[r:{kind} {{key: $id, engagement: $engagement}}]->(d) ON CREATE SET r.firstseen = $now, r.created_by = 'legacy_shim', r.source_episode_id = 'legacy' SET r.lastupdated = $now, r.weight = $weight RETURN r.key AS id"
                    );
                    let row = one(
                        graph,
                        query(&cypher)
                            .param("engagement", engagement)
                            .param("src_key", source.key.as_str())
                            .param("src_kind", source.kind.as_str())
                            .param("dst_key", destination.key.as_str())
                            .param("dst_kind", destination.kind.as_str())
                            .param("id", id.as_str())
                            .param("now", chrono::Utc::now().timestamp_millis() as f64 / 1000.0)
                            .param("weight", *weight),
                    )
                    .await?;
                    Ok(
                        json!({"id":field::<String>(&row,"id")?,"kind":kind,"stats":stats(graph, engagement).await?}),
                    )
                }
                Operation::Query {
                    kind,
                    min_severity,
                    limit,
                } => {
                    let cypher = if !min_severity.is_empty() {
                        "MATCH (n:Vulnerability) WHERE n.engagement = $engagement AND CASE toLower(coalesce(n.severity, 'info')) WHEN 'critical' THEN 4 WHEN 'high' THEN 3 WHEN 'medium' THEN 2 WHEN 'low' THEN 1 ELSE 0 END >= $rank RETURN n._legacy_id AS id, n.key AS key, head(labels(n)) AS kind, n.label AS label, properties(n) AS props ORDER BY CASE toLower(coalesce(n.severity, 'info')) WHEN 'critical' THEN 4 WHEN 'high' THEN 3 WHEN 'medium' THEN 2 WHEN 'low' THEN 1 ELSE 0 END DESC, n.firstseen ASC".to_owned()
                    } else if !kind.is_empty() {
                        format!(
                            "MATCH (n:{kind}) WHERE n.engagement = $engagement RETURN n._legacy_id AS id, n.key AS key, head(labels(n)) AS kind, n.label AS label, properties(n) AS props ORDER BY n.firstseen ASC"
                        )
                    } else {
                        "MATCH (n) WHERE n.engagement = $engagement RETURN n._legacy_id AS id, n.key AS key, head(labels(n)) AS kind, n.label AS label, properties(n) AS props ORDER BY n.firstseen ASC".to_owned()
                    };
                    let rank = match min_severity.as_str() {
                        "critical" => 4,
                        "high" => 3,
                        "medium" => 2,
                        "low" => 1,
                        _ => 0,
                    };
                    let mut result = Vec::new();
                    for row in rows(
                        graph,
                        query(&cypher)
                            .param("engagement", engagement)
                            .param("rank", rank),
                    )
                    .await?
                    {
                        result.push(json!({"id":effective_id(&row,"kind","key","id")?,"kind":field::<String>(&row,"kind")?,"label":field::<String>(&row,"label")?,"props":node_props(&row)?}));
                    }
                    let total = result.len();
                    let cap = if *limit < 0 {
                        total.saturating_sub(limit.unsigned_abs() as usize)
                    } else {
                        (*limit as usize).min(total)
                    };
                    result.truncate(cap);
                    Ok(json!({"total":total,"returned":(*limit).min(total as i64),"nodes":result}))
                }
                Operation::Neighbors {
                    id,
                    direction,
                    edge_kind,
                } => {
                    let Some(node) = resolve_node(graph, engagement, id).await? else {
                        return Ok(json!({"error":"node not found","id":id}));
                    };
                    if !edge_kind.is_empty() && !CANONICAL_EDGE_KINDS.contains(&edge_kind.as_str())
                    {
                        return Ok(json!({"error":format!("unknown edge kind: {edge_kind}")}));
                    }
                    let mut answer = Vec::new();
                    for outgoing in [true, false] {
                        if (outgoing && direction == "in") || (!outgoing && direction == "out") {
                            continue;
                        }
                        let cypher = if outgoing {
                            "MATCH (n)-[r]->(m) WHERE n.engagement = $engagement AND n.key = $key AND $kind IN labels(n) AND r.engagement = $engagement AND m.engagement = $engagement AND ($edge_kind = '' OR type(r) = $edge_kind) RETURN type(r) AS kind, coalesce(r.weight, 1.0) AS weight, m._legacy_id AS id, m.key AS node_key, head(labels(m)) AS node_kind, m.label AS label ORDER BY r.firstseen ASC"
                        } else {
                            "MATCH (m)-[r]->(n) WHERE n.engagement = $engagement AND n.key = $key AND $kind IN labels(n) AND r.engagement = $engagement AND m.engagement = $engagement AND ($edge_kind = '' OR type(r) = $edge_kind) RETURN type(r) AS kind, coalesce(r.weight, 1.0) AS weight, m._legacy_id AS id, m.key AS node_key, head(labels(m)) AS node_kind, m.label AS label ORDER BY r.firstseen ASC"
                        };
                        for row in rows(
                            graph,
                            query(cypher)
                                .param("engagement", engagement)
                                .param("key", node.key.as_str())
                                .param("kind", node.kind.as_str())
                                .param("edge_kind", edge_kind.as_str()),
                        )
                        .await?
                        {
                            answer.push(json!({"edge_kind":field::<String>(&row,"kind")?,"edge_weight":edge_weight(&row)?,"neighbor_id":effective_id(&row,"node_kind","node_key","id")?,"neighbor_kind":field::<String>(&row,"node_kind")?,"neighbor_label":field::<String>(&row,"label")?}));
                        }
                    }
                    Ok(json!(answer))
                }
                Operation::Stats => {
                    let mut result = stats(graph, engagement).await?;
                    result["backend"] = json!("neo4j");
                    Ok(result)
                }
            }
        })
    }
}

fn tool_with_store(
    name: &'static str,
    description: &'static str,
    schema: Value,
    store: Arc<dyn Store>,
) -> ToolRef {
    tool_fn(name, description, schema, move |args, runtime| {
        let store = store.clone();
        async move {
            let engagement =
                engagement(&runtime.state).map_err(|error| Fail::Py("ValueError", error))?;
            let result = match parse(name, &args).map_err(|error| Fail::Py("ValueError", error))? {
                Ok(operation) => {
                    let _guard = KG_TOOL_LOCK.lock().await;
                    store
                        .execute(engagement, &operation)
                        .await
                        .unwrap_or_else(unavailable)
                }
                Err(response) => response,
            };
            Ok::<_, Fail>(Value::String(
                serde_json::to_string_pretty(&result).unwrap_or_else(|_| result.to_string()),
            ))
        }
    })
    .into_ref()
}

fn tools_with_store(store: Arc<dyn Store>) -> Vec<ToolRef> {
    vec![
        tool_with_store(
            "kg_add_node",
            "Insert or update an engagement graph node. Kind uses canonical PascalCase; props is JSON with optional deterministic key.",
            json!({"type":"object","properties":{"kind":{"type":"string"},"label":{"type":"string"},"props":{"type":"string","default":"{}"}},"required":["kind","label"]}),
            store.clone(),
        ),
        tool_with_store(
            "kg_add_edge",
            "Connect two graph node IDs with a canonical UPPER_CASE edge kind and traversal weight.",
            json!({"type":"object","properties":{"src":{"type":"string"},"dst":{"type":"string"},"kind":{"type":"string"},"weight":{"type":"number","default":1.0}},"required":["src","dst","kind"]}),
            store.clone(),
        ),
        tool_with_store(
            "kg_query",
            "Read engagement graph nodes by kind or minimum vulnerability severity.",
            json!({"type":"object","properties":{"kind":{"type":"string","default":""},"min_severity":{"type":"string","default":""},"limit":{"type":"integer","default":25}}}),
            store.clone(),
        ),
        tool_with_store(
            "kg_neighbors",
            "Read one-hop incoming or outgoing engagement graph neighbors.",
            json!({"type":"object","properties":{"node_id":{"type":"string"},"direction":{"type":"string","default":"out"},"edge_kind":{"type":"string","default":""}},"required":["node_id"]}),
            store.clone(),
        ),
        tool_with_store(
            "kg_stats",
            "Read engagement graph counts by node and edge kind.",
            json!({"type":"object","properties":{}}),
            store,
        ),
    ]
}

/// Always register OSINT's five KG tools; unavailable Neo4j degrades at call time.
pub fn tools() -> Vec<ToolRef> {
    tools_with_store(Arc::new(Neo4jStore::default()))
}

fn env_text(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_owned())
}

fn neo4j_health_fields() -> Value {
    json!({
        "uri": env_text("DECEPTICON_NEO4J_URI", ""),
        "user": env_text("DECEPTICON_NEO4J_USER", ""),
        "database": env_text("DECEPTICON_NEO4J_DATABASE", "neo4j"),
    })
}

fn health_f64(row: &Row, key: &str) -> Result<f64, String> {
    let value: Value = field(row, key)?;
    if value.is_null() {
        return Ok(0.0);
    }
    value
        .as_f64()
        .or_else(|| value.as_i64().map(|number| number as f64))
        .ok_or_else(|| format!("KG {key} was not numeric"))
}

fn health_i64(row: &Row, key: &str) -> Result<i64, String> {
    let value: Value = field(row, key)?;
    if value.is_null() {
        return Ok(0);
    }
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|number| number as i64))
        .ok_or_else(|| format!("KG {key} was not numeric"))
}

async fn health_revision(graph: &Graph, engagement: &str) -> Result<f64, String> {
    let found = rows(
        graph,
        query("MATCH (n) WHERE n.engagement = $engagement RETURN coalesce(max(n.lastupdated), 0.0) AS rev")
            .param("engagement", engagement),
    )
    .await?;
    match found.first() {
        Some(row) => health_f64(row, "rev"),
        None => Ok(0.0),
    }
}

const HEALTH_NODES: &str = "MATCH (n) WHERE n.engagement = $engagement RETURN count(n) AS c";

async fn health_count(graph: &Graph, cypher: &str, engagement: &str) -> Result<i64, String> {
    let found = rows(graph, query(cypher).param("engagement", engagement)).await?;
    match found.first() {
        Some(row) => health_i64(row, "c"),
        None => Ok(0),
    }
}

#[derive(Clone, Copy, Debug)]
struct HealthMeasure {
    revision: f64,
    nodes: i64,
    edges: i64,
}

trait HealthStore: Send + Sync {
    fn ready<'a>(&'a self) -> Fut<'a, Result<(), String>>;
    fn measure<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<HealthMeasure, String>>;
}

impl HealthStore for Neo4jStore {
    fn ready<'a>(&'a self) -> Fut<'a, Result<(), String>> {
        Box::pin(async move { self.health_graph().await.map(|_| ()) })
    }

    fn measure<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<HealthMeasure, String>> {
        Box::pin(async move {
            let graph = self.health_graph().await?;
            let uri = stripped_env("DECEPTICON_NEO4J_URI", "");
            let map = |error: String| map_health_connect_error(&uri, &error);
            Ok(HealthMeasure {
                revision: health_revision(graph, engagement).await.map_err(map)?,
                nodes: health_count(graph, HEALTH_NODES, engagement)
                    .await
                    .map_err(map)?,
                edges: health_count(
                    graph,
                    "MATCH ()-[r]->() WHERE r.engagement = $engagement RETURN count(r) AS c",
                    engagement,
                )
                .await
                .map_err(map)?,
            })
        })
    }
}

async fn backend_health(state: &Value, store: &dyn HealthStore) -> Value {
    let mut payload = json!({
        "backend": "neo4j",
        "ok": true,
        "neo4j": neo4j_health_fields(),
    });
    let measured = async {
        store.ready().await?;
        store.measure(health_engagement(state)).await
    }
    .await;
    match measured {
        Ok(measure) => {
            payload["revision"] = json!(measure.revision);
            payload["stats"] = json!({"nodes": measure.nodes, "edges": measure.edges});
        }
        Err(error) => {
            payload["ok"] = json!(false);
            payload["error"] = json!(error);
        }
    }
    payload
}

fn health_tool_with_store(store: Arc<dyn HealthStore>) -> ToolRef {
    tool_fn(
        "kg_backend_health",
        "Report KnowledgeGraph backend health/startup diagnostics.\n\nUse at session start (or when graph writes fail) to verify whether the configured backend is reachable and returning graph stats.",
        json!({"type":"object","properties":{}}),
        move |_args, runtime| {
            let store = store.clone();
            async move {
                let _guard = KG_TOOL_LOCK.lock().await;
                let payload = backend_health(&runtime.state, store.as_ref()).await;
                Ok::<_, Fail>(Value::String(
                    serde_json::to_string_pretty(&payload)
                        .unwrap_or_else(|_| payload.to_string()),
                ))
            }
        },
    )
    .into_ref()
}

pub fn health_tool() -> ToolRef {
    health_tool_with_store(Arc::new(Neo4jStore::default()))
}

#[derive(Clone, Debug)]
pub(crate) struct EnrichNode {
    pub kind: String,
    pub label: String,
    pub key: String,
    pub props: Map<String, Value>,
}

#[derive(Clone, Debug)]
pub(crate) struct EnrichEdge {
    pub src: String,
    pub dst: String,
    pub kind: String,
    pub weight: f64,
}

pub(crate) fn enrich_node_id(kind: &str, key: &str) -> String {
    legacy_id(kind, key)
}

pub(crate) fn enrich_config_error() -> Result<(), String> {
    health_connect_config().map(|_| ())
}

pub(crate) fn enrichment_engagement(state: &Value) -> String {
    if let Some(name) = state
        .get("engagement_name")
        .and_then(Value::as_str)
        .filter(|label| !label.is_empty())
    {
        return name.to_owned();
    }
    if let Some(label) = state
        .get("kg_engagement")
        .and_then(Value::as_str)
        .filter(|label| !label.is_empty())
    {
        return label.to_owned();
    }
    "legacy".into()
}

pub(crate) trait EnrichmentGraph: Send + Sync {
    fn upsert_node<'a>(
        &'a self,
        engagement: &'a str,
        node: &'a EnrichNode,
    ) -> Fut<'a, Result<String, String>>;
    fn upsert_edge<'a>(
        &'a self,
        engagement: &'a str,
        edge: &'a EnrichEdge,
    ) -> Fut<'a, Result<(), String>>;
    fn stats<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<Value, String>>;
}

pub(crate) fn live_enrichment_graph() -> Arc<dyn EnrichmentGraph> {
    Arc::new(Neo4jStore::default())
}

impl EnrichmentGraph for Neo4jStore {
    fn upsert_node<'a>(
        &'a self,
        engagement: &'a str,
        node: &'a EnrichNode,
    ) -> Fut<'a, Result<String, String>> {
        Box::pin(async move {
            enrich_config_error()?;
            let id = enrich_node_id(&node.kind, &node.key);
            let operation = Operation::AddNode {
                kind: node.kind.clone(),
                label: node.label.clone(),
                key: node.key.clone(),
                id: id.clone(),
                props: flatten_props(Some(&Value::Object(node.props.clone())), false),
            };
            let _guard = KG_TOOL_LOCK.lock().await;
            self.execute(engagement, &operation).await?;
            Ok(id)
        })
    }

    fn upsert_edge<'a>(
        &'a self,
        engagement: &'a str,
        edge: &'a EnrichEdge,
    ) -> Fut<'a, Result<(), String>> {
        Box::pin(async move {
            enrich_config_error()?;
            let operation = Operation::AddEdge {
                src: edge.src.clone(),
                dst: edge.dst.clone(),
                kind: edge.kind.clone(),
                id: edge_id(&edge.src, &edge.kind, &edge.dst),
                weight: edge.weight,
            };
            let _guard = KG_TOOL_LOCK.lock().await;
            self.execute(engagement, &operation).await?;
            Ok(())
        })
    }

    fn stats<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<Value, String>> {
        Box::pin(async move {
            enrich_config_error()?;
            let graph = self.graph().await?;
            stats(graph, engagement).await
        })
    }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct FakeEnrichmentGraph {
    inner: std::sync::Mutex<FakeGraphState>,
}

#[cfg(test)]
#[derive(Default)]
struct FakeGraphState {
    nodes: indexmap::IndexMap<String, String>,
    edges: indexmap::IndexMap<String, String>,
}

#[cfg(test)]
impl FakeEnrichmentGraph {
    pub(crate) fn node_ids(&self) -> Vec<String> {
        self.inner.lock().unwrap().nodes.keys().cloned().collect()
    }

    pub(crate) fn edge_kinds(&self) -> Vec<String> {
        self.inner.lock().unwrap().edges.values().cloned().collect()
    }
}

#[cfg(test)]
impl EnrichmentGraph for FakeEnrichmentGraph {
    fn upsert_node<'a>(
        &'a self,
        _engagement: &'a str,
        node: &'a EnrichNode,
    ) -> Fut<'a, Result<String, String>> {
        Box::pin(async move {
            let id = enrich_node_id(&node.kind, &node.key);
            self.inner
                .lock()
                .unwrap()
                .nodes
                .entry(id.clone())
                .or_insert(node.kind.clone());
            Ok(id)
        })
    }

    fn upsert_edge<'a>(
        &'a self,
        _engagement: &'a str,
        edge: &'a EnrichEdge,
    ) -> Fut<'a, Result<(), String>> {
        Box::pin(async move {
            let id = edge_id(&edge.src, &edge.kind, &edge.dst);
            self.inner
                .lock()
                .unwrap()
                .edges
                .entry(id)
                .or_insert(edge.kind.clone());
            Ok(())
        })
    }

    fn stats<'a>(&'a self, _engagement: &'a str) -> Fut<'a, Result<Value, String>> {
        Box::pin(async move {
            let state = self.inner.lock().unwrap();
            let mut value = json!({"nodes": state.nodes.len(), "edges": state.edges.len()});
            for kind in state.nodes.values() {
                let key = format!("node.{kind}");
                let count = value.get(&key).and_then(Value::as_u64).unwrap_or(0) + 1;
                value[key] = json!(count);
            }
            for kind in state.edges.values() {
                let key = format!("edge.{kind}");
                let count = value.get(&key).and_then(Value::as_u64).unwrap_or(0) + 1;
                value[key] = json!(count);
            }
            Ok(value)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeStore(Mutex<Vec<(String, String)>>);
    impl Store for FakeStore {
        fn execute<'a>(
            &'a self,
            engagement: &'a str,
            operation: &'a Operation,
        ) -> Fut<'a, Result<Value, String>> {
            Box::pin(async move {
                self.0
                    .lock()
                    .unwrap()
                    .push((engagement.into(), format!("{operation:?}")));
                Ok(json!({"backend":"fake"}))
            })
        }
    }

    #[test]
    fn legacy_ids_and_kind_validation() {
        let args = serde_json::from_value(
            json!({"kind":"Host","label":"example","props":"{\"key\":\"example.test\"}"}),
        )
        .unwrap();
        let Ok(Operation::AddNode { id, key, .. }) = parse("kg_add_node", &args).unwrap() else {
            panic!("node");
        };
        assert_eq!(key, "example.test");
        assert_eq!(id, legacy_id("Host", "example.test"));
        assert_eq!(edge_id("abc", "HAS_VULN", "def"), "0b87f2f0d363af71");
        let args =
            serde_json::from_value(json!({"kind":"Host; DETACH DELETE n","label":"bad"})).unwrap();
        assert!(parse("kg_add_node", &args).unwrap().is_err());
        let args =
            serde_json::from_value(json!({"src":"abc","dst":"def","kind":"HAS_VULN","weight":0.3}))
                .unwrap();
        let Ok(Operation::AddEdge { id, weight, .. }) = parse("kg_add_edge", &args).unwrap() else {
            panic!("edge")
        };
        assert_eq!(id, "0b87f2f0d363af71");
        assert_eq!(weight, 0.3);
        let args =
            serde_json::from_value(json!({"kind":"not-a-kind","min_severity":"HIGH","limit":2}))
                .unwrap();
        let Ok(Operation::Query {
            kind,
            min_severity,
            limit,
        }) = parse("kg_query", &args).unwrap()
        else {
            panic!("severity query")
        };
        assert_eq!(
            (kind.as_str(), min_severity.as_str(), limit),
            ("not-a-kind", "high", 2)
        );
    }

    #[test]
    fn falsy_node_keys_preserve_python_legacy_id_and_storage_key() {
        for (raw, id_key) in [
            ("null", "None"),
            ("false", "False"),
            ("0", "0"),
            ("\"\"", ""),
        ] {
            let args = serde_json::from_value(json!({
                "kind": "Host", "label": "h", "props": format!("{{\"key\":{raw}}}")
            }))
            .unwrap();
            let Ok(Operation::AddNode { id, key, .. }) = parse("kg_add_node", &args).unwrap()
            else {
                panic!("node");
            };
            assert_eq!(id, legacy_id("Host", id_key));
            assert_eq!(key, "h");
        }
        assert_eq!(python_loaded_weight(0.0), 1.0);
        assert_eq!(python_loaded_weight(0.3), 0.3);
        let empty: Map<String, Value> =
            serde_json::from_value(json!({"kind":"Host","label":"","props":"{}"})).unwrap();
        assert!(
            parse("kg_add_node", &empty)
                .unwrap_err()
                .contains("missing mandatory 'key'")
        );
    }

    #[test]
    fn composite_node_keys_use_python_string_and_input_order() {
        let args: Map<String, Value> = serde_json::from_value(json!({
            "kind": "Host", "label": "h", "props": "{\"key\":{\"b\":1,\"a\":[true,\"x\"]}}"
        }))
        .unwrap();
        let Ok(Operation::AddNode { id, key, .. }) = parse("kg_add_node", &args).unwrap() else {
            panic!("node");
        };
        assert_eq!(key, "{'b': 1, 'a': [True, 'x']}");
        assert_eq!(id, legacy_id("Host", &key));
    }

    #[test]
    fn all_five_tools_are_registered_in_python_order() {
        let names: Vec<_> = tools_with_store(Arc::new(FakeStore::default()))
            .iter()
            .map(|tool| tool.name().to_owned())
            .collect();
        assert_eq!(
            names,
            [
                "kg_add_node",
                "kg_add_edge",
                "kg_query",
                "kg_neighbors",
                "kg_stats"
            ]
        );
    }

    #[tokio::test]
    async fn fake_store_receives_only_the_trusted_engagement() {
        let store = FakeStore::default();
        let operation = Operation::Stats;
        let state = json!({"engagement_name":"alpha","kg_engagement":"alpha"});
        store
            .execute(engagement(&state).unwrap(), &operation)
            .await
            .unwrap();
        assert_eq!(
            store.0.lock().unwrap().as_slice(),
            &[("alpha".into(), "Stats".into())]
        );
        let foreign = json!({"engagement_name":"alpha","kg_engagement":"beta"});
        assert!(engagement(&foreign).is_err());
        assert_eq!(store.0.lock().unwrap().len(), 1);
    }

    static HEALTH_ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    const HEALTH_ENV_KEYS: [&str; 4] = [
        "DECEPTICON_NEO4J_URI",
        "DECEPTICON_NEO4J_USER",
        "DECEPTICON_NEO4J_PASSWORD",
        "DECEPTICON_NEO4J_DATABASE",
    ];

    struct HealthEnv {
        saved: Vec<(&'static str, Option<String>)>,
    }

    impl HealthEnv {
        fn apply(pairs: &[(&'static str, Option<&str>)]) -> Self {
            let saved = HEALTH_ENV_KEYS
                .iter()
                .map(|key| (*key, std::env::var(key).ok()))
                .collect();
            for (key, value) in pairs {
                match value {
                    Some(value) => unsafe { std::env::set_var(key, value) },
                    None => unsafe { std::env::remove_var(key) },
                }
            }
            Self { saved }
        }
    }

    impl Drop for HealthEnv {
        fn drop(&mut self) {
            for (key, value) in &self.saved {
                match value {
                    Some(value) => unsafe { std::env::set_var(key, value) },
                    None => unsafe { std::env::remove_var(key) },
                }
            }
        }
    }

    struct FakeHealth {
        ready: Result<(), String>,
        measure: Result<HealthMeasure, String>,
        seen: Mutex<Vec<String>>,
    }

    impl FakeHealth {
        fn ok(revision: f64, nodes: i64, edges: i64) -> Self {
            Self {
                ready: Ok(()),
                measure: Ok(HealthMeasure {
                    revision,
                    nodes,
                    edges,
                }),
                seen: Mutex::new(Vec::new()),
            }
        }

        fn fail_measure(error: &str) -> Self {
            Self {
                ready: Ok(()),
                measure: Err(error.into()),
                seen: Mutex::new(Vec::new()),
            }
        }
    }

    impl HealthStore for FakeHealth {
        fn ready<'a>(&'a self) -> Fut<'a, Result<(), String>> {
            Box::pin(async move { self.ready.clone() })
        }

        fn measure<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<HealthMeasure, String>> {
            Box::pin(async move {
                self.seen.lock().unwrap().push(engagement.into());
                self.measure.clone()
            })
        }
    }

    fn health_json(text: &str) -> Value {
        let start = text.find('{').expect("health json");
        let end = text.rfind('}').expect("health json");
        serde_json::from_str(&text[start..=end])
            .unwrap_or_else(|error| panic!("health json {error}: {text:?}"))
    }

    async fn invoke_health(tool: ToolRef, extra: Value) -> String {
        use quantum_agent_harness::prelude::{
            BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
        };

        use crate::{AgentBuild, build_agent};

        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "kg_backend_health",
                        json!({}),
                        "health-1",
                    )],
                ),
                json!("Checked."),
            ])),
            role: "analyst".into(),
            system_prompt: "Read graph health as data.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: vec![tool],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .expect("graph");
        let mut state = json!({"messages":[{"role":"user","content":"Check graph health"}]});
        if let Some(fields) = extra.as_object() {
            for (key, value) in fields {
                state[key] = value.clone();
            }
        }
        let output = Arc::new(graph).invoke(state).await.expect("invoke").value;
        let message = output["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("health-1"))
            .unwrap();
        messages::content_text(message)
    }

    #[test]
    fn health_tool_stays_off_the_attached_five_name_list() {
        assert_eq!(health_tool().name(), "kg_backend_health");
        let names: Vec<_> = tools().iter().map(|tool| tool.name().to_owned()).collect();
        assert_eq!(
            names,
            [
                "kg_add_node",
                "kg_add_edge",
                "kg_query",
                "kg_neighbors",
                "kg_stats"
            ]
        );
        assert!(!names.iter().any(|name| name == "kg_backend_health"));
        assert_eq!(health_tool().args_schema()["properties"], json!({}));
    }

    #[tokio::test]
    async fn health_success_reports_unstripped_env_and_health_stats() {
        let _lock = HEALTH_ENV.lock().await;
        let _env = HealthEnv::apply(&[
            ("DECEPTICON_NEO4J_URI", Some("  bolt://kg:7687  ")),
            ("DECEPTICON_NEO4J_USER", Some(" neo4j ")),
            ("DECEPTICON_NEO4J_PASSWORD", Some("secret-password-xyz")),
            ("DECEPTICON_NEO4J_DATABASE", Some("  graphdb  ")),
        ]);
        let store = Arc::new(FakeHealth::ok(12.5, 3, 2));
        let text = invoke_health(
            health_tool_with_store(store.clone()),
            json!({"engagement_name":"alpha","kg_engagement":"alpha"}),
        )
        .await;
        assert!(!text.contains("secret-password-xyz"));
        assert!(text.contains("\n  \"backend\""));
        let payload = health_json(&text);
        assert_eq!(payload["backend"], "neo4j");
        assert_eq!(payload["ok"], true);
        assert_eq!(payload["neo4j"]["uri"], "  bolt://kg:7687  ");
        assert_eq!(payload["neo4j"]["user"], " neo4j ");
        assert_eq!(payload["neo4j"]["database"], "  graphdb  ");
        assert!(payload["neo4j"].get("password").is_none());
        assert_eq!(payload["revision"].as_f64(), Some(12.5));
        assert_eq!(payload["stats"], json!({"nodes": 3, "edges": 2}));
        assert_eq!(
            payload["stats"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            ["nodes", "edges"]
        );
        assert!(payload.get("error").is_none());
        assert_eq!(store.seen.lock().unwrap().as_slice(), ["alpha"]);
    }

    #[tokio::test]
    async fn health_empty_graph_revision_is_zero_point_zero() {
        let _lock = HEALTH_ENV.lock().await;
        let _env = HealthEnv::apply(&[
            ("DECEPTICON_NEO4J_URI", Some("bolt://kg:7687")),
            ("DECEPTICON_NEO4J_USER", Some("neo4j")),
            ("DECEPTICON_NEO4J_PASSWORD", Some("secret-password-xyz")),
            ("DECEPTICON_NEO4J_DATABASE", Some("")),
        ]);
        let text = invoke_health(
            health_tool_with_store(Arc::new(FakeHealth::ok(0.0, 0, 0))),
            json!({"engagement_name":"alpha","kg_engagement":"alpha"}),
        )
        .await;
        assert!(text.contains("\"revision\": 0.0"));
        let payload = health_json(&text);
        assert_eq!(payload["neo4j"]["database"], "");
        assert_eq!(payload["stats"], json!({"nodes": 0, "edges": 0}));
    }

    #[tokio::test]
    async fn health_measure_failure_omits_revision_and_stats() {
        let _lock = HEALTH_ENV.lock().await;
        let _env = HealthEnv::apply(&[
            ("DECEPTICON_NEO4J_URI", Some("bolt://kg:7687")),
            ("DECEPTICON_NEO4J_USER", Some("neo4j")),
            ("DECEPTICON_NEO4J_PASSWORD", Some("secret-password-xyz")),
            ("DECEPTICON_NEO4J_DATABASE", None),
        ]);
        let text = invoke_health(
            health_tool_with_store(Arc::new(FakeHealth::fail_measure("stats failed"))),
            json!({"engagement_name":"alpha","kg_engagement":"alpha"}),
        )
        .await;
        assert!(!text.contains("secret-password-xyz"));
        assert!(!text.contains("knowledge_graph_unavailable"));
        let payload = health_json(&text);
        assert_eq!(payload["ok"], false);
        assert_eq!(payload["error"], "stats failed");
        assert_eq!(payload["neo4j"]["database"], "neo4j");
        assert!(payload.get("revision").is_none());
        assert!(payload.get("stats").is_none());
    }

    #[tokio::test]
    async fn health_missing_engagement_reads_legacy() {
        let store = Arc::new(FakeHealth::ok(1.0, 1, 1));
        let text = invoke_health(health_tool_with_store(store.clone()), json!({})).await;
        let payload = health_json(&text);
        assert_eq!(payload["ok"], true);
        assert_eq!(payload["revision"].as_f64(), Some(1.0));
        assert_eq!(payload["stats"], json!({"nodes": 1, "edges": 1}));
        assert_eq!(store.seen.lock().unwrap().as_slice(), ["legacy"]);
        assert!(!text.contains("knowledge_graph_unavailable"));
    }

    #[tokio::test]
    async fn health_mismatched_engagement_uses_engagement_name() {
        let store = Arc::new(FakeHealth::ok(1.0, 1, 1));
        let text = invoke_health(
            health_tool_with_store(store.clone()),
            json!({"engagement_name":"alpha","kg_engagement":"beta"}),
        )
        .await;
        let payload = health_json(&text);
        assert_eq!(payload["ok"], true);
        assert_eq!(store.seen.lock().unwrap().as_slice(), ["alpha"]);
        assert!(payload.get("error").is_none());
    }

    #[tokio::test]
    async fn health_missing_neo4j_env_returns_health_object() {
        let _lock = HEALTH_ENV.lock().await;
        let _env = HealthEnv::apply(&[
            ("DECEPTICON_NEO4J_URI", None),
            ("DECEPTICON_NEO4J_USER", None),
            ("DECEPTICON_NEO4J_PASSWORD", None),
            ("DECEPTICON_NEO4J_DATABASE", None),
        ]);
        let text = invoke_health(
            health_tool(),
            json!({"engagement_name":"alpha","kg_engagement":"alpha"}),
        )
        .await;
        assert!(!text.contains("knowledge_graph_unavailable"));
        let payload = health_json(&text);
        assert_eq!(payload["backend"], "neo4j");
        assert_eq!(payload["ok"], false);
        assert_eq!(payload["neo4j"]["uri"], "");
        assert_eq!(payload["neo4j"]["user"], "");
        assert_eq!(payload["neo4j"]["database"], "neo4j");
        assert_eq!(
            payload["error"],
            "KGStore missing required env vars: DECEPTICON_NEO4J_URI, DECEPTICON_NEO4J_USER, DECEPTICON_NEO4J_PASSWORD"
        );
        assert!(payload.get("revision").is_none());
        assert!(payload.get("stats").is_none());
    }

    #[tokio::test]
    async fn health_missing_user_and_password_list_python_env_names() {
        let _lock = HEALTH_ENV.lock().await;
        let _env = HealthEnv::apply(&[
            ("DECEPTICON_NEO4J_URI", Some("bolt://kg:7687")),
            ("DECEPTICON_NEO4J_USER", None),
            ("DECEPTICON_NEO4J_PASSWORD", None),
            ("DECEPTICON_NEO4J_DATABASE", Some("neo4j")),
        ]);
        let text = invoke_health(
            health_tool(),
            json!({"engagement_name":"alpha","kg_engagement":"alpha"}),
        )
        .await;
        let payload = health_json(&text);
        assert_eq!(payload["ok"], false);
        assert_eq!(
            payload["error"],
            "KGStore missing required env vars: DECEPTICON_NEO4J_USER, DECEPTICON_NEO4J_PASSWORD"
        );
    }

    #[tokio::test]
    async fn health_whitespace_uri_is_reported_unstripped_and_fails() {
        let _lock = HEALTH_ENV.lock().await;
        let _env = HealthEnv::apply(&[
            ("DECEPTICON_NEO4J_URI", Some("   ")),
            ("DECEPTICON_NEO4J_USER", Some("neo4j")),
            ("DECEPTICON_NEO4J_PASSWORD", Some("secret-password-xyz")),
            ("DECEPTICON_NEO4J_DATABASE", Some("neo4j")),
        ]);
        let text = invoke_health(
            health_tool(),
            json!({"engagement_name":"alpha","kg_engagement":"alpha"}),
        )
        .await;
        assert!(!text.contains("secret-password-xyz"));
        let payload = health_json(&text);
        assert_eq!(payload["ok"], false);
        assert_eq!(payload["neo4j"]["uri"], "   ");
        assert_eq!(
            payload["error"],
            "KGStore missing required env vars: DECEPTICON_NEO4J_URI"
        );
    }

    #[tokio::test]
    async fn health_unreachable_ipv4_returns_python_driver_error() {
        let _lock = HEALTH_ENV.lock().await;
        let _env = HealthEnv::apply(&[
            ("DECEPTICON_NEO4J_URI", Some("  bolt://127.0.0.1:1  ")),
            ("DECEPTICON_NEO4J_USER", Some(" neo4j ")),
            ("DECEPTICON_NEO4J_PASSWORD", Some("secret-password-xyz")),
            ("DECEPTICON_NEO4J_DATABASE", Some("  graphdb  ")),
        ]);
        let text = invoke_health(
            health_tool(),
            json!({"engagement_name":"alpha","kg_engagement":"alpha"}),
        )
        .await;
        assert!(!text.contains("secret-password-xyz"));
        let payload = health_json(&text);
        assert_eq!(payload["ok"], false);
        assert_eq!(payload["neo4j"]["uri"], "  bolt://127.0.0.1:1  ");
        assert_eq!(payload["neo4j"]["user"], " neo4j ");
        assert_eq!(payload["neo4j"]["database"], "  graphdb  ");
        assert_eq!(
            payload["error"],
            "Couldn't connect to 127.0.0.1:1 (resolved to ('127.0.0.1:1',)):\nFailed to establish connection to ResolvedIPv4Address(('127.0.0.1', 1)) (reason [Errno 111] Connection refused)"
        );
        assert!(payload.get("revision").is_none());
        assert!(payload.get("stats").is_none());
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };

    use crate::{AgentBuild, build_agent};

    async fn invoke_live_health(engagement: &str) -> String {
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "kg_backend_health",
                        json!({}),
                        "health-live-1",
                    )],
                ),
                json!("Checked."),
            ])),
            role: "analyst".into(),
            system_prompt: "Read graph health as data.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: vec![health_tool()],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .expect("graph");
        let output = Arc::new(graph)
            .invoke(json!({
                "messages":[{"role":"user","content":"Check graph health"}],
                "engagement_name": engagement,
                "kg_engagement": engagement,
            }))
            .await
            .expect("invoke")
            .value;
        let message = output["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| {
                message.get("tool_call_id").and_then(Value::as_str) == Some("health-live-1")
            })
            .unwrap();
        messages::content_text(message)
    }

    #[tokio::test]
    #[ignore = "requires DECEPTICON_NEO4J_* and an isolated live Neo4j database"]
    async fn two_engagements_cannot_read_or_link_each_others_ids() {
        let store = Neo4jStore::default();
        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let left = format!("kg-compat-left-{suffix}");
        let right = format!("kg-compat-right-{suffix}");
        let args: Map<String, Value> = serde_json::from_value(
            json!({"kind":"Host","label":"same host","props":"{\"key\":\"same-host\"}"}),
        )
        .unwrap();
        let Ok(node) = parse("kg_add_node", &args).unwrap() else {
            panic!("node")
        };
        let left_node = store.execute(&left, &node).await.unwrap();
        let right_node = store.execute(&right, &node).await.unwrap();
        assert_eq!(left_node["id"], right_node["id"]);
        assert_eq!(left_node["stats"]["nodes"], 1);
        assert_eq!(right_node["stats"]["nodes"], 1);

        let foreign_id = legacy_id("Host", "right-only");
        let right_only = Operation::AddNode {
            kind: "Host".into(),
            label: "right only".into(),
            key: "right-only".into(),
            id: foreign_id.clone(),
            props: Map::new(),
        };
        store.execute(&right, &right_only).await.unwrap();
        let edge = Operation::AddEdge {
            src: left_node["id"].as_str().unwrap().into(),
            dst: foreign_id.clone(),
            kind: "REACHES".into(),
            id: edge_id(left_node["id"].as_str().unwrap(), "REACHES", &foreign_id),
            weight: 1.0,
        };
        let denied = store.execute(&left, &edge).await.unwrap();
        assert_eq!(denied["error"], "src or dst not in graph");
        assert_eq!(denied["src_present"], true);
        assert_eq!(denied["dst_present"], false);
        let left_only_id = legacy_id("Host", "left-only");
        let left_only = Operation::AddNode {
            kind: "Host".into(),
            label: "left only".into(),
            key: "left-only".into(),
            id: left_only_id.clone(),
            props: Map::new(),
        };
        store.execute(&left, &left_only).await.unwrap();
        let local_edge = Operation::AddEdge {
            src: left_node["id"].as_str().unwrap().into(),
            dst: left_only_id.clone(),
            kind: "REACHES".into(),
            id: edge_id(left_node["id"].as_str().unwrap(), "REACHES", &left_only_id),
            weight: 0.0,
        };
        let added = store.execute(&left, &local_edge).await.unwrap();
        assert_eq!(added["stats"]["edges"], 1);
        let repeated = store.execute(&left, &local_edge).await.unwrap();
        assert_eq!(added["id"], repeated["id"]);
        assert_eq!(repeated["stats"]["edges"], 1);
        let local_neighbors = store
            .execute(
                &left,
                &Operation::Neighbors {
                    id: left_node["id"].as_str().unwrap().into(),
                    direction: "out".into(),
                    edge_kind: "REACHES".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(local_neighbors[0]["neighbor_id"], left_only_id);
        assert_eq!(local_neighbors[0]["edge_weight"], 1.0);
        let neighbors = store
            .execute(
                &left,
                &Operation::Neighbors {
                    id: foreign_id,
                    direction: "both".into(),
                    edge_kind: "".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(neighbors["error"], "node not found");
        let left_query = store
            .execute(
                &left,
                &Operation::Query {
                    kind: "".into(),
                    min_severity: "".into(),
                    limit: 25,
                },
            )
            .await
            .unwrap();
        assert_eq!(left_query["total"], 2);
        let right_query = store
            .execute(
                &right,
                &Operation::Query {
                    kind: "".into(),
                    min_severity: "".into(),
                    limit: 25,
                },
            )
            .await
            .unwrap();
        assert_eq!(right_query["total"], 2);

        for (engagement, key, severity) in [
            (left.as_str(), "left-high", "high"),
            (left.as_str(), "left-low", "low"),
            (right.as_str(), "right-critical", "critical"),
        ] {
            store
                .execute(
                    engagement,
                    &Operation::AddNode {
                        kind: "Vulnerability".into(),
                        label: key.into(),
                        key: key.into(),
                        id: legacy_id("Vulnerability", key),
                        props: serde_json::from_value(json!({"severity": severity})).unwrap(),
                    },
                )
                .await
                .unwrap();
        }
        let left_high = store
            .execute(
                &left,
                &Operation::Query {
                    kind: "Vulnerability".into(),
                    min_severity: "high".into(),
                    limit: 25,
                },
            )
            .await
            .unwrap();
        assert_eq!(left_high["total"], 1);
        assert_eq!(
            left_high["nodes"][0]["id"],
            legacy_id("Vulnerability", "left-high")
        );
        let right_high = store
            .execute(
                &right,
                &Operation::Query {
                    kind: "Vulnerability".into(),
                    min_severity: "high".into(),
                    limit: 25,
                },
            )
            .await
            .unwrap();
        assert_eq!(right_high["total"], 1);
        assert_eq!(
            right_high["nodes"][0]["id"],
            legacy_id("Vulnerability", "right-critical")
        );

        let graph = store.graph().await.unwrap();
        graph
            .run(
                query("MATCH (n) WHERE n.engagement IN [$left, $right] DETACH DELETE n")
                    .param("left", left.as_str())
                    .param("right", right.as_str()),
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires DECEPTICON_NEO4J_* and an isolated live Neo4j database"]
    async fn health_reads_engagement_revision_and_node_edge_counts() {
        let store = Neo4jStore::default();
        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let left = format!("kg-health-left-{suffix}");
        let right = format!("kg-health-right-{suffix}");
        let empty = backend_health(
            &json!({"engagement_name": left, "kg_engagement": left}),
            &store,
        )
        .await;
        assert_eq!(empty["ok"], true);
        assert_eq!(empty["stats"], json!({"nodes": 0, "edges": 0}));
        assert_eq!(empty["revision"].as_f64(), Some(0.0));
        assert!(empty["stats"].get("node.Host").is_none());
        assert!(empty["neo4j"].get("password").is_none());

        let node = Operation::AddNode {
            kind: "Host".into(),
            label: "health host".into(),
            key: "health-host".into(),
            id: legacy_id("Host", "health-host"),
            props: Map::new(),
        };
        store.execute(&left, &node).await.unwrap();
        store.execute(&right, &node).await.unwrap();
        let peer = Operation::AddNode {
            kind: "Host".into(),
            label: "health peer".into(),
            key: "health-peer".into(),
            id: legacy_id("Host", "health-peer"),
            props: Map::new(),
        };
        store.execute(&left, &peer).await.unwrap();
        let edge = Operation::AddEdge {
            src: legacy_id("Host", "health-host"),
            dst: legacy_id("Host", "health-peer"),
            kind: "REACHES".into(),
            id: edge_id(
                &legacy_id("Host", "health-host"),
                "REACHES",
                &legacy_id("Host", "health-peer"),
            ),
            weight: 1.0,
        };
        store.execute(&left, &edge).await.unwrap();

        let left_health = backend_health(
            &json!({"engagement_name": left, "kg_engagement": left}),
            &store,
        )
        .await;
        assert_eq!(left_health["ok"], true);
        assert_eq!(left_health["stats"], json!({"nodes": 2, "edges": 1}));
        assert!(left_health["revision"].as_f64().unwrap() > 0.0);
        assert_eq!(
            left_health["stats"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            ["nodes", "edges"]
        );

        let right_health = backend_health(
            &json!({"engagement_name": right, "kg_engagement": right}),
            &store,
        )
        .await;
        assert_eq!(right_health["ok"], true);
        assert_eq!(right_health["stats"], json!({"nodes": 1, "edges": 0}));

        let live_text = invoke_live_health(&left).await;
        let start = live_text.find('{').expect("live health json");
        let end = live_text.rfind('}').expect("live health json");
        let live_payload: Value = serde_json::from_str(&live_text[start..=end]).unwrap();
        assert_eq!(live_payload["ok"], true);
        assert_eq!(live_payload["backend"], "neo4j");
        assert_eq!(live_payload["stats"], json!({"nodes": 2, "edges": 1}));
        assert!(!live_text.contains("decepticon-graph"));
        assert!(live_payload["neo4j"].get("password").is_none());

        let graph = store.graph().await.unwrap();
        graph
            .run(
                query("MATCH (n) WHERE n.engagement IN [$left, $right] DETACH DELETE n")
                    .param("left", left.as_str())
                    .param("right", right.as_str()),
            )
            .await
            .unwrap();
    }
}
