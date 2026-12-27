use std::sync::Mutex;

use quantum_agent_harness::backends::Fut;

use super::*;
use crate::python_text::parity as text_parity;
use crate::python_tool::parity;
use crate::reporting::kg::tests::{clear_report_env, env_lock};
use crate::research::kg_record::rows_for_test;

const EXACT: &str = include_str!("../../fixtures/parity-units/contracts.json");

type Write = (Vec<Value>, [String; 3]);

#[derive(Default)]
pub(crate) struct RecordingWriter(Mutex<Vec<Write>>, Option<String>);

impl RecordingWriter {
    pub(crate) fn failing(failure: Option<&str>) -> Self {
        Self(Mutex::default(), failure.map(String::from))
    }

    /// Provenance and observation keys of every write.
    pub(crate) fn summary(&self) -> Value {
        let writes = self.0.lock().expect("writes");
        writes
            .iter()
            .map(|(observations, provenance)| {
                let keys: Vec<_> = observations.iter().map(|item| &item["key"]).collect();
                json!({"provenance": provenance, "keys": keys})
            })
            .collect()
    }
}

impl IngestWriter for RecordingWriter {
    fn record_parsed<'a>(
        &'a self,
        observations: &'a [Value],
        engagement: &'a str,
        created_by: &'a str,
        episode: &'a str,
    ) -> Fut<'a, Result<Value, String>> {
        Box::pin(async move {
            if let Some(failure) = &self.1 {
                return Err(failure.clone());
            }
            let provenance = [engagement, created_by, episode].map(String::from);
            let mut writes = self.0.lock().expect("writes");
            writes.push((observations.to_vec(), provenance));
            Ok(json!({}))
        })
    }
}

fn ingest(path: &str, state: &Value, writer: &dyn IngestWriter) -> Result<String, Fail> {
    let _guard = env_lock();
    clear_report_env();
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(slither_ingest(path, state, writer))
}

fn call_any(name: &str, root: Option<&Path>, args: &Map<String, Value>) -> Result<String, Fail> {
    if name == "slither_ingest" {
        let path = text_arg(args, "path", "");
        return ingest(path, &Value::Null, &LazyObservationStore::default());
    }
    call(name, root, args)
}

#[test]
fn contract_tools_match_recorded_python_calls() {
    parity::assert_matches(
        include_str!("../../fixtures/parity/contracts.json"),
        &tools(),
        call_any,
    );
}

#[test]
fn replies_match_python_text_exactly() {
    let cases: Vec<Value> = serde_json::from_str(EXACT).expect("fixture");
    let scans: Vec<_> = cases
        .iter()
        .filter(|case| case["tool"] != "slither_ingest")
        .collect();
    let scans = serde_json::to_string(&scans).expect("cases");
    text_parity::assert_replies(&scans, |name, args| call(name, None, args));
}

/// The rows as Python's store sends them, which have no `legacy_id`.
fn python_rows(observations: &[Value]) -> Value {
    let mut rows = rows_for_test(observations);
    for nodes in rows["nodes"].as_object_mut().expect("nodes").values_mut() {
        for node in nodes.as_array_mut().expect("rows") {
            node.as_object_mut().expect("row").remove("legacy_id");
        }
    }
    rows
}

#[test]
fn slither_ingest_writes_the_rows_python_writes() {
    let cases: Vec<Value> = serde_json::from_str(EXACT).expect("fixture");
    for case in cases.iter().filter(|case| case["tool"] == "slither_ingest") {
        let directory = tempfile::tempdir().expect("directory");
        let workspace = directory.path().to_str().expect("path");
        text_parity::write_files(case, directory.path());
        let args = text_parity::in_workspace(&case["args"], workspace);
        let path = args["path"].as_str().expect("path");
        let writer = RecordingWriter::default();
        let lazy = LazyObservationStore::default();
        let writer_used: &dyn IngestWriter = if case["unconfigured"] == true {
            &lazy
        } else {
            &writer
        };
        let reply = ingest(path, &Value::Null, writer_used);
        text_parity::assert_reply(case, workspace, reply);
        let writes = writer.0.into_inner().expect("writes");
        let Some(written) = case.get("written") else {
            assert!(writes.is_empty(), "{}", case["name"]);
            continue;
        };
        assert_eq!(writes.len(), 1, "{}", case["name"]);
        let (observations, provenance) = &writes[0];
        let rows = python_rows(observations);
        assert_eq!(rows["nodes"], written["nodes"], "{}", case["name"]);
        assert_eq!(rows["edges"], written["edges"], "{}", case["name"]);
        assert_eq!(
            json!([provenance]),
            written["provenance"],
            "{}",
            case["name"]
        );
    }
}

#[test]
fn slither_ingest_writes_to_the_run_engagement() {
    let directory = tempfile::tempdir().expect("directory");
    let path = directory.path().join("out.json");
    let payload = json!({"results": {"detectors": [{"check": "x", "id": "1"}]}});
    std::fs::write(&path, payload.to_string()).expect("payload");
    let path = path.to_str().expect("path");
    let writer = RecordingWriter::default();
    let state = json!({"engagement_name": "eng-a"});
    let reply = ingest(path, &state, &writer).expect("reply");
    assert!(reply.contains("\"ingested\": 1"), "{reply}");
    let foreign = json!({"engagement_name": "eng-a", "kg_engagement": "eng-b"});
    let refused = ingest(path, &foreign, &writer).expect("reply");
    assert!(refused.contains("\"error\""), "{refused}");
    let writes = writer.0.into_inner().expect("writes");
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].1[0], "eng-a");
}

#[tokio::test]
async fn graph_calls_scan_and_ingest() {
    let args = json!({"source": "tx.origin"});
    let reply = parity::invoke_in_graph(tools(), "solidity_scan", args, None).await;
    assert!(reply.contains("auth.tx-origin"), "{reply}");
    let args = json!({"path": "/nonexistent/decepticon/out.json"});
    let reply = parity::invoke_in_graph(tools(), "slither_ingest", args, None).await;
    assert!(reply.contains("[Errno 2]"), "{reply}");
}
