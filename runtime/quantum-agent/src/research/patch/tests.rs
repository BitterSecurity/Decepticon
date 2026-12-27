use super::*;
use std::collections::VecDeque;
use std::sync::Mutex as StdMutex;

use crate::roles;
use crate::sandbox::client::SessionRequest;
use crate::{AgentBuild, build_agent};
use neo4rs::query;
use quantum_agent_harness::prelude::{
    BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
};
use serde_json::json;

const ENGAGEMENT: &str = "patch-eng";

#[derive(Default)]
struct MemoryStore {
    graph: StdMutex<GraphSnapshot>,
}

impl MemoryStore {
    fn seed_vuln(&self) -> String {
        let key = "app.py:search_products:sqli";
        let id = legacy_id("Vulnerability", key);
        let mut props = Map::new();
        props.insert("severity".into(), json!("high"));
        props.insert("file".into(), json!("/workspace/target/app.py"));
        props.insert("line".into(), json!(42));
        props.insert("validated".into(), json!(true));
        props.insert("cvss_score".into(), json!(7.5));
        self.graph.lock().expect("graph").upsert_node(GraphNode {
            id: id.clone(),
            kind: "Vulnerability".into(),
            key: key.into(),
            label: "SQLi in product search".into(),
            props,
        });
        id
    }

    fn seed_finding(&self) -> String {
        let key = "finding::demo";
        let id = legacy_id("Finding", key);
        self.graph.lock().expect("graph").upsert_node(GraphNode {
            id: id.clone(),
            kind: "Finding".into(),
            key: key.into(),
            label: "demo finding".into(),
            props: Map::new(),
        });
        id
    }
}

impl PatchStore for MemoryStore {
    fn ready<'a>(&'a self) -> Fut<'a, Result<(), String>> {
        Box::pin(async move { Ok(()) })
    }

    fn load<'a>(&'a self, _engagement: &'a str) -> Fut<'a, Result<GraphSnapshot, String>> {
        Box::pin(async move { Ok(self.graph.lock().expect("graph").clone()) })
    }

    fn save<'a>(
        &'a self,
        _engagement: &'a str,
        graph: &'a GraphSnapshot,
    ) -> Fut<'a, Result<(), String>> {
        Box::pin(async move {
            *self.graph.lock().expect("graph") = graph.clone();
            Ok(())
        })
    }
}

struct FakeSession {
    outputs: StdMutex<VecDeque<String>>,
    commands: StdMutex<Vec<String>>,
}

impl FakeSession {
    fn new(outputs: impl IntoIterator<Item = String>) -> Self {
        Self {
            outputs: StdMutex::new(outputs.into_iter().collect()),
            commands: StdMutex::new(Vec::new()),
        }
    }
}

impl SessionRequest for FakeSession {
    fn request<'a>(
        &'a self,
        path: &'a str,
        body: Value,
        _timeout: f64,
    ) -> Fut<'a, Result<Value, String>> {
        let result = match path {
            "/execute_tmux" => {
                if let Some(command) = body.get("command").and_then(Value::as_str) {
                    self.commands
                        .lock()
                        .expect("commands")
                        .push(command.to_owned());
                }
                self.outputs
                    .lock()
                    .expect("outputs")
                    .pop_front()
                    .map(|output| json!({"output": output}))
                    .ok_or_else(|| "expected command".into())
            }
            other => panic!("unexpected sandbox route {other}"),
        };
        Box::pin(async move { result })
    }

    fn python_crash_type(&self) -> &'static str {
        "RuntimeError"
    }
}

fn parse(raw: &str) -> Value {
    serde_json::from_str(raw).expect("patch json")
}

fn runner_from(fake: Arc<FakeSession>) -> CommandRunner {
    let client = Arc::new(SandboxDaemonClient::with_request_transport(fake));
    runner_for(Some(client), "/workspace/eng".into()).expect("runner")
}

fn complete(marker: &str, code: i64) -> String {
    format!("{marker}\n[DCPTN_COMPLETE exit={code}]")
}

