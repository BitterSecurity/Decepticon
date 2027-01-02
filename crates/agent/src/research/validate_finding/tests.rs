use super::*;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::sandbox::client::SessionRequest;
use crate::sandbox::transport::finish_openshell_session;
use neo4rs::query;
use serde_json::json;
use sha1::{Digest, Sha1};

const VECTOR: &str = "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H";
const ENGAGEMENT: &str = "arena-eng";

struct FakeSession {
    outputs: Mutex<VecDeque<Result<String, String>>>,
    calls: Mutex<Vec<(String, Value)>>,
}

impl FakeSession {
    fn new(outputs: impl IntoIterator<Item = Result<&'static str, &'static str>>) -> Self {
        Self::owned(
            outputs
                .into_iter()
                .map(|result| result.map(str::to_owned).map_err(str::to_owned)),
        )
    }

    fn owned(outputs: impl IntoIterator<Item = Result<String, String>>) -> Self {
        Self {
            outputs: Mutex::new(outputs.into_iter().collect()),
            calls: Mutex::new(Vec::new()),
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
        self.calls.lock().expect("calls").push((path.into(), body));
        let result = match path {
            "/execute_tmux" => self
                .outputs
                .lock()
                .expect("outputs")
                .pop_front()
                .expect("expected command")
                .map(|output| json!({"output": output})),
            other => panic!("unexpected sandbox route {other}"),
        };
        Box::pin(async move { result })
    }

    fn python_crash_type(&self) -> &'static str {
        "RuntimeError"
    }
}

struct OpenShellHttp500;

impl SessionRequest for OpenShellHttp500 {
    fn request<'a>(
        &'a self,
        path: &'a str,
        _body: Value,
        _timeout: f64,
    ) -> Fut<'a, Result<Value, String>> {
        let result =
            finish_openshell_session(path, 0, br#"{"status":500,"body":{"token":"secret"}}"#);
        Box::pin(async move { result })
    }
}

#[derive(Default)]
struct MemoryGraph {
    ready_error: Mutex<Option<String>>,
    nodes: Mutex<Vec<GraphNode>>,
    edges: Mutex<Vec<GraphEdge>>,
}

impl MemoryGraph {
    fn with_vuln(label: &str, props: Map<String, Value>) -> Self {
        let key = label.to_owned();
        let id = legacy_id("Vulnerability", &key);
        Self {
            nodes: Mutex::new(vec![GraphNode {
                id,
                kind: "Vulnerability".into(),
                key,
                label: label.into(),
                props,
            }]),
            ..Self::default()
        }
    }

    fn vuln_id(label: &str) -> String {
        legacy_id("Vulnerability", label)
    }
}

impl GraphStore for MemoryGraph {
    fn ready<'a>(&'a self) -> Fut<'a, Result<(), String>> {
        Box::pin(async move {
            match self.ready_error.lock().expect("ready").clone() {
                Some(error) => Err(error),
                None => Ok(()),
            }
        })
    }

    fn lookup<'a>(
        &'a self,
        _engagement: &'a str,
        vuln_id: &'a str,
    ) -> Fut<'a, Result<Option<GraphNode>, String>> {
        Box::pin(async move {
            Ok(self
                .nodes
                .lock()
                .expect("nodes")
                .iter()
                .find(|node| node.id == vuln_id)
                .cloned())
        })
    }

    fn persist<'a>(
        &'a self,
        _engagement: &'a str,
        vuln: &'a GraphNode,
        finding: GraphNode,
        edges: Vec<GraphEdge>,
    ) -> Fut<'a, Result<(), String>> {
        Box::pin(async move {
            let mut nodes = self.nodes.lock().expect("nodes");
            if let Some(existing) = nodes.iter_mut().find(|node| node.id == vuln.id) {
                *existing = vuln.clone();
            }
            if let Some(existing) = nodes.iter_mut().find(|node| node.id == finding.id) {
                *existing = finding;
            } else {
                nodes.push(finding);
            }
            *self.edges.lock().expect("edges") = edges;
            Ok(())
        })
    }
}

#[derive(Default)]
struct CaptureTelemetry {
    events: Mutex<Vec<Value>>,
}

