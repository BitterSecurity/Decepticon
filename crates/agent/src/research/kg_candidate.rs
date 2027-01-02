//! Engagement-scoped Neo4j candidate writes for the vulnerability scanner.

use std::collections::BTreeMap;
use std::sync::Arc;

use neo4rs::{ConfigBuilder, Graph, query};
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};

const CANDIDATE_CONSTRAINT: &str = "CREATE CONSTRAINT candidate_key_engagement IF NOT EXISTS \
FOR (n:Candidate) REQUIRE (n.key, n.engagement) IS UNIQUE";

const UPSERT_CANDIDATE: &str = "\
MERGE (n:Candidate {key: $key, engagement: $engagement}) \
ON CREATE SET n.firstseen = $now \
SET n.label = $label, n.lastupdated = $now, n.created_by = $created_by, \
    n.source_episode_id = $episode, n._legacy_id = $id, n.path = $path, \
    n.line = $line, n.sink_kind = $sink_kind, n.score = $score, \
    n.status = 'pending', n.severity = $severity, \
    n.reason = CASE WHEN $reason = '' THEN n.reason ELSE $reason END \
WITH n \
OPTIONAL MATCH (repo) WHERE $repo <> '' AND repo._legacy_id = $repo \
    AND repo.engagement = $engagement \
FOREACH (_ IN CASE WHEN repo IS NULL THEN [] ELSE [1] END | \
    MERGE (n)-[r:DEFINED_IN {key: $edge_key, engagement: $engagement}]->(repo) \
    ON CREATE SET r.firstseen = $now, r.created_by = $created_by, \
        r.source_episode_id = $episode \
    SET r.lastupdated = $now, r.weight = 1.0) \
WITH DISTINCT n \
CALL { WITH n MATCH (m) WHERE m.engagement = $engagement \
    WITH head(labels(m)) AS kind, count(*) AS c \
    RETURN collect({kind: kind, count: c}) AS node_rows, sum(c) AS nodes } \
CALL { WITH n OPTIONAL MATCH ()-[r]->() WHERE r.engagement = $engagement \
    WITH type(r) AS kind, count(r) AS c \
    RETURN collect(CASE WHEN kind IS NULL THEN null ELSE {kind: kind, count: c} END) \
        AS edge_rows, sum(c) AS edges } \
RETURN n.label AS label, n.severity AS severity, node_rows, nodes, edge_rows, edges";

fn legacy_id(input: &str) -> String {
    let digest = Sha1::digest(input.as_bytes());
    let mut id = String::with_capacity(16);
    for byte in &digest[..8] {
        id.push_str(&format!("{byte:02x}"));
    }
    id
}

#[derive(Clone, Debug, PartialEq)]
struct Candidate {
    path: String,
    line: i64,
    score: f64,
    sink_kind: String,
    reason: String,
    repo: String,
    key: String,
    id: String,
    edge_key: String,
    label: String,
    severity: &'static str,
}

impl Candidate {
    fn from_args(args: &Map<String, Value>) -> Result<Self, String> {
        let required_string = |key: &str| {
            args.get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| format!("{key} must be a string"))
        };
        let path = required_string("path")?;
        let line = args
            .get("line")
            .and_then(Value::as_i64)
            .ok_or("line must be an integer")?;
        let score = args
            .get("score")
            .and_then(Value::as_f64)
            .filter(|score| score.is_finite())
            .ok_or("score must be a finite number")?;
        let sink_kind = required_string("sink_kind")?;
        let optional_string = |key: &str| match args.get(key) {
            None => Ok(String::new()),
            Some(value) => value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{key} must be a string")),
        };
        let reason = optional_string("reason")?;
        let repo = optional_string("repo")?;
        let key = format!("{path}:{line}:{sink_kind}");
        let id = legacy_id(&format!("Candidate::{key}"));
        let edge_key = legacy_id(&format!("{id}->DEFINED_IN->{repo}::"));
        let name = std::path::Path::new(&path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let label = format!("{sink_kind}@{name}:{line}");
        let severity = if score >= 0.85 {
            "high"
        } else if score >= 0.60 {
            "medium"
        } else {
            "low"
        };
        Ok(Self {
            path,
            line,
            score,
            sink_kind,
            reason,
            repo,
            key,
            id,
            edge_key,
            label,
            severity,
        })
    }
}