#[test]
fn python_ids_match_seeded_propose() {
    assert_eq!(
        legacy_id("Vulnerability", "app.py:search_products:sqli"),
        "bc634d65ab2b5a87"
    );
    let diff = "--- a/app.py\n+++ b/app.py\n- old\n+ new\n";
    assert_eq!(hash_diff(diff), "6a3734d38619b444");
    assert_eq!(
        legacy_id("Patch", "patch::bc634d65ab2b5a87::6a3734d38619b444"),
        "76c42d6720f82e48"
    );
}

#[tokio::test]
async fn propose_records_patch_node_and_edge() {
    let store = MemoryStore::default();
    let vuln_id = store.seed_vuln();
    let raw = propose(
        &store,
        ENGAGEMENT,
        &vuln_id,
        "--- a/app.py\n+++ b/app.py\n- old\n+ new\n",
        "fix(api): parameterize product search",
        "",
        false,
    )
    .await
    .expect("propose");
    let result = parse(&raw);
    assert_eq!(result["vuln_id"], vuln_id);
    assert_eq!(result["status"], "proposed");
    assert_eq!(result["id"], "76c42d6720f82e48");
    assert_eq!(
        result["stats"],
        json!({
            "nodes": 2,
            "edges": 1,
            "node.Vulnerability": 1,
            "node.Patch": 1,
            "edge.PATCHES": 1
        })
    );
    let stats_keys: Vec<_> = result["stats"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(
        stats_keys,
        [
            "nodes",
            "edges",
            "node.Vulnerability",
            "node.Patch",
            "edge.PATCHES"
        ]
    );
    let graph = store.graph.lock().expect("graph");
    let patch = graph.nodes.get(result["id"].as_str().unwrap()).unwrap();
    assert_eq!(patch.kind, "Patch");
    assert_eq!(patch.props["status"], "proposed");
    assert_eq!(patch.props["applied"], false);
    assert_eq!(
        patch.props["commit_message"],
        "fix(api): parameterize product search"
    );
    let edges: Vec<_> = graph
        .edges
        .values()
        .filter(|edge| edge.src == patch.id && edge.dst == vuln_id && edge.kind == "PATCHES")
        .collect();
    assert_eq!(edges.len(), 1);
}

#[tokio::test]
async fn propose_rejects_unknown_vuln() {
    let store = MemoryStore::default();
    let raw = propose(&store, ENGAGEMENT, "does-not-exist", "", "noop", "", false)
        .await
        .expect("propose");
    assert_eq!(parse(&raw)["error"], "vuln node not found: does-not-exist");
}

#[tokio::test]
async fn propose_rejects_wrong_kind() {
    let store = MemoryStore::default();
    let finding_id = store.seed_finding();
    let raw = propose(&store, ENGAGEMENT, &finding_id, "x", "noop", "", false)
        .await
        .expect("propose");
    assert_eq!(
        parse(&raw)["error"],
        format!("node {finding_id} is kind=Finding, expected vulnerability")
    );
}

#[tokio::test]
async fn propose_links_existing_finding_and_skips_missing() {
    let store = MemoryStore::default();
    let vuln_id = store.seed_vuln();
    let finding_id = store.seed_finding();
    let linked = parse(
        &propose(
            &store,
            ENGAGEMENT,
            &vuln_id,
            "diff-a",
            "fix: a",
            &finding_id,
            false,
        )
        .await
        .expect("linked"),
    );
    let patch_id = linked["id"].as_str().unwrap();
    {
        let graph = store.graph.lock().expect("graph");
        assert_eq!(graph.nodes[patch_id].props["finding_id"], finding_id);
        assert!(graph.edges.values().any(|edge| {
            edge.src == patch_id
                && edge.dst == finding_id
                && edge.kind == "PATCHES"
                && edge.id == edge_id(patch_id, "PATCHES", &finding_id, "finding")
        }));
    }
    let skipped = parse(
        &propose(
            &store,
            ENGAGEMENT,
            &vuln_id,
            "diff-b",
            "fix: b",
            "missing-finding",
            false,
        )
        .await
        .expect("skipped"),
    );
    let graph = store.graph.lock().expect("graph");
    let skipped_id = skipped["id"].as_str().unwrap();
    assert_eq!(
        graph.nodes[skipped_id].props["finding_id"],
        "missing-finding"
    );
    assert!(
        !graph
            .edges
            .values()
            .any(|edge| edge.dst == "missing-finding")
    );
}

#[tokio::test]
async fn propose_records_unvalidated_vuln() {
    let store = MemoryStore::default();
    let vuln_id = store.seed_vuln();
    store
        .graph
        .lock()
        .expect("graph")
        .nodes
        .get_mut(&vuln_id)
        .unwrap()
        .props
        .insert("validated".into(), json!(false));
    let raw = propose(&store, ENGAGEMENT, &vuln_id, "diff", "fix: x", "", false)
        .await
        .expect("propose");
    assert_eq!(parse(&raw)["status"], "proposed");
}

#[tokio::test]
async fn propose_truncates_diff_and_keeps_original_utf8_bytes() {
    let store = MemoryStore::default();
    let vuln_id = store.seed_vuln();
    let diff = "한".repeat(20000);
    let raw = propose(&store, ENGAGEMENT, &vuln_id, &diff, "fix: long", "", false)
        .await
        .expect("propose");
    let result = parse(&raw);
    let graph = store.graph.lock().expect("graph");
    let patch = &graph.nodes[result["id"].as_str().unwrap()];
    assert_eq!(patch.props["diff"].as_str().unwrap().chars().count(), 16384);
    assert_eq!(patch.props["diff_bytes"], diff.len());
    assert_eq!(result["diff_hash"], hash_diff(&diff));
}

#[tokio::test]
async fn propose_is_idempotent_on_same_diff() {
    let store = MemoryStore::default();
    let vuln_id = store.seed_vuln();
    let diff = "--- a/x\n+++ b/x\n- 1\n+ 2\n";
    let first = parse(
        &propose(&store, ENGAGEMENT, &vuln_id, diff, "fix: x", "", false)
            .await
            .expect("first"),
    );
    let second = parse(
        &propose(&store, ENGAGEMENT, &vuln_id, diff, "fix: x", "", false)
            .await
            .expect("second"),
    );
    assert_eq!(first["id"], second["id"]);
}

#[tokio::test]
async fn verify_flips_severity_when_poc_is_gone() {
    let store = MemoryStore::default();
    let vuln_id = store.seed_vuln();
    let proposed = parse(
        &propose(&store, ENGAGEMENT, &vuln_id, "diff", "fix: sqli", "", false)
            .await
            .expect("propose"),
    );
    let patch_id = proposed["id"].as_str().unwrap().to_owned();
    let fake = Arc::new(FakeSession::new([complete("all good, no sql error", 0)]));
    let raw = verify(
        &store,
        ENGAGEMENT,
        Some(runner_from(fake)),
        &patch_id,
        "probe-patched-target",
        "sql syntax error,sqlite_master",
        "",
    )
    .await
    .expect("verify");
    let result = parse(&raw);
    assert_eq!(result["status"], "verified");
    assert_eq!(result["poc_still_fires"], false);
    assert_eq!(result["signals"], json!([]));
    let graph = store.graph.lock().expect("graph");
    let vuln = graph.nodes.get(&vuln_id).unwrap();
    assert_eq!(vuln.props["severity"], "info");
    assert_eq!(vuln.props["severity_before_patch"], "high");
    assert_eq!(vuln.props["patched"], true);
    assert_eq!(vuln.props["patched_by"], patch_id);
}

#[tokio::test]
async fn verify_regression_leaves_vuln_untouched() {
    let store = MemoryStore::default();
    let vuln_id = store.seed_vuln();
    let proposed = parse(
        &propose(&store, ENGAGEMENT, &vuln_id, "bad fix", "fix: x", "", false)
            .await
            .expect("propose"),
    );
    let patch_id = proposed["id"].as_str().unwrap().to_owned();
    let fake = Arc::new(FakeSession::new([complete(
        "sql syntax error near quote",
        1,
    )]));
    let raw = verify(
        &store,
        ENGAGEMENT,
        Some(runner_from(fake)),
        &patch_id,
        "probe-patched-target",
        "sql syntax error",
        "",
    )
    .await
    .expect("verify");
    let result = parse(&raw);
    assert_eq!(result["status"], "regressed");
    assert_eq!(result["poc_still_fires"], true);
    let graph = store.graph.lock().expect("graph");
    let vuln = graph.nodes.get(&vuln_id).unwrap();
    assert_eq!(vuln.props["severity"], "high");
    assert_ne!(vuln.props.get("patched"), Some(&json!(true)));
}

#[tokio::test]
async fn verify_tests_failed_skips_poc() {
    let store = MemoryStore::default();
    let vuln_id = store.seed_vuln();
    let proposed = parse(
        &propose(&store, ENGAGEMENT, &vuln_id, "x", "fix", "", false)
            .await
            .expect("propose"),
    );
    let patch_id = proposed["id"].as_str().unwrap().to_owned();
    let fake = Arc::new(FakeSession::new([
        complete("FAILED 3 tests", 1),
        complete("should not run", 0),
    ]));
    let raw = verify(
        &store,
        ENGAGEMENT,
        Some(runner_from(fake.clone())),
        &patch_id,
        "never_runs",
        "x",
        "pytest -q",
    )
    .await
    .expect("verify");
    let result = parse(&raw);
    assert_eq!(result["status"], "tests_failed");
    assert_eq!(result["tests_passed"], false);
    let commands = fake.commands.lock().expect("commands");
    assert_eq!(commands.len(), 1);
    assert!(commands[0].contains("pytest"));
}

#[tokio::test]
async fn verify_crash_warning_does_not_block_verified() {
    let store = MemoryStore::default();
    let vuln_id = store.seed_vuln();
    let proposed = parse(
        &propose(&store, ENGAGEMENT, &vuln_id, "diff", "fix", "", false)
            .await
            .expect("propose"),
    );
    let fake = Arc::new(FakeSession::new([complete(
        "Traceback (most recent call last)",
        1,
    )]));
    let raw = verify(
        &store,
        ENGAGEMENT,
        Some(runner_from(fake)),
        proposed["id"].as_str().unwrap(),
        "probe-patched-target",
        "sql syntax error",
        "",
    )
    .await
    .expect("verify");
    let result = parse(&raw);
    assert_eq!(result["status"], "verified");
    assert_eq!(result["crash_warning"], true);
}

#[tokio::test]
async fn verify_python_regex_dialect_matches_patch_py() {
    let store = MemoryStore::default();
    let vuln_id = store.seed_vuln();
    let proposed = parse(
        &propose(&store, ENGAGEMENT, &vuln_id, "diff", "fix: sqli", "", false)
            .await
            .expect("propose"),
    );
    let patch_id = proposed["id"].as_str().unwrap().to_owned();
    for (output, pattern) in [
        ("sql syntax error", "(?=sql syntax)"),
        ("error error", r"(error) \1"),
        ("sql syntax", "(?<=sql) syntax"),
        ("fixed", r"\[DCPTN_COMPLETE exit=0\]$"),
        ("ıstanbul", "istanbul"),
        ("İstanbul", "istanbul"),
    ] {
        let fake = Arc::new(FakeSession::new([complete(output, 0)]));
        let raw = verify(
            &store,
            ENGAGEMENT,
            Some(runner_from(fake)),
            &patch_id,
            "probe-patched-target",
            pattern,
            "",
        )
        .await
        .expect("verify");
        let result = parse(&raw);
        assert_eq!(result["status"], "regressed", "{pattern} {output}");
        store
            .graph
            .lock()
            .expect("graph")
            .nodes
            .get_mut(&vuln_id)
            .unwrap()
            .props
            .insert("severity".into(), json!("high"));
    }
}

#[tokio::test]
async fn verify_missing_vuln_id_matches_python_none() {
    let store = MemoryStore::default();
    store.seed_vuln();
    let orphan_id = legacy_id("Patch", "patch::orphan");
    store.graph.lock().expect("graph").upsert_node(GraphNode {
        id: orphan_id.clone(),
        kind: "Patch".into(),
        key: "patch::orphan".into(),
        label: "patch: orphan".into(),
        props: Map::new(),
    });
    let fake = Arc::new(FakeSession::new([] as [String; 0]));
    let raw = verify(
        &store,
        ENGAGEMENT,
        Some(runner_from(fake)),
        &orphan_id,
        "probe",
        "x",
        "",
    )
    .await
    .expect("verify");
    assert_eq!(parse(&raw)["error"], "linked vuln not found: None");
}

#[tokio::test]
async fn verify_invalid_regex_falls_back_to_substring() {
    let store = MemoryStore::default();
    let vuln_id = store.seed_vuln();
    let proposed = parse(
        &propose(&store, ENGAGEMENT, &vuln_id, "diff", "fix", "", false)
            .await
            .expect("propose"),
    );
    let fake = Arc::new(FakeSession::new([complete("foo [unclosed bar", 0)]));
    let raw = verify(
        &store,
        ENGAGEMENT,
        Some(runner_from(fake)),
        proposed["id"].as_str().unwrap(),
        "probe-patched-target",
        "[unclosed",
        "",
    )
    .await
    .expect("verify");
    let result = parse(&raw);
    assert_eq!(result["status"], "regressed");
    assert_eq!(result["signals"], json!(["[unclosed"]));
}

#[tokio::test]
async fn verify_reports_missing_patch_and_linked_vuln() {
    let store = MemoryStore::default();
    let vuln_id = store.seed_vuln();
    let fake = Arc::new(FakeSession::new([] as [String; 0]));
    let missing = parse(
        &verify(
            &store,
            ENGAGEMENT,
            Some(runner_from(fake.clone())),
            "no-such-patch",
            "probe",
            "x",
            "",
        )
        .await
        .expect("missing"),
    );
    assert_eq!(missing["error"], "patch node not found: no-such-patch");
    let wrong = parse(
        &verify(
            &store,
            ENGAGEMENT,
            Some(runner_from(fake.clone())),
            &vuln_id,
            "probe",
            "x",
            "",
        )
        .await
        .expect("wrong"),
    );
    assert_eq!(wrong["error"], format!("patch node not found: {vuln_id}"));
    let orphan_id = legacy_id("Patch", "patch::orphan");
    let mut props = Map::new();
    props.insert("vuln_id".into(), json!("gone"));
    store.graph.lock().expect("graph").upsert_node(GraphNode {
        id: orphan_id.clone(),
        kind: "Patch".into(),
        key: "patch::orphan".into(),
        label: "patch: orphan".into(),
        props,
    });
    let linked = parse(
        &verify(
            &store,
            ENGAGEMENT,
            Some(runner_from(fake)),
            &orphan_id,
            "probe",
            "x",
            "",
        )
        .await
        .expect("linked"),
    );
    assert_eq!(linked["error"], "linked vuln not found: gone");
}

#[tokio::test]
async fn verify_without_sandbox_matches_python_error() {
    let store = MemoryStore::default();
    let raw = verify(&store, ENGAGEMENT, None, "missing", "probe", "x", "")
        .await
        .expect("verify");
    assert_eq!(parse(&raw)["error"], "HTTPTransportSandbox not initialized");
}

#[test]
fn tools_export_python_names_and_stay_unattached() {
    let names: Vec<_> = tools().iter().map(|tool| tool.name().to_string()).collect();
    assert_eq!(names, ["patch_propose", "patch_verify"]);
    let backend: BackendRef = Arc::new(quantum_agent_harness::prelude::StateBackend);
    let mut roles_checked = vec![
        "analyst".to_string(),
        "recon".to_string(),
        "exploit".to_string(),
    ];
    for spec in roles::builtin_roster().specs {
        if !roles_checked.iter().any(|role| role == &spec.name) {
            roles_checked.push(spec.name);
        }
    }
    for role in roles_checked {
        let attached: Vec<_> = roles::standard_tools(&role, &[], &[], &[], &backend)
            .iter()
            .map(|tool| tool.name().to_string())
            .collect();
        for name in &names {
            assert!(
                !attached.iter().any(|item| item == name),
                "{role} attached {name}"
            );
        }
    }
}

#[test]
fn sandbox_completion_requires_dcptn_marker() {
    assert_eq!(completion_code("ok\n[DCPTN_COMPLETE exit=0]"), Some(0));
    assert_eq!(completion_code("ok\n[Exit code: 0]"), None);
    assert_eq!(completion_code("[DCPTN_COMPLETE exit=256]"), None);
}

fn tool_json(text: &str) -> Value {
    let trimmed = text.trim();
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return value;
    }
    let start = trimmed.find('{').expect("patch tool json");
    let end = trimmed.rfind('}').expect("patch tool json");
    serde_json::from_str(&trimmed[start..=end]).expect("patch tool json")
}

