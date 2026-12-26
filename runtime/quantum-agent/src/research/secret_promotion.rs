//! Puts validated secrets into the engagement graph as Credential and Secret
//! nodes. Only their redacted form is stored.

use std::sync::Arc;

use indexmap::IndexSet;
use neo4rs::{BoltType, Query, query};
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use super::bounty::{Neo4jGraphStore, graph_fail};
use super::kg_candidate::engagement;
use super::kg_record::flatten_props;
use super::python_text::{get_or, iterate, to_text};
use crate::python_tool::{
    error_json, now_seconds, object, pretty, python_error, text_arg, truthy, type_name,
};
use crate::reporting::kg::{Edge, KnowledgeGraph, Node, load_engagement_graph};

/// Keeps the reads and writes of parallel calls apart.
static GRAPH_LOCK: Mutex<()> = Mutex::const_new(());

/// Where the engagement graph is kept.
trait SecretGraph: Send + Sync {
    fn load<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<KnowledgeGraph, String>>;
    fn save<'a>(
        &'a self,
        engagement: &'a str,
        nodes: Vec<&'a Node>,
        edges: Vec<&'a Edge>,
    ) -> Fut<'a, Result<(), String>>;
}

impl SecretGraph for Neo4jGraphStore {
    fn load<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<KnowledgeGraph, String>> {
        Box::pin(async move {
            self.graph().await?;
            load_engagement_graph(engagement).await
        })
    }

    fn save<'a>(
        &'a self,
        engagement: &'a str,
        nodes: Vec<&'a Node>,
        edges: Vec<&'a Edge>,
    ) -> Fut<'a, Result<(), String>> {
        Box::pin(async move {
            let graph = self.graph().await?;
            let mut transaction = graph.start_txn().await.map_err(|error| error.to_string())?;
            for node in nodes {
                let statement = node_query(engagement, node)?;
                transaction
                    .run(statement)
                    .await
                    .map_err(|error| error.to_string())?;
            }
            for edge in edges {
                transaction
                    .run(edge_query(engagement, edge))
                    .await
                    .map_err(|error| error.to_string())?;
            }
            transaction
                .commit()
                .await
                .map_err(|error| error.to_string())
        })
    }
}

fn node_query(engagement: &str, node: &Node) -> Result<Query, String> {
    let props = Value::Object(flatten_props(Some(&json!(node.props)), false));
    let props = BoltType::try_from(props).map_err(|error| error.to_string())?;
    let key = node.props.get("key").filter(|key| truthy(key));
    Ok(query(&format!(
        "MERGE (n:{} {{key: $key, engagement: $engagement}}) \
         ON CREATE SET n.firstseen = $now \
         SET n.label = $label, n.lastupdated = $now, n.created_by = 'legacy_shim', \
             n.source_episode_id = 'legacy', n += $props, n._legacy_id = $id",
        node.kind
    ))
    .param("key", key.map_or_else(|| node.label.clone(), to_text))
    .param("engagement", engagement)
    .param("now", now_seconds())
    .param("label", node.label.as_str())
    .param("props", props)
    .param("id", node.id.as_str()))
}

fn edge_query(engagement: &str, edge: &Edge) -> Query {
    query(&format!(
        "MATCH (s) WHERE s.engagement = $engagement AND s._legacy_id = $src \
         MATCH (d) WHERE d.engagement = $engagement AND d._legacy_id = $dst \
         MERGE (s)-[r:{} {{key: $key, engagement: $engagement}}]->(d) \
         ON CREATE SET r.firstseen = $now, r.created_by = 'legacy_shim', \
             r.source_episode_id = 'legacy' \
         SET r.lastupdated = $now, r.weight = $weight",
        edge.kind
    ))
    .param("engagement", engagement)
    .param("src", edge.src.as_str())
    .param("dst", edge.dst.as_str())
    .param("key", edge.id.as_str())
    .param("now", now_seconds())
    .param("weight", edge.weight)
}

/// The graph after the promotion, and the ids it added or changed.
#[derive(Default)]
struct Promotion {
    graph: KnowledgeGraph,
    nodes: IndexSet<String>,
    edges: IndexSet<String>,
}

impl Promotion {
    fn upsert_node(&mut self, node: Node) -> String {
        let id = node.id.clone();
        self.nodes.insert(id.clone());
        match self.graph.nodes.get_mut(&id) {
            Some(existing) => {
                existing.label = node.label;
                existing.props.extend(node.props);
            }
            None => {
                self.graph.nodes.insert(id.clone(), node);
            }
        }
        id
    }

    fn upsert_edge(&mut self, edge: Edge) {
        self.edges.insert(edge.id.clone());
        match self.graph.edges.get_mut(&edge.id) {
            Some(existing) => existing.weight = edge.weight,
            None => {
                self.graph.edges.insert(edge.id.clone(), edge);
            }
        }
    }