impl FindingTelemetry for CaptureTelemetry {
    fn record_finding(
        &self,
        severity: Option<&str>,
        cwe: Option<&[String]>,
        mitre: Option<&[String]>,
        confidence: &str,
        _finding_ref: &str,
        _state: &Value,
    ) {
        self.events.lock().expect("events").push(json!({
            "severity": severity,
            "cwe": cwe,
            "mitre": mitre,
            "confidence": confidence,
        }));
    }
}

struct PanicTelemetry;

impl FindingTelemetry for PanicTelemetry {
    fn record_finding(
        &self,
        _severity: Option<&str>,
        _cwe: Option<&[String]>,
        _mitre: Option<&[String]>,
        _confidence: &str,
        _finding_ref: &str,
        _state: &Value,
    ) {
        panic!("telemetry boom");
    }
}

fn args(vuln_id: &str, command: &str, patterns: &str) -> Map<String, Value> {
    json!({
        "vuln_id": vuln_id,
        "poc_command": command,
        "success_patterns": patterns,
    })
    .as_object()
    .expect("args")
    .clone()
}

fn state() -> Value {
    json!({"engagement_name": ENGAGEMENT, "workspace_path": "/workspace/eng"})
}

async fn invoke(
    sandbox: Option<Arc<SandboxDaemonClient>>,
    store: Arc<MemoryGraph>,
    telemetry: Arc<dyn FindingTelemetry>,
    args: Map<String, Value>,
) -> Result<String, Fail> {
    run_tool(
        args,
        state(),
        sandbox,
        store,
        telemetry,
        "/workspace/eng".into(),
    )
    .await
}

fn parse_ok(raw: &str) -> Value {
    serde_json::from_str(raw).expect("json")
}

fn client(fake: Arc<FakeSession>) -> Arc<SandboxDaemonClient> {
    Arc::new(SandboxDaemonClient::with_request_transport(fake))
}

fn complete(marker: &str) -> String {
    format!("{marker}\n[DCPTN_COMPLETE exit=0]")
}

#[test]
fn parse_cvss_vector_matches_python_rules() {
    assert_eq!(
        parse_cvss_vector("CVSS:3.0/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H").unwrap_err(),
        "CVSS vector must start with 'CVSS:3.1/'"
    );
    assert_eq!(
        parse_cvss_vector("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H/E:H").unwrap_err(),
        "unsupported CVSS metrics: E"
    );
    assert_eq!(
        parse_cvss_vector("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H").unwrap_err(),
        "missing CVSS metrics: A"
    );
    assert_eq!(
        parse_cvss_vector("CVSS:3.1/AV:N/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H").unwrap_err(),
        "duplicate CVSS metric 'AV'"
    );
    assert_eq!(
        parse_cvss_vector("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:X").unwrap_err(),
        "'X' is not a valid Impact"
    );
    assert_eq!(
        parse_cvss_vector("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:X/C:H/I:H/A:H").unwrap_err(),
        "'X' is not a valid Scope"
    );
    let parsed = parse_cvss_vector(VECTOR).unwrap();
    assert_eq!(parsed.base_score(), 9.8);
    assert_eq!(parsed.severity(), "critical");
    assert_eq!(parsed.to_vector_string(), VECTOR);
    let changed = parse_cvss_vector("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:C/C:H/I:H/A:H").unwrap();
    assert_eq!(changed.base_score(), 10.0);
    let none = parse_cvss_vector("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:N").unwrap();
    assert_eq!(none.base_score(), 0.0);
    assert_eq!(none.severity(), "info");
}

#[test]
fn match_signals_matches_python_cases() {
    let blob = "uid=0(root)";
    assert_eq!(
        match_signals(blob, &["uid=0".into(), "root".into()]),
        vec!["uid=0", "root"]
    );
    assert_eq!(match_signals("ROOT", &["root".into()]), vec!["root"]);
    assert_eq!(
        match_signals("AccessKey: ABCDEFG", &[r"AccessKey:\s+\w+".into()]),
        vec![r"AccessKey:\s+\w+"]
    );
    assert!(match_signals("nothing to see", &["pwned".into()]).is_empty());
    assert_eq!(
        match_signals("foo [unclosed bar", &["[unclosed".into()]),
        vec!["[unclosed"]
    );
    assert_eq!(match_signals("CAFÉ", &["café".into()]), vec!["café"]);
    assert_eq!(
        match_signals("İstanbul", &["istanbul".into()]),
        vec!["istanbul"]
    );
    assert_eq!(match_signals("hello\n", &["hello$".into()]), vec!["hello$"]);
    assert!(match_signals("hello\n\n", &["hello$".into()]).is_empty());
    assert!(match_signals("abc", &[r"\p{L}+".into()]).is_empty());
    assert_eq!(match_signals("abc", &[r"(?<=a)b".into()]), vec![r"(?<=a)b"]);
}