async fn invoke_patch(tools: Vec<ToolRef>, name: &str, args: Value) -> Result<Value, String> {
    let graph = build_agent(AgentBuild {
        model: Arc::new(GenericFakeChatModel::new([
            messages::ai("", None, &[messages::ToolCall::new(name, args, "patch-1")]),
            json!("Recorded."),
        ])),
        role: "analyst".into(),
        system_prompt: "Use patch tools as data.".into(),
        backend: Arc::new(StateBackend) as BackendRef,
        subagents: vec![],
        tools,
        model_info: ModelInfo::default(),
        step_budget: None,
        budget: None,
        sandbox_notification: None,
        model_override: None,
        run_controls: None,
    })
    .expect("graph");
    let state = json!({
        "messages":[{"role":"user","content":"Record patch"}],
        "engagement_name": ENGAGEMENT,
        "workspace_path": "/workspace/patch-eng"
    });
    match Arc::new(graph).invoke(state).await {
        Ok(output) => {
            let message = output.value["messages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|message| {
                    message.get("tool_call_id").and_then(Value::as_str) == Some("patch-1")
                })
                .unwrap();
            Ok(tool_json(&messages::content_text(message)))
        }
        Err(error) => Err(error.to_string()),
    }
}

#[tokio::test]
async fn graph_invoke_proposes_through_memory_store() {
    let store = Arc::new(MemoryStore::default());
    let vuln_id = store.seed_vuln();
    let result = invoke_patch(
        tools_with(None, store),
        "patch_propose",
        json!({
            "vuln_id": vuln_id,
            "diff": "--- a/app.py\n+++ b/app.py\n- old\n+ new\n",
            "commit_message": "fix(api): parameterize product search"
        }),
    )
    .await
    .expect("invoke");
    assert_eq!(result["id"], "76c42d6720f82e48");
    assert_eq!(result["status"], "proposed");
}

