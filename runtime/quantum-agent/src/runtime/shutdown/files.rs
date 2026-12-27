//! The files of a shutdown checkpoint.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};

use super::flush::error_repr;
use crate::python_file::os_fail;
use crate::python_json::{dumps_ascii, pretty_ascii};
use crate::python_object::{Py, codec};
use crate::python_tool::{now_seconds, truthy};
use crate::python_value::{int_text, no_attribute, python_repr, text};
use crate::reporting::executive::render_executive_summary;
use crate::reporting::kg::{Edge, KnowledgeGraph, Node};

fn given<'a>(state: &'a Value, key: &str) -> Option<&'a Value> {
    state.get(key).filter(|value| truthy(value))
}

/// The run keeps its own findings and report, which are not to be touched.
fn has_canonical_documents(state: &Value) -> bool {
    given(state, "search_state").is_some() || given(state, "artifact_registry").is_some()
}

fn make_parent(target: &Path) -> Result<(), Fail> {
    match target.parent() {
        Some(parent) => fs::create_dir_all(parent).map_err(|error| os_fail(&error, parent)),
        None => Ok(()),
    }
}

/// Writes to `<target>.tmp` and then renames it.
pub(super) fn write_atomic(target: &Path, content: &str) -> Result<(), Fail> {
    make_parent(target)?;
    let mut name = OsString::from(target);
    name.push(".tmp");
    let temporary = Path::new(&name);
    fs::write(temporary, content).map_err(|error| os_fail(&error, temporary))?;
    fs::rename(temporary, target).map_err(|error| os_fail(&error, target))
}

/// One more than the highest number of a `FIND-<number>.md`.
pub(super) fn next_finding_id(findings: &Path) -> Result<i64, Fail> {
    if !findings.exists() {
        return Ok(1);
    }
    let failed = |error: std::io::Error| os_fail(&error, findings);
    let mut highest = 0;
    for entry in fs::read_dir(findings).map_err(failed)? {
        let name = entry.map_err(failed)?.file_name();
        let number = name
            .to_str()
            .and_then(|name| name.strip_prefix("FIND-")?.strip_suffix(".md"))
            .and_then(|number| int_text(number).ok());
        highest = highest.max(number.unwrap_or(0));
    }
    Ok(highest.saturating_add(1))
}

pub(super) fn write_findings(state: &Value, workspace: &Path) -> Result<usize, Fail> {
    if has_canonical_documents(state) {
        return Ok(0);
    }
    let candidates = given(state, "pending_findings").or_else(|| given(state, "findings"));
    let Some(candidates) = candidates.and_then(Value::as_array) else {
        return Ok(0);
    };
    let directory = workspace.join("findings");
    let first = next_finding_id(&directory)?;
    for (number, finding) in (first..).zip(candidates) {
        let body = match finding {
            Value::Object(finding) => finding_markdown(finding),
            other => finding_fallback(other),
        };
        write_atomic(&directory.join(format!("FIND-{number:03}.md")), &body)?;
    }
    Ok(candidates.len())
}

pub(super) fn finding_markdown(finding: &Map<String, Value>) -> String {
    let get = |key: &str, default: &str| finding.get(key).map_or(default.to_owned(), text);
    let summary = get("summary", "");
    let mut lines = vec![
        format!("# {}", get("title", "Untitled finding")),
        String::new(),
        format!("- **Severity:** {}", get("severity", "info").to_uppercase()),
        "- **Captured by:** graceful-shutdown checkpoint".into(),
        String::new(),
    ];
    if !summary.is_empty() {
        lines.extend(["## Summary".into(), String::new(), summary, String::new()]);
    }
    if let Some(evidence) = finding.get("evidence").filter(|value| !value.is_null()) {
        lines.extend([
            "## Evidence (raw, captured at shutdown)".into(),
            String::new(),
            "```json".into(),
            codec::indented_sorted(&Py::from(evidence)),
            "```".into(),
            String::new(),
        ]);
    }
    lines.join("\n")
}

fn finding_fallback(raw: &Value) -> String {
    format!(
        "# Untitled finding (raw capture)\n\n- **Severity:** UNKNOWN\n- **Captured by:** graceful-shutdown checkpoint\n\n## Raw payload\n\n```\n{}\n```\n",
        python_repr(raw)
    )
}

pub(super) fn write_opplan(state: &Value, workspace: &Path) -> Result<bool, Fail> {
    let Some(objectives) = state.get("objectives").filter(|value| !value.is_null()) else {
        return Ok(false);
    };
    let get = |key: &str, default: Value| state.get(key).cloned().unwrap_or(default);
    let filled = |key: &str, default: Value| given(state, key).cloned().unwrap_or(default);
    let payload = json!({
        "schema_version": "2",
        "saved_at": now_seconds(),
        "engagement_name": get("engagement_name", json!("engagement")),
        "threat_profile": filled("threat_profile", json!("")),
        "revision": get("plan_revision", json!(0)),
        "facts": filled("plan_facts", json!([])),
        "objectives": objectives,
    });
    write_atomic(&workspace.join("plan/opplan.json"), &pretty_ascii(&payload))?;
    Ok(true)
}

