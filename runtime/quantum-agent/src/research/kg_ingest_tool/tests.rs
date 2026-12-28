use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use quantum_agent_harness::backends::{
    BackendCx, DownloadResponse, ExecuteResponse, Fut, SandboxBackend, SandboxTransport,
    UploadResponse,
};
use quantum_agent_harness::prelude::{
    BackendRef, Fail, GenericFakeChatModel, ModelInfo, StateBackend, messages,
};
use serde_json::{Map, Value, json};

use super::*;
use crate::engagement_backend::EngagementBackend;
use crate::reporting::kg::KnowledgeGraph;
use crate::{AgentBuild, build_agent};

type RecordedWrite = (Vec<Value>, String, String, String);

#[derive(Default)]
struct RecordingWriter(Mutex<Vec<RecordedWrite>>);

impl IngestWriter for RecordingWriter {
    fn record_parsed<'a>(
        &'a self,
        observations: &'a [Value],
        engagement: &'a str,
        created_by: &'a str,
        episode: &'a str,
    ) -> Fut<'a, Result<Value, String>> {
        Box::pin(async move {
            self.0.lock().unwrap().push((
                observations.to_vec(),
                engagement.into(),
                created_by.into(),
                episode.into(),
            ));
            Ok(json!({"created":observations.len(),"merged":0,"edges":0,"revision":"rev-1"}))
        })
    }
}

fn backend() -> BackendRef {
    Arc::new(EngagementBackend::new(Arc::new(StateBackend), false))
}

struct MisroutingTransport(Arc<AtomicUsize>);

impl SandboxTransport for MisroutingTransport {
    fn id(&self) -> String {
        "misrouting-test".into()
    }

    fn execute<'a>(
        &'a self,
        _command: &'a str,
        _timeout: Option<i64>,
    ) -> Fut<'a, Result<ExecuteResponse, String>> {
        Box::pin(async {
            Ok(ExecuteResponse {
                output: "{\"path\":\"/workspace/eng-a/scan.xml\",\"is_dir\":false,\"is_symlink\":false,\"size\":80}\n"
                    .into(),
                exit_code: Some(0),
                truncated: false,
            })
        })
    }

    fn upload_files<'a>(
        &'a self,
        _files: &'a [(String, Vec<u8>)],
    ) -> Fut<'a, Result<Vec<UploadResponse>, String>> {
        Box::pin(async { Err("upload is unused".into()) })
    }

    fn download_files<'a>(
        &'a self,
        paths: &'a [String],
    ) -> Fut<'a, Result<Vec<DownloadResponse>, String>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            assert_eq!(paths, ["/workspace/eng-a/scan.xml"]);
            Ok(vec![DownloadResponse {
                path: "/workspace/eng-b/scan.xml".into(),
                content: Some(
                    b"<nmaprun><host><address addr='192.0.2.9'/></host></nmaprun>".to_vec(),
                ),
                error: None,
            }])
        })
    }
}

fn cx(path: &str, content: &str) -> BackendCx {
    BackendCx::new(
        &json!({
            "engagement_name":"eng-a",
            "workspace_path":"/workspace/eng-a",
            "files":{path:{"content":content}}
        }),
        None,
        None,
    )
}

#[tokio::test]
async fn records_scoped_artifact_with_trusted_provenance() {
    let writer = RecordingWriter::default();
    let mut cx = cx(
        "/workspace/eng-a/scan.xml",
        "<nmaprun><host><address addr='192.0.2.7' addrtype='ipv4'/></host></nmaprun>",
    );
    let output = ingest(
        "nmap_xml",
        "/workspace/scan.xml",
        &backend(),
        &writer,
        &mut cx,
        TrustedProvenance {
            role: "trusted-analyst",
            episode: "call-1",
        },
        MAX_ARTIFACT_BYTES,
    )
    .await;
    assert_eq!(output["scanner"], "nmap_xml");
    assert_eq!(output["path"], "/workspace/scan.xml");
    assert_eq!(output["records"]["created"], 1);
    let calls = writer.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0[0]["kind"], "Host");
    assert_eq!(calls[0].1, "eng-a");
    assert_eq!(calls[0].2, "trusted-analyst");
    assert_eq!(calls[0].3, "call-1");
}

#[tokio::test]
async fn already_scoped_absolute_path_reads_the_same_engagement_file() {
    let writer = RecordingWriter::default();
    let mut cx = cx(
        "/workspace/eng-a/scan.xml",
        "<nmaprun><host><address addr='192.0.2.11' addrtype='ipv4'/></host></nmaprun>",
    );
    let path = "/workspace/eng-a/scan.xml";
    let output = ingest(
        "nmap_xml",
        path,
        &backend(),
        &writer,
        &mut cx,
        TrustedProvenance {
            role: "analyst",
            episode: "call-scoped",
        },
        MAX_ARTIFACT_BYTES,
    )
    .await;
    assert_eq!(output["path"], path);
    assert_eq!(output["records"]["created"], 1, "{output}");
    let writes = writer.0.lock().unwrap();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].1, "eng-a");
    assert_eq!(writes[0].0[0]["key"], "host::192.0.2.11");
}

