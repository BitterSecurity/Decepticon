//! The load, change and save cycle behind Python's `graph_transaction`.
//!
//! A tool changes an in-memory copy of the engagement graph; saving writes every
//! node and edge of that copy back, as the Python shim does.

use std::sync::Arc;

use neo4rs::{BoltType, ConfigBuilder, Graph, query};
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};
use tokio::sync::OnceCell;

use super::kg_compat::{KG_TOOL_LOCK, health_connect_config, unavailable};
use crate::python_call::Args;
use crate::python_json::dumps_ascii;
use crate::python_tool::{now_seconds, parameters_schema, pretty, python_error, truthy};
use crate::reporting::kg::{
    Edge, KnowledgeGraph, Node, edge_id, load_connected, python_str, rows, run_engagement,
};

const LEGACY_ENGAGEMENT: &str = "legacy";
pub(crate) const CONFIG_ERROR: &str = "KGStoreConfigError";
pub(crate) const UNAVAILABLE_ERROR: &str = "KGStoreUnavailableError";
const WRITE_REFUSED: &str = "{neo4j_code: Neo.ClientError.Statement.AccessMode} {message: Writing in read access mode not allowed. Attempted write to neo4j} {gql_status: 50N42} {gql_status_description: error: general processing exception - unexpected error. Unexpected error has occurred. See debug log for details.}";
/// Properties `record_observations` never takes from a caller.
const PROVENANCE: [&str; 5] = [
    "engagement",
    "firstseen",
    "lastupdated",
    "created_by",
    "source_episode_id",
];

// ── In-memory changes ───────────────────────────────────────────────────────

impl KnowledgeGraph {
    /// Adds a node or merges its properties into the node with the same id.
    pub(crate) fn put(&mut self, kind: &str, label: &str, key: &str, props: Value) -> String {
        let Value::Object(props) = props else {
            unreachable!("node properties are written as a JSON object");
        };
        let node = Node::make(kind, label, key, props);
        let id = node.id.clone();
        match self.nodes.get_mut(&id) {
            Some(existing) => {
                existing.props.extend(node.props);
                existing.label = node.label;
            }
            None => {
                self.nodes.insert(id.clone(), node);
            }
        }
        id
    }

    pub(crate) fn link(&mut self, src: &str, dst: &str, kind: &str, weight: f64) {
        self.link_edge(Edge::make(src, dst, kind, weight, Map::new()));
    }

    /// A link whose `key` lets it exist beside others of the same kind.
    pub(crate) fn link_keyed(&mut self, src: &str, dst: &str, kind: &str, weight: f64, key: &str) {
        let props = Map::from_iter([("key".to_owned(), json!(key))]);
        let mut edge = Edge::make(src, dst, kind, weight, props);
        edge.id = edge_id(src, dst, kind, key);
        self.link_edge(edge);
    }

    fn link_edge(&mut self, edge: Edge) {
        match self.edges.get_mut(&edge.id) {
            Some(existing) => {
                existing.weight = edge.weight;
                existing.props.extend(edge.props);
            }
            None => {
                self.edges.insert(edge.id.clone(), edge);
            }
        }
    }

    /// Counts in the order Python reports them: kinds as they first appear.
    pub(crate) fn ordered_stats(&self) -> Value {
        let mut counts = json!({"nodes": self.nodes.len(), "edges": self.edges.len()});
        let node_kinds = self
            .nodes
            .values()
            .map(|node| format!("node.{}", node.kind));
        let edge_kinds = self
            .edges
            .values()
            .map(|edge| format!("edge.{}", edge.kind));
        for name in node_kinds.chain(edge_kinds) {
            counts[&name] = json!(counts[&name].as_u64().unwrap_or(0) + 1);
        }
        counts
    }
}

// ── Saving ──────────────────────────────────────────────────────────────────

/// Fixed Cypher with its parameters.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Statement {
    pub cypher: String,
    pub params: Map<String, Value>,
}