    fn add_secrets(&mut self, secrets: &Value, source: &Value) -> Result<usize, Fail> {
        let source = if truthy(source) {
            let path = source.as_str().ok_or_else(|| {
                python_error("ValidationError", "label: Input should be a valid string")
            })?;
            Some(self.upsert_node(Node::make("SourceFile", path, path, Map::new())))
        } else {
            None
        };
        let secrets = iterate(secrets)?;
        for secret in &secrets {
            let id = self.upsert_node(secret_node(secret)?);
            if let Some(source) = &source {
                self.upsert_edge(Edge::make(source, &id, "LEAKS", 1.0, Map::new()));
            }
        }
        Ok(secrets.len())
    }

    /// Counts in the order that Python meets the kinds.
    fn stats(&self) -> Value {
        let mut stats = Map::new();
        stats.insert("nodes".into(), json!(self.graph.nodes.len()));
        stats.insert("edges".into(), json!(self.graph.edges.len()));
        let nodes = self.graph.nodes.values().map(|node| ("node", &node.kind));
        let edges = self.graph.edges.values().map(|edge| ("edge", &edge.kind));
        for (item, kind) in nodes.chain(edges) {
            let count = stats.entry(format!("{item}.{kind}")).or_insert(json!(0));
            *count = json!(count.as_u64().unwrap_or(0) + 1);
        }
        Value::Object(stats)
    }
}

fn secret_node(secret: &Value) -> Result<Node, Fail> {
    let secret = object(secret)?;
    let redacted = get_or(secret, "secret_redacted", json!("unknown"));
    let fallback = get_or(secret, "type", json!("unknown"));
    let pattern = get_or(secret, "pattern", fallback);
    let confidence = get_or(secret, "confidence", json!("pattern_match"));
    let (kind, severity) = match confidence.as_str() {
        Some("live_confirmed" | "admin_confirmed") => ("Credential", "critical"),
        Some("dead") => ("Secret", "info"),
        _ => ("Secret", "medium"),
    };
    let label = format!("{}:{}", to_text(&pattern), to_text(&redacted));
    let mut props = Map::new();
    props.insert("secret_type".into(), pattern);
    props.insert("confidence".into(), confidence);
    props.insert(
        "status".into(),
        get_or(secret, "status", json!("unvalidated")),
    );
    props.insert("severity".into(), json!(severity));
    let scope = get_or(secret, "scope_info", json!({}));
    let scope = scope.as_object().ok_or_else(|| {
        let kind = type_name(&scope);
        python_error(
            "AttributeError",
            format!("'{kind}' object has no attribute 'items'"),
        )
    })?;
    for (name, value) in scope {
        props.insert(format!("scope_{name}"), value.clone());
    }
    Ok(Node::make(kind, &label, &label, props))
}

async fn promote(store: &dyn SecretGraph, state: &Value, raw: &str) -> Result<String, Fail> {
    let (secrets, source) = match serde_json::from_str::<Value>(raw) {
        Err(_) => return Ok(error_json("Invalid JSON input")),
        Ok(Value::Object(report)) => (
            get_or(&report, "secrets", json!([])),
            get_or(&report, "source", json!("")),
        ),
        Ok(list @ Value::Array(_)) => (list, json!("")),
        Ok(_) => return Ok(error_json("Expected object or array")),
    };
    let engagement = engagement(state).map_err(|error| python_error("ValueError", error))?;
    let _guard = GRAPH_LOCK.lock().await;
    let mut promotion = Promotion {
        graph: store.load(engagement).await.map_err(graph_fail)?,
        ..Promotion::default()
    };
    let promoted = promotion.add_secrets(&secrets, &source)?;
    let graph = &promotion.graph;
    let nodes = promotion.nodes.iter().map(|id| &graph.nodes[id]).collect();
    let edges = promotion.edges.iter().map(|id| &graph.edges[id]).collect();
    store
        .save(engagement, nodes, edges)
        .await
        .map_err(graph_fail)?;
    Ok(pretty(
        &json!({"promoted": promoted, "stats": promotion.stats()}),
    ))
}

fn tool_with_store(store: Arc<dyn SecretGraph>) -> ToolRef {
    tool_fn(
        "promote_secrets_to_kg",
        "Promote validated secrets to the knowledge graph as Credential/Secret nodes.\n\nWHEN TO USE: After running ``validate_secrets`` or\n``validate_single_secret``, pass the output JSON to create persistent\nCredential nodes in the engagement knowledge graph.  Live-confirmed\nsecrets become Critical-severity Credential nodes; dead secrets become\nInfo-severity nodes.  Each node is connected via LEAKS edges to a\nSource node when ``source`` is present.\n\nArgs:\n    secrets_json: JSON string — either the full output of\n        ``validate_secrets`` or a list of individual secret dicts.\n\nReturns:\n    JSON string with ``promoted`` count and ``stats``.",
        json!({
            "type": "object",
            "properties": {"secrets_json": {"type": "string"}},
            "required": ["secrets_json"],
        }),
        move |args, runtime| {
            let store = Arc::clone(&store);
            async move {
                let raw = text_arg(&args, "secrets_json", "");
                promote(&*store, &runtime.state, raw).await.map(Value::String)
            }
        },
    )
    .into_ref()
}