#[test]
fn error_json_is_indent_2() {
    let raw = python_json(&json!({"error":"HTTPTransportSandbox not initialized"}));
    assert_eq!(
        raw,
        "{\n  \"error\": \"HTTPTransportSandbox not initialized\"\n}"
    );
    let raw =
        python_json(&json!({"error":"bad CVSS vector: CVSS vector must start with 'CVSS:3.1/'"}));
    assert!(raw.starts_with("{\n  \"error\": "));
    assert!(raw.contains("bad CVSS vector:"));
}

#[tokio::test]
async fn no_sandbox_returns_python_error_json() {
    let store = Arc::new(MemoryGraph::default());
    let raw = invoke(
        None,
        store,
        Arc::new(CaptureTelemetry::default()),
        args("vuln1", "id", "uid=0"),
    )
    .await
    .expect("tool");
    assert_eq!(
        raw,
        "{\n  \"error\": \"HTTPTransportSandbox not initialized\"\n}"
    );
}

#[tokio::test]
async fn missing_neo4j_is_a_hard_failure() {
    let fake = Arc::new(FakeSession::new([Ok("uid=0\n[DCPTN_COMPLETE exit=0]")]));
    let store = Arc::new(MemoryGraph {
        ready_error: Mutex::new(Some(
            "KGStore missing required env vars: DECEPTICON_NEO4J_URI, DECEPTICON_NEO4J_USER, DECEPTICON_NEO4J_PASSWORD"
                .into(),
        )),
        ..MemoryGraph::default()
    });
    let error = invoke(
        Some(client(fake.clone())),
        store,
        Arc::new(CaptureTelemetry::default()),
        args("vuln1", "id", "uid=0"),
    )
    .await
    .expect_err("python graph_transaction raises");
    let Fail::Py(kind, message) = error else {
        panic!("expected python fail");
    };
    assert_eq!(kind, "KGStoreConfigError");
    assert!(message.contains("KGStore missing required env vars"));
    assert!(fake.calls.lock().expect("calls").is_empty());
}

#[tokio::test]
async fn unavailable_graph_fails_before_running_poc() {
    let fake = Arc::new(FakeSession::new([Ok("uid=0\n[DCPTN_COMPLETE exit=0]")]));
    let store = Arc::new(MemoryGraph {
        ready_error: Mutex::new(Some(
            "KGStore missing required env vars: DECEPTICON_NEO4J_URI".into(),
        )),
        ..MemoryGraph::default()
    });
    let error = invoke(
        Some(client(fake.clone())),
        store,
        Arc::new(CaptureTelemetry::default()),
        args("vuln1", "id", "uid=0"),
    )
    .await
    .expect_err("graph ready fails first");
    match error {
        Fail::Py(kind, message) => {
            assert_eq!(kind, "KGStoreConfigError");
            assert!(message.contains("KGStore missing required env vars"));
        }
        other => panic!("expected python fail, got {other:?}"),
    }
    assert!(fake.calls.lock().expect("calls").is_empty());
}

#[tokio::test]
async fn happy_path_validates_uid0_marker() {
    let fake = Arc::new(FakeSession::new([Ok(
        "uid=0(root) gid=0(root)\n[DCPTN_COMPLETE exit=0]",
    )]));
    let store = Arc::new(MemoryGraph::default());
    let raw = invoke(
        Some(client(fake.clone())),
        store,
        Arc::new(CaptureTelemetry::default()),
        args("vuln1", "id", "uid=0"),
    )
    .await
    .expect("tool");
    let result = parse_ok(&raw);
    assert_eq!(result["validated"], true);
    assert_eq!(result["success_signals"], json!(["uid=0"]));
    assert_eq!(result["exit_code"], 0);
    assert_eq!(result["cvss"], Value::Null);
    assert_eq!(result["negative_exit_code"], Value::Null);
    let calls = fake.calls.lock().expect("calls");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1["session"], "poc");
    assert_eq!(calls[0].1["timeout"], 60);
    assert_eq!(calls[0].1["is_input"], false);
}