pub(crate) fn engagement(state: &Value) -> Result<&str, String> {
    let kg_label = state
        .get("kg_engagement")
        .and_then(Value::as_str)
        .filter(|label| !label.is_empty());
    let name = state
        .get("engagement_name")
        .and_then(Value::as_str)
        .filter(|label| !label.is_empty());
    if let (Some(kg_label), Some(name)) = (kg_label, name)
        && kg_label != name
    {
        return Err("kg_engagement does not match engagement_name".into());
    }
    let label = name
        .or(kg_label)
        .ok_or("kg_engagement is not set on agent state")?;
    let label = label.trim();
    let bytes = label.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 128
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err("invalid kg_engagement label".into());
    }
    Ok(label)
}

#[derive(Debug, Deserialize)]
struct StatRow {
    kind: String,
    count: i64,
}

struct CandidateResult {
    stats: BTreeMap<String, i64>,
}

trait CandidateStore: Send + Sync {
    fn upsert<'a>(
        &'a self,
        engagement: &'a str,
        candidate: &'a Candidate,
        episode: &'a str,
    ) -> Fut<'a, Result<CandidateResult, String>>;
}

pub struct Neo4jCandidateStore {
    graph: Graph,
}

impl Neo4jCandidateStore {
    /// Connect using the same Neo4j environment variables as the Python KG store.
    pub async fn from_env() -> Result<Self, String> {
        let required = |key: &str| {
            std::env::var(key)
                .ok()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| format!("missing required {key}"))
        };
        let uri = required("DECEPTICON_NEO4J_URI")?;
        let user = required("DECEPTICON_NEO4J_USER")?;
        let password = required("DECEPTICON_NEO4J_PASSWORD")?;
        let db = std::env::var("DECEPTICON_NEO4J_DATABASE")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "neo4j".into());
        let config = ConfigBuilder::default()
            .uri(uri)
            .user(user)
            .password(password)
            .db(db)
            .build()
            .map_err(|error| error.to_string())?;
        let graph = Graph::connect(config)
            .await
            .map_err(|error| format!("Neo4j connection failed: {error}"))?;
        graph
            .run(query(CANDIDATE_CONSTRAINT))
            .await
            .map_err(|error| format!("Neo4j candidate constraint failed: {error}"))?;
        Ok(Self { graph })
    }
}

impl CandidateStore for Neo4jCandidateStore {
    fn upsert<'a>(
        &'a self,
        engagement: &'a str,
        candidate: &'a Candidate,
        episode: &'a str,
    ) -> Fut<'a, Result<CandidateResult, String>> {
        Box::pin(async move {
            let mut retries = 0u32;
            loop {
                let result: Result<CandidateResult, String> = async {
                    let now = chrono::Utc::now().timestamp();
                    let statement = query(UPSERT_CANDIDATE)
                        .param("engagement", engagement)
                        .param("key", candidate.key.as_str())
                        .param("now", now)
                        .param("created_by", "scanner")
                        .param("episode", episode)
                        .param("id", candidate.id.as_str())
                        .param("label", candidate.label.as_str())
                        .param("path", candidate.path.as_str())
                        .param("line", candidate.line)
                        .param("sink_kind", candidate.sink_kind.as_str())
                        .param("score", candidate.score)
                        .param("severity", candidate.severity)
                        .param("reason", candidate.reason.as_str())
                        .param("repo", candidate.repo.as_str())
                        .param("edge_key", candidate.edge_key.as_str());
                    let mut stream = self
                        .graph
                        .execute(statement)
                        .await
                        .map_err(|error| format!("candidate write failed: {error}"))?;
                    let row = stream
                        .next()
                        .await
                        .map_err(|error| format!("candidate response failed: {error}"))?
                        .ok_or("candidate write returned no row")?;
                    if stream
                        .next()
                        .await
                        .map_err(|error| format!("candidate completion failed: {error}"))?
                        .is_some()
                    {
                        return Err("candidate write returned multiple rows".into());
                    }
                    let nodes: i64 = row.get("nodes").map_err(|error| error.to_string())?;
                    let edges: i64 = row.get("edges").map_err(|error| error.to_string())?;
                    let node_rows: Vec<StatRow> =
                        row.get("node_rows").map_err(|error| error.to_string())?;
                    let edge_rows: Vec<StatRow> =
                        row.get("edge_rows").map_err(|error| error.to_string())?;
                    let mut stats =
                        BTreeMap::from([("nodes".into(), nodes), ("edges".into(), edges)]);
                    for StatRow { kind, count } in node_rows {
                        stats.insert(format!("node.{kind}"), count);
                    }
                    for StatRow { kind, count } in edge_rows {
                        stats.insert(format!("edge.{kind}"), count);
                    }
                    Ok(CandidateResult { stats })
                }
                .await;
                match result {
                    Ok(value) => return Ok(value),
                    Err(error)
                        if retries < 6
                            && error
                                .contains("Neo.TransientError.Transaction.DeadlockDetected") =>
                    {
                        let delay_ms = (25u64 << retries)
                            + u64::from(episode.as_bytes().last().copied().unwrap_or(0) % 17);
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        retries += 1;
                    }
                    Err(error) => return Err(error),
                }
            }
        })
    }
}

