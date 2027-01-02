use super::*;
use std::sync::{Arc, Mutex};

use crate::roles;
use neo4rs::query;
use quantum_agent_harness::prelude::{BackendRef, StateBackend};
use serde_json::json;

const ENGAGEMENT: &str = "arena-eng";
const VECTOR: &str = "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H";

#[derive(Default)]
struct MemoryGraph {
    ready_error: Mutex<Option<String>>,
    nodes: Mutex<Vec<GraphNode>>,
    edges: Mutex<Vec<GraphEdge>>,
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

    fn load<'a>(&'a self, _engagement: &'a str) -> Fut<'a, Result<GraphSnapshot, String>> {
        Box::pin(async move {
            Ok((
                self.nodes.lock().expect("nodes").clone(),
                self.edges.lock().expect("edges").clone(),
            ))
        })
    }

    fn upsert_node<'a>(
        &'a self,
        _engagement: &'a str,
        node: GraphNode,
    ) -> Fut<'a, Result<(), String>> {
        Box::pin(async move {
            let mut nodes = self.nodes.lock().expect("nodes");
            if let Some(existing) = nodes.iter_mut().find(|item| item.id == node.id) {
                for (key, value) in node.props {
                    existing.props.insert(key, value);
                }
                existing.label = node.label;
                existing.kind = node.kind;
                existing.key = node.key;
            } else {
                nodes.push(node);
            }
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
        _finding_ref: &str,
        _state: &Value,
    ) {
        self.events.lock().expect("events").push(json!({
            "severity": severity,
            "cwe": cwe,
            "mitre": mitre,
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
        _finding_ref: &str,
        _state: &Value,
    ) {
        panic!("telemetry boom");
    }
}

fn state() -> Value {
    json!({"engagement_name": ENGAGEMENT, "workspace_path": "/workspace/eng"})
}

fn parse_ok(raw: &str) -> Value {
    serde_json::from_str(raw).expect("json")
}

async fn scope(store: Arc<MemoryGraph>, args: Value) -> String {
    run_scope_check(args.as_object().expect("args").clone(), state(), store)
        .await
        .expect("scope")
}

async fn report(
    store: Arc<MemoryGraph>,
    telemetry: Arc<dyn FindingTelemetry>,
    args: Value,
    workspace: &str,
) -> String {
    run_format_report(
        args.as_object().expect("args").clone(),
        state(),
        store,
        telemetry,
        workspace.into(),
    )
    .await
    .expect("report")
}

fn finding_and_vuln(
    store: &MemoryGraph,
    edge_kind: &str,
    cvss_score: f64,
    extra_vuln: Map<String, Value>,
) -> (String, String) {
    let vuln_key = "vuln-sqli-1";
    let finding_key = "finding-sqli-1";
    let vuln_id = legacy_id("Vulnerability", vuln_key);
    let finding_id = legacy_id("Finding", finding_key);
    let mut vuln_props = extra_vuln;
    if !vuln_props.contains_key("cvss_score") {
        vuln_props.insert("cvss_score".into(), json!(cvss_score));
    }
    if !vuln_props.contains_key("cvss_vector") {
        vuln_props.insert("cvss_vector".into(), json!(VECTOR));
    }
    if !vuln_props.contains_key("cwe") {
        vuln_props.insert("cwe".into(), json!(["CWE-89"]));
    }
    if !vuln_props.contains_key("file") {
        vuln_props.insert("file".into(), json!("app/login.py"));
    }
    if !vuln_props.contains_key("line") {
        vuln_props.insert("line".into(), json!(42));
    }
    store.nodes.lock().expect("nodes").extend([
        GraphNode {
            id: vuln_id.clone(),
            kind: "Vulnerability".into(),
            key: vuln_key.into(),
            label: "SQL Injection in login endpoint".into(),
            props: vuln_props,
        },
        GraphNode {
            id: finding_id.clone(),
            kind: "Finding".into(),
            key: finding_key.into(),
            label: "validated: SQL Injection in login endpoint".into(),
            props: Map::from_iter([
                ("validated".into(), json!(true)),
                ("stdout_excerpt".into(), json!("1' OR '1'='1")),
            ]),
        },
    ]);
    store.edges.lock().expect("edges").push(GraphEdge {
        src: finding_id.clone(),
        dst: vuln_id.clone(),
        kind: edge_kind.into(),
    });
    (finding_id, vuln_id)
}

#[test]
fn normalize_class_matches_python() {
    assert_eq!(normalize_class("SQL Injection"), "sql-injection");
    assert_eq!(normalize_class("  Self XSS  "), "self-xss");
    assert_eq!(normalize_class("Rate_Limiting"), "rate-limiting");
    assert_eq!(normalize_class("ssrf"), "ssrf");
    assert_eq!(normalize_class("path-traversal"), "path-traversal");
    assert_eq!(normalize_class(""), "");
}

#[test]
fn severity_label_matches_python_boundaries() {
    assert_eq!(severity_label(10.0), "Critical");
    assert_eq!(severity_label(9.8), "Critical");
    assert_eq!(severity_label(9.0), "Critical");
    assert_eq!(severity_label(8.5), "High");
    assert_eq!(severity_label(7.0), "High");
    assert_eq!(severity_label(6.9), "Medium");
    assert_eq!(severity_label(4.0), "Medium");
    assert_eq!(severity_label(3.9), "Low");
    assert_eq!(severity_label(0.1), "Low");
    assert_eq!(severity_label(0.0), "Informational");
}

#[test]
fn commonly_excluded_set_matches_python() {
    assert!(COMMONLY_EXCLUDED.contains(&"self-xss"));
    assert!(COMMONLY_EXCLUDED.contains(&"dos"));
    assert!(COMMONLY_EXCLUDED.contains(&"denial-of-service"));
    assert!(COMMONLY_EXCLUDED.contains(&"clickjacking"));
    for class in [
        "rce",
        "sqli",
        "sql-injection",
        "ssrf",
        "xss",
        "idor",
        "path-traversal",
    ] {
        assert!(!COMMONLY_EXCLUDED.contains(&class), "{class}");
    }
}

#[test]
fn python_json_is_indent_2_and_keeps_unicode() {
    assert_eq!(
        python_json(&json!({"error":"FINDING node missing not found in graph"})),
        "{\n  \"error\": \"FINDING node missing not found in graph\"\n}"
    );
    assert_eq!(
        python_json(&json!({"title":"한글"})),
        "{\n  \"title\": \"한글\"\n}"
    );
}

#[test]
fn scope_check_node_id_matches_python_node_make() {
    let key = "scope-check::example.com::rce";
    assert_eq!(legacy_id("Hypothesis", key).len(), 16);
    assert_eq!(legacy_id("Hypothesis", key), {
        use sha1::{Digest, Sha1};
        let digest = Sha1::digest(b"Hypothesis::scope-check::example.com::rce");
        digest[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    });
}

#[test]
fn tool_names_match_python() {
    assert_eq!(scope_check_tool().name(), "bounty_scope_check");
    assert_eq!(format_report_tool().name(), "format_bounty_report");
}

#[test]
fn tools_stay_unattached_on_live_roles() {
    let backend: BackendRef = Arc::new(StateBackend);
    for role in [
        "analyst",
        "recon",
        "exploit",
        "finding_reporter",
        "finding_verifier",
        "detector",
    ] {
        let inventories = [
            roles::standard_tools(role, &[], &[], &[], &backend),
            roles::tools_for_role(role, &[], &[], &[], &backend),
        ];
        for tools in inventories {
            let names: Vec<_> = tools.iter().map(|tool| tool.name().to_string()).collect();
            for name in ["bounty_scope_check", "format_bounty_report"] {
                assert!(
                    !names.iter().any(|attached| attached == name),
                    "{role} attached {name}"
                );
            }
        }
    }
}

#[test]
fn wildcard_glob_matches_one_label_only() {
    assert!(matches_domain_glob("*.example.com", "sub.example.com"));
    assert!(matches_domain_glob("*.example.com", "API.EXAMPLE.COM"));
    assert!(!matches_domain_glob("*.example.com", "example.com"));
    assert!(!matches_domain_glob("*.example.com", "a.b.example.com"));
}

#[tokio::test]
async fn clean_target_and_class_is_in_scope() {
    let store = Arc::new(MemoryGraph::default());
    let result = parse_ok(
        &scope(
            store.clone(),
            json!({"target":"api.example.com","vuln_class":"sqli"}),
        )
        .await,
    );
    assert_eq!(result["in_scope"], true);
    assert_eq!(result["warnings"], json!([]));
    assert_eq!(result["target"], "api.example.com");
    assert_eq!(result["vuln_class"], "sqli");
    let nodes = store.nodes.lock().expect("nodes");
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].kind, "Hypothesis");
    assert_eq!(nodes[0].key, "scope-check::api.example.com::sqli");
    assert_eq!(nodes[0].id, result["node_id"]);
    assert_eq!(nodes[0].id, legacy_id("Hypothesis", &nodes[0].key));
}

#[tokio::test]
async fn explicitly_excluded_class_is_out_of_scope() {
    let result = parse_ok(
        &scope(
            Arc::new(MemoryGraph::default()),
            json!({
                "target":"example.com",
                "vuln_class":"xss",
                "excluded_classes":"[\"xss\", \"dos\"]"
            }),
        )
        .await,
    );
    assert_eq!(result["in_scope"], false);
    assert!(
        result["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning.as_str().unwrap().contains("excluded"))
    );
}

#[tokio::test]
async fn commonly_excluded_class_adds_warning_but_stays_in_scope() {
    let result = parse_ok(
        &scope(
            Arc::new(MemoryGraph::default()),
            json!({"target":"example.com","vuln_class":"clickjacking"}),
        )
        .await,
    );
    assert_eq!(result["in_scope"], true);
    assert!(
        result["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning.as_str().unwrap().contains("commonly excluded"))
    );
}

#[tokio::test]
async fn domain_mismatch_uses_python_list_repr() {
    let result = parse_ok(
        &scope(
            Arc::new(MemoryGraph::default()),
            json!({
                "target":"evil.com",
                "vuln_class":"rce",
                "in_scope_domains":"[\"*.example.com\", \"api.example.com\"]"
            }),
        )
        .await,
    );
    assert_eq!(result["in_scope"], false);
    let warning = result["warnings"][0].as_str().unwrap();
    assert!(warning.contains("does not match"));
    assert!(warning.contains("['*.example.com', 'api.example.com']"));
}

#[tokio::test]
async fn wildcard_domain_match_and_rejects_apex_and_deeper() {
    let store = MemoryGraph::default();
    let ok = parse_ok(
        &scope(
            Arc::new(store),
            json!({
                "target":"sub.example.com",
                "vuln_class":"ssrf",
                "in_scope_domains":"[\"*.example.com\"]"
            }),
        )
        .await,
    );
    assert_eq!(ok["in_scope"], true);

    for target in ["example.com", "a.b.example.com"] {
        let result = parse_ok(
            &scope(
                Arc::new(MemoryGraph::default()),
                json!({
                    "target": target,
                    "vuln_class":"ssrf",
                    "in_scope_domains":"[\"*.example.com\"]"
                }),
            )
            .await,
        );
        assert_eq!(result["in_scope"], false, "{target}");
    }
}

#[tokio::test]
async fn exact_domain_match_and_url_suffix() {
    let exact = parse_ok(
        &scope(
            Arc::new(MemoryGraph::default()),
            json!({
                "target":"api.example.com",
                "vuln_class":"idor",
                "in_scope_domains":"[\"api.example.com\"]"
            }),
        )
        .await,
    );
    assert_eq!(exact["in_scope"], true);

    let url = parse_ok(
        &scope(
            Arc::new(MemoryGraph::default()),
            json!({
                "target":"https://api.example.com",
                "vuln_class":"idor",
                "in_scope_domains":"[\"api.example.com\"]"
            }),
        )
        .await,
    );
    assert_eq!(url["in_scope"], true);
}

#[tokio::test]
async fn normalised_vuln_class_matching() {
    let result = parse_ok(
        &scope(
            Arc::new(MemoryGraph::default()),
            json!({
                "target":"example.com",
                "vuln_class":"SQL Injection",
                "excluded_classes":"[\"sql-injection\"]"
            }),
        )
        .await,
    );
    assert_eq!(result["in_scope"], false);
    assert_eq!(
        result["node_id"],
        legacy_id("Hypothesis", "scope-check::example.com::sql-injection")
    );
}

#[tokio::test]
async fn invalid_json_exclusions_and_domains_are_empty_not_errors() {
    let exclusions = parse_ok(
        &scope(
            Arc::new(MemoryGraph::default()),
            json!({
                "target":"example.com",
                "vuln_class":"xss",
                "excluded_classes":"not-valid-json"
            }),
        )
        .await,
    );
    assert_eq!(exclusions["in_scope"], true);

    let domains = parse_ok(
        &scope(
            Arc::new(MemoryGraph::default()),
            json!({
                "target":"evil.com",
                "vuln_class":"rce",
                "in_scope_domains":"not-valid-json"
            }),
        )
        .await,
    );
    assert_eq!(domains["in_scope"], true);
    assert_eq!(domains["warnings"], json!([]));
}

#[tokio::test]
async fn low_impact_class_adds_warning() {
    let result = parse_ok(
        &scope(
            Arc::new(MemoryGraph::default()),
            json!({"target":"example.com","vuln_class":"version-disclosure"}),
        )
        .await,
    );
    let warnings: Vec<_> = result["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    assert!(
        warnings
            .iter()
            .any(|warning| warning.contains("Low-impact"))
    );
    assert!(
        warnings
            .iter()
            .any(|warning| warning.contains("commonly excluded"))
    );
}

#[tokio::test]
async fn missing_graph_is_a_hard_failure() {
    let store = Arc::new(MemoryGraph {
        ready_error: Mutex::new(Some(
            "KGStore missing required env vars: DECEPTICON_NEO4J_URI".into(),
        )),
        ..MemoryGraph::default()
    });
    let error = run_scope_check(
        json!({"target":"example.com","vuln_class":"rce"})
            .as_object()
            .unwrap()
            .clone(),
        state(),
        store,
    )
    .await
    .expect_err("graph ready fails");
    let Fail::Py(kind, message) = error else {
        panic!("expected python fail");
    };
    assert_eq!(kind, "KGStoreConfigError");
    assert!(message.contains("KGStore missing required env vars"));
}

#[tokio::test]
async fn missing_finding_returns_python_error() {
    let result = parse_ok(
        &report(
            Arc::new(MemoryGraph::default()),
            Arc::new(CaptureTelemetry::default()),
            json!({"finding_id":"nonexistent-id-xyz"}),
            "/tmp/unused",
        )
        .await,
    );
    assert_eq!(
        result["error"],
        "FINDING node nonexistent-id-xyz not found in graph"
    );
}

#[tokio::test]
async fn non_finding_node_returns_python_error() {
    let store = Arc::new(MemoryGraph::default());
    let host_id = legacy_id("Host", "host-1");
    store.nodes.lock().expect("nodes").push(GraphNode {
        id: host_id.clone(),
        kind: "Host".into(),
        key: "host-1".into(),
        label: "web server".into(),
        props: Map::new(),
    });
    let result = parse_ok(
        &report(
            store,
            Arc::new(CaptureTelemetry::default()),
            json!({"finding_id": host_id}),
            "/tmp/unused",
        )
        .await,
    );
    assert_eq!(
        result["error"],
        format!("Node {host_id} is Host, not finding")
    );
}

#[tokio::test]
async fn unvalidated_finding_returns_python_error() {
    let store = Arc::new(MemoryGraph::default());
    let finding_id = legacy_id("Finding", "f-unval");
    store.nodes.lock().expect("nodes").push(GraphNode {
        id: finding_id.clone(),
        kind: "Finding".into(),
        key: "f-unval".into(),
        label: "unvalidated XSS".into(),
        props: Map::from_iter([("validated".into(), json!(false))]),
    });
    let result = parse_ok(
        &report(
            store,
            Arc::new(CaptureTelemetry::default()),
            json!({"finding_id": finding_id}),
            "/tmp/unused",
        )
        .await,
    );
    assert_eq!(
        result["error"],
        "Finding is not validated — run validate_finding first"
    );
}

#[tokio::test]
async fn validated_finding_writes_report_under_workspace() {
    let store = Arc::new(MemoryGraph::default());
    let (finding_id, _) = finding_and_vuln(&store, "VALIDATES", 9.1, Map::new());
    let workspace = tempfile::tempdir().expect("workspace");
    let telemetry = Arc::new(CaptureTelemetry::default());
    let result = parse_ok(
        &report(
            store,
            telemetry.clone(),
            json!({
                "finding_id": finding_id,
                "platform": "hackerone",
                "program_name": "AcmeCorp",
                "component_name": "Login"
            }),
            workspace.path().to_str().expect("utf8"),
        )
        .await,
    );
    assert_eq!(result["title"], "Login: SQL Injection in login endpoint");
    assert!(!result["title"].as_str().unwrap().contains("validated:"));
    assert_eq!(result["severity"], "Critical");
    assert_eq!(result["cvss_score"], 9.1);
    assert_eq!(result["cvss_vector"], VECTOR);
    assert_eq!(result["platform"], "hackerone");
    let preview = result["preview"].as_str().unwrap();
    assert!(preview.chars().count() <= 500);
    let short_id: String = finding_id.chars().take(8).collect();
    let expected = workspace
        .path()
        .join("findings")
        .join(format!("BOUNTY-{short_id}.md"));
    assert_eq!(result["report_path"], expected.to_string_lossy().as_ref());
    let body = std::fs::read_to_string(&expected).expect("report file");
    let expected_body = format!(
        "# Login: SQL Injection in login endpoint\n\
         \n\
         ## Summary\n\
         \n\
         SQL Injection in login endpoint.\n\
         Affected file: `app/login.py` (line 42)\n\
         \n\
         ## Severity\n\
         \n\
         **CVSS 3.1**: `{VECTOR}` (9.1 Critical)\n\
         \n\
         **CWE**: CWE-89\n\
         \n\
         ## Steps to Reproduce\n\
         \n\
         _(Fill in exact reproduction steps from the PoC command)_\n\
         \n\
         ## Proof of Concept\n\
         \n\
         ```\n\
         1' OR '1'='1\n\
         ```\n\
         \n\
         ## Impact\n\
         \n\
         Validated with CVSS 9.1 (Critical).\n\
         _(Describe only the demonstrated impact — do not extrapolate)_\n\
         \n\
         ## Remediation\n\
         \n\
         _(Provide a specific code fix — not generic advice)_\n\
         \n\
         ---\n\
         _Generated by Decepticon vulnresearch pipeline for hackerone_\n\
         _Program: AcmeCorp_\n\
         _Finding ID: {finding_id}_"
    );
    assert_eq!(body, expected_body);
    let events = telemetry.events.lock().expect("events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["severity"], "critical");
    assert_eq!(events[0]["cwe"], json!(["CWE-89"]));
    assert_eq!(events[0]["mitre"], Value::Null);
    assert!(events[0].get("target").is_none());
}

#[tokio::test]
async fn maps_to_fallback_and_validates_wins() {
    let store = Arc::new(MemoryGraph::default());
    let (finding_id, _) = finding_and_vuln(&store, "MAPS_TO", 7.5, Map::new());
    let workspace = tempfile::tempdir().expect("workspace");
    let result = parse_ok(
        &report(
            store.clone(),
            Arc::new(CaptureTelemetry::default()),
            json!({"finding_id": finding_id, "component_name": "API"}),
            workspace.path().to_str().expect("utf8"),
        )
        .await,
    );
    assert_eq!(result["severity"], "High");
    assert_eq!(result["title"], "API: SQL Injection in login endpoint");

    let other_key = "other-vuln";
    let other_id = legacy_id("Vulnerability", other_key);
    store.nodes.lock().expect("nodes").push(GraphNode {
        id: other_id.clone(),
        kind: "Vulnerability".into(),
        key: other_key.into(),
        label: "other".into(),
        props: Map::from_iter([("cvss_score".into(), json!(4.0))]),
    });
    store.edges.lock().expect("edges").insert(
        0,
        GraphEdge {
            src: finding_id.clone(),
            dst: other_id,
            kind: "VALIDATES".into(),
        },
    );
    let workspace = tempfile::tempdir().expect("workspace");
    let result = parse_ok(
        &report(
            store,
            Arc::new(CaptureTelemetry::default()),
            json!({"finding_id": finding_id}),
            workspace.path().to_str().expect("utf8"),
        )
        .await,
    );
    assert_eq!(result["severity"], "Medium");
    assert_eq!(result["title"], "Target: other");
}

#[tokio::test]
async fn write_failure_returns_null_report_path_and_still_emits_telemetry() {
    let store = Arc::new(MemoryGraph::default());
    let mut mitre = Map::new();
    mitre.insert("mitre".into(), json!(["T1190", 1190]));
    mitre.insert("cwe".into(), json!(["CWE-89", 89]));
    let (finding_id, _) = finding_and_vuln(&store, "VALIDATES", 9.1, mitre);
    let workspace = tempfile::tempdir().expect("workspace");
    std::fs::write(workspace.path().join("findings"), b"not a directory").expect("block dir");
    let telemetry = Arc::new(CaptureTelemetry::default());
    let result = parse_ok(
        &report(
            store,
            telemetry.clone(),
            json!({"finding_id": finding_id}),
            workspace.path().to_str().expect("utf8"),
        )
        .await,
    );
    assert!(result["report_path"].is_null());
    assert_eq!(result["title"], "Target: SQL Injection in login endpoint");
    let events = telemetry.events.lock().expect("events");
    assert_eq!(events[0]["severity"], "critical");
    assert_eq!(events[0]["cwe"], json!(["CWE-89"]));
    assert_eq!(events[0]["mitre"], json!(["T1190"]));
}

#[tokio::test]
async fn unknown_severity_omits_telemetry_severity() {
    let store = Arc::new(MemoryGraph::default());
    let (finding_id, _) = finding_and_vuln(&store, "VALIDATES", 0.0, Map::new());
    let workspace = tempfile::tempdir().expect("workspace");
    let telemetry = Arc::new(CaptureTelemetry::default());
    let result = parse_ok(
        &report(
            store,
            telemetry.clone(),
            json!({"finding_id": finding_id}),
            workspace.path().to_str().expect("utf8"),
        )
        .await,
    );
    assert_eq!(result["severity"], "Unknown");
    assert_eq!(
        telemetry.events.lock().expect("events")[0]["severity"],
        Value::Null
    );
}

#[tokio::test]
async fn telemetry_panic_does_not_break_the_tool() {
    let store = Arc::new(MemoryGraph::default());
    let (finding_id, _) = finding_and_vuln(&store, "VALIDATES", 9.1, Map::new());
    let workspace = tempfile::tempdir().expect("workspace");
    let result = parse_ok(
        &report(
            store,
            Arc::new(PanicTelemetry),
            json!({"finding_id": finding_id}),
            workspace.path().to_str().expect("utf8"),
        )
        .await,
    );
    assert_eq!(result["severity"], "Critical");
    assert!(result.get("error").is_none());
}

#[tokio::test]
#[ignore = "requires DECEPTICON_NEO4J_* and an isolated live Neo4j database"]
async fn live_neo4j_scope_check_and_report_round_trip() {
    let engagement = format!("bounty-live-{}", uuid::Uuid::new_v4().simple());
    let store = Neo4jGraphStore::default();
    store.ready().await.expect("neo4j");
    let scope = run_scope_check(
        json!({"target":"api.example.com","vuln_class":"sqli"})
            .as_object()
            .cloned()
            .unwrap(),
        json!({"engagement_name": engagement, "workspace_path": "/workspace"}),
        Arc::new(Neo4jGraphStore::default()),
    )
    .await
    .expect("scope");
    assert_eq!(parse_ok(&scope)["node_id"], "efad311af3da3e7d");

    let graph = store.graph().await.expect("graph");
    let vuln_id = legacy_id("Vulnerability", "vuln-sqli-1");
    let finding_id = legacy_id("Finding", "finding-sqli-1");
    graph
        .run(
            query(
                "MERGE (v:Vulnerability {key: $vkey, engagement: $engagement}) \
                 SET v.label = $vlabel, v._legacy_id = $vid, v.cvss_score = 9.1, \
                     v.cvss_vector = $vector, v.cwe = ['CWE-89'], v.file = 'app/login.py', \
                     v.line = 42, v.mitre = ['T1190'] \
                 MERGE (f:Finding {key: $fkey, engagement: $engagement}) \
                 SET f.label = $flabel, f._legacy_id = $fid, f.validated = true, \
                     f.stdout_excerpt = $stdout \
                 MERGE (f)-[r:VALIDATES {key: $eid, engagement: $engagement}]->(v)",
            )
            .param("vkey", "vuln-sqli-1")
            .param("engagement", engagement.as_str())
            .param("vlabel", "SQL Injection in login endpoint")
            .param("vid", vuln_id.as_str())
            .param("vector", VECTOR)
            .param("fkey", "finding-sqli-1")
            .param("flabel", "validated: SQL Injection in login endpoint")
            .param("fid", finding_id.as_str())
            .param("stdout", "1' OR '1'='1")
            .param("eid", "validates-live"),
        )
        .await
        .expect("seed finding");

    let workspace = tempfile::tempdir().expect("workspace");
    let raw = run_format_report(
        json!({
            "finding_id": finding_id,
            "platform": "hackerone",
            "program_name": "AcmeCorp",
            "component_name": "Login"
        })
        .as_object()
        .cloned()
        .unwrap(),
        json!({"engagement_name": engagement, "workspace_path": workspace.path().to_str().unwrap()}),
        Arc::new(Neo4jGraphStore::default()),
        Arc::new(CaptureTelemetry::default()),
        workspace.path().to_string_lossy().into_owned(),
    )
    .await
    .expect("report");
    let result = parse_ok(&raw);
    assert_eq!(result["title"], "Login: SQL Injection in login endpoint");
    assert_eq!(result["severity"], "Critical");
    assert!(result["report_path"].as_str().is_some());
}

#[tokio::test]
async fn preview_is_first_500_chars_of_report() {
    let store = Arc::new(MemoryGraph::default());
    let (finding_id, _) = finding_and_vuln(&store, "VALIDATES", 7.5, Map::new());
    let workspace = tempfile::tempdir().expect("workspace");
    let result = parse_ok(
        &report(
            store,
            Arc::new(CaptureTelemetry::default()),
            json!({"finding_id": finding_id}),
            workspace.path().to_str().expect("utf8"),
        )
        .await,
    );
    let preview = result["preview"].as_str().unwrap();
    assert!(preview.chars().count() <= 500);
    let path = result["report_path"].as_str().unwrap();
    let body = std::fs::read_to_string(path).expect("body");
    assert_eq!(preview, chars_prefix(&body, 500));
}

#[tokio::test]
async fn json_string_domains_match_python_iteration() {
    let result = parse_ok(
        &scope(
            Arc::new(MemoryGraph::default()),
            json!({
                "target":"sub.example.com",
                "vuln_class":"ssrf",
                "in_scope_domains":"\"*.example.com\""
            }),
        )
        .await,
    );
    assert_eq!(result["in_scope"], false);
    assert_eq!(
        result["warnings"][0],
        "Target 'sub.example.com' does not match any in-scope domain: *.example.com"
    );
}

#[tokio::test]
async fn null_cvss_vector_and_file_match_python_none() {
    let store = Arc::new(MemoryGraph::default());
    let (finding_id, _) = finding_and_vuln(
        &store,
        "VALIDATES",
        9.1,
        Map::from_iter([
            ("cvss_vector".into(), Value::Null),
            ("file".into(), Value::Null),
        ]),
    );
    let workspace = tempfile::tempdir().expect("workspace");
    let result = parse_ok(
        &report(
            store,
            Arc::new(CaptureTelemetry::default()),
            json!({"finding_id": finding_id, "component_name": "Login"}),
            workspace.path().to_str().expect("utf8"),
        )
        .await,
    );
    assert_eq!(result["cvss_vector"], Value::Null);
    let body = std::fs::read_to_string(result["report_path"].as_str().unwrap()).expect("body");
    assert!(body.contains("Affected file: `None` (line 42)"));
    assert!(body.contains("**CVSS 3.1**: `None` (9.1 Critical)"));
}