/// Other tests set `DECEPTICON_NEO4J_*` in this process, so the check runs in a
/// child process without them.
#[test]
fn production_tools_fail_closed_without_neo4j() {
    const NAME: &str = "production_tools_without_neo4j_settings";
    let module = module_path!().split_once("::").expect("crate path").1;
    let mut child = std::process::Command::new(std::env::current_exe().expect("test binary"));
    child.args(["--exact", "--ignored", &format!("{module}::{NAME}")]);
    for key in ["URI", "USER", "PASSWORD"] {
        child.env_remove(format!("DECEPTICON_NEO4J_{key}"));
    }
    let output = child.output().expect("run child test");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{text}"
    );
}

#[tokio::test]
#[ignore = "run by production_tools_fail_closed_without_neo4j in a child process"]
async fn production_tools_without_neo4j_settings() {
    let error = invoke_patch(
        tools(),
        "patch_propose",
        json!({
            "vuln_id": "bc634d65ab2b5a87",
            "diff": "diff",
            "commit_message": "fix: x"
        }),
    )
    .await
    .expect_err("neo4j required");
    assert!(
        error.contains("KGStore missing required env vars") || error.contains("KGStoreConfigError"),
        "{error}"
    );
}

fn neo4j_configured() -> bool {
    [
        "DECEPTICON_NEO4J_URI",
        "DECEPTICON_NEO4J_USER",
        "DECEPTICON_NEO4J_PASSWORD",
    ]
    .iter()
    .all(|key| {
        std::env::var(key)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .is_some()
    })
}

