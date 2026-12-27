//! Replays `packages/decepticon/tests/unit/research/test_rust_graph_store_parity.py`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use quantum_agent_harness::backends::{
    Backend, BackendCx, DeleteResult, DownloadResponse, EditResult, Fut, GlobResult, GrepResult,
    LsResult, ReadResult, WriteResult,
};
use quantum_agent_harness::prelude::{BackendRef, Fail};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::driver::{KgStore, Neo4jKgStore, Statement, refuse_write};
use super::graph::{Edge, KnowledgeGraph, Node};
use super::store::KgClient;
use super::{kinds, migrations};
use crate::python_tool::parity::{assert_units, outcome};
use crate::python_tool::{now_seconds, python_error};
use crate::reporting::scoped_io::ingest_sarif_scoped;

const FIXTURE: &str = include_str!("../../fixtures/parity-units/graph_store.json");
/// The whole second that Python's recorder stops the clock in.
const RECORDED_NOW: i64 = 1_700_000_000;

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn props(value: &Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

// ── In-memory graph ─────────────────────────────────────────────────────────

fn change(graph: &mut KnowledgeGraph, operation: &Value) -> Value {
    let args = &operation[1];
    match text(&operation[0]) {
        "node" => {
            let mut node = Node::new(text(args), text(&operation[2]), props(&operation[3]));
            node.created_at = graph.nodes.len() as f64;
            json!(graph.upsert_node(node).id)
        }
        "edge" => {
            let (dst, kind) = (text(&operation[2]), text(&operation[3]));
            let weight = operation[4].as_f64().unwrap();
            let edge = Edge::new(text(args), dst, kind, weight, props(&operation[5]));
            json!(graph.upsert_edge(edge).id)
        }
        "bulk" => {
            let nodes = args.as_array().unwrap().iter();
            let nodes = nodes.map(|node| Node::new(text(&node[0]), text(&node[1]), Map::new()));
            let edges = operation[2].as_array().unwrap().iter().map(|edge| {
                let (src, dst, kind) = (text(&edge[0]), text(&edge[1]), text(&edge[2]));
                Edge::new(src, dst, kind, 1.0, Map::new())
            });
            json!([
                graph.bulk_upsert_nodes(nodes),
                graph.bulk_upsert_edges(edges)
            ])
        }
        _ => json!(graph.remove_node(text(args))),
    }
}

fn ids(nodes: &[&Node]) -> Value {
    nodes.iter().map(|node| json!(node.id)).collect()
}

fn ask(graph: &KnowledgeGraph, query: &Value) -> Result<Value, Fail> {
    Ok(match text(&query[0]) {
        "by_kind" => ids(&graph.by_kind(text(&query[1]))),
        "find" => ids(&graph.find(query[1].as_str(), &props(&query[2]))),
        "neighbors" => {
            let direction = text(&query[3]).parse()?;
            let found = graph.neighbors(text(&query[1]), query[2].as_str(), direction);
            found
                .iter()
                .map(|(edge, node)| json!([edge.id, node.id]))
                .collect()
        }
        "adjacency" => {
            let adjacency = graph.adjacency().into_iter();
            let entries = adjacency.map(|(node, out)| {
                let out = out.iter().map(|(other, edge)| json!([other, edge.id]));
                (node.to_owned(), out.collect())
            });
            Value::Object(entries.collect())
        }
        "stats" => json!(Vec::from_iter(graph.ordered_stats())),
        "severity" => ids(&graph.vulnerabilities_by_severity(text(&query[1]))?),
        _ => {
            let depth = query[3].as_u64().unwrap() as usize;
            json!(Vec::from_iter(graph.iter_paths(
                text(&query[1]),
                text(&query[2]),
                depth
            )))
        }
    })
}

fn graph(args: &Value) -> Value {
    let mut graph = KnowledgeGraph::default();
    let changes = args["changes"].as_array().unwrap().iter();
    let changes: Vec<_> = changes.map(|entry| change(&mut graph, entry)).collect();
    let asks = args["asks"].as_array().unwrap().iter();
    let answers: Vec<_> = asks.map(|query| outcome(ask(&graph, query))).collect();
    let nodes = graph.nodes.values();
    let edges = graph.edges.values();
    json!({
        "changes": changes,
        "answers": answers,
        "nodes": nodes.map(|node| json!([node.id, node.label, node.props])).collect::<Vec<_>>(),
        "edges": edges.map(|edge| json!([edge.id, edge.weight, edge.props])).collect::<Vec<_>>(),
    })
}

fn vocabulary() -> Value {
    json!({
        "nodes": kinds::NODE_KINDS,
        "edges": kinds::EDGE_KINDS,
        "categories": kinds::TECHNOLOGY_CATEGORIES,
        "scores": kinds::SEVERITY_SCORE,
        "costs": kinds::SEVERITY_COST_MULTIPLIER,
    })
}

// ── Store ───────────────────────────────────────────────────────────────────

/// Keeps every statement and answers with the next recorded rows.
#[derive(Default)]
struct Recorder {
    replies: Mutex<VecDeque<Value>>,
    sent: Mutex<Vec<Value>>,
}

impl Recorder {
    fn new(replies: &Value) -> Arc<Self> {
        let replies = replies.as_array().into_iter().flatten().cloned().collect();
        Arc::new(Self {
            replies: Mutex::new(replies),
            ..Self::default()
        })
    }

    fn client(self: &Arc<Self>) -> KgClient {
        KgClient::new(self.clone())
    }

    fn run(&self, mode: &str, statement: Statement) -> Result<Vec<Value>, Fail> {
        let Statement { cypher, params } = statement;
        let sent = json!({"mode": mode, "cypher": cypher, "params": params});
        self.sent.lock().unwrap().push(sent);
        match self.replies.lock().unwrap().pop_front() {
            Some(Value::Array(rows)) => Ok(rows),
            Some(failure) => Err(python_error("ClientError", text(&failure))),
            None => Ok(Vec::new()),
        }
    }

    /// The reply and the statements, at the second the recorder stopped the clock.
    fn finish(&self, reply: Result<Value, Fail>) -> Value {
        let mut sent = std::mem::take(&mut *self.sent.lock().unwrap());
        let mut reply = outcome(reply);
        for statement in &mut sent {
            if let Some(now) = statement["params"].get_mut("now") {
                let written = now.as_i64().unwrap();
                assert!((written - now_seconds() as i64).abs() < 60);
                for revision in ["/returns/revision", "/returns/records/revision"] {
                    if let Some(Value::String(token)) = reply.pointer_mut(revision) {
                        *token = token.replace(&written.to_string(), &RECORDED_NOW.to_string());
                    }
                }
                *now = json!(RECORDED_NOW);
            }
        }
        json!({"reply": reply, "sent": sent})
    }
}

impl KgStore for Recorder {
    fn open<'a>(&'a self) -> Fut<'a, Result<(), Fail>> {
        Box::pin(async { Ok(()) })
    }

    fn load<'a>(&'a self, _: &'a str) -> Fut<'a, Result<KnowledgeGraph, Fail>> {
        Box::pin(async { Ok(KnowledgeGraph::default()) })
    }

    fn read(&self, statement: Statement) -> Fut<'_, Result<Vec<Value>, Fail>> {
        Box::pin(async move { self.run("read", statement) })
    }

    fn write(&self, transaction: Vec<Statement>) -> Fut<'_, Result<Vec<Vec<Value>>, Fail>> {
        let statements = transaction.into_iter();
        let rows = statements.map(|statement| self.run("write", statement));
        let rows = rows.collect();
        Box::pin(async { rows })
    }
}