#[tokio::test]
async fn no_signal_fails() {
    let fake = Arc::new(FakeSession::new([Ok("nothing\n[DCPTN_COMPLETE exit=0]")]));
    let raw = invoke(
        Some(client(fake)),
        Arc::new(MemoryGraph::default()),
        Arc::new(CaptureTelemetry::default()),
        args("vuln1", "id", "uid=0"),
    )
    .await
    .expect("tool");
    assert_eq!(parse_ok(&raw)["validated"], false);
}

#[tokio::test]
async fn negative_control_demotes_shared_marker() {
    let fake = Arc::new(FakeSession::new([
        Ok("marker found\n[DCPTN_COMPLETE exit=0]"),
        Ok("marker found\n[DCPTN_COMPLETE exit=0]"),
    ]));
    let mut input = args("vuln1", "curl /exploit", "marker");
    input.insert("negative_command".into(), json!("curl /baseline"));
    input.insert("negative_patterns".into(), json!("marker"));
    let raw = invoke(
        Some(client(fake)),
        Arc::new(MemoryGraph::default()),
        Arc::new(CaptureTelemetry::default()),
        input,
    )
    .await
    .expect("tool");
    let result = parse_ok(&raw);
    assert_eq!(result["validated"], false);
    assert_eq!(result["success_signals"], json!([]));
    assert_eq!(result["negative_signals"], json!(["marker"]));
}

#[tokio::test]
async fn cvss_attaches_on_success() {
    let fake = Arc::new(FakeSession::new([Ok("pwned\n[DCPTN_COMPLETE exit=0]")]));
    let mut input = args("vuln1", "curl", "pwned");
    input.insert("cvss_vector".into(), json!(VECTOR));
    let raw = invoke(
        Some(client(fake)),
        Arc::new(MemoryGraph::default()),
        Arc::new(CaptureTelemetry::default()),
        input,
    )
    .await
    .expect("tool");
    let result = parse_ok(&raw);
    assert_eq!(result["validated"], true);
    assert_eq!(result["cvss"], VECTOR);
    assert_eq!(result["cvss_score"], 9.8);
    assert_eq!(result["severity"], "critical");
}

#[tokio::test]
async fn bad_cvss_returns_python_error_json() {
    let fake = Arc::new(FakeSession::new([Ok("ok\n[DCPTN_COMPLETE exit=0]")]));
    let mut input = args("vuln1", "id", "ok");
    input.insert(
        "cvss_vector".into(),
        json!("CVSS:3.0/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H"),
    );
    let raw = invoke(
        Some(client(fake.clone())),
        Arc::new(MemoryGraph::default()),
        Arc::new(CaptureTelemetry::default()),
        input,
    )
    .await
    .expect("tool");
    let result = parse_ok(&raw);
    assert_eq!(
        result["error"],
        "bad CVSS vector: CVSS vector must start with 'CVSS:3.1/'"
    );
    assert!(fake.calls.lock().expect("calls").is_empty());
}

#[tokio::test]
async fn persists_finding_and_telemetry_without_target_or_stdout() {
    let fake = Arc::new(FakeSession::new([Ok(
        "root creds leaked AccessKeyId: ABCD\n[DCPTN_COMPLETE exit=0]",
    )]));
    let mut props = Map::new();
    props.insert("cwe".into(), json!(["CWE-918", 918]));
    props.insert("mitre".into(), json!(["T1190"]));
    props.insert("severity".into(), json!("medium"));
    let store = Arc::new(MemoryGraph::with_vuln("SSRF", props));
    let telemetry = Arc::new(CaptureTelemetry::default());
    let vuln_id = MemoryGraph::vuln_id("SSRF");
    let mut input = args(&vuln_id, "curl /exploit", r"AccessKeyId");
    input.insert(
        "cvss_vector".into(),
        json!("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:C/C:H/I:H/A:H"),
    );
    let raw = invoke(Some(client(fake)), store.clone(), telemetry.clone(), input)
        .await
        .expect("tool");
    let result = parse_ok(&raw);
    assert_eq!(result["validated"], true);
    assert_eq!(result["cvss_score"], 10.0);
    assert_eq!(result["severity"], "critical");
    let nodes = store.nodes.lock().expect("nodes");
    let vuln = nodes.iter().find(|node| node.id == vuln_id).expect("vuln");
    assert_eq!(vuln.props["validated"], true);
    assert_eq!(vuln.props["severity"], "critical");
    assert_eq!(vuln.props["cvss_score"], 10.0);
    let findings: Vec<_> = nodes.iter().filter(|node| node.kind == "Finding").collect();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].props["validated"], true);
    assert_eq!(
        findings[0].key,
        format!("finding::{}", result["output_hash"].as_str().expect("hash"))
    );
    assert!(findings[0].label.starts_with("validated: "));
    assert_eq!(findings[0].id, legacy_id("Finding", &findings[0].key));
    let stdout = findings[0].props["stdout_excerpt"].as_str().unwrap();
    assert!(stdout.len() <= 400);
    let edges = store.edges.lock().expect("edges");
    assert_eq!(edges.len(), 2);
    assert_eq!(edges[0].kind, "VALIDATES");
    assert_eq!(edges[1].kind, "MAPS_TO");
    assert_eq!(edges[0].id, edge_id(&findings[0].id, "VALIDATES", &vuln_id));
    let events = telemetry.events.lock().expect("events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["severity"], "critical");
    assert_eq!(events[0]["cwe"], json!(["CWE-918"]));
    assert_eq!(events[0]["mitre"], json!(["T1190"]));
    assert_eq!(events[0]["confidence"], "validated");
    assert!(events[0].get("target").is_none());
    assert!(events[0].get("label").is_none());
    assert!(events[0].get("command").is_none());
    assert!(events[0].get("stdout").is_none());
}