#[derive(Default)]
struct LazyNeo4jCandidateStore {
    inner: tokio::sync::OnceCell<Neo4jCandidateStore>,
}

impl CandidateStore for LazyNeo4jCandidateStore {
    fn upsert<'a>(
        &'a self,
        engagement: &'a str,
        candidate: &'a Candidate,
        episode: &'a str,
    ) -> Fut<'a, Result<CandidateResult, String>> {
        Box::pin(async move {
            let store = self
                .inner
                .get_or_try_init(Neo4jCandidateStore::from_env)
                .await?;
            store.upsert(engagement, candidate, episode).await
        })
    }
}

fn tool_with_store(store: Arc<dyn CandidateStore>) -> ToolRef {
    tool_fn(
        "kg_add_candidate",
        "Save a top-ranked scanner hit as an engagement-scoped Candidate in Neo4j.",
        json!({"type":"object","properties":{
            "path":{"type":"string"}, "line":{"type":"integer"},
            "score":{"type":"number"}, "sink_kind":{"type":"string"},
            "reason":{"type":"string","default":""},
            "repo":{"type":"string","default":""}
        },"required":["path","line","score","sink_kind"]}),
        move |args, runtime| {
            let store = store.clone();
            async move {
                let engagement =
                    engagement(&runtime.state).map_err(|error| Fail::Py("ValueError", error))?;
                let candidate =
                    Candidate::from_args(&args).map_err(|error| Fail::Py("ValueError", error))?;
                let result = store
                    .upsert(engagement, &candidate, &runtime.tool_call_id)
                    .await
                    .map_err(|error| Fail::Py("RuntimeError", error))?;
                Ok::<_, Fail>(Value::String(
                    json!({
                        "id": candidate.id,
                        "kind": "Candidate",
                        "label": candidate.label,
                        "severity": candidate.severity,
                        "stats": result.stats,
                    })
                    .to_string(),
                ))
            }
        },
    )
    .into_ref()
}

/// Build the scanner candidate writer after the host has connected to Neo4j.
pub fn neo4j_tool(store: Arc<Neo4jCandidateStore>) -> ToolRef {
    tool_with_store(store)
}