fn block_on<T>(work: impl Future<Output = T>) -> T {
    tokio::runtime::Runtime::new().unwrap().block_on(work)
}

async fn snapshot(client: &KgClient, engagement: &str) -> Result<Value, Fail> {
    let found = client.snapshot(engagement).await?;
    let nodes = found.nodes.iter();
    let nodes = nodes.map(|(node, props)| json!([[node.kind, node.label], props]));
    let edges = found.edges.iter().map(|((src, dst, kind), props)| {
        json!([[src.kind, src.label], [dst.kind, dst.label], kind, props])
    });
    Ok(json!({
        "id": found.snapshot_id,
        "nodes": nodes.collect::<Vec<_>>(),
        "edges": edges.collect::<Vec<_>>(),
    }))
}

async fn call(client: &KgClient, args: &Value) -> Result<Value, Fail> {
    let (given, engagement) = (&args["args"], text(&args["engagement"]));
    let cypher = given["cypher"].as_str().unwrap_or_default();
    let params = given["params"].clone();
    match text(&args["method"]) {
        "execute_read" => Ok(json!(
            client.execute_read(cypher, params, engagement).await?
        )),
        "execute_write" => Ok(json!(
            client.execute_write(cypher, params, engagement).await?
        )),
        "revision" => Ok(json!(client.revision(engagement).await?)),
        "delete_stale" => {
            let before = given["before_unix"].as_i64().unwrap();
            Ok(json!(client.delete_stale(engagement, before).await?))
        }
        "snapshot" => snapshot(client, engagement).await,
        _ => {
            let observations = given["observations"].as_array().unwrap();
            let (by, episode) = (
                text(&given["created_by"]),
                text(&given["source_episode_id"]),
            );
            client
                .record_observations(observations, engagement, by, episode)
                .await
        }
    }
}

