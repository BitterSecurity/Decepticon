//! Unattached Quantum port of Python `patch_propose` and `patch_verify`.
//!
//! Role inventories do not register these tools. Graph reads and writes stay
//! engagement-scoped. `patch_verify` runs commands through an injected sandbox.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use indexmap::IndexMap;
use neo4rs::{BoltType, ConfigBuilder, Graph, Row, query};
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};
use tokio::sync::{Mutex, OnceCell};

use crate::research::kg_candidate::engagement;
use crate::research::kg_record::{CANONICAL_EDGE_KINDS, CANONICAL_KINDS, legacy_id};
use crate::research::validate_finding::pattern_matches;
use crate::sandbox::client::{SandboxDaemonClient, SandboxSessionError, normalize_workspace};
use crate::sandbox::local::LocalBindingResolver;

const RUNNER_TIMEOUT_SECONDS: f64 = 120.0;
const COMMAND_TIMEOUT_SECONDS: i64 = 60;
const POC_SESSION: &str = "poc";
const POC_ERR_TIMEOUT: &str = "[POC_TIMEOUT]";
const POC_ERR_INCOMPLETE: &str = "[POC_INCOMPLETE]";
const POC_ERR_SANDBOX: &str = "[SANDBOX_ERROR]";
const DIFF_CHAR_CAP: usize = 16384;
const LABEL_CAP: usize = 80;
const EXCERPT_CAP: usize = 800;
const ERROR_INDICATORS: [&str; 5] = [
    "500",
    "Internal Server Error",
    "Traceback",
    "FATAL",
    "panic:",
];
static GRAPH_LOCK: Mutex<()> = Mutex::const_new(());

type ClientResolver =
    Arc<dyn Fn(String) -> Fut<'static, Result<Arc<SandboxDaemonClient>, String>> + Send + Sync>;
type CommandRunner = Arc<dyn Fn(String) -> Fut<'static, CommandResult> + Send + Sync>;

#[derive(Clone, Debug)]
struct CommandResult {
    stdout: String,
    stderr: String,
    code: i64,
}

#[derive(Clone, Debug)]
pub(crate) struct GraphNode {
    pub id: String,
    pub kind: String,
    pub key: String,
    pub label: String,
    pub props: Map<String, Value>,
}

#[derive(Clone, Debug)]
pub(crate) struct GraphEdge {
    pub id: String,
    pub src: String,
    pub dst: String,
    pub kind: String,
    pub weight: f64,
    pub props: Map<String, Value>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct GraphSnapshot {
    pub nodes: IndexMap<String, GraphNode>,
    pub edges: IndexMap<String, GraphEdge>,
}

impl GraphSnapshot {
    fn stats(&self) -> Value {
        let mut counts = Map::new();
        counts.insert("nodes".into(), json!(self.nodes.len()));
        counts.insert("edges".into(), json!(self.edges.len()));
        for node in self.nodes.values() {
            let key = format!("node.{}", node.kind);
            let next = counts.get(&key).and_then(Value::as_u64).unwrap_or(0) + 1;
            counts.insert(key, json!(next));
        }
        for edge in self.edges.values() {
            let key = format!("edge.{}", edge.kind);
            let next = counts.get(&key).and_then(Value::as_u64).unwrap_or(0) + 1;
            counts.insert(key, json!(next));
        }
        Value::Object(counts)
    }

    fn upsert_node(&mut self, node: GraphNode) {
        if let Some(existing) = self.nodes.get_mut(&node.id) {
            for (key, value) in node.props {
                existing.props.insert(key, value);
            }
            existing.label = node.label;
            existing.kind = node.kind;
            existing.key = node.key;
        } else {
            self.nodes.insert(node.id.clone(), node);
        }
    }