/// Connect on the first candidate write so graph registration stays independent
/// of Neo4j startup order.
pub fn lazy_neo4j_tool() -> ToolRef {
    tool_with_store(Arc::new(LazyNeo4jCandidateStore::default()))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };

    use super::*;
    use crate::{AgentBuild, build_agent};

    #[derive(Default)]
    struct RecordingStore(Mutex<Vec<(String, Candidate, String)>>);

    impl CandidateStore for RecordingStore {
        fn upsert<'a>(
            &'a self,
            engagement: &'a str,
            candidate: &'a Candidate,
            episode: &'a str,
        ) -> Fut<'a, Result<CandidateResult, String>> {
            Box::pin(async move {
                self.0.lock().unwrap().push((
                    engagement.to_owned(),
                    candidate.clone(),
                    episode.to_owned(),
                ));
                Ok(CandidateResult {
                    stats: BTreeMap::from([
                        ("nodes".into(), 1),
                        ("edges".into(), 0),
                        ("node.Candidate".into(), 1),
                    ]),
                })
            })
        }
    }

    #[test]
    fn candidate_matches_python_id_and_severity_buckets() {
        let fixture = json!({"path":"/workspace/repo/app.py","line":17,
            "score":0.85,"sink_kind":"sql","reason":"tainted"});
        let candidate = Candidate::from_args(fixture.as_object().unwrap()).unwrap();
        assert_eq!(candidate.key, "/workspace/repo/app.py:17:sql");
        assert_eq!(candidate.id, "330b8d305e9d46f1");
        assert_eq!(candidate.label, "sql@app.py:17");
        assert_eq!(candidate.severity, "high");
        assert_eq!(candidate.reason, "tainted");
        let linked_args = json!({"path":"/workspace/repo/app.py",
            "line":17,"score":0.85,"sink_kind":"sql","repo":"abc123"});
        let linked = Candidate::from_args(linked_args.as_object().unwrap()).unwrap();
        assert_eq!(linked.edge_key, "9a61ce61096df9a1");
        assert_eq!(
            Candidate::from_args(
                json!({"score":0.60,"path":"a","line":1,"sink_kind":"xss"})
                    .as_object()
                    .unwrap()
            )
            .unwrap()
            .severity,
            "medium"
        );
        assert_eq!(
            Candidate::from_args(
                json!({"score":0.59,"path":"a","line":1,"sink_kind":"xss"})
                    .as_object()
                    .unwrap()
            )
            .unwrap()
            .severity,
            "low"
        );
    }

    #[test]
    fn cypher_scopes_candidate_and_optional_repo_edge() {
        assert!(
            UPSERT_CANDIDATE.contains("MERGE (n:Candidate {key: $key, engagement: $engagement})")
        );
        assert!(
            UPSERT_CANDIDATE.contains("repo._legacy_id = $repo AND repo.engagement = $engagement")
        );
        assert!(
            UPSERT_CANDIDATE.contains("[r:DEFINED_IN {key: $edge_key, engagement: $engagement}]")
        );
        assert!(UPSERT_CANDIDATE.contains("r.engagement = $engagement"));
    }

    #[tokio::test]
    async fn quantum_tool_uses_state_engagement_and_preserves_json_response() {
        let store = Arc::new(RecordingStore::default());
        let args = json!({"path":"/workspace/repo/app.py","line":17,
            "score":0.85,"sink_kind":"sql","engagement":"forged"});
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "kg_add_candidate",
                        args,
                        "candidate-1",
                    )],
                ),
                json!("Saved."),
            ])),
            role: "scanner".into(),
            system_prompt: "Save candidate.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: vec![tool_with_store(store.clone())],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .unwrap();
        let result = Arc::new(graph)
            .invoke(json!({
                "messages":[{"role":"user","content":"Save candidate"}],
                "kg_engagement":"engagement-1",
                "engagement_name":"engagement-1"
            }))
            .await
            .unwrap()
            .value;
        let calls = store.0.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "engagement-1");
        assert_eq!(calls[0].1.key, "/workspace/repo/app.py:17:sql");
        assert_eq!(calls[0].2, "candidate-1");
        assert!(result["messages"].to_string().contains("node.Candidate"));
        assert!(
            result["messages"]
                .to_string()
                .contains("UNTRUSTED_TOOL_OUTPUT")
        );
    }

    #[tokio::test]
    async fn quantum_tool_rejects_foreign_kg_scope_before_upsert() {
        let store = Arc::new(RecordingStore::default());
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "kg_add_candidate",
                        json!({"path":"/workspace/app.py","line":1,"score":0.8,"sink_kind":"sql"}),
                        "candidate-foreign",
                    )],
                ),
                json!("done"),
            ])),
            role: "scanner".into(),
            system_prompt: "Save candidate.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: vec![tool_with_store(store.clone())],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .unwrap();
        let error = Arc::new(graph)
            .invoke(json!({
                "messages":[{"role":"user","content":"Save candidate"}],
                "engagement_name":"owned","kg_engagement":"foreign"
            }))
            .await
            .expect_err("foreign KG scope is rejected");
        assert!(store.0.lock().unwrap().is_empty());
        assert!(format!("{error:?}").contains("kg_engagement does not match engagement_name"));
    }

    #[test]
    fn rejects_missing_or_malformed_trusted_scope() {
        assert!(engagement(&json!({})).is_err());
        assert!(engagement(&json!({"kg_engagement":"bad/label"})).is_err());
        assert_eq!(engagement(&json!({"engagement_name":"eng.1"})), Ok("eng.1"));
        assert!(engagement(&json!({"engagement_name":"eng.1","kg_engagement":"foreign"})).is_err());
        assert_eq!(
            engagement(&json!({"kg_engagement":"standalone"})),
            Ok("standalone")
        );
    }

    #[tokio::test]
    #[ignore = "requires an isolated local Neo4j instance and DECEPTICON_KG_LIVE_TEST=1"]
    async fn live_neo4j_candidate_write_is_scoped_and_concurrent() {
        assert_eq!(std::env::var("DECEPTICON_KG_LIVE_TEST").as_deref(), Ok("1"));
        let uri = std::env::var("DECEPTICON_NEO4J_URI").unwrap();
        let port = uri
            .strip_prefix("bolt://localhost:")
            .or_else(|| uri.strip_prefix("bolt://127.0.0.1:"))
            .expect("live test requires an exact loopback Bolt host");
        assert!(port.parse::<u16>().is_ok());
        let store = Arc::new(Neo4jCandidateStore::from_env().await.unwrap());
        let unique = format!(
            "kg-test-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_millis()
        );
        let foreign = format!("{unique}-foreign");
        let repo_id = format!("{unique}-repo");
        store
            .graph
            .run(
                query("CREATE (:Repository {_legacy_id: $id, engagement: $engagement})")
                    .param("id", repo_id.as_str())
                    .param("engagement", foreign.as_str()),
            )
            .await
            .unwrap();
        let args = json!({"path":format!("/workspace/{unique}/app.py"),
            "line":17,"score":0.85,"sink_kind":"sql","repo":repo_id});
        let candidate = Candidate::from_args(args.as_object().unwrap()).unwrap();

        let first = store.upsert(&unique, &candidate, "live-1").await.unwrap();
        assert_eq!(first.stats["nodes"], 1);
        assert_eq!(first.stats["edges"], 0);
        store
            .graph
            .run(
                query("CREATE (:Repository {_legacy_id: $id, engagement: $engagement})")
                    .param("id", repo_id.as_str())
                    .param("engagement", unique.as_str()),
            )
            .await
            .unwrap();

        let (a, b, c, d) = tokio::join!(
            store.upsert(&unique, &candidate, "live-2"),
            store.upsert(&unique, &candidate, "live-3"),
            store.upsert(&unique, &candidate, "live-4"),
            store.upsert(&unique, &candidate, "live-5"),
        );
        for result in [a, b, c, d] {
            let result = result.unwrap();
            assert_eq!(result.stats["nodes"], 2);
            assert_eq!(result.stats["edges"], 1);
        }
        let mut rows = store
            .graph
            .execute(
                query(
                    "MATCH (n:Candidate {key: $key, engagement: $engagement}) \
                     OPTIONAL MATCH (n)-[r:DEFINED_IN]->(repo) \
                     RETURN count(DISTINCT n) AS candidates, count(r) AS edges, \
                     collect(DISTINCT repo.engagement) AS targets",
                )
                .param("key", candidate.key.as_str())
                .param("engagement", unique.as_str()),
            )
            .await
            .unwrap();
        let row = rows.next().await.unwrap().unwrap();
        assert_eq!(row.get::<i64>("candidates").unwrap(), 1);
        assert_eq!(row.get::<i64>("edges").unwrap(), 1);
        assert_eq!(
            row.get::<Vec<String>>("targets").unwrap(),
            vec![unique.clone()]
        );

        let graph_args = json!({"path":format!("/workspace/{unique}/graph.py"),
            "line":23,"score":0.7,"sink_kind":"xss","repo":repo_id});
        let graph_candidate = Candidate::from_args(graph_args.as_object().unwrap()).unwrap();
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "kg_add_candidate",
                        graph_args,
                        "live-graph-1",
                    )],
                ),
                json!("Saved."),
            ])),
            role: "scanner".into(),
            system_prompt: "Save candidate.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: vec![neo4j_tool(store.clone())],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .unwrap();
        let graph_result = Arc::new(graph)
            .invoke(
                json!({"messages":[{"role":"user","content":"Save candidate"}],
                "kg_engagement":unique}),
            )
            .await
            .unwrap()
            .value;
        assert!(
            graph_result["messages"]
                .to_string()
                .contains("UNTRUSTED_TOOL_OUTPUT")
        );
        assert!(
            graph_result["messages"]
                .to_string()
                .contains("node.Candidate")
        );
        let mut rows = store
            .graph
            .execute(
                query(
                    "MATCH (n:Candidate {_legacy_id: $id, engagement: $engagement}) \
                     RETURN n.source_episode_id AS episode, n.created_by AS creator, \
                     n.severity AS severity",
                )
                .param("id", graph_candidate.id.as_str())
                .param("engagement", unique.as_str()),
            )
            .await
            .unwrap();
        let row = rows.next().await.unwrap().unwrap();
        assert_eq!(row.get::<String>("episode").unwrap(), "live-graph-1");
        assert_eq!(row.get::<String>("creator").unwrap(), "scanner");
        assert_eq!(row.get::<String>("severity").unwrap(), "medium");

        for engagement in [&unique, &foreign] {
            store
                .graph
                .run(
                    query("MATCH (n {engagement: $engagement}) DETACH DELETE n")
                        .param("engagement", engagement.as_str()),
                )
                .await
                .unwrap();
        }
    }
}
