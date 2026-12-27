//! Replays graph tool calls recorded by
//! `packages/decepticon/tests/unit/research/test_rust_kg_parity.py`.

use std::path::Path;
use std::sync::{Arc, Mutex};

use quantum_agent_harness::quantum_agent_llm::tool::ToolOutput;

use quantum_agent_harness::backends::Fut;

use super::*;
use crate::kg::driver::{Neo4jKgStore, refuse_write};
use crate::python_tool::parity;

/// A graph backend in memory that keeps what tools send to it.
#[derive(Default)]
pub(crate) struct FakeStore {
    failure: Option<(&'static str, String)>,
    graph: KnowledgeGraph,
    /// Lets a read query write, to reach what follows Neo4j's refusal.
    writable: bool,
    rows: Mutex<std::collections::VecDeque<Value>>,
    reads: Mutex<Vec<Statement>>,
    writes: Mutex<Vec<Vec<Statement>>>,
    engagements: Mutex<Vec<String>>,
}

impl KgStore for FakeStore {
    fn open<'a>(&'a self) -> Fut<'a, Result<(), Fail>> {
        let failure = self.failure.clone();
        Box::pin(
            async move { failure.map_or(Ok(()), |(kind, text)| Err(python_error(kind, text))) },
        )
    }

    fn load<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<KnowledgeGraph, Fail>> {
        self.engagements.lock().unwrap().push(engagement.into());
        Box::pin(async move { Ok(self.graph.clone()) })
    }

    fn read(&self, statement: Statement) -> Fut<'_, Result<Vec<Value>, Fail>> {
        let refusal = refuse_write(&statement).err().filter(|_| !self.writable);
        self.reads.lock().unwrap().push(statement);
        let rows = match refusal {
            Some(refusal) => Err(refusal),
            None => match self.rows.lock().unwrap().pop_front() {
                Some(Value::Array(rows)) => Ok(rows),
                Some(failure) => Err(python_error("ClientError", failure.to_string())),
                None => Ok(Vec::new()),
            },
        };
        Box::pin(async move { rows })
    }

    fn write(&self, transaction: Vec<Statement>) -> Fut<'_, Result<Vec<Vec<Value>>, Fail>> {
        let rows = vec![Vec::new(); transaction.len()];
        self.writes.lock().unwrap().push(transaction);
        Box::pin(async { Ok(rows) })
    }
}

impl FakeStore {
    fn seeded(case: &Value) -> Self {
        let mut graph = KnowledgeGraph::default();
        for node in case["graph"]["nodes"].as_array().into_iter().flatten() {
            let text = |name: &str| node[name].as_str().unwrap();
            graph.put(
                text("kind"),
                text("label"),
                text("key"),
                node["props"].clone(),
            );
        }
        for edge in case["graph"]["edges"].as_array().into_iter().flatten() {
            let end = |name: &str| {
                let (kind, key) = edge[name].as_str().unwrap().split_once("::").unwrap();
                Node::make(kind, "", key, Map::new()).id
            };
            let (kind, weight) = (
                edge["kind"].as_str().unwrap(),
                edge["weight"].as_f64().unwrap(),
            );
            graph.link(&end("src"), &end("dst"), kind, weight);
        }
        for (node, at) in graph.nodes.values_mut().zip(1..) {
            node.created_at = f64::from(at);
        }
        let failure = case["backend"].as_array().map(|failure| {
            let kind = match failure[0].as_str().unwrap() {
                "KGStoreConfigError" => CONFIG_ERROR,
                _ => UNAVAILABLE_ERROR,
            };
            (kind, failure[1].as_str().unwrap().to_owned())
        });
        let rows = case["rows"].as_array().into_iter().flatten();
        Self {
            failure,
            graph,
            writable: case["writable"] == true,
            rows: Mutex::new(rows.cloned().collect()),
            ..Self::default()
        }
    }

    /// What was written, in the short form the recorder keeps.
    fn written(&self, cypher: &Value) -> Value {
        let mut written = json!({"nodes": [], "edges": []});
        let mut engagements = self.engagements.lock().unwrap().clone();
        for (index, transaction) in self.writes.lock().unwrap().iter().enumerate() {
            for statement in transaction {
                let mut params = statement.params.clone();
                let node = params.contains_key("rows");
                let now = params.remove("now").unwrap();
                assert_eq!((node, now.is_i64()), (index == 0, index == 0));
                engagements.push(params["engagement"].as_str().unwrap().into());
                params.remove("engagement");
                assert_eq!(params.remove("created_by"), Some(json!("legacy_shim")));
                let (group, episode) = if node {
                    ("nodes", "source_episode_id")
                } else {
                    ("edges", "sep")
                };
                assert_eq!(params.remove(episode), Some(json!("legacy")));
                let template = cypher[group].as_str().unwrap();
                let (before, after) = template.split_once("{kind}").unwrap();
                let kind = statement.cypher.strip_prefix(before);
                let kind = kind
                    .and_then(|rest| rest.strip_suffix(after))
                    .expect("same Cypher");
                params.insert("kind".into(), json!(kind));
                written[group]
                    .as_array_mut()
                    .unwrap()
                    .push(Value::Object(params));
            }
        }
        engagements.dedup();
        written["engagements"] = json!(engagements);
        let reads = self.reads.lock().unwrap();
        written["reads"] = reads
            .iter()
            .map(|read| {
                let mut params = read.params.clone();
                if params.contains_key("now") {
                    params["now"] = json!("<time>");
                }
                json!({"cypher": read.cypher, "params": params})
            })
            .collect();
        written
    }
}