#[tokio::test]
#[ignore = "requires DECEPTICON_NEO4J_* and an isolated live Neo4j database"]
async fn live_neo4j_matches_python_edge_identity_and_scope() {
    assert!(neo4j_configured(), "DECEPTICON_NEO4J_* must be set");
    let engagement = format!("patch-live-{}", uuid::Uuid::new_v4().simple());
    let store = Neo4jPatchStore::default();
    store.ready().await.expect("neo4j");
    let graph = store.graph().await.expect("graph");
    let vuln_id = legacy_id("Vulnerability", "app.py:search_products:sqli");
    let finding_id = legacy_id("Finding", "finding::demo");
    let host_id = legacy_id("Host", "edge-host");
    graph
        .run(
            query(
                "MERGE (v:Vulnerability {key: $vkey, engagement: $engagement}) \
                 SET v.label = 'SQLi in product search', v._legacy_id = $vid, \
                     v.severity = 'high', v.validated = true \
                 MERGE (f:Finding {key: $fkey, engagement: $engagement}) \
                 SET f.label = 'demo finding', f._legacy_id = $fid \
                 MERGE (h:Host {key: $hkey, engagement: $engagement}) \
                 SET h.label = 'edge-host', h._legacy_id = $hid \
                 MERGE (h)-[r:HAS_VULN]->(v) SET r.weight = 1.0",
            )
            .param("engagement", engagement.as_str())
            .param("vkey", "app.py:search_products:sqli")
            .param("vid", vuln_id.as_str())
            .param("fkey", "finding::demo")
            .param("fid", finding_id.as_str())
            .param("hkey", "edge-host")
            .param("hid", host_id.as_str()),
        )
        .await
        .expect("seed");
    let raw = propose(
        &store,
        &engagement,
        &vuln_id,
        "--- a/app.py\n+++ b/app.py\n- old\n+ new\n",
        "fix(api): parameterize product search",
        &finding_id,
        false,
    )
    .await
    .expect("propose");
    let result = parse(&raw);
    assert_eq!(result["stats"]["edges"], 2);
    assert_eq!(result["stats"]["edge.PATCHES"], 2);
    assert!(result["stats"].get("edge.HAS_VULN").is_none());
    let loaded = store.load(&engagement).await.expect("load");
    let finding_edge = loaded
        .edges
        .values()
        .find(|edge| edge.dst == finding_id)
        .expect("finding edge");
    assert_eq!(
        finding_edge.id,
        edge_id(result["id"].as_str().unwrap(), "PATCHES", &finding_id, "")
    );
    let mut keys = graph
        .execute(
            query(
                "MATCH (s)-[r:PATCHES]->(d) WHERE s.engagement = $engagement \
                 RETURN r.key AS key ORDER BY r.key",
            )
            .param("engagement", engagement.as_str()),
        )
        .await
        .expect("keys");
    let mut stored = Vec::new();
    while let Some(row) = keys.next().await.expect("row") {
        stored.push(row.get::<String>("key").expect("key"));
    }
    stored.sort();
    assert_eq!(
        stored,
        vec!["4e69f47a1d4e3053".to_string(), "finding".to_string()]
    );
    let mut unscoped = graph
        .execute(
            query(
                "MATCH (h:Host)-[r:HAS_VULN]->(v:Vulnerability) \
                 WHERE h.engagement = $engagement \
                 RETURN r.engagement AS engagement, r.key AS key",
            )
            .param("engagement", engagement.as_str()),
        )
        .await
        .expect("unscoped");
    let row = unscoped.next().await.expect("row").expect("has_vuln");
    assert!(
        row.get::<Option<String>>("engagement")
            .ok()
            .flatten()
            .is_none()
    );
    assert!(unscoped.next().await.expect("end").is_none());

    let python_engagement = "py-verify-b";
    let python_loaded = store.load(python_engagement).await.expect("python graph");
    if python_loaded.nodes.contains_key(&vuln_id) {
        let loaded_finding = python_loaded
            .edges
            .values()
            .find(|edge| edge.dst == finding_id && edge.kind == "PATCHES")
            .expect("python finding edge");
        assert_eq!(loaded_finding.id, "82a116282a63bbfe");
    }
}

#[test]
fn error_json_is_indent_2() {
    let raw = python_json(&json!({"error": "HTTPTransportSandbox not initialized"}));
    assert_eq!(
        raw,
        "{\n  \"error\": \"HTTPTransportSandbox not initialized\"\n}"
    );
}