    fn upsert_edge(&mut self, edge: GraphEdge) {
        if let Some(existing) = self.edges.get_mut(&edge.id) {
            existing.weight = edge.weight;
            for (key, value) in edge.props {
                existing.props.insert(key, value);
            }
        } else {
            self.edges.insert(edge.id.clone(), edge);
        }
    }
}

pub(crate) trait PatchStore: Send + Sync {
    fn ready<'a>(&'a self) -> Fut<'a, Result<(), String>>;
    fn load<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<GraphSnapshot, String>>;
    fn save<'a>(
        &'a self,
        engagement: &'a str,
        graph: &'a GraphSnapshot,
    ) -> Fut<'a, Result<(), String>>;
}

fn python_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

fn sha1_prefix(text: &str) -> String {
    let digest = Sha1::digest(text.as_bytes());
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn hash_diff(diff: &str) -> String {
    sha1_prefix(diff)
}

fn edge_id(src: &str, kind: &str, dst: &str, key: &str) -> String {
    sha1_prefix(&format!("{src}->{kind}->{dst}::{key}"))
}

fn take_chars(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

fn split_patterns(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

fn match_signals(blob: &str, patterns: &[String]) -> Vec<String> {
    patterns
        .iter()
        .filter(|pattern| pattern_matches(blob, pattern))
        .cloned()
        .collect()
}

fn sandbox_crash_stderr(error: &SandboxSessionError) -> String {
    format!(
        "{POC_ERR_SANDBOX} {}: {}",
        error.python_type(),
        error.message()
    )
}

fn completion_code(output: &str) -> Option<i64> {
    static COMPLETE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let complete = COMPLETE.get_or_init(|| {
        regex::Regex::new(r"(?:^|\n)\[DCPTN_COMPLETE exit=(\d{1,3})\]\s*\z")
            .expect("static completion pattern")
    });
    complete
        .captures(output)
        .and_then(|matched| matched[1].parse::<i64>().ok())
        .filter(|code| *code <= 255)
}

async fn sandbox_runner(
    client: &SandboxDaemonClient,
    command: &str,
    workspace: &str,
) -> CommandResult {
    let result = tokio::time::timeout(
        std::time::Duration::from_secs_f64(RUNNER_TIMEOUT_SECONDS),
        client.execute_tmux_session(
            command,
            POC_SESSION,
            Some(COMMAND_TIMEOUT_SECONDS),
            false,
            Some(workspace),
        ),
    )
    .await;
    match result {
        Err(_) => CommandResult {
            stdout: String::new(),
            stderr: format!(
                "{POC_ERR_TIMEOUT} runner exceeded {:.1}s",
                RUNNER_TIMEOUT_SECONDS
            ),
            code: -1,
        },
        Ok(Err(error)) => CommandResult {
            stdout: String::new(),
            stderr: sandbox_crash_stderr(&error),
            code: -1,
        },
        Ok(Ok(output)) => {
            let code = completion_code(&output);
            CommandResult {
                code: code.unwrap_or(-1),
                stderr: if code.is_some() {
                    String::new()
                } else {
                    format!("{POC_ERR_INCOMPLETE} terminal command completion is unverified")
                },
                stdout: output,
            }
        }
    }
}

fn graph_fail(error: String) -> Fail {
    if error.starts_with("KGStore missing required env vars") {
        Fail::Py("KGStoreConfigError", error)
    } else {
        Fail::Py("KGStoreUnavailableError", error)
    }
}

fn required_string<'a>(args: &'a Map<String, Value>, name: &str) -> Result<&'a str, Value> {
    args.get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| json!({"error": format!("{name} must be a string")}))
}

fn optional_string<'a>(
    args: &'a Map<String, Value>,
    name: &str,
    default: &'a str,
) -> Result<&'a str, Value> {
    match args.get(name) {
        None => Ok(default),
        Some(value) => value
            .as_str()
            .ok_or_else(|| json!({"error": format!("{name} must be a string")})),
    }
}

fn optional_bool(args: &Map<String, Value>, name: &str, default: bool) -> Result<bool, Value> {
    match args.get(name) {
        None => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(json!({"error": format!("{name} must be a boolean")})),
    }
}