pub(crate) fn fixture(group: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures/parity-units")
        .join(format!("{group}.json"));
    crate::python_tool::parity::read_fixture(&std::fs::read_to_string(path).unwrap())
}

pub(crate) fn replace(value: &Value, from: &str, to: &str) -> Value {
    match value {
        Value::String(text) => json!(text.replace(from, to)),
        Value::Array(items) => items.iter().map(|item| replace(item, from, to)).collect(),
        Value::Object(map) => map
            .iter()
            .map(|(key, item)| (key.replace(from, to), replace(item, from, to)))
            .collect::<Map<_, _>>()
            .into(),
        other => other.clone(),
    }
}

/// Names the ids that depend on the workspace path, which are hashes of it.
fn name_ids(mut actual: Value) -> Value {
    let mut names = Vec::new();
    for batch in actual["written"]["nodes"].as_array().unwrap() {
        for row in batch["rows"].as_array().unwrap() {
            let (kind, key) = (
                batch["kind"].as_str().unwrap(),
                row["key"].as_str().unwrap(),
            );
            if key.contains("<workspace>") {
                let id = row["props"]["_legacy_id"].as_str().unwrap().to_owned();
                names.push((id, format!("<id of {kind} {key}>")));
            }
        }
    }
    let named = |id: &Value| names.iter().any(|(old, _)| id == old);
    for edge in actual["written"]["edges"].as_array_mut().unwrap() {
        if named(&edge["src"]) || named(&edge["dst"]) {
            edge["edge_key"] = json!("<edge id>");
        }
    }
    for (old, new) in &names {
        actual = replace(&actual, old, new);
    }
    actual
}

/// Files are text; `latin1` files hold one byte per character.
pub(crate) fn write_files(case: &Value, root: &Path) {
    for (group, latin1) in [("files", false), ("latin1", true)] {
        for (name, text) in case[group].as_object().into_iter().flatten() {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let text = text.as_str().unwrap();
            let bytes = if latin1 {
                text.chars().map(|ch| ch as u8).collect()
            } else {
                text.as_bytes().to_vec()
            };
            std::fs::write(path, bytes).unwrap();
        }
    }
}

/// Runs `tool` in a graph and keeps its exact result, or its error.
pub(crate) async fn call(tool: ToolRef, args: &Value, state: Value) -> Value {
    let kept = Arc::new(Mutex::new(Value::Null));
    let (result, inner) = (kept.clone(), tool.clone());
    let recorder = tool_fn(
        tool.name(),
        tool.description(),
        tool.args_schema().clone(),
        move |args, runtime: ToolRuntime| {
            let (tool, result) = (inner.clone(), result.clone());
            async move {
                let actual = match tool.invoke(args, runtime).await {
                    Ok(ToolOutput::Content(reply)) => json!({"reply": reply}),
                    Err(Fail::Py(kind, message)) => json!({"raises": kind, "message": message}),
                    _ => panic!("unexpected tool result"),
                };
                *result.lock().unwrap() = actual;
                Ok(json!("done"))
            }
        },
    )
    .into_ref();
    parity::invoke_with_state(vec![recorder], tool.name(), args.clone(), state).await;
    let actual = kept.lock().unwrap().clone();
    if actual.is_null() {
        // The harness checks arguments against the schema before the call.
        return json!({"raises": "ValidationError", "message": ""});
    }
    actual
}

