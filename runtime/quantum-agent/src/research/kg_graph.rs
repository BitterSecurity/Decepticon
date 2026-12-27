//! The load, change and save cycle behind Python's `graph_transaction`.
//!
//! A tool changes an in-memory copy of the engagement graph; saving writes every
//! node and edge of that copy back, as the Python shim does.

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};

use super::kg_compat::{KG_TOOL_LOCK, unavailable};
pub(crate) use crate::kg::driver::{
    CONFIG_ERROR, KgStore, Statement, Store, UNAVAILABLE_ERROR, neo4j_store,
};
use crate::kg::graph::{Edge, KnowledgeGraph, Node};
use crate::kg::observations::{Origin, group, node_row, node_statement};
use crate::python_call::Args;
use crate::python_tool::{now_seconds, parameters_schema, pretty, python_error, truthy};
use crate::python_value::text;
use crate::reporting::kg::run_engagement;

const LEGACY_ENGAGEMENT: &str = "legacy";
const LEGACY_AUTHOR: &str = "legacy_shim";
const LEGACY_EPISODE: &str = "legacy";

// ── Saving ──────────────────────────────────────────────────────────────────

/// Python `_node_to_observation`: the id is kept for the edges to match on.
fn observation(node: &Node) -> Map<String, Value> {
    let key = node.props.get("key").filter(|key| truthy(key));
    let mut props = node.props.clone();
    props.shift_remove("key");
    props.insert("_legacy_id".into(), json!(node.id));
    Map::from_iter([
        ("kind".into(), json!(node.kind)),
        (
            "key".into(),
            json!(key.map_or_else(|| node.label.clone(), text)),
        ),
        ("label".into(), json!(node.label)),
        ("props".into(), Value::Object(props)),
    ])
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
            "created_by": LEGACY_AUTHOR,
            "sep": LEGACY_EPISODE,
        }),
    )
}

/// The transactions that save `graph`: all nodes in one, then one per edge.
fn save_plan(
    graph: &KnowledgeGraph,
    engagement: &str,
    now: f64,
) -> Result<Vec<Vec<Statement>>, Fail> {
    let origin = Origin {
        engagement,
        created_by: LEGACY_AUTHOR,
        episode: LEGACY_EPISODE,
        now: now as i64,
    };
    let rows = graph
        .nodes
        .values()
        .map(|node| node_row(&observation(node)));
    let nodes: Vec<_> = group(rows.collect::<Result<_, _>>()?)
        .into_iter()
        .map(|(kind, rows)| node_statement(&kind, rows, &origin))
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

#[cfg(test)]
pub(crate) mod tests;