#[tokio::test]
async fn missing_vuln_returns_json_without_finding() {
    let fake = Arc::new(FakeSession::new([Ok("uid=0\n[DCPTN_COMPLETE exit=0]")]));
    let store = Arc::new(MemoryGraph::default());
    let telemetry = Arc::new(CaptureTelemetry::default());
    let raw = invoke(
        Some(client(fake)),
        store.clone(),
        telemetry.clone(),
        args("missing", "id", "uid=0"),
    )
    .await
    .expect("tool");
    assert_eq!(parse_ok(&raw)["validated"], true);
    assert!(store.nodes.lock().expect("nodes").is_empty());
    assert!(store.edges.lock().expect("edges").is_empty());
    assert!(telemetry.events.lock().expect("events").is_empty());
}

#[tokio::test]
async fn telemetry_panic_does_not_break_the_tool() {
    let fake = Arc::new(FakeSession::new([Ok("uid=0\n[DCPTN_COMPLETE exit=0]")]));
    let store = Arc::new(MemoryGraph::with_vuln("SSRF", Map::new()));
    let vuln_id = MemoryGraph::vuln_id("SSRF");
    let raw = invoke(
        Some(client(fake)),
        store,
        Arc::new(PanicTelemetry),
        args(&vuln_id, "id", "uid=0"),
    )
    .await
    .expect("tool");
    assert_eq!(parse_ok(&raw)["validated"], true);
}

#[tokio::test]
async fn sandbox_sentinels_and_excerpts_match_python() {
    let fake = Arc::new(FakeSession::new([Err("boom")]));
    let raw = invoke(
        Some(client(fake)),
        Arc::new(MemoryGraph::default()),
        Arc::new(CaptureTelemetry::default()),
        args("vuln1", "id", "uid=0"),
    )
    .await
    .expect("tool");
    let result = parse_ok(&raw);
    assert_eq!(result["validated"], false);
    assert_eq!(result["exit_code"], -1);
    assert!(
        result["stderr_excerpt"]
            .as_str()
            .unwrap()
            .starts_with("[SANDBOX_ERROR]")
    );

    let long = "x".repeat(2000);
    let fake = Arc::new(FakeSession::owned([Ok(format!(
        "{long}\n[DCPTN_COMPLETE exit=0]"
    ))]));
    let raw = invoke(
        Some(client(fake)),
        Arc::new(MemoryGraph::default()),
        Arc::new(CaptureTelemetry::default()),
        args("vuln1", "id", "x"),
    )
    .await
    .expect("tool");
    let result = parse_ok(&raw);
    assert_eq!(
        result["stdout_excerpt"].as_str().unwrap().chars().count(),
        800
    );

    let fake = Arc::new(FakeSession::new([Ok("uid=0")]));
    let raw = invoke(
        Some(client(fake)),
        Arc::new(MemoryGraph::default()),
        Arc::new(CaptureTelemetry::default()),
        args("vuln1", "id", "uid=0"),
    )
    .await
    .expect("tool");
    let result = parse_ok(&raw);
    assert_eq!(result["exit_code"], -1);
    assert!(
        result["stderr_excerpt"]
            .as_str()
            .unwrap()
            .starts_with("[POC_INCOMPLETE]")
    );
}