impl Statement {
    pub(crate) fn new(cypher: String, params: Value) -> Self {
        let Value::Object(params) = params else {
            unreachable!("statement parameters are written as a JSON object");
        };
        Self { cypher, params }
    }
}

fn primitive(value: &Value) -> bool {
    matches!(value, Value::String(_) | Value::Number(_) | Value::Bool(_))
}

fn flatten(props: &Map<String, Value>) -> Map<String, Value> {
    let flat = |value: &Value| match value {
        Value::Array(items) if items.iter().all(primitive) => value.clone(),
        Value::Array(_) | Value::Object(_) => Value::String(dumps_ascii(value)),
        _ => value.clone(),
    };
    props
        .iter()
        .map(|(key, value)| (key.clone(), flat(value)))
        .collect()
}

fn node_row(node: &Node) -> Result<Value, Fail> {
    let key = match node.props.get("key").filter(|key| truthy(key)) {
        Some(key) => python_str(key),
        None => node.label.clone(),
    };
    if key.is_empty() {
        return Err(python_error(
            "ValueError",
            format!(
                "observation kind='{}' missing mandatory 'key' (deterministic dedup)",
                node.kind
            ),
        ));
    }
    let mut props = flatten(&node.props);
    props.shift_remove("key");
    props.insert("_legacy_id".into(), json!(node.id));
    for reserved in PROVENANCE {
        props.shift_remove(reserved);
    }
    let label = if node.label.is_empty() {
        &key
    } else {
        &node.label
    };
    Ok(json!({"kind": node.kind, "key": key, "label": label, "props": props}))
}

fn node_statement(kind: &str, rows: Vec<Value>, engagement: &str, now: f64) -> Statement {
    Statement::new(
        format!(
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
        ),
        json!({
            "rows": rows,
            "engagement": engagement,
            "now": now as i64,
            "created_by": "legacy_shim",
            "source_episode_id": "legacy",
        }),
    )
}

fn edge_statement(edge: &Edge, engagement: &str, now: f64) -> Statement {
    let kind = &edge.kind;
    Statement::new(
        format!(
            "MATCH (s) WHERE s.engagement = $engagement AND s._legacy_id = $src \
             MATCH (d) WHERE d.engagement = $engagement AND d._legacy_id = $dst \
             MERGE (s)-[r:{kind} {{key: $edge_key, engagement: $engagement}}]->(d) \
             ON CREATE SET r.firstseen = $now, r.lastupdated = $now,   \
             r.weight = $weight, r.created_by = $created_by,   \
             r.source_episode_id = $sep, r += $props \
             ON MATCH SET r.lastupdated = $now, r.weight = $weight"
        ),
        json!({
            "engagement": engagement,
            "src": edge.src,
            "dst": edge.dst,
            "edge_key": edge.id,
            "weight": edge.weight,
            "props": edge.props,
            "now": now,
            "created_by": "legacy_shim",
            "sep": "legacy",
        }),
    )
}

/// The transactions that save `graph`: all nodes in one, then one per edge.
fn save_plan(
    graph: &KnowledgeGraph,
    engagement: &str,
    now: f64,
) -> Result<Vec<Vec<Statement>>, Fail> {
    let mut by_kind: indexmap::IndexMap<&str, Vec<Value>> = indexmap::IndexMap::new();
    for node in graph.nodes.values() {
        by_kind.entry(&node.kind).or_default().push(node_row(node)?);
    }
    let nodes: Vec<_> = by_kind
        .into_iter()
        .map(|(kind, rows)| node_statement(kind, rows, engagement, now))
        .collect();
    let mut plan = Vec::new();
    if !nodes.is_empty() {
        plan.push(nodes);
    }
    for edge in graph.edges.values() {
        plan.push(vec![edge_statement(edge, engagement, now)]);
    }
    Ok(plan)
}

// ── Store ───────────────────────────────────────────────────────────────────