// ── Migrations and SARIF ────────────────────────────────────────────────────

fn migrate(args: &Value) -> Value {
    let recorder = Recorder::new(&args["rows"]);
    let files = args.get("files").and_then(Value::as_object);
    let root = tempfile::tempdir().unwrap();
    for (name, text) in files.into_iter().flatten() {
        std::fs::write(root.path().join(name), text.as_str().unwrap()).unwrap();
    }
    let chosen = match files {
        Some(_) => migrations::read_dir(root.path()).unwrap(),
        None => migrations::embedded(),
    };
    let applied = block_on(migrations::apply_migrations(&recorder.client(), &chosen));
    let mut actual = recorder.finish(applied.map(|names| json!(names)));
    for sent in actual["sent"].as_array_mut().unwrap() {
        if files.is_none() && sent["params"]["name"].is_null() {
            sent["cypher"] = json!(format!("{:x}", Sha256::digest(text(&sent["cypher"]))));
        }
    }
    actual
}

/// A sandbox that answers a download with recorded files.
struct Downloads {
    replies: Value,
    asked: Mutex<Vec<Vec<String>>>,
}

impl Downloads {
    fn reply(reply: &Value, asked: &str) -> DownloadResponse {
        let padding = " ".repeat(reply["padding"].as_u64().unwrap_or(0) as usize);
        let bytes = reply["bytes"].as_array().map(|bytes| {
            let bytes = bytes.iter().map(|byte| byte.as_u64().unwrap() as u8);
            bytes.collect()
        });
        let text = reply["text"].as_str();
        DownloadResponse {
            path: reply["path"].as_str().unwrap_or(asked).to_owned(),
            content: bytes.or(text.map(|text| format!("{text}{padding}").into_bytes())),
            error: reply["error"].as_str().map(str::to_owned),
        }
    }
}

fn unused<T>() -> T {
    panic!("the import only downloads")
}

impl Backend for Downloads {
    fn ls<'a>(&'a self, _: &'a mut BackendCx, _: &'a str) -> Fut<'a, Result<LsResult, Fail>> {
        unused()
    }

    fn read<'a>(
        &'a self,
        _: &'a mut BackendCx,
        _: &'a str,
        _: i64,
        _: i64,
    ) -> Fut<'a, Result<ReadResult, Fail>> {
        unused()
    }

    fn write<'a>(&'a self, _: &'a mut BackendCx, _: &'a str, _: &'a str) -> Fut<'a, WriteResult> {
        unused()
    }

    fn edit<'a>(
        &'a self,
        _: &'a mut BackendCx,
        _: &'a str,
        _: &'a str,
        _: &'a str,
        _: bool,
    ) -> Fut<'a, EditResult> {
        unused()
    }

    fn delete<'a>(&'a self, _: &'a mut BackendCx, _: &'a str) -> Fut<'a, DeleteResult> {
        unused()
    }

    fn grep<'a>(
        &'a self,
        _: &'a mut BackendCx,
        _: &'a str,
        _: Option<&'a str>,
        _: Option<&'a str>,
        _: Option<usize>,
    ) -> Fut<'a, GrepResult> {
        unused()
    }

    fn glob<'a>(
        &'a self,
        _: &'a mut BackendCx,
        _: &'a str,
        _: Option<&'a str>,
    ) -> Fut<'a, Result<GlobResult, Fail>> {
        unused()
    }

    fn download_files<'a>(
        &'a self,
        _: &'a mut BackendCx,
        paths: &'a [String],
    ) -> Fut<'a, Vec<DownloadResponse>> {
        self.asked.lock().unwrap().push(paths.to_vec());
        let replies = self.replies.as_array().unwrap().iter();
        let replies = replies.map(|reply| Self::reply(reply, &paths[0])).collect();
        Box::pin(async { replies })
    }
}

