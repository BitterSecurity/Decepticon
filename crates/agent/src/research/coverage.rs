//! Unattached Quantum port of the Python coverage ledger tools.
//!
//! Role inventories do not register these tools. Each call binds
//! `workspace_path` from run state and reads or writes `coverage.json`.

use std::cell::Cell;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};
use uuid::Uuid;

const UNBOUND: &str = "no engagement workspace is bound to this tool call; the run state carries workspace_path and EngagementContextMiddleware binds it per call";
const OUTCOMES: [&str; 5] = [
    "reported",
    "no_issue_found",
    "ruled_out",
    "not_applicable",
    "needs_follow_up",
];
static LEDGER_LOCK: Mutex<()> = Mutex::new(());

thread_local! {
    static NOW_OVERRIDE: Cell<Option<f64>> = const { Cell::new(None) };
}

fn json_text(value: &Value) -> String {
    serde_json::to_string_pretty(value)
        .unwrap_or_else(|_| "{\"error\":\"coverage json failed\"}".into())
}

fn now_seconds() -> f64 {
    if let Some(now) = NOW_OVERRIDE.with(Cell::get) {
        return now;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

fn workspace_root(workspace: Option<&Path>) -> Result<&Path, String> {
    match workspace {
        Some(path) if !path.as_os_str().is_empty() => Ok(path),
        _ => Err(UNBOUND.into()),
    }
}

fn bound_workspace(state: &Value) -> Option<&Path> {
    state
        .get("workspace_path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
        .map(Path::new)
}

fn coverage_path(workspace: &Path) -> PathBuf {
    workspace.join("coverage.json")
}

fn default_document() -> Value {
    json!({
        "entries": [],
        "frontier": {"cells": {}},
        "metadata": {"created_at": now_seconds()},
    })
}

fn normalize_document(mut data: Value) -> Value {
    if !data.get("entries").is_some_and(Value::is_array) {
        data["entries"] = json!([]);
    }
    if !data.get("metadata").is_some_and(Value::is_object) {
        data["metadata"] = json!({"created_at": now_seconds()});
    }
    if !data.get("frontier").is_some_and(Value::is_object) {
        data["frontier"] = json!({"cells": {}});
    }
    if !data["frontier"].get("cells").is_some_and(Value::is_object) {
        data["frontier"]["cells"] = json!({});
    }
    data
}

fn load_coverage(workspace: &Path) -> Value {
    let path = coverage_path(workspace);
    if let Ok(text) = fs::read_to_string(&path)
        && let Ok(loaded) = serde_json::from_str::<Value>(&text)
        && loaded.is_object()
    {
        return normalize_document(loaded);
    }
    default_document()
}

fn save_coverage(workspace: &Path, data: &Value) -> Result<(), String> {
    let path = coverage_path(workspace);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, json_text(data)).map_err(|error| error.to_string())?;
    fs::rename(&tmp, &path).map_err(|error| error.to_string())
}

fn cell_id(surface: &str, risk_area: &str, vector: &str, actor: &str) -> String {
    let joined = [surface, risk_area, vector, actor]
        .into_iter()
        .map(|part| part.trim().to_lowercase())
        .collect::<Vec<_>>()
        .join("\0");
    let digest = Sha1::digest(joined.as_bytes());
    let mut id = String::from("cell:");
    for byte in &digest[..10] {
        id.push_str(&format!("{byte:02x}"));
    }
    id
}

fn frontier_state(outcome: &str) -> &'static str {
    match outcome {
        "reported" => "vulnerable",
        "no_issue_found" | "ruled_out" => "verified_clean",
        "not_applicable" => "waived",
        "needs_follow_up" => "running",
        _ => "untested",
    }
}

fn evidence_required(outcome: &str) -> bool {
    matches!(outcome, "ruled_out" | "not_applicable" | "needs_follow_up")
}

fn sync_frontier(data: &mut Value, entry: &Value) -> Value {
    let surface = entry.get("surface").and_then(Value::as_str).unwrap_or("");
    let risk_area = entry.get("risk_area").and_then(Value::as_str).unwrap_or("");
    let vector = entry.get("vector").and_then(Value::as_str).unwrap_or("");
    let actor = entry.get("actor").and_then(Value::as_str).unwrap_or("");
    let id = cell_id(surface, risk_area, vector, actor);
    let cell = json!({
        "id": id,
        "surface": surface,
        "risk_area": risk_area,
        "vector": vector,
        "actor": actor,
        "state": frontier_state(entry.get("outcome").and_then(Value::as_str).unwrap_or("")),
        "entry_id": entry.get("id").cloned().unwrap_or(Value::Null),
        "evidence": entry.get("evidence").and_then(Value::as_str).unwrap_or(""),
        "waiver": Value::Null,
        "updated_at": now_seconds(),
    });
    data["frontier"]["cells"][&id] = cell.clone();
    cell
}

fn open_frontier_cells(data: &Value) -> Vec<Value> {
    data.pointer("/frontier/cells")
        .and_then(Value::as_object)
        .map(|cells| {
            cells
                .values()
                .filter(|cell| {
                    cell.as_object().is_some_and(|row| {
                        matches!(
                            row.get("state")
                                .and_then(Value::as_str)
                                .unwrap_or("untested"),
                            "untested" | "running"
                        )
                    })
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

fn arg_str<'a>(args: &'a Map<String, Value>, key: &str, default: &'a str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or(default)
}

pub struct RecordCoverage<'a> {
    pub surface: &'a str,
    pub risk_area: &'a str,
    pub outcome: &'a str,
    pub evidence: &'a str,
    pub agent_name: &'a str,
    pub vector: &'a str,
    pub actor: &'a str,
}

pub fn record_coverage(workspace: Option<&Path>, input: RecordCoverage<'_>) -> String {
    let RecordCoverage {
        surface,
        risk_area,
        outcome,
        evidence,
        agent_name,
        vector,
        actor,
    } = input;
    let Ok(workspace) = workspace_root(workspace) else {
        return json_text(&json!({"error": UNBOUND}));
    };
    if !OUTCOMES.contains(&outcome) {
        return json_text(&json!({
            "error": format!("invalid outcome: '{outcome}'"),
            "valid": OUTCOMES,
        }));
    }
    if evidence_required(outcome) && evidence.trim().is_empty() {
        return json_text(&json!({
            "error": format!("evidence required for outcome '{outcome}'"),
            "hint": "Explain why this was ruled out or needs follow-up",
        }));
    }
    let _guard = LEDGER_LOCK.lock().expect("coverage lock");
    let mut data = load_coverage(workspace);
    if let Some(existing) = data["entries"].as_array().and_then(|entries| {
        entries.iter().find(|entry| {
            entry.get("surface").and_then(Value::as_str) == Some(surface)
                && entry.get("risk_area").and_then(Value::as_str) == Some(risk_area)
        })
    }) {
        let entry_id = existing.get("id").and_then(Value::as_str).unwrap_or("");
        return json_text(&json!({
            "error": "duplicate",
            "hint": format!("Use update_coverage with entry_id={entry_id}"),
            "existing": existing,
        }));
    }
    let entry = json!({
        "id": &Uuid::new_v4().to_string()[..8],
        "surface": surface,
        "risk_area": risk_area,
        "vector": vector,
        "actor": actor,
        "outcome": outcome,
        "evidence": evidence,
        "agent": agent_name,
        "recorded_at": now_seconds(),
        "history": [],
    });
    data["entries"]
        .as_array_mut()
        .expect("entries")
        .push(entry.clone());
    let cell = sync_frontier(&mut data, &entry);
    data["metadata"]["last_updated"] = json!(now_seconds());
    if let Err(error) = save_coverage(workspace, &data) {
        return json_text(&json!({"error": error}));
    }
    json_text(&json!({"recorded": true, "entry": entry, "frontier_cell": cell}))
}

pub fn update_coverage(
    workspace: Option<&Path>,
    entry_id: &str,
    outcome: &str,
    evidence: &str,
) -> String {
    let Ok(workspace) = workspace_root(workspace) else {
        return json_text(&json!({"error": UNBOUND}));
    };
    if !OUTCOMES.contains(&outcome) {
        return json_text(&json!({"error": format!("invalid outcome: '{outcome}'")}));
    }
    if evidence_required(outcome) && evidence.trim().is_empty() {
        return json_text(&json!({"error": format!("evidence required for outcome '{outcome}'")}));
    }
    let _guard = LEDGER_LOCK.lock().expect("coverage lock");
    let mut data = load_coverage(workspace);
    let Some(entries) = data["entries"].as_array_mut() else {
        return json_text(&json!({"error": format!("entry not found: {entry_id}")}));
    };
    let Some(entry) = entries
        .iter_mut()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(entry_id))
    else {
        return json_text(&json!({"error": format!("entry not found: {entry_id}")}));
    };
    let previous_outcome = entry.get("outcome").cloned().unwrap_or(Value::Null);
    let previous_evidence = entry.get("evidence").cloned().unwrap_or(json!(""));
    if let Some(history) = entry
        .as_object_mut()
        .and_then(|row| row.get_mut("history"))
        .and_then(Value::as_array_mut)
    {
        history.push(json!({
            "previous_outcome": previous_outcome,
            "previous_evidence": previous_evidence,
            "superseded_at": now_seconds(),
        }));
    }
    entry["outcome"] = json!(outcome);
    entry["evidence"] = json!(evidence);
    entry["updated_at"] = json!(now_seconds());
    let snapshot = entry.clone();
    let cell = sync_frontier(&mut data, &snapshot);
    if let Err(error) = save_coverage(workspace, &data) {
        return json_text(&json!({"error": error}));
    }
    json_text(&json!({"updated": true, "entry": snapshot, "frontier_cell": cell}))
}

pub fn list_coverage(
    workspace: Option<&Path>,
    outcome: &str,
    surface: &str,
    risk_area: &str,
) -> String {
    let Ok(workspace) = workspace_root(workspace) else {
        return json_text(&json!({"error": UNBOUND}));
    };
    let data = load_coverage(workspace);
    let all = data
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let entries: Vec<Value> = all
        .iter()
        .filter(|entry| {
            (outcome.is_empty() || entry.get("outcome").and_then(Value::as_str) == Some(outcome))
                && (surface.is_empty()
                    || entry
                        .get("surface")
                        .and_then(Value::as_str)
                        .is_some_and(|value| {
                            value.to_lowercase().contains(&surface.to_lowercase())
                        }))
                && (risk_area.is_empty()
                    || entry
                        .get("risk_area")
                        .and_then(Value::as_str)
                        .is_some_and(|value| {
                            value.to_lowercase().contains(&risk_area.to_lowercase())
                        }))
        })
        .map(|entry| {
            json!({
                "id": entry.get("id").cloned().unwrap_or(Value::Null),
                "surface": entry.get("surface").cloned().unwrap_or(Value::Null),
                "risk_area": entry.get("risk_area").cloned().unwrap_or(Value::Null),
                "outcome": entry.get("outcome").cloned().unwrap_or(Value::Null),
                "agent": entry.get("agent").and_then(Value::as_str).unwrap_or(""),
            })
        })
        .collect();
    let mut outcome_counts = Map::new();
    for entry in &all {
        let key = entry
            .get("outcome")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let count = outcome_counts
            .get(&key)
            .and_then(Value::as_u64)
            .unwrap_or(0)
            + 1;
        outcome_counts.insert(key, json!(count));
    }
    json_text(&json!({
        "total": entries.len(),
        "outcome_counts": outcome_counts,
        "entries": entries,
    }))
}

pub fn coverage_gaps(workspace: Option<&Path>, skills_json: &str) -> String {
    let Ok(workspace) = workspace_root(workspace) else {
        return json_text(&json!({"error": UNBOUND}));
    };
    let data = load_coverage(workspace);
    let entries = data
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let covered: Vec<&str> = entries
        .iter()
        .filter_map(|entry| entry.get("risk_area").and_then(Value::as_str))
        .collect();
    let assigned = if skills_json.trim().is_empty() {
        Vec::new()
    } else {
        serde_json::from_str::<Value>(skills_json)
            .ok()
            .and_then(|value| value.as_array().cloned())
            .unwrap_or_default()
    };
    let gaps: Vec<Value> = assigned
        .iter()
        .filter(|skill| {
            skill
                .as_str()
                .is_none_or(|name| !covered.iter().any(|covered| covered == &name))
        })
        .cloned()
        .collect();
    let follow_ups: Vec<Value> = entries
        .iter()
        .filter(|entry| entry.get("outcome").and_then(Value::as_str) == Some("needs_follow_up"))
        .map(|entry| {
            json!({
                "id": entry.get("id").cloned().unwrap_or(Value::Null),
                "surface": entry.get("surface").cloned().unwrap_or(Value::Null),
                "risk_area": entry.get("risk_area").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    let mut unique = covered;
    unique.sort_unstable();
    unique.dedup();
    json_text(&json!({
        "total_covered": unique.len(),
        "assigned_skills": assigned.len(),
        "gaps": gaps,
        "gap_count": gaps.len(),
        "needs_follow_up": follow_ups,
    }))
}

pub fn seed_coverage_frontier(workspace: Option<&Path>, cells_json: &str, replace: bool) -> String {
    let Ok(workspace) = workspace_root(workspace) else {
        return json_text(&json!({"error": UNBOUND}));
    };
    let raw_cells = match serde_json::from_str::<Value>(cells_json) {
        Ok(value) => value,
        Err(error) => {
            return json_text(
                &json!({"error": format!("cells_json must be a JSON array: {error}")}),
            );
        }
    };
    let Some(raw_cells) = raw_cells.as_array() else {
        return json_text(&json!({"error": "cells_json must be a JSON array"}));
    };
    if raw_cells.is_empty() {
        return json_text(&json!({"error": "at least one frontier cell is required"}));
    }
    let mut seeds = Vec::new();
    for (index, raw) in raw_cells.iter().enumerate() {
        let Some(row) = raw.as_object() else {
            return json_text(&json!({"error": format!("cell {index} must be an object")}));
        };
        let surface = row
            .get("surface")
            .map(python_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let risk_area = row
            .get("risk_area")
            .map(python_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        if surface.is_empty() || risk_area.is_empty() {
            return json_text(
                &json!({"error": format!("cell {index} requires surface and risk_area")}),
            );
        }
        seeds.push(json!({
            "surface": surface,
            "risk_area": risk_area,
            "vector": row.get("vector").map(python_str).unwrap_or_default().trim(),
            "actor": row.get("actor").map(python_str).unwrap_or_default().trim(),
        }));
    }
    let _guard = LEDGER_LOCK.lock().expect("coverage lock");
    let mut data = load_coverage(workspace);
    let conflicts: Vec<String> = seeds
        .iter()
        .filter_map(|seed| {
            let id = cell_id(
                seed["surface"].as_str().unwrap_or(""),
                seed["risk_area"].as_str().unwrap_or(""),
                seed["vector"].as_str().unwrap_or(""),
                seed["actor"].as_str().unwrap_or(""),
            );
            data["frontier"]["cells"].get(&id).map(|_| id)
        })
        .collect();
    if !conflicts.is_empty() && !replace {
        return json_text(&json!({
            "error": "frontier cell already exists",
            "hint": "Pass replace=true to reset existing seeded cells explicitly.",
            "conflicts": conflicts,
        }));
    }
    let mut seeded = Vec::new();
    for seed in &seeds {
        let id = cell_id(
            seed["surface"].as_str().unwrap_or(""),
            seed["risk_area"].as_str().unwrap_or(""),
            seed["vector"].as_str().unwrap_or(""),
            seed["actor"].as_str().unwrap_or(""),
        );
        let cell = json!({
            "id": id,
            "surface": seed["surface"],
            "risk_area": seed["risk_area"],
            "vector": seed["vector"],
            "actor": seed["actor"],
            "state": "untested",
            "entry_id": Value::Null,
            "evidence": "",
            "waiver": Value::Null,
            "updated_at": now_seconds(),
        });
        data["frontier"]["cells"][&id] = cell.clone();
        seeded.push(cell);
    }
    data["metadata"]["last_updated"] = json!(now_seconds());
    if let Err(error) = save_coverage(workspace, &data) {
        return json_text(&json!({"error": error}));
    }
    let total = data["frontier"]["cells"]
        .as_object()
        .map(Map::len)
        .unwrap_or(0);
    json_text(&json!({"seeded": seeded.len(), "cells": seeded, "total": total}))
}

fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

pub fn waive_coverage_cell(
    workspace: Option<&Path>,
    cell_id_value: &str,
    reason: &str,
    operator: &str,
) -> String {
    let Ok(workspace) = workspace_root(workspace) else {
        return json_text(&json!({"error": UNBOUND}));
    };
    if reason.trim().is_empty() {
        return json_text(&json!({"error": "reason is required"}));
    }
    let _guard = LEDGER_LOCK.lock().expect("coverage lock");
    let mut data = load_coverage(workspace);
    let Some(cell) = data["frontier"]["cells"].get_mut(cell_id_value) else {
        return json_text(&json!({"error": format!("frontier cell not found: {cell_id_value}")}));
    };
    if !cell.is_object() {
        return json_text(&json!({"error": format!("frontier cell not found: {cell_id_value}")}));
    }
    let state = cell
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !matches!(state.as_str(), "untested" | "running" | "waived") {
        return json_text(&json!({
            "error": format!("only untested or running cells can be waived (state={state})")
        }));
    }
    let operator = {
        let trimmed = operator.trim();
        if trimmed.is_empty() {
            "operator"
        } else {
            trimmed
        }
    };
    let waiver = json!({
        "reason": reason.trim(),
        "operator": operator,
        "waived_at": now_seconds(),
    });
    cell["state"] = json!("waived");
    cell["waiver"] = waiver.clone();
    cell["updated_at"] = json!(now_seconds());
    let snapshot = cell.clone();
    data["metadata"]["last_updated"] = json!(now_seconds());
    if let Err(error) = save_coverage(workspace, &data) {
        return json_text(&json!({"error": error}));
    }
    let waivers_path = workspace.join("coverage-waivers.jsonl");
    if let Some(parent) = waivers_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&waivers_path)
    {
        let line = json!({
            "cell_id": cell_id_value,
            "reason": waiver["reason"],
            "operator": waiver["operator"],
            "waived_at": waiver["waived_at"],
            "surface": snapshot.get("surface").cloned().unwrap_or(Value::Null),
            "risk_area": snapshot.get("risk_area").cloned().unwrap_or(Value::Null),
        });
        let _ = writeln!(
            file,
            "{}",
            serde_json::to_string(&line).unwrap_or_else(|_| "{}".into())
        );
    }
    json_text(&json!({"waived": true, "cell": snapshot}))
}

pub fn coverage_summary(workspace: Option<&Path>) -> String {
    let Ok(workspace) = workspace_root(workspace) else {
        return json_text(&json!({"error": UNBOUND}));
    };
    let data = load_coverage(workspace);
    let mut state_counts = Map::new();
    if let Some(cells) = data.pointer("/frontier/cells").and_then(Value::as_object) {
        for cell in cells.values() {
            let state = if cell.is_object() {
                cell.get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("untested")
            } else {
                "untested"
            };
            let count = state_counts.get(state).and_then(Value::as_u64).unwrap_or(0) + 1;
            state_counts.insert(state.to_string(), json!(count));
        }
    }
    let open_cells = open_frontier_cells(&data);
    let mut outcome_counts = Map::new();
    let entries = data
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for entry in &entries {
        let key = entry
            .get("outcome")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let count = outcome_counts
            .get(&key)
            .and_then(Value::as_u64)
            .unwrap_or(0)
            + 1;
        outcome_counts.insert(key, json!(count));
    }
    let total: u64 = state_counts.values().filter_map(Value::as_u64).sum();
    json_text(&json!({
        "entries": entries.len(),
        "outcome_counts": outcome_counts,
        "frontier": {
            "total": total,
            "state_counts": state_counts,
            "open": open_cells.len(),
            "open_cells": open_cells,
        },
        "blocking": !open_cells.is_empty(),
    }))
}

fn record_coverage_tool() -> ToolRef {
    tool_fn(
        "record_coverage",
        "Record a coverage entry for a tested surface and risk area.",
        json!({
            "type": "object",
            "properties": {
                "surface": {"type": "string"},
                "risk_area": {"type": "string"},
                "outcome": {"type": "string"},
                "evidence": {"type": "string", "default": ""},
                "agent_name": {"type": "string", "default": ""},
                "vector": {"type": "string", "default": ""},
                "actor": {"type": "string", "default": ""}
            },
            "required": ["surface", "risk_area", "outcome"]
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(record_coverage(
                bound_workspace(&runtime.state),
                RecordCoverage {
                    surface: arg_str(&args, "surface", ""),
                    risk_area: arg_str(&args, "risk_area", ""),
                    outcome: arg_str(&args, "outcome", ""),
                    evidence: arg_str(&args, "evidence", ""),
                    agent_name: arg_str(&args, "agent_name", ""),
                    vector: arg_str(&args, "vector", ""),
                    actor: arg_str(&args, "actor", ""),
                },
            )))
        },
    )
    .into_ref()
}

fn update_coverage_tool() -> ToolRef {
    tool_fn(
        "update_coverage",
        "Update an existing coverage entry with a new outcome.",
        json!({
            "type": "object",
            "properties": {
                "entry_id": {"type": "string"},
                "outcome": {"type": "string"},
                "evidence": {"type": "string", "default": ""}
            },
            "required": ["entry_id", "outcome"]
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(update_coverage(
                bound_workspace(&runtime.state),
                arg_str(&args, "entry_id", ""),
                arg_str(&args, "outcome", ""),
                arg_str(&args, "evidence", ""),
            )))
        },
    )
    .into_ref()
}

fn list_coverage_tool() -> ToolRef {
    tool_fn(
        "list_coverage",
        "List coverage entries with optional filtering.",
        json!({
            "type": "object",
            "properties": {
                "outcome": {"type": "string", "default": ""},
                "surface": {"type": "string", "default": ""},
                "risk_area": {"type": "string", "default": ""}
            }
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(list_coverage(
                bound_workspace(&runtime.state),
                arg_str(&args, "outcome", ""),
                arg_str(&args, "surface", ""),
                arg_str(&args, "risk_area", ""),
            )))
        },
    )
    .into_ref()
}

fn coverage_gaps_tool() -> ToolRef {
    tool_fn(
        "coverage_gaps",
        "Detect coverage gaps for assigned risk areas that were never tested.",
        json!({
            "type": "object",
            "properties": {
                "skills_json": {"type": "string", "default": "[]"}
            }
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(coverage_gaps(
                bound_workspace(&runtime.state),
                arg_str(&args, "skills_json", "[]"),
            )))
        },
    )
    .into_ref()
}

fn seed_coverage_frontier_tool() -> ToolRef {
    tool_fn(
        "seed_coverage_frontier",
        "Seed surface by risk-area frontier cells that must be closed or waived.",
        json!({
            "type": "object",
            "properties": {
                "cells_json": {"type": "string"},
                "replace": {"type": "boolean", "default": false}
            },
            "required": ["cells_json"]
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(seed_coverage_frontier(
                bound_workspace(&runtime.state),
                arg_str(&args, "cells_json", ""),
                args.get("replace")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            )))
        },
    )
    .into_ref()
}

fn waive_coverage_cell_tool() -> ToolRef {
    tool_fn(
        "waive_coverage_cell",
        "Waive one open frontier cell with an auditable reason and operator.",
        json!({
            "type": "object",
            "properties": {
                "cell_id": {"type": "string"},
                "reason": {"type": "string"},
                "operator": {"type": "string", "default": "operator"}
            },
            "required": ["cell_id", "reason"]
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(waive_coverage_cell(
                bound_workspace(&runtime.state),
                arg_str(&args, "cell_id", ""),
                arg_str(&args, "reason", ""),
                arg_str(&args, "operator", "operator"),
            )))
        },
    )
    .into_ref()
}

fn coverage_summary_tool() -> ToolRef {
    tool_fn(
        "coverage_summary",
        "Summarize recorded outcomes and open frontier cells before finishing.",
        json!({"type": "object", "properties": {}}),
        |_args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(coverage_summary(bound_workspace(
                &runtime.state,
            ))))
        },
    )
    .into_ref()
}

pub fn tools() -> Vec<ToolRef> {
    vec![
        record_coverage_tool(),
        update_coverage_tool(),
        list_coverage_tool(),
        coverage_gaps_tool(),
        seed_coverage_frontier_tool(),
        waive_coverage_cell_tool(),
        coverage_summary_tool(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles;
    use crate::{AgentBuild, build_agent};
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use std::sync::Arc;

    fn parse(raw: &str) -> Value {
        serde_json::from_str(raw).expect("coverage json")
    }

    #[test]
    fn cell_id_matches_python_login_authz() {
        assert_eq!(
            cell_id("/login", "authz", "", ""),
            "cell:a88051c4f66631fe01fb"
        );
        assert_eq!(
            cell_id("/api/export", "ssrf", "", ""),
            "cell:d554510f97e563eb0c93"
        );
    }

    #[test]
    fn seed_record_and_summary_match_python_frontier_contract() {
        let workspace = tempfile::tempdir().unwrap();
        let root = Some(workspace.path());
        let cells = r#"[{"surface": "/login", "risk_area": "authz"}]"#;
        let first = parse(&seed_coverage_frontier(root, cells, false));
        assert_eq!(first["seeded"], 1);
        assert_eq!(first["cells"][0]["id"], "cell:a88051c4f66631fe01fb");
        let duplicate = parse(&seed_coverage_frontier(root, cells, false));
        assert_eq!(duplicate["error"], "frontier cell already exists");
        let before = parse(&coverage_summary(root));
        assert_eq!(before["frontier"]["open"], 1);
        assert_eq!(before["blocking"], true);
        let recorded = parse(&record_coverage(
            root,
            RecordCoverage {
                surface: "/login",
                risk_area: "authz",
                outcome: "no_issue_found",
                evidence: "negative authz test returned 403",
                agent_name: "",
                vector: "",
                actor: "",
            },
        ));
        assert_eq!(recorded["recorded"], true);
        assert_eq!(recorded["frontier_cell"]["state"], "verified_clean");
        let after = parse(&coverage_summary(root));
        assert_eq!(after["frontier"]["open"], 0);
        assert_eq!(after["blocking"], false);
        let listed = parse(&list_coverage(root, "", "", ""));
        assert_eq!(listed["total"], 1);
        let gaps = parse(&coverage_gaps(root, r#"["authz","xss"]"#));
        assert_eq!(gaps["gaps"], json!(["xss"]));
        let dup = parse(&record_coverage(
            root,
            RecordCoverage {
                surface: "/login",
                risk_area: "authz",
                outcome: "reported",
                evidence: "",
                agent_name: "",
                vector: "",
                actor: "",
            },
        ));
        assert_eq!(dup["error"], "duplicate");
        let entry_id = recorded["entry"]["id"].as_str().unwrap();
        let updated = parse(&update_coverage(
            root,
            entry_id,
            "needs_follow_up",
            "retest after authz change",
        ));
        assert_eq!(updated["updated"], true);
        assert_eq!(
            updated["entry"]["history"][0]["previous_outcome"],
            "no_issue_found"
        );
        assert_eq!(updated["frontier_cell"]["state"], "running");
        let missing = parse(&update_coverage(root, "deadbeef", "reported", ""));
        assert_eq!(missing["error"], "entry not found: deadbeef");
    }

    #[test]
    fn waive_requires_reason_and_appends_audit_line() {
        let workspace = tempfile::tempdir().unwrap();
        let root = Some(workspace.path());
        let seeded = parse(&seed_coverage_frontier(
            root,
            r#"[{"surface": "/api/export", "risk_area": "ssrf"}]"#,
            false,
        ));
        let cell_id = seeded["cells"][0]["id"].as_str().unwrap();
        let missing = parse(&waive_coverage_cell(root, cell_id, "", "tester"));
        assert_eq!(missing["error"], "reason is required");
        let waived = parse(&waive_coverage_cell(
            root,
            cell_id,
            "out of approved window",
            "tester",
        ));
        assert_eq!(waived["waived"], true);
        assert_eq!(waived["cell"]["state"], "waived");
        let audit = fs::read_to_string(workspace.path().join("coverage-waivers.jsonl")).unwrap();
        let record: Value = serde_json::from_str(audit.lines().next().unwrap()).unwrap();
        assert_eq!(record["cell_id"], cell_id);
        assert_eq!(record["operator"], "tester");
    }

    #[test]
    fn invalid_outcome_and_missing_evidence_match_python_errors() {
        let workspace = tempfile::tempdir().unwrap();
        let root = Some(workspace.path());
        let invalid = parse(&record_coverage(
            root,
            RecordCoverage {
                surface: "/x",
                risk_area: "xss",
                outcome: "nope",
                evidence: "",
                agent_name: "",
                vector: "",
                actor: "",
            },
        ));
        assert_eq!(invalid["error"], "invalid outcome: 'nope'");
        let missing = parse(&record_coverage(
            root,
            RecordCoverage {
                surface: "/y",
                risk_area: "idor",
                outcome: "ruled_out",
                evidence: "",
                agent_name: "",
                vector: "",
                actor: "",
            },
        ));
        assert_eq!(
            missing["error"],
            "evidence required for outcome 'ruled_out'"
        );
        let unbound = parse(&coverage_summary(None));
        assert_eq!(unbound["error"], UNBOUND);
    }

    #[test]
    fn tools_export_python_names_and_stay_unattached() {
        let names: Vec<_> = tools().iter().map(|tool| tool.name().to_string()).collect();
        assert_eq!(
            names,
            [
                "record_coverage",
                "update_coverage",
                "list_coverage",
                "coverage_gaps",
                "seed_coverage_frontier",
                "waive_coverage_cell",
                "coverage_summary",
            ]
        );
        let backend: BackendRef = Arc::new(StateBackend);
        for role in ["analyst", "recon", "exploit"] {
            let attached: Vec<_> = roles::standard_tools(role, &[], &[], &[], &backend)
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

    fn tool_json(text: &str) -> Value {
        let trimmed = text.trim();
        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            return value;
        }
        let start = trimmed.find('{').expect("coverage tool json");
        let end = trimmed.rfind('}').expect("coverage tool json");
        serde_json::from_str(&trimmed[start..=end]).expect("coverage tool json")
    }

    async fn invoke_coverage(name: &str, args: Value, workspace: Option<&str>) -> Value {
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(name, args, "coverage-1")],
                ),
                json!("Recorded."),
            ])),
            role: "analyst".into(),
            system_prompt: "Use coverage tools as data.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: tools(),
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .expect("graph");
        let mut state = json!({"messages":[{"role":"user","content":"Record coverage"}]});
        if let Some(workspace) = workspace {
            state["workspace_path"] = json!(workspace);
        }
        let output = Arc::new(graph).invoke(state).await.expect("invoke").value;
        let message = output["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| {
                message.get("tool_call_id").and_then(Value::as_str) == Some("coverage-1")
            })
            .unwrap();
        tool_json(&messages::content_text(message))
    }

    #[tokio::test]
    async fn graph_invoke_seeds_and_rejects_unbound_workspace() {
        let workspace = tempfile::tempdir().unwrap();
        let seeded = invoke_coverage(
            "seed_coverage_frontier",
            json!({"cells_json": "[{\"surface\":\"/login\",\"risk_area\":\"authz\"}]"}),
            Some(workspace.path().to_str().unwrap()),
        )
        .await;
        assert_eq!(seeded["seeded"], 1);
        let unbound = invoke_coverage("coverage_summary", json!({}), None).await;
        assert_eq!(unbound["error"], UNBOUND);
    }
}