pub(super) fn promote_tool() -> ToolRef {
    tool_with_store(Arc::new(Neo4jGraphStore::default()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_tool::parity;
    use crate::research::recon_replay::{expected, outcome};

    const CASES: &str = include_str!("../../fixtures/parity-units/recon_secret_promotion.json");

    /// Holds the graph of one recorded case and takes the writes.
    struct RecordedGraph {
        graph: std::sync::Mutex<KnowledgeGraph>,
        saved: std::sync::atomic::AtomicBool,
    }

    impl SecretGraph for RecordedGraph {
        fn load<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<KnowledgeGraph, String>> {
            assert_eq!(engagement, "acme");
            Box::pin(async move { Ok(self.graph.lock().unwrap().clone()) })
        }

        fn save<'a>(
            &'a self,
            _engagement: &'a str,
            nodes: Vec<&'a Node>,
            edges: Vec<&'a Edge>,
        ) -> Fut<'a, Result<(), String>> {
            self.saved.store(true, std::sync::atomic::Ordering::SeqCst);
            let mut graph = self.graph.lock().unwrap();
            for node in nodes {
                graph.nodes.insert(node.id.clone(), node.clone());
            }
            for edge in edges {
                graph.edges.insert(edge.id.clone(), edge.clone());
            }
            Box::pin(async { Ok(()) })
        }
    }

    fn recorded_graph(recorded: &Value) -> KnowledgeGraph {
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        let mut graph = KnowledgeGraph::default();
        for node in recorded["nodes"].as_array().into_iter().flatten() {
            let props = node["props"].as_object().unwrap().clone();
            let key = text(&props["key"]);
            let node = Node::make(&text(&node["kind"]), &text(&node["label"]), &key, props);
            graph.nodes.insert(node.id.clone(), node);
        }
        for edge in recorded["edges"].as_array().into_iter().flatten() {
            let [src, dst, kind] = ["src", "dst", "kind"].map(|key| text(&edge[key]));
            let weight = edge["weight"].as_f64().unwrap();
            let edge = Edge::make(&src, &dst, &kind, weight, Map::new());
            graph.edges.insert(edge.id.clone(), edge);
        }
        graph
    }

    fn dump(graph: &KnowledgeGraph) -> Value {
        let nodes: Vec<_> = graph
            .nodes
            .values()
            .map(|node| {
                json!({"id": node.id, "kind": node.kind, "label": node.label, "props": node.props})
            })
            .collect();
        let edges: Vec<_> = graph
            .edges
            .values()
            .map(|edge| {
                json!({
                    "id": edge.id, "src": edge.src, "dst": edge.dst,
                    "kind": edge.kind, "weight": edge.weight,
                })
            })
            .collect();
        json!({"nodes": nodes, "edges": edges})
    }

    #[tokio::test]
    async fn promotions_match_recorded_python_calls() {
        let recorded: Value = serde_json::from_str(CASES).unwrap();
        parity::assert_specs_match(&recorded, &[promote_tool()]);
        for case in recorded["cases"].as_array().unwrap() {
            let store = RecordedGraph {
                graph: recorded_graph(&case["graph"]).into(),
                saved: false.into(),
            };
            let raw = case["args"]["secrets_json"].as_str().unwrap();
            let state = json!({"engagement_name": "acme"});
            let result = promote(&store, &state, raw).await;
            assert_eq!(outcome(result), expected(case), "{}", case["name"]);
            let saved = store
                .saved
                .into_inner()
                .then(|| dump(&store.graph.lock().unwrap()));
            assert_eq!(saved.as_ref(), case.get("graph_after"), "{}", case["name"]);
        }
    }

    #[tokio::test]
    async fn an_unbound_engagement_is_refused_before_the_graph_is_read() {
        let store = RecordedGraph {
            graph: KnowledgeGraph::default().into(),
            saved: false.into(),
        };
        let result = promote(&store, &json!({}), "[]").await;
        assert!(matches!(result, Err(Fail::Py("ValueError", _))));
    }

    #[tokio::test]
    async fn graph_call_reports_bad_json() {
        let args = json!({"secrets_json": "{"});
        let reply =
            parity::invoke_in_graph(vec![promote_tool()], "promote_secrets_to_kg", args, None)
                .await;
        assert!(reply.contains("Invalid JSON input"), "{reply}");
    }
}