pub(crate) trait KgStore: Send + Sync {
    /// Python `get_store()`: fails without configuration or a usable driver.
    fn open<'a>(&'a self) -> Fut<'a, Result<(), Fail>>;
    fn load<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<KnowledgeGraph, Fail>>;
    /// Runs one statement in a read transaction and returns its rows.
    fn read(&self, statement: Statement) -> Fut<'_, Result<Vec<Value>, Fail>>;
    fn write(&self, transaction: Vec<Statement>) -> Fut<'_, Result<(), Fail>>;
}

pub(crate) type Store = Arc<dyn KgStore>;

pub(crate) fn resolve_engagement(state: &Value) -> Result<String, Fail> {
    run_engagement(state)
        .map(|label| label.unwrap_or_else(|| LEGACY_ENGAGEMENT.into()))
        .map_err(|error| python_error("ValueError", error))
}

pub(crate) async fn load(store: &dyn KgStore, engagement: &str) -> Result<KnowledgeGraph, Fail> {
    store.open().await?;
    store.load(engagement).await
}

pub(crate) async fn save(
    store: &dyn KgStore,
    graph: &KnowledgeGraph,
    engagement: &str,
) -> Result<(), Fail> {
    for transaction in save_plan(graph, engagement, now_seconds())? {
        store.write(transaction).await?;
    }
    Ok(())
}

pub(crate) type Change = Box<dyn FnOnce(&mut KnowledgeGraph) -> Result<Value, Fail> + Send>;

/// Python `with graph_transaction() as graph`: a failed change is not saved.
pub(crate) async fn transact(
    store: &dyn KgStore,
    state: &Value,
    change: Change,
) -> Result<Value, Fail> {
    let _guard = KG_TOOL_LOCK.lock().await;
    let engagement = resolve_engagement(state)?;
    let mut graph = load(store, &engagement).await?;
    let reply = change(&mut graph)?;
    save(store, &graph, &engagement).await?;
    Ok(reply)
}

/// What a tool does once its arguments are read.
pub(crate) enum Step {
    Reply(Value),
    Change(Change),
}

impl Step {
    pub(crate) fn change(
        change: impl FnOnce(&mut KnowledgeGraph) -> Result<Value, Fail> + Send + 'static,
    ) -> Result<Self, Fail> {
        Ok(Self::Change(Box::new(change)))
    }

    pub(crate) fn error(message: impl AsRef<str>) -> Result<Self, Fail> {
        Ok(Self::Reply(json!({"error": message.as_ref()})))
    }
}

pub(crate) type Prepare = fn(Args) -> Result<Step, Fail>;

/// Python `@kg_degrades`: a missing backend becomes a reply, other errors stay.
pub(crate) fn degraded(result: Result<Value, Fail>) -> Result<Value, Fail> {
    match result {
        Err(Fail::Py(CONFIG_ERROR | UNAVAILABLE_ERROR, detail)) => Ok(unavailable(detail)),
        other => other,
    }
}

/// Everything the model sees of a graph tool, and what it runs.
pub(crate) struct GraphTool<'a> {
    pub name: &'static str,
    pub description: &'a str,
    pub parameters: &'a [(&'a str, Option<Value>)],
    pub degrades: bool,
    pub prepare: Prepare,
}

pub(crate) fn graph_tool(store: &Store, tool: GraphTool) -> ToolRef {
    let GraphTool {
        name,
        description,
        parameters,
        degrades,
        prepare,
    } = tool;
    let store = store.clone();
    tool_fn(
        name,
        description,
        parameters_schema(parameters),
        move |values, runtime: ToolRuntime| {
            let store = store.clone();
            async move {
                let step = prepare(Args::new(name, &values))?;
                let reply = match step {
                    Step::Reply(reply) => Ok(reply),
                    Step::Change(change) => transact(store.as_ref(), &runtime.state, change).await,
                };
                let reply = if degrades { degraded(reply)? } else { reply? };
                Ok(Value::String(pretty(&reply)))
            }
        },
    )
    .into_ref()
}

// ── Neo4j ───────────────────────────────────────────────────────────────────