async fn propose(
    store: &dyn PatchStore,
    engagement: &str,
    vuln_id: &str,
    diff: &str,
    commit_message: &str,
    finding_id: &str,
    applied: bool,
) -> Result<String, Fail> {
    store.ready().await.map_err(graph_fail)?;
    let mut graph = store.load(engagement).await.map_err(graph_fail)?;
    let Some(vuln) = graph.nodes.get(vuln_id) else {
        return Ok(python_json(
            &json!({"error": format!("vuln node not found: {vuln_id}")}),
        ));
    };
    if vuln.kind != "Vulnerability" {
        return Ok(python_json(&json!({
            "error": format!(
                "node {vuln_id} is kind={}, expected vulnerability",
                vuln.kind
            )
        })));
    }
    let diff_hash = hash_diff(diff);
    let key = format!("patch::{vuln_id}::{diff_hash}");
    let id = legacy_id("Patch", &key);
    let stored_diff = take_chars(diff, DIFF_CHAR_CAP);
    let mut props = Map::new();
    props.insert("key".into(), json!(key.clone()));
    props.insert("vuln_id".into(), json!(vuln_id));
    props.insert(
        "finding_id".into(),
        if finding_id.is_empty() {
            Value::Null
        } else {
            json!(finding_id)
        },
    );
    props.insert("diff".into(), json!(stored_diff));
    props.insert("diff_hash".into(), json!(diff_hash.clone()));
    props.insert("diff_bytes".into(), json!(diff.len()));
    props.insert("commit_message".into(), json!(commit_message));
    props.insert("applied".into(), json!(applied));
    props.insert("status".into(), json!("proposed"));
    props.insert("created_at".into(), json!(now_seconds()));
    graph.upsert_node(GraphNode {
        id: id.clone(),
        kind: "Patch".into(),
        key,
        label: format!("patch: {}", take_chars(commit_message, LABEL_CAP)),
        props,
    });
    graph.upsert_edge(GraphEdge {
        id: edge_id(&id, "PATCHES", vuln_id, ""),
        src: id.clone(),
        dst: vuln_id.to_owned(),
        kind: "PATCHES".into(),
        weight: 0.5,
        props: Map::new(),
    });
    if !finding_id.is_empty() && graph.nodes.contains_key(finding_id) {
        let mut edge_props = Map::new();
        edge_props.insert("key".into(), json!("finding"));
        graph.upsert_edge(GraphEdge {
            id: edge_id(&id, "PATCHES", finding_id, "finding"),
            src: id.clone(),
            dst: finding_id.to_owned(),
            kind: "PATCHES".into(),
            weight: 0.5,
            props: edge_props,
        });
    }
    let stats = graph.stats();
    store.save(engagement, &graph).await.map_err(graph_fail)?;
    Ok(python_json(&json!({
        "id": id,
        "vuln_id": vuln_id,
        "diff_hash": diff_hash,
        "status": "proposed",
        "stats": stats,
    })))
}