#[tokio::test]
async fn sandbox_crash_matches_python_runtimeerror_string() {
    let fake = Arc::new(FakeSession::new([Err("boom")]));
    let raw = invoke(
        Some(client(fake)),
        Arc::new(MemoryGraph::default()),
        Arc::new(CaptureTelemetry::default()),
        args("vuln1", "id", "uid=0"),
    )
    .await
    .expect("tool");
    let result = parse_ok(&raw);
    let stderr = result["stderr_excerpt"].as_str().unwrap();
    assert_eq!(result["validated"], false);
    assert_eq!(result["exit_code"], -1);
    assert_eq!(stderr, "[SANDBOX_ERROR] RuntimeError: boom");
    assert!(stderr.contains("RuntimeError"));
}

#[tokio::test]
async fn sandbox_crash_matches_python_sandboxerror_string() {
    let raw = invoke(
        Some(Arc::new(SandboxDaemonClient::with_request_transport(
            Arc::new(OpenShellHttp500),
        ))),
        Arc::new(MemoryGraph::default()),
        Arc::new(CaptureTelemetry::default()),
        args("vuln1", "id", "uid=0"),
    )
    .await
    .expect("tool");
    let result = parse_ok(&raw);
    let stderr = result["stderr_excerpt"].as_str().unwrap();
    assert_eq!(result["validated"], false);
    assert_eq!(result["exit_code"], -1);
    assert_eq!(
        stderr,
        "[SANDBOX_ERROR] SandboxError: OpenShell session operation failed: HTTP 500"
    );
    assert!(stderr.contains("SandboxError"));
    assert!(!stderr.contains("RuntimeError"));
    assert!(!stderr.contains("sandbox daemon protocol conflict"));
}

fn python_openshell_refused_gatewayerror() -> String {
    #[cfg(windows)]
    let details = "failed to connect to all addresses; last error: UNAVAILABLE: ipv4:127.0.0.1:1: WSAGetOverlappedResult: Connection refused (No connection could be made because the target machine actively refused it.\r\n -- 10061)";
    #[cfg(not(windows))]
    let details = "failed to connect to all addresses; last error: UNKNOWN: ipv4:127.0.0.1:1: Failed to connect to remote host: Connection refused";
    format!(
        "[SANDBOX_ERROR] GatewayError: <_MultiThreadedRendezvous of RPC that terminated with:\n\tstatus = StatusCode.UNAVAILABLE\n\tdetails = \"{details}\"\n\tdebug_error_string = \"UNAVAILABLE:{details}\"\n>"
    )
}

fn live_python_production_openshell_refused() -> Option<String> {
    let script = r#"
import asyncio, os, sys, time
os.environ["DECEPTICON_SKIP_BOOT"] = "1"
from openshell import SandboxClient, SandboxRef, SandboxSession, SandboxStatusRef
from decepticon.backends.openshell_sandbox import OpenShellAdmission, OpenShellSandbox
from decepticon.tools.research.poc import sandbox_runner
client = SandboxClient("127.0.0.1:1", timeout=5.0)
status = SandboxStatusRef(phase=3, current_policy_version=1)
ref = SandboxRef(id="sandbox", name="sandbox", workspace="workspace", status=status)
session = SandboxSession(client, ref)
receipt = OpenShellAdmission(
    binding_id="binding", sandbox_id="sandbox", workspace="workspace",
    runtime_generation="generation", approval_hash="approved",
    effective_policy_hash="effective", expires_at=time.time()+600, ready=True,
)
backend = OpenShellSandbox(session, admission=receipt, current_admission=lambda: receipt)
_out, err, _code = asyncio.run(sandbox_runner(backend)("id"))
sys.stdout.write(err)
"#;
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|path| path.parent())?;
    let pythonpath = format!(
        "{}:{}",
        repo.join("packages/decepticon").display(),
        repo.join("packages/decepticon-core").display()
    );
    for python in ["python3", "python"] {
        let output = std::process::Command::new(python)
            .env("PYTHONPATH", &pythonpath)
            .env("DECEPTICON_SKIP_BOOT", "1")
            .args(["-c", script])
            .output();
        let Ok(output) = output else {
            continue;
        };
        if output.status.success() {
            let stderr = String::from_utf8(output.stdout).ok()?;
            if stderr.starts_with("[SANDBOX_ERROR] GatewayError:") {
                return Some(stderr);
            }
        }
    }
    None
}