fn sarif(args: &Value) -> Value {
    let recorder = Recorder::new(&json!([[{"created": 2, "merged": 0}], [], [{"written": 1}]]));
    let downloads = Arc::new(Downloads {
        replies: args["replies"].clone(),
        asked: Mutex::default(),
    });
    let backend: BackendRef = downloads.clone();
    let reply = block_on(ingest_sarif_scoped(
        text(&args["path"]),
        &recorder.client(),
        &args["state"],
        Some(&args["config"]),
        &backend,
        "analyst",
        "call-1",
    ));
    let mut actual = recorder.finish(reply);
    actual["downloads"] = json!(*downloads.asked.lock().unwrap());
    actual
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[test]
fn graph_store_and_imports_match_recorded_python_results() {
    assert_units(FIXTURE, |name, args| match name {
        "vocabulary" => outcome(Ok(vocabulary())),
        "node_kind" => outcome(kinds::node_kind(args).map(Value::from)),
        "edge_kind" => outcome(kinds::edge_kind(args).map(Value::from)),
        "technology_key" => {
            let key = kinds::technology_key(text(&args[0]), text(&args[1]));
            outcome(key.map(Value::from))
        }
        "graph" => outcome(Ok(graph(args))),
        "client" => {
            let recorder = Recorder::new(&args["rows"]);
            let reply = block_on(call(&recorder.client(), args));
            outcome(Ok(recorder.finish(reply)))
        }
        "migrations" => outcome(Ok(migrate(args))),
        _ => outcome(Ok(sarif(args))),
    });
}

/// Python's `$` also matches before a final newline; the port does not.
#[test]
fn labels_with_a_final_newline_are_refused() {
    let recorder = Recorder::new(&Value::Null);
    let client = recorder.client();
    let host = [json!({"kind": "Host\n", "key": "k"})];
    let cases = [
        ("acme\n", [json!({"kind": "Host", "key": "k"})]),
        ("acme", host),
    ];
    for (engagement, observation) in cases {
        let written = client.record_observations(&observation, engagement, "a", "b");
        assert!(matches!(block_on(written), Err(Fail::Py("ValueError", _))));
    }
    assert!(recorder.sent.lock().unwrap().is_empty());
}

#[test]
fn reads_refuse_every_writing_clause() {
    let refused = |cypher: &str| refuse_write(&Statement::new(cypher.into(), json!({}))).is_err();
    for cypher in [
        "MERGE (n:Host)",
        "create (n:Host)",
        "MATCH (n) DETACH DELETE n",
        "MATCH (n)\nSET n.a = 1",
        "MATCH (n) REMOVE n.a",
        "DROP INDEX a",
        "LOAD  CSV FROM 'file' AS row RETURN row",
        "MATCH (n) FOREACH (x IN [1] | SET n.a = x)",
    ] {
        assert!(refused(cypher), "{cypher}");
    }
    for cypher in [
        "MATCH (n) WHERE n.set = 1 RETURN n.created AS merged",
        "MATCH (n) WHERE n.label = 'MERGE \\' SET' RETURN n",
        "MATCH (n:`DELETE`) RETURN n // SET later",
        "MATCH (n {create: $set}) RETURN \"DROP\"",
    ] {
        assert!(!refused(cypher), "{cypher}");
    }
}

/// Needs `DECEPTICON_NEO4J_*` for a disposable server.
#[tokio::test]
#[ignore = "needs a live Neo4j"]
async fn live_client_migrates_records_and_deletes() {
    let client = KgClient::new(Arc::new(Neo4jKgStore::default()));
    migrations::apply_migrations(&client, &migrations::embedded())
        .await
        .unwrap();
    let engagement = format!("live-{}", (now_seconds() * 1000.0) as u64);
    let observations = [
        json!({"kind": "Host", "key": "host::a", "edges_out": [{"to_key": "host::b", "kind": "EXPOSES"}]}),
        json!({"kind": "Host", "key": "host::b"}),
    ];
    let written = client
        .record_observations(&observations, &engagement, "recon", "call-1")
        .await
        .unwrap();
    assert_eq!(
        (&written["created"], &written["edges"]),
        (&json!(2), &json!(1))
    );
    let cutoff = now_seconds() as i64 + 10;
    assert_eq!(client.delete_stale(&engagement, cutoff).await.unwrap(), 2);
}