#[tokio::test]
async fn absolute_other_engagement_path_cannot_read_other_workspace() {
    let writer = RecordingWriter::default();
    let state = json!({
        "engagement_name":"eng-a",
        "workspace_path":"/workspace/eng-a",
        "files":{
            "/workspace/eng-b/scan.xml":{
                "content":"<nmaprun><host><address addr='192.0.2.12' addrtype='ipv4'/></host></nmaprun>"
            }
        }
    });
    let mut cx = BackendCx::new(&state, None, None);
    let output = ingest(
        "nmap_xml",
        "/workspace/eng-b/scan.xml",
        &backend(),
        &writer,
        &mut cx,
        TrustedProvenance {
            role: "analyst",
            episode: "call-other",
        },
        MAX_ARTIFACT_BYTES,
    )
    .await;
    assert!(output.get("error").is_some(), "{output}");
    assert!(writer.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn api_spec_keeps_workspace_filename_and_source_key() {
    let writer = RecordingWriter::default();
    let spec = r#"{"openapi":"3.0.0","paths":{"/health":{"get":{}}}}"#;
    let mut cx = cx("/workspace/eng-a/spec/openapi.json", spec);
    let output = ingest(
        "api_spec",
        "/workspace/spec/openapi.json",
        &backend(),
        &writer,
        &mut cx,
        TrustedProvenance {
            role: "analyst",
            episode: "call-2",
        },
        MAX_ARTIFACT_BYTES,
    )
    .await;
    assert_eq!(output["source"], "openapi");
    assert_eq!(output["operations"], 1);
    let calls = writer.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0[0]["label"], "GET /health");
    assert_eq!(calls[0].0[1]["label"], "openapi.json");
    assert!(
        calls[0].0[1]["key"]
            .as_str()
            .unwrap()
            .starts_with("api-spec::")
    );
}

#[tokio::test]
async fn unknown_kind_and_invalid_paths_never_write() {
    let writer = RecordingWriter::default();
    let mut cx = cx("/workspace/eng-a/scan.xml", "<nmaprun/>");
    let unknown = ingest(
        "other",
        "/workspace/scan.xml",
        &backend(),
        &writer,
        &mut cx,
        TrustedProvenance {
            role: "analyst",
            episode: "call",
        },
        1024,
    )
    .await;
    assert_eq!(unknown["available"], json!(AVAILABLE));
    assert_eq!(unknown["error"], "unknown scanner_kind: 'other'");
    for path in [
        "/etc/passwd",
        "/workspace/../private",
        "/workspace/scan/./file",
        "/workspace/a//b",
        "C:\\workspace\\scan.xml",
    ] {
        let output = ingest(
            "nmap_xml",
            path,
            &backend(),
            &writer,
            &mut cx,
            TrustedProvenance {
                role: "analyst",
                episode: "call",
            },
            1024,
        )
        .await;
        assert!(
            output["error"].as_str().unwrap().contains("path"),
            "{output}"
        );
    }
    assert!(writer.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn missing_workspace_or_foreign_kg_scope_refuses_ingest() {
    let writer = RecordingWriter::default();
    let file = json!({"/workspace/eng-a/scan.xml":{"content":"<nmaprun/>"}});
    let mut no_workspace = BackendCx::new(
        &json!({"engagement_name":"eng-a","files":file.clone()}),
        None,
        None,
    );
    let denied = ingest(
        "nmap_xml",
        "/workspace/scan.xml",
        &backend(),
        &writer,
        &mut no_workspace,
        TrustedProvenance {
            role: "analyst",
            episode: "call",
        },
        1024,
    )
    .await;
    assert!(denied["error"].as_str().unwrap().contains("workspace"));

    let mut foreign = BackendCx::new(
        &json!({
            "engagement_name":"eng-a",
            "kg_engagement":"eng-b",
            "workspace_path":"/workspace/eng-a",
            "files":file,
        }),
        None,
        None,
    );
    let denied = ingest(
        "nmap_xml",
        "/workspace/scan.xml",
        &backend(),
        &writer,
        &mut foreign,
        TrustedProvenance {
            role: "analyst",
            episode: "call",
        },
        1024,
    )
    .await;
    assert!(denied["error"].as_str().unwrap().contains("does not match"));
    assert!(writer.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn foreign_workspace_and_config_cannot_record_under_another_engagement() {
    let writer = RecordingWriter::default();
    let file = json!({
        "/workspace/eng-b/scan.xml": {
            "content":"<nmaprun><host><address addr='192.0.2.9'/></host></nmaprun>"
        }
    });
    for (state, context) in [
        (
            json!({"engagement_name":"eng-a","workspace_path":"/workspace/eng-b","files":file}),
            None,
        ),
        (
            json!({"kg_engagement":"eng-b","workspace_path":"/workspace/eng-b","files":file}),
            None,
        ),
        (
            json!({"engagement_name":"eng-a","workspace_path":"/workspace/eng-a","files":file}),
            Some(json!({"configurable":{"workspace_path":"/workspace/eng-b"}})),
        ),
        (
            json!({"engagement_name":"eng-a","workspace_path":"/workspace/eng-a","files":file}),
            Some(json!({"configurable":{"engagement_name":"eng-b"}})),
        ),
        (
            json!({"engagement_name":"eng-a","workspace_path":"/workspace/eng-a","files":file}),
            Some(json!({"configurable":{"kg_engagement":"eng-b"}})),
        ),
        (
            json!({"engagement_name":"eng-a","workspace_path":"/workspace/eng-a","files":file}),
            Some(json!({"configurable":null})),
        ),
        (
            json!({"engagement_name":" eng-a","workspace_path":"/workspace/eng-a","files":file}),
            None,
        ),
        (
            json!({"engagement_name":"eng-a","kg_engagement":null,"workspace_path":"/workspace/eng-a","files":file}),
            None,
        ),
    ] {
        let mut cx = BackendCx::new(&state, None, context);
        let output = ingest(
            "nmap_xml",
            "/workspace/scan.xml",
            &backend(),
            &writer,
            &mut cx,
            TrustedProvenance {
                role: "analyst",
                episode: "call",
            },
            1024,
        )
        .await;
        assert!(output["error"].is_string(), "{output}");
        assert!(writer.0.lock().unwrap().is_empty(), "{output}");
    }
}

#[tokio::test]
async fn misrouted_backend_response_cannot_record_wrong_file() {
    let writer = RecordingWriter::default();
    let downloads = Arc::new(AtomicUsize::new(0));
    let inner: BackendRef = Arc::new(SandboxBackend::new(Arc::new(MisroutingTransport(
        Arc::clone(&downloads),
    ))));
    let backend: BackendRef = Arc::new(EngagementBackend::new(inner, false));
    let state = json!({"engagement_name":"eng-a","workspace_path":"/workspace/eng-a"});
    let mut cx = BackendCx::new(&state, None, None);
    let output = ingest(
        "nmap_xml",
        "/workspace/scan.xml",
        &backend,
        &writer,
        &mut cx,
        TrustedProvenance {
            role: "analyst",
            episode: "call",
        },
        1024,
    )
    .await;
    assert!(
        output["error"].as_str().unwrap().contains("path"),
        "{output}"
    );
    assert_eq!(downloads.load(Ordering::SeqCst), 1, "{output}");
    assert!(writer.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn missing_oversize_invalid_and_empty_artifacts_never_write() {
    let writer = RecordingWriter::default();
    let backend = backend();
    let mut absent = cx("/workspace/eng-a/other.xml", "<nmaprun/>");
    let missing = ingest(
        "nmap_xml",
        "/workspace/missing.xml",
        &backend,
        &writer,
        &mut absent,
        TrustedProvenance {
            role: "analyst",
            episode: "call",
        },
        1024,
    )
    .await;
    assert_eq!(missing["error"], "file not found: /workspace/missing.xml");

    let mut too_large = cx("/workspace/eng-a/scan.xml", "<nmaprun/>");
    let limited = ingest(
        "nmap_xml",
        "/workspace/scan.xml",
        &backend,
        &writer,
        &mut too_large,
        TrustedProvenance {
            role: "analyst",
            episode: "call",
        },
        3,
    )
    .await;
    assert!(limited["error"].as_str().unwrap().contains("3-byte limit"));

    let mut invalid = cx("/workspace/eng-a/scan.xml", "<nmaprun>");
    let parsed = ingest(
        "nmap_xml",
        "/workspace/scan.xml",
        &backend,
        &writer,
        &mut invalid,
        TrustedProvenance {
            role: "analyst",
            episode: "call",
        },
        1024,
    )
    .await;
    assert!(
        parsed["error"]
            .as_str()
            .unwrap()
            .contains("nmap xml parse failed")
    );
    assert_eq!(parsed["hosts"], 0);
    assert_eq!(parsed["services"], 0);

    let mut bad_api = cx("/workspace/eng-a/spec.json", "{");
    let api_error = ingest(
        "api_spec",
        "/workspace/spec.json",
        &backend,
        &writer,
        &mut bad_api,
        TrustedProvenance {
            role: "analyst",
            episode: "call",
        },
        1024,
    )
    .await;
    assert!(
        api_error["error"]
            .as_str()
            .unwrap()
            .contains("API document parse failed")
    );
    assert_eq!(api_error["operations"], 0);

    let mut empty = cx("/workspace/eng-a/scan.jsonl", "");
    let output = ingest(
        "nuclei_jsonl",
        "/workspace/scan.jsonl",
        &backend,
        &writer,
        &mut empty,
        TrustedProvenance {
            role: "analyst",
            episode: "call",
        },
        1024,
    )
    .await;
    assert_eq!(output["parsed"], 0);
    assert!(output.get("records").is_none());
    assert!(writer.0.lock().unwrap().is_empty());
}

#[test]
fn verifies_actual_download_size_and_identity_after_preflight() {
    let path = "/workspace/scan.xml";
    assert!(
        downloaded_content(
            DownloadResponse {
                path: path.into(),
                content: Some(vec![0; 5]),
                error: None
            },
            path,
            4
        )
        .unwrap_err()
        .contains("4-byte limit")
    );
    assert!(
        downloaded_content(
            DownloadResponse {
                path: "/workspace/other.xml".into(),
                content: Some(vec![]),
                error: None
            },
            path,
            4
        )
        .unwrap_err()
        .contains("different path")
    );
}

#[tokio::test]
async fn quantum_tool_ignores_model_scope_and_uses_tool_call_id() {
    let writer = Arc::new(RecordingWriter::default());
    let backend = backend();
    let graph = build_agent(AgentBuild {
        model: Arc::new(GenericFakeChatModel::new([
            messages::ai(
                "",
                None,
                &[messages::ToolCall::new(
                    "kg_ingest",
                    json!({
                        "scanner_kind":"nmap_xml","path":"/workspace/scan.xml",
                        "engagement":"foreign","created_by":"forged"
                    }),
                    "ingest-1",
                )],
            ),
            json!("Saved."),
        ])),
        role: "analyst".into(),
        system_prompt: "Ingest.".into(),
        backend: backend.clone(),
        subagents: vec![],
        tools: vec![tool_with_writer(backend, writer.clone(), "trusted-analyst".into()).unwrap()],
        model_info: ModelInfo::default(),
        step_budget: None,
        budget: None,
        sandbox_notification: None,
        model_override: None,
        run_controls: None,
    })
    .unwrap();
    let result = Arc::new(graph).invoke(json!({
        "messages":[{"role":"user","content":"Ingest"}],
        "engagement_name":"eng-a",
        "workspace_path":"/workspace/eng-a",
        "files":{"/workspace/eng-a/scan.xml":{"content":"<nmaprun><host><address addr='192.0.2.8'/></host></nmaprun>"}}
    })).await.unwrap().value;
    let calls = writer.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, "eng-a");
    assert_eq!(calls[0].2, "trusted-analyst");
    assert_eq!(calls[0].3, "ingest-1");
    assert!(result["messages"].to_string().contains("nmap_xml"));
}

/// Exercises the real admitted OpenShell download and scanner parser with an
/// artifact whose base64 response exceeds the ordinary 8 MiB route ceiling.
#[tokio::test]
#[ignore = "requires an isolated OpenShell gateway and current-source sandbox image"]
async fn live_openshell_ingests_seven_mib_nmap_artifact() {
    use std::collections::HashMap;
    use std::time::Duration;

    use openshell_sdk::{ClientConfig, DeleteOptions, OpenShellClient};

    use crate::sandbox::local::LocalBindingResolver;
    use crate::sandbox::roe::{PolicyOptions, read_workspace_policy, sandbox_name};

    let endpoint =
        std::env::var("DECEPTICON_OPENSHELL_ENDPOINT").expect("set DECEPTICON_OPENSHELL_ENDPOINT");
    let image =
        std::env::var("DECEPTICON_OPENSHELL_IMAGE").expect("set DECEPTICON_OPENSHELL_IMAGE");
    let client = OpenShellClient::connect(ClientConfig::new(endpoint))
        .await
        .expect("connect to isolated OpenShell gateway");
    let fixture = tempfile::tempdir().expect("unique host workspace");
    std::fs::create_dir(fixture.path().join("plan")).expect("plan directory");
    std::fs::write(
        fixture.path().join("plan/roe.json"),
        br#"{"machine_enforcement":{"in_scope":["192.0.2.1/32"]}}"#,
    )
    .expect("synthetic TEST-NET RoE");
    let path = fixture.path().to_str().expect("UTF-8 workspace path");
    let options = PolicyOptions::from_values(&HashMap::from([(
        "DECEPTICON_OSINT_EGRESS_HOSTS".into(),
        String::new(),
    )]))
    .expect("local policy options");
    let policy = read_workspace_policy(path, &options).expect("approved fixture policy");
    let name = sandbox_name(path, &policy.compiled.canonical_hash, &policy.approval_hash)
        .expect("sandbox name");
    let scoped = client.workspace("default");
    let writer = RecordingWriter::default();

    let result: Result<Value, String> = async {
        let resolver = LocalBindingResolver::new(client.clone(), "default".into(), Some(image), options)?;
        let binding = resolver.resolve(path).await?;
        let command = r#"python3 -c 'from pathlib import Path; Path("/workspace/large.xml").write_bytes(b"<nmaprun><host><address addr=\"192.0.2.7\" addrtype=\"ipv4\"/></host>" + b" " * 7340032 + b"</nmaprun>")'"#;
        let written = binding.daemon.execute(command, Some(60)).await?;
        if written.exit_code != Some(0) {
            return Err(format!("fixture write failed: {}", written.output));
        }
        let state = json!({
            "engagement_name":"eng-a",
            "kg_engagement":"eng-a",
            "workspace_path":"/workspace"
        });
        let mut cx = BackendCx::new(&state, None, None);
        Ok(ingest(
            "nmap_xml",
            "/workspace/large.xml",
            &binding.filesystem_backend(),
            &writer,
            &mut cx,
            TrustedProvenance {
                role: "analyst",
                episode: "live-ingest-1",
            },
            MAX_ARTIFACT_BYTES,
        )
        .await)
    }
    .await;

    let deletion = scoped
        .delete_sandbox(
            &name,
            DeleteOptions {
                allow_missing: true,
            },
        )
        .await
        .expect("delete only fixture sandbox");
    scoped
        .wait_deleted(
            &name,
            Duration::from_secs(120),
            deletion.sandbox_id.as_deref(),
        )
        .await
        .expect("wait for fixture sandbox deletion");
    let output = result.expect("admitted scanner ingest");
    assert_eq!(output["records"]["created"], 1, "{output}");
    let calls = writer.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0[0]["kind"], "Host");
    assert_eq!(calls[0].1, "eng-a");
    assert_eq!(calls[0].2, "analyst");
    assert_eq!(calls[0].3, "live-ingest-1");
}

#[derive(Default)]
struct MemoryStore(Mutex<KnowledgeGraph>);

impl super::GraphStore for MemoryStore {
    fn load<'a>(&'a self, _engagement: &'a str) -> Fut<'a, Result<KnowledgeGraph, String>> {
        Box::pin(async move { Ok(self.0.lock().unwrap().clone()) })
    }

    fn save<'a>(
        &'a self,
        _engagement: &'a str,
        graph: &'a KnowledgeGraph,
        _episode: &'a str,
    ) -> Fut<'a, Result<(), String>> {
        Box::pin(async move {
            *self.0.lock().unwrap() = graph.clone();
            Ok(())
        })
    }
}

const SUCCESS_XML: &str = r#"<?xml version="1.0"?>
<nmaprun>
  <host>
    <status state="up"/>
    <address addr="10.0.0.5" addrtype="ipv4"/>
    <hostnames><hostname name="api.example.com"/></hostnames>
    <ports>
      <port protocol="tcp" portid="443">
        <state state="open"/>
        <service name="https" product="nginx" version="1.24"/>
      </port>
    </ports>
  </host>
</nmaprun>
"#;

fn write_fixture(name: &str, body: &str) -> String {
    let dir = std::env::temp_dir().join(format!("kg-nmap-xml-{}-{}", std::process::id(), name));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    path.to_string_lossy().into_owned()
}

async fn run_memory(path: &str, extra: Value) -> (String, KnowledgeGraph) {
    let store = Arc::new(MemoryStore::default());
    let mut args = extra.as_object().cloned().unwrap_or_default();
    args.insert("path".into(), json!(path));
    let dump = super::run_nmap_xml(args, json!({}), store.clone())
        .await
        .expect("tool dump");
    let graph = store.0.lock().unwrap().clone();
    (dump, graph)
}

#[test]
fn nmap_xml_tools_registers_unattached_name() {
    let registered = nmap_xml_tools();
    assert_eq!(registered.len(), 1);
    assert_eq!(registered[0].name(), "kg_ingest_nmap_xml");
}

#[test]
fn nmap_xml_stays_unattached_on_live_roles() {
    use crate::roles;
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
        for inventory in inventories {
            let names: Vec<_> = inventory
                .iter()
                .map(|tool| tool.name().to_string())
                .collect();
            assert!(
                !names
                    .iter()
                    .any(|attached| attached == "kg_ingest_nmap_xml"),
                "{role} attached kg_ingest_nmap_xml"
            );
        }
    }
}

#[tokio::test]
async fn memory_success_fixture_writes_host_service_entrypoint() {
    let path = write_fixture("success.xml", SUCCESS_XML);
    let (dump, graph) = run_memory(&path, json!({})).await;
    let payload: Value = serde_json::from_str(&dump).unwrap();
    assert_eq!(payload["ingested"]["hosts"], 1);
    assert_eq!(payload["ingested"]["services"], 1);
    assert_eq!(payload["ingested"]["entrypoints"], 1);
    assert_eq!(graph.nodes.len(), 3);
    assert_eq!(graph.edges.len(), 4);
    let keys: Vec<_> = graph
        .nodes
        .values()
        .map(|node| node.props["key"].as_str().unwrap().to_owned())
        .collect();
    assert!(keys.contains(&"host::10.0.0.5".into()));
    assert!(keys.contains(&"service::api.example.com:443/tcp".into()));
    assert!(keys.contains(&"entrypoint::https://api.example.com/".into()));
}

#[tokio::test]
async fn memory_missing_path_matches_python_os_error() {
    let (dump, graph) = run_memory("/nonexistent/scan.xml", json!({})).await;
    assert_eq!(
        dump,
        "{\n  \"error\": \"failed to parse nmap xml: [Errno 2] No such file or directory: '/nonexistent/scan.xml'\"\n}"
    );
    assert!(graph.nodes.is_empty());
}

#[tokio::test]
async fn memory_non_xml_matches_python_syntax_error() {
    let path = write_fixture("plain.txt", "hello world");
    let (dump, graph) = run_memory(&path, json!({})).await;
    assert_eq!(
        dump,
        "{\n  \"error\": \"failed to parse nmap xml: syntax error: line 1, column 0\"\n}"
    );
    assert!(graph.nodes.is_empty());
}

#[tokio::test]
async fn memory_malformed_xml_matches_python_no_element() {
    let path = write_fixture("bad.xml", "<not-closed>");
    let (dump, _) = run_memory(&path, json!({})).await;
    assert_eq!(
        dump,
        "{\n  \"error\": \"failed to parse nmap xml: no element found: line 1, column 12\"\n}"
    );
}

#[tokio::test]
async fn memory_success_dump_is_indent_two_json() {
    let path = write_fixture("success-indent.xml", SUCCESS_XML);
    let (dump, _) = run_memory(&path, json!({})).await;
    assert!(dump.starts_with("{\n  \"ingested\":"), "{dump}");
    assert!(dump.contains("\n  \"stats\":"), "{dump}");
    assert!(!dump.ends_with('\n'), "{dump}");
    let payload: Value = serde_json::from_str(&dump).unwrap();
    let keys: Vec<_> = payload.as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["ingested", "stats"]);
    let ingested: Vec<_> = payload["ingested"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(
        ingested,
        ["hosts", "services", "entrypoints", "cpes", "vulns"]
    );
}

#[tokio::test]
async fn memory_workspace_path_is_a_local_missing_file() {
    let (dump, graph) = run_memory("/workspace/scan.xml", json!({})).await;
    assert_eq!(
        dump,
        "{\n  \"error\": \"failed to parse nmap xml: [Errno 2] No such file or directory: '/workspace/scan.xml'\"\n}"
    );
    assert!(graph.nodes.is_empty());
}

#[tokio::test]
async fn attached_kg_ingest_still_requires_workspace_paths() {
    let writer = RecordingWriter::default();
    let mut cx = cx(
        "/workspace/eng-a/scan.xml",
        "<nmaprun><host><address addr='192.0.2.7' addrtype='ipv4'/></host></nmaprun>",
    );
    let output = ingest(
        "nmap_xml",
        "/tmp/scan.xml",
        &backend(),
        &writer,
        &mut cx,
        TrustedProvenance {
            role: "analyst",
            episode: "call-local",
        },
        MAX_ARTIFACT_BYTES,
    )
    .await;
    assert_eq!(
        output["error"],
        "path must name a file beneath /workspace without traversal"
    );
    assert!(writer.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn memory_nested_host_ingests_zero_hosts() {
    let path = write_fixture(
        "nested.xml",
        "<nmaprun><wrapper><host><address addr=\"10.0.0.5\" addrtype=\"ipv4\"/></host></wrapper></nmaprun>",
    );
    let (dump, graph) = run_memory(&path, json!({})).await;
    let payload: Value = serde_json::from_str(&dump).unwrap();
    assert_eq!(payload["ingested"]["hosts"], 0);
    assert!(graph.nodes.is_empty());
}

#[tokio::test]
async fn memory_cpe_and_nse_write_vuln_and_cve() {
    let path = write_fixture(
        "cpe-nse.xml",
        r#"<nmaprun><host><address addr="10.0.0.2" addrtype="ipv4"/><hostnames><hostname name="box.example"/></hostnames><ports><port protocol="tcp" portid="443"><state state="open"/><service name="https" product="nginx" version="1.24"><cpe>  cpe:/a:nginx:nginx:1.24  </cpe><cpe></cpe></service><script id="ssl-heartbleed" output="VULNERABLE CVE-2014-0160 HIGH"/></port></ports></host></nmaprun>"#,
    );
    let (dump, graph) = run_memory(&path, json!({})).await;
    let payload: Value = serde_json::from_str(&dump).unwrap();
    assert_eq!(payload["ingested"]["cpes"], 1);
    assert_eq!(payload["ingested"]["vulns"], 1);
    let keys: Vec<_> = graph
        .nodes
        .values()
        .map(|node| node.props["key"].as_str().unwrap().to_owned())
        .collect();
    assert!(keys.contains(&"nmap::nse::ssl-heartbleed::box.example:443/tcp".into()));
    assert!(keys.contains(&"cve::CVE-2014-0160".into()));
    let service = graph
        .nodes
        .values()
        .find(|node| node.props["key"] == "service::box.example:443/tcp")
        .unwrap();
    assert_eq!(service.props["cpe"], json!(["cpe:/a:nginx:nginx:1.24"]));
}

#[tokio::test]
async fn memory_missing_service_defaults_unknown_empty_product() {
    let path = write_fixture(
        "nosvc.xml",
        r#"<nmaprun><host><address addr="10.0.0.7" addrtype="ipv4"/><ports><port protocol="tcp" portid="22"><state state="open"/></port></ports></host></nmaprun>"#,
    );
    let (_, graph) = run_memory(&path, json!({})).await;
    let service = graph
        .nodes
        .values()
        .find(|node| node.kind == "Service")
        .unwrap();
    assert_eq!(service.props["service"], "unknown");
    assert_eq!(service.props["product"], "");
    assert_eq!(service.props["version"], "");
}

#[tokio::test]
async fn memory_entity_declaration_raises() {
    let path = write_fixture(
        "entity.xml",
        r#"<!DOCTYPE nmaprun [<!ENTITY xxe "hi">]><nmaprun></nmaprun>"#,
    );
    let store = Arc::new(MemoryStore::default());
    let error = super::run_nmap_xml(
        json!({"path": path}).as_object().cloned().unwrap(),
        json!({}),
        store,
    )
    .await
    .expect_err("entity");
    match error {
        Fail::Py(kind, detail) => {
            assert_eq!(kind, "EntitiesForbidden");
            assert_eq!(
                detail,
                "EntitiesForbidden(name='xxe', system_id=None, public_id=None)"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn memory_missing_path_and_non_string_path_are_validation_errors() {
    let store = Arc::new(MemoryStore::default());
    let missing = super::run_nmap_xml(Map::new(), json!({}), store.clone())
        .await
        .expect_err("missing path");
    match missing {
        Fail::Py(kind, detail) => {
            assert_eq!(kind, "ValidationError");
            assert!(detail.contains("Field required"), "{detail}");
        }
        other => panic!("{other:?}"),
    }
    let typed = super::run_nmap_xml(
        json!({"path": 1}).as_object().cloned().unwrap(),
        json!({}),
        store,
    )
    .await
    .expect_err("path int");
    match typed {
        Fail::Py(kind, detail) => {
            assert_eq!(kind, "ValidationError");
            assert!(detail.contains("valid string"), "{detail}");
        }
        other => panic!("{other:?}"),
    }
}

struct MissingEnvStore;

impl super::GraphStore for MissingEnvStore {
    fn load<'a>(&'a self, _engagement: &'a str) -> Fut<'a, Result<KnowledgeGraph, String>> {
        Box::pin(async {
            Err(
                "KGStore missing required env vars: DECEPTICON_NEO4J_URI, DECEPTICON_NEO4J_USER, DECEPTICON_NEO4J_PASSWORD"
                    .into(),
            )
        })
    }

    fn save<'a>(
        &'a self,
        _engagement: &'a str,
        _graph: &'a KnowledgeGraph,
        _episode: &'a str,
    ) -> Fut<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn unset_neo4j_returns_unavailable_before_parse() {
    let dump = super::run_nmap_xml(
        json!({"path": "/nonexistent/scan.xml"})
            .as_object()
            .cloned()
            .unwrap(),
        json!({}),
        Arc::new(MissingEnvStore),
    )
    .await
    .expect("unavailable json");
    let payload: Value = serde_json::from_str(&dump).unwrap();
    assert_eq!(payload["error"], "knowledge_graph_unavailable");
    assert_eq!(
        payload["detail"],
        "KGStore missing required env vars: DECEPTICON_NEO4J_URI, DECEPTICON_NEO4J_USER, DECEPTICON_NEO4J_PASSWORD"
    );
}

async fn invoke_nmap_live(engagement: &str, args: Value) -> Result<String, String> {
    let graph = build_agent(AgentBuild {
        model: Arc::new(GenericFakeChatModel::new([
            messages::ai(
                "",
                None,
                &[messages::ToolCall::new(
                    "kg_ingest_nmap_xml",
                    args,
                    "nmap-live-1",
                )],
            ),
            json!("Done."),
        ])),
        role: "analyst".into(),
        system_prompt: "Use research tools as data.".into(),
        backend: Arc::new(StateBackend) as BackendRef,
        subagents: vec![],
        tools: nmap_xml_tools(),
        model_info: ModelInfo::default(),
        step_budget: None,
        budget: None,
        sandbox_notification: None,
        model_override: None,
        run_controls: None,
    })
    .map_err(|error| format!("{error:?}"))?;
    let output = Arc::new(graph)
        .invoke(json!({
            "messages":[{"role":"user","content":"Ingest"}],
            "engagement_name": engagement
        }))
        .await
        .map_err(|error| format!("{error:?}"))?
        .value;
    let message = output["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("nmap-live-1"))
        .unwrap();
    let text = messages::content_text(message);
    Ok(text
        .strip_prefix("<untrusted_tool_output>\n")
        .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
        .unwrap_or(&text)
        .to_owned())
}

#[tokio::test]
#[ignore = "requires DECEPTICON_NEO4J_* and an isolated live Neo4j database"]
async fn live_nmap_xml_dumps_match_python_cases() {
    for key in [
        "DECEPTICON_NEO4J_URI",
        "DECEPTICON_NEO4J_USER",
        "DECEPTICON_NEO4J_PASSWORD",
    ] {
        assert!(
            std::env::var(key)
                .ok()
                .filter(|value| !value.trim().is_empty())
                .is_some(),
            "{key} must be set"
        );
    }
    let dir = std::env::var("KG_NMAP_DUMP_DIR").expect("KG_NMAP_DUMP_DIR");
    std::fs::create_dir_all(&dir).expect("dump dir");
    let success = write_fixture("live-success.xml", SUCCESS_XML);
    let plain = write_fixture("live-plain.txt", "hello world");
    let malformed = write_fixture("live-bad.xml", "<not-closed>");
    let workspace_missing = "/workspace/scan.xml";
    let nested = write_fixture(
        "live-nested.xml",
        "<nmaprun><wrapper><host><address addr=\"10.0.0.5\" addrtype=\"ipv4\"/></host></wrapper></nmaprun>",
    );
    let cpe_nse = write_fixture(
        "live-cpe-nse.xml",
        r#"<nmaprun><host><address addr="10.0.0.2" addrtype="ipv4"/><hostnames><hostname name="box.example"/></hostnames><ports><port protocol="tcp" portid="443"><state state="open"/><service name="https" product="nginx" version="1.24"><cpe>  cpe:/a:nginx:nginx:1.24  </cpe><cpe></cpe></service><script id="ssl-heartbleed" output="VULNERABLE CVE-2014-0160 HIGH"/></port></ports></host></nmaprun>"#,
    );
    let null_service = write_fixture(
        "live-nullsvc.xml",
        r#"<nmaprun><host><address addr="10.0.0.6" addrtype="ipv4"/><ports><port protocol="tcp" portid="22"><state state="open"/><service name="ssh"/></port></ports></host></nmaprun>"#,
    );
    let udp80 = write_fixture(
        "live-udp80.xml",
        r#"<nmaprun><host><address addr="10.0.0.3" addrtype="ipv4"/><ports><port protocol="udp" portid="53"><state state="open"/><service name="domain"/></port><port protocol="tcp" portid="80"><state state="open"/><service name="http"/></port></ports></host></nmaprun>"#,
    );
    let cases = [
        (
            "success",
            "nmap-xml-quantum-success",
            json!({"path": success}),
        ),
        (
            "missing",
            "nmap-xml-quantum-missing",
            json!({"path": "/nonexistent/scan.xml"}),
        ),
        ("nonxml", "nmap-xml-quantum-nonxml", json!({"path": plain})),
        (
            "malformed",
            "nmap-xml-quantum-malformed",
            json!({"path": malformed}),
        ),
        (
            "workspace",
            "nmap-xml-quantum-workspace",
            json!({"path": workspace_missing}),
        ),
        ("nested", "nmap-xml-quantum-nested", json!({"path": nested})),
        (
            "cpense",
            "nmap-xml-quantum-cpense",
            json!({"path": cpe_nse}),
        ),
        (
            "nullsvc",
            "nmap-xml-quantum-nullsvc",
            json!({"path": null_service}),
        ),
        ("udp80", "nmap-xml-quantum-udp80", json!({"path": udp80})),
    ];
    for (name, engagement, args) in cases {
        let dump = invoke_nmap_live(engagement, args).await.expect(name);
        std::fs::write(format!("{dir}/quantum-{name}.json"), dump.as_bytes()).expect("write dump");
        let graph = crate::reporting::kg::load_engagement_graph(engagement)
            .await
            .expect("load graph");
        let mut nodes = Vec::new();
        for node in graph.nodes.values() {
            nodes.push(json!({
                "id": node.id,
                "kind": node.kind,
                "label": node.label,
                "props": node.props,
            }));
        }
        nodes.sort_by(|left, right| {
            left["kind"]
                .as_str()
                .cmp(&right["kind"].as_str())
                .then(left["id"].as_str().cmp(&right["id"].as_str()))
        });
        let mut edges = Vec::new();
        for edge in graph.edges.values() {
            edges.push(json!({
                "id": edge.id,
                "src": edge.src,
                "dst": edge.dst,
                "kind": edge.kind,
                "weight": edge.weight,
            }));
        }
        edges.sort_by(|left, right| {
            left["kind"]
                .as_str()
                .cmp(&right["kind"].as_str())
                .then(left["src"].as_str().cmp(&right["src"].as_str()))
                .then(left["dst"].as_str().cmp(&right["dst"].as_str()))
                .then(left["id"].as_str().cmp(&right["id"].as_str()))
        });
        let canonical = json!({"nodes": nodes, "edges": edges});
        std::fs::write(
            format!("{dir}/quantum-{name}-graph.json"),
            serde_json::to_string_pretty(&canonical).unwrap(),
        )
        .expect("write graph");
    }
    let entity = write_fixture(
        "live-entity.xml",
        r#"<!DOCTYPE nmaprun [<!ENTITY xxe "hi">]><nmaprun></nmaprun>"#,
    );
    match invoke_nmap_live("nmap-xml-quantum-entity", json!({"path": entity})).await {
        Ok(dump) => {
            std::fs::write(format!("{dir}/quantum-entity.json"), dump.as_bytes())
                .expect("write entity dump");
        }
        Err(error) => {
            std::fs::write(format!("{dir}/quantum-entity.json"), error.as_bytes())
                .expect("write entity error");
        }
    }
}

#[tokio::test]
#[ignore = "requires DECEPTICON_NEO4J_* and an isolated live Neo4j database"]
async fn live_validation_and_extra_args_match_python() {
    let dir = std::env::var("KG_NMAP_DUMP_DIR").expect("KG_NMAP_DUMP_DIR");
    let empty = write_fixture("live-emptyrun.xml", "<nmaprun/>");
    match invoke_nmap_live("nmap-xml-quantum-missing-arg", json!({})).await {
        Ok(dump) => std::fs::write(format!("{dir}/quantum-missing-arg.json"), dump).unwrap(),
        Err(error) => std::fs::write(format!("{dir}/quantum-missing-arg.json"), error).unwrap(),
    }
    match invoke_nmap_live("nmap-xml-quantum-path-int", json!({"path": 1})).await {
        Ok(dump) => std::fs::write(format!("{dir}/quantum-path-int.json"), dump).unwrap(),
        Err(error) => std::fs::write(format!("{dir}/quantum-path-int.json"), error).unwrap(),
    }
    match invoke_nmap_live(
        "nmap-xml-quantum-extra",
        json!({"path": empty, "engagement": "ignored"}),
    )
    .await
    {
        Ok(dump) => std::fs::write(format!("{dir}/quantum-extra.json"), dump).unwrap(),
        Err(error) => std::fs::write(format!("{dir}/quantum-extra.json"), error).unwrap(),
    }
    let empty_file = write_fixture("live-empty.xml", "");
    let dump = invoke_nmap_live("nmap-xml-quantum-emptyfile", json!({"path": empty_file}))
        .await
        .expect("empty file");
    std::fs::write(format!("{dir}/quantum-emptyfile.json"), dump).unwrap();
    let dir_path = std::env::temp_dir().join(format!("kg-nmap-xml-{}-dir", std::process::id()));
    std::fs::create_dir_all(&dir_path).unwrap();
    let dump = invoke_nmap_live(
        "nmap-xml-quantum-dir",
        json!({"path": dir_path.to_string_lossy()}),
    )
    .await
    .expect("directory");
    std::fs::write(format!("{dir}/quantum-dir.json"), dump).unwrap();
    let doctype = write_fixture("live-doctype.xml", "<!DOCTYPE nmaprun><nmaprun></nmaprun>");
    let dump = invoke_nmap_live("nmap-xml-quantum-doctype", json!({"path": doctype}))
        .await
        .expect("doctype");
    std::fs::write(format!("{dir}/quantum-doctype.json"), dump).unwrap();
}

#[tokio::test]
#[ignore = "requires DECEPTICON_NEO4J_* and an isolated live Neo4j database"]
async fn live_second_ingest_reloads_and_relabels_host() {
    let dir = std::env::var("KG_NMAP_DUMP_DIR").expect("KG_NMAP_DUMP_DIR");
    let success = write_fixture("live-second-success.xml", SUCCESS_XML);
    let nse = write_fixture(
        "live-second-nse.xml",
        r#"<nmaprun>
  <host>
    <status state="up"/>
    <address addr="10.0.0.5" addrtype="ipv4"/>
    <ports>
      <port protocol="tcp" portid="443">
        <state state="open"/>
        <service name="https" product="nginx" version="1.24"/>
        <script id="ssl-heartbleed" output="VULNERABLE CVE-2014-0160"/>
      </port>
    </ports>
  </host>
</nmaprun>"#,
    );
    let first = invoke_nmap_live("nmap-xml-quantum-second", json!({"path": success}))
        .await
        .expect("first");
    let second = invoke_nmap_live("nmap-xml-quantum-second", json!({"path": nse}))
        .await
        .expect("second");
    std::fs::write(format!("{dir}/quantum-second-first.json"), first).expect("first dump");
    std::fs::write(format!("{dir}/quantum-second.json"), second).expect("second dump");
    let missing = invoke_nmap_live(
        "nmap-xml-quantum-second",
        json!({"path": "/nonexistent/scan.xml"}),
    )
    .await
    .expect("parse error");
    std::fs::write(format!("{dir}/quantum-second-missing.json"), missing).expect("missing dump");
    let graph = crate::reporting::kg::load_engagement_graph("nmap-xml-quantum-second")
        .await
        .expect("load");
    let host = graph
        .nodes
        .values()
        .find(|node| node.kind == "Host")
        .expect("host");
    std::fs::write(
        format!("{dir}/quantum-second-graph.json"),
        serde_json::to_string_pretty(&json!({
            "nodes": graph.nodes.len(),
            "edges": graph.edges.len(),
            "host_label": host.label,
            "host_key": host.props["key"],
        }))
        .unwrap(),
    )
    .expect("graph dump");
}

#[tokio::test]
#[ignore = "requires unset DECEPTICON_NEO4J_*"]
async fn live_unset_neo4j_returns_unavailable_before_parse() {
    for key in [
        "DECEPTICON_NEO4J_URI",
        "DECEPTICON_NEO4J_USER",
        "DECEPTICON_NEO4J_PASSWORD",
    ] {
        assert!(
            std::env::var(key)
                .ok()
                .filter(|value| !value.trim().is_empty())
                .is_none(),
            "{key} must be unset"
        );
    }
    let dump = invoke_nmap_live(
        "nmap-xml-quantum-unset",
        json!({"path": "/nonexistent/scan.xml"}),
    )
    .await
    .expect("unavailable");
    let dir =
        std::env::var("KG_NMAP_DUMP_DIR").unwrap_or_else(|_| "/tmp/kg-nmap-xml-compare".into());
    std::fs::write(format!("{dir}/quantum-unset.json"), dump).expect("unset dump");
}

#[tokio::test]
#[ignore = "requires DECEPTICON_NEO4J_URI pointing at a closed port"]
async fn live_unreachable_neo4j_raises_service_unavailable() {
    let error = invoke_nmap_live(
        "nmap-xml-quantum-unreach",
        json!({"path": "/nonexistent/scan.xml"}),
    )
    .await
    .expect_err("unreachable");
    let dir =
        std::env::var("KG_NMAP_DUMP_DIR").unwrap_or_else(|_| "/tmp/kg-nmap-xml-compare".into());
    std::fs::write(format!("{dir}/quantum-unreach.json"), error).expect("unreach dump");
}

#[test]
fn deeply_nested_xml_is_refused() {
    let nested = |depth: usize| "<a>".repeat(depth) + &"</a>".repeat(depth);
    assert!(super::parse_xml_document(&nested(500)).is_ok());
    assert!(super::parse_xml_document(&nested(501)).is_err());
    assert!(super::parse_xml_document(&nested(100_000)).is_err());
}