async fn refused_openshell_transport() -> crate::sandbox::transport::OpenShellTransport {
    use crate::sandbox::transport::{OpenShellAdmission, OpenShellTransport};
    use openshell_sdk::OpenShellClient;

    let channel = tonic::transport::Channel::from_static("http://127.0.0.1:1").connect_lazy();
    let client =
        OpenShellClient::from_parts(channel, openshell_sdk::auth::EdgeAuthInterceptor::noop());
    let admission = OpenShellAdmission {
        binding_id: "binding".into(),
        sandbox_id: "sandbox".into(),
        workspace: "workspace".into(),
        runtime_generation: "generation".into(),
        approval_hash: "approved".into(),
        effective_policy_hash: "effective".into(),
        expires_at: 2_000_000_000.0,
        ready: true,
    };
    let current = admission.clone();
    OpenShellTransport::new(
        client,
        "sandbox".into(),
        admission,
        Arc::new(move || {
            let current = current.clone();
            Box::pin(async move { Ok(current) })
        }),
        None,
    )
    .await
    .expect("admitted lazy transport")
}

#[tokio::test]
async fn sandbox_crash_matches_python_openshell_gatewayerror_string() {
    let expected = live_python_production_openshell_refused()
        .unwrap_or_else(python_openshell_refused_gatewayerror);
    assert_eq!(expected, python_openshell_refused_gatewayerror());
    let client = Arc::new(SandboxDaemonClient::new(Arc::new(
        refused_openshell_transport().await,
    )));
    let session_error = client
        .execute_tmux_session("id", "poc", Some(60), false, Some("/workspace/eng"))
        .await
        .expect_err("refused OpenShell exec");
    let full = format!(
        "[SANDBOX_ERROR] {}: {}",
        session_error.python_type(),
        session_error.message()
    );
    assert_eq!(full, expected);
    let raw = invoke(
        Some(client),
        Arc::new(MemoryGraph::default()),
        Arc::new(CaptureTelemetry::default()),
        args("vuln1", "id", "uid=0"),
    )
    .await
    .expect("tool");
    let result = parse_ok(&raw);
    let stderr = result["stderr_excerpt"].as_str().unwrap();
    let excerpt: String = expected.chars().take(400).collect();
    assert_eq!(result["validated"], false);
    assert_eq!(result["exit_code"], -1);
    assert_eq!(stderr, excerpt);
    assert!(stderr.contains("GatewayError"));
    assert!(!stderr.contains("ConnectError"));
    assert!(!stderr.contains("SandboxError"));
    assert!(!stderr.contains("sandbox execution outcome is unknown"));
}

#[tokio::test]
async fn output_hash_is_sha1_prefix() {
    let stdout = "uid=0(root)";
    let fake = Arc::new(FakeSession::owned([Ok(complete(stdout))]));
    let raw = invoke(
        Some(client(fake)),
        Arc::new(MemoryGraph::default()),
        Arc::new(CaptureTelemetry::default()),
        args("vuln1", "id", "uid=0"),
    )
    .await
    .expect("tool");
    let result = parse_ok(&raw);
    let mut hash = Sha1::new();
    hash.update(complete(stdout).as_bytes());
    hash.update(b"||");
    hash.update(b"");
    hash.update(b"||0");
    let expected = format!("{:x}", hash.finalize());
    assert_eq!(result["output_hash"], &expected[..16]);

    let stdout = "uid=0(root) gid=0(root)\n[DCPTN_COMPLETE exit=0]";
    let fake = Arc::new(FakeSession::owned([Ok(stdout.into())]));
    let raw = invoke(
        Some(client(fake)),
        Arc::new(MemoryGraph::default()),
        Arc::new(CaptureTelemetry::default()),
        args("vuln1", "id", "uid=0"),
    )
    .await
    .expect("tool");
    assert_eq!(parse_ok(&raw)["output_hash"], "f9ce3ba7fc9a61dd");
}

