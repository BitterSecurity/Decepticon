//! Solidity pattern findings and Slither reports on the engagement graph.

use std::sync::Arc;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};

use super::kg_graph::{
    GraphTool, Step, Store, degraded, graph_tool, neo4j_store, resolve_engagement,
};
use super::kg_record::{IngestWriter, LazyObservationStore};
use crate::contracts::patterns::{ContractFinding, scan_solidity_source};
use crate::contracts::slither::ingest_slither_json;
use crate::python_call::Args;
use crate::python_file::{caught, path_text, python_path, read_text};
use crate::python_tool::{parameters_schema, pretty, strip};
use crate::reporting::kg::KnowledgeGraph;

const SCAN: &str = "Scan Solidity source with offline heuristics and ingest findings.";
const SLITHER: &str = "Ingest Slither JSON output into the engagement KG.\n\nWrites flow directly through ``KGStore.record_observations`` —\na single atomic batch per file. The engagement label is resolved\nfrom the ``EngagementContextMiddleware`` contextvar; falls back\nto the shared ``_LEGACY_ENGAGEMENT_LABEL`` outside the standard\nmiddleware stack (matches the convention used by the rest of\nRESEARCH_TOOLS).";
const VALUE_ERRORS: [&str; 3] = ["ValueError", "JSONDecodeError", "UnicodeDecodeError"];

/// Python `_severity_from_string`.
pub(super) fn severity_name(text: &str) -> &'static str {
    match strip(text).to_lowercase().as_str() {
        "critical" => "critical",
        "high" => "high",
        "low" => "low",
        "info" | "informational" => "info",
        _ => "medium",
    }
}

fn rank(severity: &str) -> u8 {
    match severity {
        "critical" => 4,
        "high" => 3,
        "medium" => 2,
        "low" => 1,
        _ => 0,
    }
}

struct Scan {
    path: String,
    scanner: String,
    lowest: u8,
    findings: Vec<ContractFinding>,
}

impl Scan {
    fn put_finding(&self, graph: &mut KnowledgeGraph, file: &str, finding: &ContractFinding) {
        let (path, scanner) = (&self.path, &self.scanner);
        let (rule, line) = (finding.rule, finding.line);
        let name = path.rsplit('/').next().unwrap_or(path);
        let cwe: Vec<_> = Some(finding.cwe)
            .filter(|cwe| !cwe.is_empty())
            .into_iter()
            .collect();
        let vulnerability = graph.put(
            "Vulnerability",
            &format!("[{scanner}:{rule}] {name}:{line}"),
            &format!("{scanner}::{path}::{rule}::{line}"),
            json!({
                "scanner": scanner,
                "rule_id": rule,
                "severity": finding.severity,
                "description": finding.description,
                "recommendation": finding.recommendation,
                "cwe": cwe,
                "file": path,
                "line": line,
            }),
        );
        let location = graph.put(
            "CodeLocation",
            &format!("{path}:{line}"),
            &format!("{path}::{line}"),
            json!({"file": path, "start_line": line}),
        );
        graph.link(&vulnerability, &location, "DEFINED_IN", 1.0);
        graph.link(&location, file, "DEFINED_IN", 1.0);
    }

    fn save(&self, graph: &mut KnowledgeGraph) -> Value {
        let file = graph.put(
            "SourceFile",
            &self.path,
            &format!("file::{}", self.path),
            json!({"source": self.scanner, "language": "solidity"}),
        );
        let mut ingested = 0;
        let mut by_severity = Map::new();
        for finding in &self.findings {
            if rank(finding.severity) < self.lowest {
                continue;
            }
            self.put_finding(graph, &file, finding);
            let count = by_severity.get(finding.severity).and_then(Value::as_u64);
            by_severity.insert(
                finding.severity.into(),
                json!(count.unwrap_or_default() + 1),
            );
            ingested += 1;
        }
        json!({
            "file": self.path,
            "matches": self.findings.len(),
            "ingested": ingested,
            "by_severity": by_severity,
            "stats": graph.ordered_stats(),
        })
    }
}