#[derive(Default)]
pub(crate) struct Neo4jKgStore {
    graph: OnceCell<Graph>,
}

pub(crate) fn neo4j_store() -> Store {
    Arc::new(Neo4jKgStore::default())
}

fn driver_fail(error: impl ToString) -> Fail {
    let message = error.to_string();
    let kind = if message.starts_with("Neo4j error") {
        "ClientError"
    } else {
        "ServiceUnavailable"
    };
    python_error(kind, message)
}

fn bound(statement: &Statement) -> Result<neo4rs::Query, Fail> {
    let mut bound = query(&statement.cypher);
    for (name, value) in &statement.params {
        let value = BoltType::try_from(value.clone())
            .map_err(|error| python_error("ValueError", error.to_string()))?;
        bound = bound.param(name, value);
    }
    Ok(bound)
}

impl Neo4jKgStore {
    async fn graph(&self) -> Result<&Graph, Fail> {
        self.graph
            .get_or_try_init(|| async {
                let (uri, user, password, database) =
                    health_connect_config().map_err(|error| python_error(CONFIG_ERROR, error))?;
                let refused = |error: neo4rs::Error| {
                    python_error(
                        UNAVAILABLE_ERROR,
                        format!("failed to open Neo4j driver at {uri}: {error}"),
                    )
                };
                let config = ConfigBuilder::default()
                    .uri(uri.as_str())
                    .user(user)
                    .password(password)
                    .db(database)
                    .build()
                    .map_err(refused)?;
                Graph::connect(config).await.map_err(refused)
            })
            .await
    }

    async fn write_once(&self, transaction: &[Statement]) -> Result<(), Fail> {
        let mut open = self.graph().await?.start_txn().await.map_err(driver_fail)?;
        for statement in transaction {
            let written = match bound(statement) {
                Ok(statement) => open.run(statement).await.map_err(driver_fail),
                Err(error) => Err(error),
            };
            if let Err(error) = written {
                return Err(match open.rollback().await {
                    Ok(()) => error,
                    Err(rollback) => driver_fail(format!("{error:?}; rollback failed: {rollback}")),
                });
            }
        }
        open.commit().await.map_err(driver_fail)
    }
}

/// Python runs raw queries in a read transaction, where Neo4j refuses writes.
/// This driver cannot open one, so the refusal is made here.
fn refuse_write(statement: &Statement) -> Result<(), Fail> {
    if statement.cypher.contains("MERGE ") {
        return Err(python_error("ClientError", WRITE_REFUSED));
    }
    Ok(())
}

/// Python's driver retries these on its own.
fn transient(error: &Fail) -> bool {
    matches!(error, Fail::Py(_, message) if message.contains("Neo.TransientError"))
}

impl KgStore for Neo4jKgStore {
    fn open<'a>(&'a self) -> Fut<'a, Result<(), Fail>> {
        Box::pin(async move { self.graph().await.map(|_| ()) })
    }

    fn load<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<KnowledgeGraph, Fail>> {
        Box::pin(async move {
            load_connected(self.graph().await?, engagement)
                .await
                .map_err(driver_fail)
        })
    }

    fn read(&self, statement: Statement) -> Fut<'_, Result<Vec<Value>, Fail>> {
        Box::pin(async move {
            refuse_write(&statement)?;
            rows(self.graph().await?, bound(&statement)?)
                .await
                .map_err(driver_fail)?
                .iter()
                .map(|row| row.to::<Value>().map_err(driver_fail))
                .collect()
        })
    }

    fn write(&self, transaction: Vec<Statement>) -> Fut<'_, Result<(), Fail>> {
        Box::pin(async move {
            for retry in 0..6 {
                match self.write_once(&transaction).await {
                    Err(error) if transient(&error) => {
                        tokio::time::sleep(std::time::Duration::from_millis(25 << retry)).await;
                    }
                    finished => return finished,
                }
            }
            self.write_once(&transaction).await
        })
    }
}

#[cfg(test)]
pub(crate) mod tests;