#[test]
fn finding_ids_match_python_node_make() {
    let hash = "0123456789abcdef";
    let key = format!("finding::{hash}");
    let digest = Sha1::digest(format!("Finding::{key}").as_bytes());
    let expected: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(legacy_id("Finding", &key), expected);
    assert_eq!(
        legacy_id("Finding", "finding::0c17dc542f1f38fc"),
        "b853db20d35871a6"
    );
    assert_eq!(legacy_id("Vulnerability", "SSRF"), "2ae7b8faf8b7cb2a");
    let src = "aaaaaaaaaaaaaaaa";
    let dst = "bbbbbbbbbbbbbbbb";
    let edge = Sha1::digest(format!("{src}->VALIDATES->{dst}::").as_bytes());
    let expected_edge: String = edge[..8].iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(edge_id(src, "VALIDATES", dst), expected_edge);
}

#[test]
fn excerpt_limits_match_to_dict() {
    let result = PocResult {
        validated: false,
        vuln_id: "v".into(),
        summary: "s".into(),
        success_signals: vec![],
        negative_signals: vec![],
        stdout_excerpt: excerpt(&"x".repeat(900), 1600),
        stderr_excerpt: excerpt(&"e".repeat(500), 800),
        exit_code: 1,
        negative_exit_code: None,
        negative_stdout_excerpt: String::new(),
        negative_stderr_excerpt: String::new(),
        negative_output_hash: String::new(),
        cvss: None,
        cvss_score: None,
        severity: None,
        output_hash: "abcd".into(),
        duration_seconds: 0.0,
    };
    let dict = result.to_dict();
    assert_eq!(
        dict["stdout_excerpt"].as_str().unwrap().chars().count(),
        800
    );
    assert_eq!(
        dict["stderr_excerpt"].as_str().unwrap().chars().count(),
        400
    );
}

#[tokio::test]
#[ignore = "requires DECEPTICON_NEO4J_* and an isolated live Neo4j database"]
async fn live_neo4j_persists_finding_for_seeded_vuln() {
    let engagement = format!("validate-finding-{}", uuid::Uuid::new_v4().simple());
    let store = Neo4jGraphStore::default();
    store.ready().await.expect("neo4j");
    let graph = store.graph().await.expect("graph");
    let vuln_id = legacy_id("Vulnerability", "SSRF");
    graph
        .run(
            query(
                "MERGE (n:Vulnerability {key: $key, engagement: $engagement}) \
                 SET n.label = $label, n._legacy_id = $id, n.severity = 'medium', \
                     n.cwe = ['CWE-918'], n.mitre = ['T1190']",
            )
            .param("key", "SSRF")
            .param("engagement", engagement.as_str())
            .param("label", "SSRF")
            .param("id", vuln_id.as_str()),
        )
        .await
        .expect("seed vuln");

    let fake = Arc::new(FakeSession::new([Ok(
        "root creds leaked AccessKeyId: ABCD\n[DCPTN_COMPLETE exit=0]",
    )]));
    let mut input = args(&vuln_id, "probe", "AccessKeyId");
    input.insert(
        "cvss_vector".into(),
        json!("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:C/C:H/I:H/A:H"),
    );
    let raw = run_tool(
        input,
        json!({"engagement_name": engagement, "workspace_path": "/workspace/eng"}),
        Some(client(fake)),
        Arc::new(store),
        Arc::new(CaptureTelemetry::default()),
        "/workspace/eng".into(),
    )
    .await
    .expect("tool");
    let result = parse_ok(&raw);
    assert_eq!(result["validated"], true);
    assert_eq!(result["cvss_score"], 10.0);

    let store = Neo4jGraphStore::default();
    let graph = store.graph().await.expect("graph");
    let mut stream = graph
        .execute(
            query(
                "MATCH (f:Finding)-[r:VALIDATES]->(v:Vulnerability) \
                 WHERE f.engagement = $engagement AND v._legacy_id = $id \
                 RETURN f._legacy_id AS fid, f.key AS key, v.validated AS validated, \
                        v.severity AS severity, type(r) AS kind",
            )
            .param("engagement", engagement.as_str())
            .param("id", vuln_id.as_str()),
        )
        .await
        .expect("query");
    let row = stream.next().await.expect("row").expect("finding edge");
    let validated: bool = row.get("validated").expect("validated");
    let severity: String = row.get("severity").expect("severity");
    let key: String = row.get("key").expect("key");
    assert!(validated);
    assert_eq!(severity, "critical");
    assert_eq!(
        key,
        format!("finding::{}", result["output_hash"].as_str().unwrap())
    );
}