fn scan_step(args: Args) -> Result<Step, Fail> {
    let path = args.required("path")?;
    let lowest = rank(severity_name(args.text("min_severity", "low")?));
    let scanner = args.text("scanner_hint", "solidity-patterns")?.to_owned();
    if !python_path(path).exists() {
        return Step::error(format!("file not found: {path}"));
    }
    let source = match read_text(&python_path(path)) {
        Ok(source) => source,
        Err(error) => {
            let message = caught(error, &[])?;
            return Step::error(format!("failed to read solidity file: {message}"));
        }
    };
    let scan = Scan {
        path: path_text(path),
        scanner,
        lowest,
        findings: scan_solidity_source(&source)?,
    };
    Step::change(move |graph| Ok(scan.save(graph)))
}

/// Python `ingest_slither_file`: a file that cannot be opened has no findings.
async fn ingest_file(path: &str, state: &Value, writer: &dyn IngestWriter) -> Result<usize, Fail> {
    let engagement = resolve_engagement(state)?;
    match read_text(&python_path(path)) {
        Ok(data) => ingest_slither_json(&data, &engagement, writer).await,
        Err(error) => caught(error, &[]).map(|_| 0),
    }
}

async fn slither_reply(
    path: &str,
    state: &Value,
    writer: &dyn IngestWriter,
) -> Result<Value, Fail> {
    match ingest_file(path, state, writer).await {
        Ok(count) => Ok(json!({"ingested": count})),
        Err(Fail::Py(kind, message)) if VALUE_ERRORS.contains(&kind) => {
            Ok(json!({"error": message}))
        }
        Err(error) => degraded(Err(error)),
    }
}

fn slither_tool(writer: Arc<dyn IngestWriter>) -> ToolRef {
    const NAME: &str = "kg_ingest_slither";
    tool_fn(
        NAME,
        SLITHER,
        parameters_schema(&[("path", None)]),
        move |values, runtime: ToolRuntime| {
            let writer = writer.clone();
            async move {
                let path = Args::new(NAME, &values).required("path")?.to_owned();
                let reply = slither_reply(&path, &runtime.state, writer.as_ref()).await?;
                Ok(Value::String(pretty(&reply)))
            }
        },
    )
    .into_ref()
}

fn scan_tool(store: &Store) -> ToolRef {
    graph_tool(
        store,
        GraphTool {
            name: "kg_scan_solidity",
            description: SCAN,
            parameters: &[
                ("path", None),
                ("min_severity", Some(json!("low"))),
                ("scanner_hint", Some(json!("solidity-patterns"))),
            ],
            degrades: true,
            prepare: scan_step,
        },
    )
}

/// Smart contract findings on the engagement graph. No role registers them.
pub fn tools() -> Vec<ToolRef> {
    vec![
        scan_tool(&neo4j_store()),
        slither_tool(Arc::new(LazyObservationStore::default())),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::tests::RecordingWriter;
    use crate::research::kg_graph::tests::{
        assert_replays, assert_runs_in_graph, call, fixture, replace, write_files,
    };

    fn scan_tools(store: &Store) -> Vec<ToolRef> {
        vec![scan_tool(store)]
    }

    #[tokio::test]
    async fn solidity_scans_match_recorded_python_calls() {
        assert_replays("kg_solidity", scan_tools).await;
        assert_runs_in_graph("kg_solidity", scan_tools).await;
    }

    /// `contracts` proves the rows; this covers what the wrapper adds.
    #[tokio::test]
    async fn slither_reports_match_recorded_python_calls() {
        let recorded = fixture("kg_slither");
        let shared: Arc<dyn IngestWriter> = Arc::new(RecordingWriter::default());
        crate::python_tool::parity::assert_specs_match(&recorded, &[slither_tool(shared)]);
        for case in recorded["cases"].as_array().unwrap() {
            let workspace = tempfile::tempdir().unwrap();
            let root = workspace.path().to_str().unwrap();
            write_files(case, workspace.path());
            let writer = Arc::new(RecordingWriter::failing(case["backend"][1].as_str()));
            let mut state = json!({"workspace_path": root});
            if let Some(engagement) = case["engagement"].as_str() {
                state["engagement_name"] = json!(engagement);
            }
            let args = replace(&case["args"], "<workspace>", root);
            let mut actual = call(slither_tool(writer.clone()), &args, state).await;
            actual["written"] = writer.summary();
            let mut expected = case["expected"].clone();
            if expected["raises"] == "ValidationError" {
                expected["message"] = json!("");
            }
            let actual = replace(&actual, root, "<workspace>");
            assert_eq!(actual, expected, "{}", case["name"]);
        }
    }
}