async fn verify(
    store: &dyn PatchStore,
    engagement: &str,
    runner: Option<CommandRunner>,
    patch_id: &str,
    poc_command: &str,
    success_patterns: &str,
    test_cmd: &str,
) -> Result<String, Fail> {
    let Some(runner) = runner else {
        return Ok(python_json(
            &json!({"error":"HTTPTransportSandbox not initialized"}),
        ));
    };
    store.ready().await.map_err(graph_fail)?;
    let mut graph = store.load(engagement).await.map_err(graph_fail)?;
    let Some(patch) = graph.nodes.get(patch_id).cloned() else {
        return Ok(python_json(
            &json!({"error": format!("patch node not found: {patch_id}")}),
        ));
    };
    if patch.kind != "Patch" {
        return Ok(python_json(
            &json!({"error": format!("patch node not found: {patch_id}")}),
        ));
    }
    let vuln_id = match patch.props.get("vuln_id") {
        Some(Value::String(value)) => value.clone(),
        Some(Value::Null) | None => "None".into(),
        Some(other) => other.to_string(),
    };
    if !graph.nodes.contains_key(&vuln_id) {
        return Ok(python_json(
            &json!({"error": format!("linked vuln not found: {vuln_id}")}),
        ));
    }

    let mut result = json!({
        "patch_id": patch_id,
        "vuln_id": vuln_id,
        "tests_passed": Value::Null,
        "poc_still_fires": Value::Null,
        "signals": [],
        "stdout_excerpt": "",
        "status": "regressed",
    });

    if !test_cmd.is_empty() {
        let ran = runner(test_cmd.to_owned()).await;
        let tests_passed = ran.code == 0;
        result["tests_passed"] = json!(tests_passed);
        if !tests_passed {
            result["status"] = json!("tests_failed");
            result["stdout_excerpt"] = json!(take_chars(
                &format!("{}{}", ran.stdout, ran.stderr),
                EXCERPT_CAP
            ));
            if let Some(node) = graph.nodes.get_mut(patch_id) {
                node.props.insert("status".into(), json!("regressed"));
                node.props.insert("tests_passed".into(), json!(false));
                node.props
                    .insert("verified_at".into(), json!(now_seconds()));
            }
            store.save(engagement, &graph).await.map_err(graph_fail)?;
            return Ok(python_json(&result));
        }
    }

    let ran = runner(poc_command.to_owned()).await;
    let combined = format!("{}\n{}", ran.stdout, ran.stderr);
    let matches = match_signals(&combined, &split_patterns(success_patterns));
    if matches.is_empty() {
        let looks_like_crash = ran.code != 0
            || ERROR_INDICATORS
                .iter()
                .any(|marker| combined.contains(marker));
        if looks_like_crash {
            result["crash_warning"] = json!(true);
        }
    }
    let still_fires = !matches.is_empty();
    result["poc_still_fires"] = json!(still_fires);
    result["signals"] = json!(matches);
    result["stdout_excerpt"] = json!(take_chars(&combined, EXCERPT_CAP));
    result["poc_exit_code"] = json!(ran.code);

    let now = now_seconds();
    if still_fires {
        result["status"] = json!("regressed");
        if let Some(node) = graph.nodes.get_mut(patch_id) {
            node.props.insert("status".into(), json!("regressed"));
            node.props.insert("poc_still_fires".into(), json!(true));
            node.props.insert("verified_at".into(), json!(now));
        }
    } else {
        result["status"] = json!("verified");
        if let Some(node) = graph.nodes.get_mut(patch_id) {
            node.props.insert("status".into(), json!("verified"));
            node.props.insert("poc_still_fires".into(), json!(false));
            node.props.insert("verified_at".into(), json!(now));
        }
        if let Some(vuln) = graph.nodes.get_mut(&vuln_id) {
            let original = vuln
                .props
                .get("severity")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if let Some(original) = original
                && original != "info"
            {
                vuln.props
                    .insert("severity_before_patch".into(), json!(original));
            }
            vuln.props.insert("severity".into(), json!("info"));
            vuln.props.insert("patched".into(), json!(true));
            vuln.props.insert("patched_by".into(), json!(patch_id));
            vuln.props.insert("patched_at".into(), json!(now));
        }
    }
    store.save(engagement, &graph).await.map_err(graph_fail)?;
    Ok(python_json(&result))
}

fn runner_for(
    sandbox: Option<Arc<SandboxDaemonClient>>,
    workspace: String,
) -> Option<CommandRunner> {
    sandbox.map(|client| {
        Arc::new(move |command: String| {
            let client = client.clone();
            let workspace = workspace.clone();
            Box::pin(async move { sandbox_runner(&client, &command, &workspace).await })
                as Fut<'static, CommandResult>
        }) as CommandRunner
    })
}