/// Replays every case of a group; `make` builds its tools over a case's backend.
pub(crate) async fn replay(group: &str, make: impl Fn(&Value, &Store) -> Vec<ToolRef>) {
    let recorded = fixture(group);
    let specs = make(&Value::Null, &(Arc::new(FakeStore::default()) as Store));
    parity::assert_specs_match(&recorded, &specs);
    for tool in &specs {
        let covered = |case: &Value| case["tool"] == tool.name();
        assert!(
            recorded["cases"].as_array().unwrap().iter().any(covered),
            "{}",
            tool.name()
        );
    }
    for case in recorded["cases"].as_array().unwrap() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().to_str().unwrap();
        write_files(case, workspace.path());
        let store = Arc::new(FakeStore::seeded(case));
        let tools = make(
            &replace(case, "<workspace>", root),
            &(store.clone() as Store),
        );
        let tool = tools
            .into_iter()
            .find(|tool| case["tool"] == tool.name())
            .unwrap();
        let mut state = json!({"workspace_path": root});
        if let Some(engagement) = case["engagement"].as_str() {
            state["engagement_name"] = json!(engagement);
        }
        let args = replace(&case["args"], "<workspace>", root);
        let mut actual = call(tool, &args, state).await;
        actual["written"] = store.written(&recorded["cypher"]);
        let mut actual = name_ids(replace(&actual, root, "<workspace>"));
        let mut expected = case["expected"].clone();
        if expected["raises"] == "ValidationError" {
            // pydantic's wording changes with its version.
            actual["message"] = json!("");
            expected["message"] = json!("");
        }
        assert_eq!(actual, expected, "{}: {}", case["tool"], case["name"]);
    }
}

/// [`replay`] for tools that need only the graph.
pub(crate) async fn assert_replays(group: &str, make: fn(&Store) -> Vec<ToolRef>) {
    replay(group, |_, store| make(store)).await;
}

/// The first recorded reply of a group reaches the model unchanged.
pub(crate) async fn assert_runs_in_graph(group: &str, make: fn(&Store) -> Vec<ToolRef>) {
    let recorded = fixture(group);
    let case = &recorded["cases"][0];
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().to_str().unwrap();
    write_files(case, workspace.path());
    let store: Store = Arc::new(FakeStore::seeded(case));
    let reply = parity::invoke_with_state(
        make(&store),
        case["tool"].as_str().unwrap(),
        replace(&case["args"], "<workspace>", root),
        json!({"workspace_path": root}),
    )
    .await;
    let expected = replace(&case["expected"]["reply"], "<workspace>", root);
    assert!(reply.contains(expected.as_str().unwrap()), "{reply}");
}

#[test]
fn reserved_and_empty_keys_follow_the_python_store() {
    let props = json!({"created_by": "someone", "engagement": "other", "nested": {"a": [1]}});
    let mut graph = KnowledgeGraph::default();
    graph.put("Host", "h", "host::h", props);
    let plan = save_plan(&graph, "legacy", 1.0).unwrap();
    let row = &plan[0][0].params["rows"][0];
    assert_eq!(row["props"]["nested"], "{\"a\": [1]}");
    assert_eq!(row["props"].as_object().unwrap().len(), 2);
    let mut unnamed = KnowledgeGraph::default();
    unnamed.put("Host", "", "", json!({}));
    assert!(matches!(
        save_plan(&unnamed, "legacy", 1.0),
        Err(Fail::Py("ValueError", _))
    ));
}

/// Needs `DECEPTICON_NEO4J_*` for a disposable server.
#[tokio::test]
#[ignore = "needs a live Neo4j"]
async fn live_store_saves_and_loads_the_graph() {
    let store = Neo4jKgStore::default();
    let engagement = format!("live-{}", (now_seconds() * 1000.0) as u64);
    let state = json!({"engagement_name": engagement});
    for _ in 0..2 {
        let change = |graph: &mut KnowledgeGraph| {
            let props = json!({"tags": ["a"], "nested": {"x": 1}, "score": 1.5, "none": null});
            let host = graph.put("Host", "h", "host::h", props);
            let alias = graph.put("Host", "a", "host::a", json!({}));
            graph.link(&host, &alias, "EXPOSES", 0.5);
            Ok(json!(null))
        };
        transact(&store, &state, Box::new(change)).await.unwrap();
    }
    let loaded = store.load(&engagement).await.unwrap();
    assert_eq!((loaded.nodes.len(), loaded.edges.len()), (2, 1));
    let host = &loaded.nodes[&Node::make("Host", "", "host::h", Map::new()).id];
    assert_eq!(host.props["key"], "host::h");
    assert_eq!(host.props["nested"], "{\"x\": 1}");
    assert_eq!(host.props["score"], 1.5);
    let count = "MATCH (n) WHERE n.engagement = $engagement RETURN count(n) AS nodes";
    let params = json!({"engagement": engagement});
    let found = store
        .read(Statement::new(count.into(), params.clone()))
        .await
        .unwrap();
    assert_eq!(found, [json!({"nodes": 2})]);
    let write = Statement::new("MERGE (n:Host {engagement: $engagement})".into(), params);
    assert!(matches!(
        store.read(write).await,
        Err(Fail::Py("ClientError", _))
    ));
}
