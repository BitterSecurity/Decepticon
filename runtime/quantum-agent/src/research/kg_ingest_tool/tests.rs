use std::sync::{Arc, Mutex};

use quantum_agent_harness::backends::{
    BackendCx, DownloadResponse, ExecuteResponse, Fut, SandboxBackend, SandboxTransport,
    UploadResponse,
};
use quantum_agent_harness::prelude::{
    BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
};
use serde_json::{Value, json};

use super::*;
use crate::engagement_backend::EngagementBackend;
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

struct MisroutingTransport;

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
                output: "{\"path\":\"/workspace/eng-a/scan.xml\",\"is_dir\":false,\"size\":80}\n"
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
    let inner: BackendRef = Arc::new(SandboxBackend::new(Arc::new(MisroutingTransport)));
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