fn propose_tool(store: Arc<dyn PatchStore>) -> ToolRef {
    tool_fn(
        "patch_propose",
        "Record a proposed fix diff for a verified vulnerability.",
        json!({"type":"object","properties":{
            "vuln_id":{"type":"string"},
            "diff":{"type":"string"},
            "commit_message":{"type":"string"},
            "finding_id":{"type":"string","default":""},
            "applied":{"type":"boolean","default":false}
        },"required":["vuln_id","diff","commit_message"]}),
        move |args, runtime: ToolRuntime| {
            let store = store.clone();
            async move {
                let vuln_id = match required_string(&args, "vuln_id") {
                    Ok(value) => value.to_owned(),
                    Err(error) => return Ok::<_, Fail>(Value::String(python_json(&error))),
                };
                let diff = match required_string(&args, "diff") {
                    Ok(value) => value.to_owned(),
                    Err(error) => return Ok(Value::String(python_json(&error))),
                };
                let commit_message = match required_string(&args, "commit_message") {
                    Ok(value) => value.to_owned(),
                    Err(error) => return Ok(Value::String(python_json(&error))),
                };
                let finding_id = match optional_string(&args, "finding_id", "") {
                    Ok(value) => value.to_owned(),
                    Err(error) => return Ok(Value::String(python_json(&error))),
                };
                let applied = match optional_bool(&args, "applied", false) {
                    Ok(value) => value,
                    Err(error) => return Ok(Value::String(python_json(&error))),
                };
                let _guard = GRAPH_LOCK.lock().await;
                let engagement = engagement(&runtime.state)
                    .map_err(|error| Fail::Py("ValueError", error.to_owned()))?;
                let text = propose(
                    store.as_ref(),
                    engagement,
                    &vuln_id,
                    &diff,
                    &commit_message,
                    &finding_id,
                    applied,
                )
                .await?;
                Ok(Value::String(text))
            }
        },
    )
    .into_ref()
}

fn verify_tool(resolver: Option<ClientResolver>, store: Arc<dyn PatchStore>) -> ToolRef {
    tool_fn(
        "patch_verify",
        "Re-run the PoC against the patched target and verify the fix holds.",
        json!({"type":"object","properties":{
            "patch_id":{"type":"string"},
            "poc_command":{"type":"string"},
            "success_patterns":{"type":"string"},
            "test_cmd":{"type":"string","default":""}
        },"required":["patch_id","poc_command","success_patterns"]}),
        move |args, runtime: ToolRuntime| {
            let resolver = resolver.clone();
            let store = store.clone();
            async move {
                let patch_id = match required_string(&args, "patch_id") {
                    Ok(value) => value.to_owned(),
                    Err(error) => return Ok::<_, Fail>(Value::String(python_json(&error))),
                };
                let poc_command = match required_string(&args, "poc_command") {
                    Ok(value) => value.to_owned(),
                    Err(error) => return Ok(Value::String(python_json(&error))),
                };
                let success_patterns = match required_string(&args, "success_patterns") {
                    Ok(value) => value.to_owned(),
                    Err(error) => return Ok(Value::String(python_json(&error))),
                };
                let test_cmd = match optional_string(&args, "test_cmd", "") {
                    Ok(value) => value.to_owned(),
                    Err(error) => return Ok(Value::String(python_json(&error))),
                };
                let workspace = normalize_workspace(
                    runtime.state.get("workspace_path").and_then(Value::as_str),
                );
                let sandbox = match resolver {
                    Some(resolver) => resolver(workspace.clone()).await.ok(),
                    None => None,
                };
                let _guard = GRAPH_LOCK.lock().await;
                let engagement = engagement(&runtime.state)
                    .map_err(|error| Fail::Py("ValueError", error.to_owned()))?;
                let text = verify(
                    store.as_ref(),
                    engagement,
                    runner_for(sandbox, workspace),
                    &patch_id,
                    &poc_command,
                    &success_patterns,
                    &test_cmd,
                )
                .await?;
                Ok(Value::String(text))
            }
        },
    )
    .into_ref()
}

fn tools_with(resolver: Option<ClientResolver>, store: Arc<dyn PatchStore>) -> Vec<ToolRef> {
    vec![propose_tool(store.clone()), verify_tool(resolver, store)]
}

/// Unattached production constructors. Sandbox stays uninitialized until a
/// caller supplies an admitted resolver.
pub fn tools() -> Vec<ToolRef> {
    tools_with(None, Arc::new(Neo4jPatchStore::default()))
}