/// A knowledge graph as the run state holds it: nodes and edges by id.
fn knowledge_graph(value: &Value) -> Option<KnowledgeGraph> {
    let props = |item: &Value| match item.get("props") {
        None => Some(Map::new()),
        Some(props) => props.as_object().cloned(),
    };
    let string = |item: &Value, key: &str| Some(item.get(key)?.as_str()?.to_owned());
    let time = |item: &Value, key: &str| item.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    let node = |(id, item): (&String, &Value)| {
        let node = Node {
            id: string(item, "id")?,
            kind: string(item, "kind")?,
            label: string(item, "label")?,
            props: props(item)?,
            created_at: time(item, "created_at"),
            updated_at: time(item, "updated_at"),
        };
        Some((id.clone(), node))
    };
    let edge = |(id, item): (&String, &Value)| {
        let edge = Edge {
            id: string(item, "id")?,
            src: string(item, "src")?,
            dst: string(item, "dst")?,
            kind: string(item, "kind")?,
            weight: item.get("weight").map_or(Some(1.0), Value::as_f64)?,
            props: props(item)?,
            created_at: time(item, "created_at"),
        };
        Some((id.clone(), edge))
    };
    let edges = match value.get("edges") {
        None => Default::default(),
        Some(edges) => edges.as_object()?.iter().map(edge).collect::<Option<_>>()?,
    };
    Some(KnowledgeGraph {
        nodes: value
            .get("nodes")?
            .as_object()?
            .iter()
            .map(node)
            .collect::<Option<_>>()?,
        edges,
    })
}

pub(super) fn write_partial_executive(state: &Value, workspace: &Path) -> Result<bool, Fail> {
    if has_canonical_documents(state) {
        return Ok(false);
    }
    let engagement = given(state, "engagement_name").map_or("Engagement".into(), text);
    let graph = given(state, "knowledge_graph")
        .or_else(|| state.get("graph"))
        .filter(|graph| !graph.is_null());
    let body = match graph.map(|graph| (graph, knowledge_graph(graph))) {
        Some((_, Some(graph))) => render_executive_summary(&graph, &engagement),
        Some((other, None)) => {
            let error = error_repr(&no_attribute(other, "by_kind"));
            fallback_executive(&engagement, state, &format!("graph render failed: {error}"))
        }
        None => fallback_executive(&engagement, state, "no knowledge graph in state"),
    };
    let target = workspace.join("report/report_partial_executive.md");
    write_atomic(&target, &body)?;
    Ok(true)
}

fn fallback_executive(engagement: &str, state: &Value, note: &str) -> String {
    let revision = state
        .get("plan_revision")
        .map_or("None".into(), python_repr);
    let objectives = state
        .get("objectives")
        .and_then(Value::as_array)
        .map_or("unknown".into(), |objectives| objectives.len().to_string());
    [
        &format!("# {engagement} — Partial Executive Summary (graceful shutdown)"),
        "",
        "## Status",
        "",
        &format!("- {note}"),
        "- Persisted from in-memory state at shutdown; not a final report.",
        "",
        "## OPPLAN snapshot",
        "",
        &format!("- plan revision: {revision}"),
        &format!("- objectives recorded: {objectives}"),
        "",
    ]
    .join("\n")
}

/// The line about the checkpoint in the event log.
pub(super) struct CheckpointEvent {
    pub(super) signal: String,
    pub(super) findings_written: usize,
    pub(super) executive_written: bool,
    pub(super) opplan_written: bool,
}

/// Appends the event if the run has an event log.
pub(super) fn append_event(workspace: &Path, event: &CheckpointEvent) -> Result<bool, Fail> {
    let path = workspace.join("events.jsonl");
    if !path.exists() {
        return Ok(false);
    }
    let executive = event
        .executive_written
        .then_some("report/report_partial_executive.md");
    let line = json!({
        "ts": now_seconds(),
        "type": "engagement.checkpoint",
        "reason": "signal",
        "signal": event.signal,
        "findings_written": event.findings_written,
        "partial_executive": executive,
        "opplan_checkpoint": event.opplan_written.then_some("plan/opplan.json"),
    });
    let failed = |error: std::io::Error| os_fail(&error, &path);
    let mut file = OpenOptions::new()
        .append(true)
        .open(&path)
        .map_err(failed)?;
    file.write_all(format!("{}\n", dumps_ascii(&line)).as_bytes())
        .map_err(failed)?;
    Ok(true)
}