/// Same tools bound to an admitted local sandbox resolver. Still unattached.
pub fn admitted_tools(resolver: Arc<LocalBindingResolver>) -> Vec<ToolRef> {
    let client: ClientResolver = Arc::new(move |workspace| {
        let resolver = resolver.clone();
        Box::pin(async move { Ok(resolver.resolve(&workspace).await?.daemon.clone()) })
    });
    tools_with(Some(client), Arc::new(Neo4jPatchStore::default()))
}

#[derive(Default)]
struct Neo4jPatchStore {
    graph: OnceCell<Graph>,
}

impl Neo4jPatchStore {
    async fn graph(&self) -> Result<&Graph, String> {
        self.graph
            .get_or_try_init(|| async {
                let required = |key: &str| {
                    std::env::var(key)
                        .ok()
                        .filter(|value| !value.trim().is_empty())
                        .ok_or(())
                };
                let mut missing = Vec::new();
                let uri = required("DECEPTICON_NEO4J_URI").unwrap_or_default();
                let user = required("DECEPTICON_NEO4J_USER").unwrap_or_default();
                let password = required("DECEPTICON_NEO4J_PASSWORD").unwrap_or_default();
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
                let config = ConfigBuilder::default()
                    .uri(uri)
                    .user(user)
                    .password(password)
                    .db(std::env::var("DECEPTICON_NEO4J_DATABASE")
                        .ok()
                        .filter(|value| !value.trim().is_empty())
                        .unwrap_or_else(|| "neo4j".into()))
                    .build()
                    .map_err(|error| error.to_string())?;
                Graph::connect(config)
                    .await
                    .map_err(|error| format!("failed to open Neo4j driver at connection: {error}"))
            })
            .await
    }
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

fn field<T: serde::de::DeserializeOwned>(row: &Row, key: &str) -> Result<T, String> {
    row.get(key).map_err(|error| format!("KG {key}: {error}"))
}

const NODE_RESERVED: &[&str] = &[
    "engagement",
    "label",
    "firstseen",
    "lastupdated",
    "created_by",
    "source_episode_id",
    "_legacy_id",
    "key",
];

impl PatchStore for Neo4jPatchStore {
    fn ready<'a>(&'a self) -> Fut<'a, Result<(), String>> {
        Box::pin(async move { self.graph().await.map(|_| ()) })
    }

    fn load<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<GraphSnapshot, String>> {
        Box::pin(async move {
            let graph = self.graph().await?;
            let mut snapshot = GraphSnapshot::default();
            for row in rows(
                graph,
                query(
                    "MATCH (n) WHERE n.engagement = $engagement \
                     RETURN head(labels(n)) AS kind, n.key AS key, n._legacy_id AS id, \
                            n.label AS label, properties(n) AS props",
                )
                .param("engagement", engagement),
            )
            .await?
            {
                let kind: String = field(&row, "kind")?;
                let key: String = field(&row, "key").unwrap_or_default();
                let stored: Option<String> = field(&row, "id")?;
                let id = stored
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| legacy_id(&kind, &key));
                let label: String = field(&row, "label").unwrap_or_else(|_| key.clone());
                let mut props: Value = field(&row, "props")?;
                let map = props
                    .as_object_mut()
                    .ok_or("KG node properties were not an object")?;
                for reserved in NODE_RESERVED {
                    map.remove(*reserved);
                }
                snapshot.nodes.insert(
                    id.clone(),
                    GraphNode {
                        id,
                        kind,
                        key,
                        label,
                        props: map.clone(),
                    },
                );
            }
            for row in rows(
                graph,
                query(
                    "MATCH (s)-[r]->(d) \
                     WHERE s.engagement = $engagement AND r.engagement = $engagement \
                       AND d.engagement = $engagement \
                     RETURN type(r) AS kind, coalesce(r.weight, 1.0) AS weight, \
                            s._legacy_id AS src_id, s.key AS src_key, head(labels(s)) AS src_kind, \
                            d._legacy_id AS dst_id, d.key AS dst_key, head(labels(d)) AS dst_kind, \
                            properties(r) AS props",
                )
                .param("engagement", engagement),
            )
            .await?
            {
                let src_kind: String = field(&row, "src_kind")?;
                let src_key: String = field(&row, "src_key").unwrap_or_default();
                let src = field::<Option<String>>(&row, "src_id")?
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| legacy_id(&src_kind, &src_key));
                let dst_kind: String = field(&row, "dst_kind")?;
                let dst_key: String = field(&row, "dst_key").unwrap_or_default();
                let dst = field::<Option<String>>(&row, "dst_id")?
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| legacy_id(&dst_kind, &dst_key));
                let kind: String = field(&row, "kind")?;
                let weight: f64 = field(&row, "weight").unwrap_or(1.0);
                let mut props: Value = field(&row, "props").unwrap_or_else(|_| json!({}));
                if let Some(map) = props.as_object_mut() {
                    for reserved in [
                        "engagement",
                        "key",
                        "firstseen",
                        "lastupdated",
                        "created_by",
                        "source_episode_id",
                        "weight",
                    ] {
                        map.remove(reserved);
                    }
                }
                let props = props.as_object().cloned().unwrap_or_default();
                let edge_key = props
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let id = edge_id(&src, &kind, &dst, &edge_key);
                snapshot.edges.insert(
                    id.clone(),
                    GraphEdge {
                        id,
                        src,
                        dst,
                        kind,
                        weight,
                        props,
                    },
                );
            }
            Ok(snapshot)
        })
    }

    fn save<'a>(
        &'a self,
        engagement: &'a str,
        snapshot: &'a GraphSnapshot,
    ) -> Fut<'a, Result<(), String>> {
        Box::pin(async move {
            let graph = self.graph().await?;
            let now = now_seconds();
            for node in snapshot.nodes.values() {
                if !CANONICAL_KINDS.contains(&node.kind.as_str()) {
                    return Err(format!("unsupported node kind {}", node.kind));
                }
                let props = BoltType::try_from(Value::Object(node.props.clone()))
                    .map_err(|error| error.to_string())?;
                graph
                    .run(
                        query(&format!(
                            "MERGE (n:{} {{key: $key, engagement: $engagement}}) \
                             ON CREATE SET n.firstseen = $now \
                             SET n += $props, n._legacy_id = $id, n.lastupdated = $now, \
                                 n.label = $label, n.created_by = 'legacy_shim', \
                                 n.source_episode_id = 'legacy'",
                            node.kind
                        ))
                        .param("engagement", engagement)
                        .param("key", node.key.as_str())
                        .param("now", now)
                        .param("props", props)
                        .param("id", node.id.as_str())
                        .param("label", node.label.as_str()),
                    )
                    .await
                    .map_err(|error| error.to_string())?;
            }
            for edge in snapshot.edges.values() {
                if !CANONICAL_EDGE_KINDS.contains(&edge.kind.as_str()) {
                    return Err(format!("unsupported edge kind {}", edge.kind));
                }
                let props = BoltType::try_from(Value::Object(edge.props.clone()))
                    .map_err(|error| error.to_string())?;
                graph
                    .run(
                        query(&format!(
                            "MATCH (s) WHERE s.engagement = $engagement AND s._legacy_id = $src \
                             MATCH (d) WHERE d.engagement = $engagement AND d._legacy_id = $dst \
                             MERGE (s)-[r:{} {{key: $edge_key, engagement: $engagement}}]->(d) \
                             ON CREATE SET r.firstseen = $now, r.lastupdated = $now, \
                                 r.weight = $weight, r.created_by = 'legacy_shim', \
                                 r.source_episode_id = 'legacy', r += $props \
                             ON MATCH SET r.lastupdated = $now, r.weight = $weight",
                            edge.kind
                        ))
                        .param("engagement", engagement)
                        .param("src", edge.src.as_str())
                        .param("dst", edge.dst.as_str())
                        .param("edge_key", edge.id.as_str())
                        .param("now", now)
                        .param("weight", edge.weight)
                        .param("props", props),
                    )
                    .await
                    .map_err(|error| error.to_string())?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
#[path = "patch/tests.rs"]
mod tests;
