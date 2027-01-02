//! Read-only OPPLAN tools and the detailed agent-facing overview.

use std::collections::HashSet;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde_json::{Value, json};

use super::{Objective, PlanFact, graph::inspect_plan};

fn field<'a>(row: &'a Value, key: &str, default: &'a str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or(default)
}

fn priority(row: &Value) -> i64 {
    row.get("priority").and_then(Value::as_i64).unwrap_or(999)
}

fn list<'a>(row: &'a Value, key: &str) -> Vec<&'a str> {
    row.get(key)
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn py_get(row: &Value, key: &str, default: &str) -> String {
    match row.get(key) {
        None => default.into(),
        Some(Value::Null) => "None".into(),
        Some(Value::String(value)) => value.clone(),
        Some(value) => value.to_string(),
    }
}

pub fn format_overview(
    objectives: &[Value],
    engagement_name: &str,
    threat_profile: &str,
    status_ready_ids: Option<&[String]>,
) -> String {
    let completed = objectives
        .iter()
        .filter(|row| field(row, "status", "") == "completed")
        .count();
    let blocked = objectives
        .iter()
        .filter(|row| field(row, "status", "") == "blocked")
        .count();
    let has_tree = objectives
        .iter()
        .any(|row| !field(row, "parent_id", "").is_empty());
    let mut lines = vec![
        format!("# OPPLAN: {engagement_name}"),
        format!("Threat Profile: {threat_profile}"),
        format!(
            "Progress: {completed}/{} completed, {blocked} blocked",
            objectives.len()
        ),
        String::new(),
        "| ID | Phase | Title | Status | Priority | Owner | Blocked By |".into(),
        "|---|---|---|---|---|---|---|".into(),
    ];
    let mut sorted: Vec<_> = objectives.iter().collect();
    sorted.sort_by_key(|row| priority(row));
    for row in &sorted {
        let title = if !field(row, "parent_id", "").is_empty() {
            format!("↳ {}", field(row, "title", "?"))
        } else {
            field(row, "title", "?").into()
        };
        let blocked_by = list(row, "blocked_by").join(", ");
        lines.push(format!(
            "| {} | {} | {title} | {} | {} | {} | {} |",
            field(row, "id", "?"),
            field(row, "phase", "?"),
            field(row, "status", "pending"),
            py_get(row, "priority", "?"),
            row.get("owner")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("-"),
            if blocked_by.is_empty() {
                "-"
            } else {
                &blocked_by
            },
        ));
    }
    lines.push(String::new());
    if has_tree {
        lines.push("## Task Tree".into());
        let mut visited = HashSet::new();
        render_children(objectives, None, 0, &mut visited, &mut lines);
        lines.push(String::new());
    }
    let next = sorted.into_iter().find(|row| {
        if let Some(ready) = status_ready_ids {
            ready.iter().any(|id| id == field(row, "id", ""))
        } else {
            matches!(field(row, "status", ""), "pending" | "in-progress")
        }
    });
    if let Some(next) = next {
        lines.push(format!(
            "Next: {} — {} (phase: {}, priority: {})",
            py_get(next, "id", "None"),
            py_get(next, "title", "None"),
            py_get(next, "phase", "None"),
            py_get(next, "priority", "None"),
        ));
    } else if !objectives.is_empty() && completed == objectives.len() {
        lines.push("ALL OBJECTIVES COMPLETE — Generate final engagement report.".into());
    } else {
        lines.push("No actionable objectives — review blocked items for retry.".into());
    }
    lines.join("\n")
}

fn render_children(
    objectives: &[Value],
    parent_id: Option<&str>,
    depth: usize,
    visited: &mut HashSet<String>,
    lines: &mut Vec<String>,
) {
    let mut children: Vec<_> = objectives
        .iter()
        .filter(|row| row.get("parent_id").and_then(Value::as_str) == parent_id)
        .collect();
    children.sort_by_key(|row| priority(row));
    for row in children {
        let id = field(row, "id", "");
        if id.is_empty() || !visited.insert(id.into()) {
            continue;
        }
        let status = field(row, "status", "pending");
        let marker = match status {
            "completed" => "[x]",
            "blocked" => "[!]",
            "cancelled" => "[-]",
            "in-progress" => "[~]",
            _ => "[ ]",
        };
        lines.push(format!(
            "{}- {marker} {id} {} ({status})",
            "  ".repeat(depth),
            field(row, "title", "?")
        ));
        render_children(objectives, Some(id), depth + 1, visited, lines);
    }
}

pub fn format_detail(
    objectives: &[Value],
    facts: &[Value],
    objective_id: &str,
) -> Result<String, String> {
    let Some(target) = objectives
        .iter()
        .find(|row| field(row, "id", "") == objective_id)
    else {
        let available = objectives
            .iter()
            .map(|row| field(row, "id", "?"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "Objective '{objective_id}' not found. Available: {}",
            if available.is_empty() {
                "none (use commit_opplan first)"
            } else {
                &available
            }
        ));
    };
    let status = field(target, "status", "pending");
    let mut lines = vec![
        format!("## {objective_id} [{}]", status.to_uppercase()),
        format!("Title: {}", field(target, "title", "")),
        format!(
            "Phase: {} | Priority: {}",
            field(target, "phase", ""),
            py_get(target, "priority", "None")
        ),
        format!(
            "OPSEC: {} | C2: {}",
            field(target, "opsec", "standard"),
            field(target, "c2_tier", "interactive")
        ),
        format!("Description: {}", field(target, "description", "")),
    ];
    if let Some(attack) = target.get("attack").filter(|value| value.is_object()) {
        lines.push(format!(
            "ATT&CK v{}: {} {}",
            field(attack, "version", "?"),
            field(attack, "tactic_id", "?"),
            field(attack, "tactic_name", "")
        ));
        if !field(attack, "tactic_description", "").is_empty() {
            lines.push(format!("  {}", field(attack, "tactic_description", "")));
        }
        for technique in attack
            .get("techniques")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            lines.push(format!(
                "  - {} {}: {}",
                field(technique, "id", "?"),
                field(technique, "name", ""),
                field(technique, "description", "")
            ));
        }
    } else if !list(target, "mitre").is_empty() {
        lines.push(format!(
            "Legacy ATT&CK IDs requiring catalog review: {}",
            list(target, "mitre").join(", ")
        ));
    }
    let criteria = list(target, "acceptance_criteria");
    if !criteria.is_empty() {
        lines.push("Acceptance Criteria:".into());
        let check = if status == "completed" { "x" } else { " " };
        lines.extend(criteria.iter().map(|item| format!("  - [{check}] {item}")));
    }
    let blocked_by = list(target, "blocked_by");
    if !blocked_by.is_empty() {
        lines.push(format!("Blocked By: {}", blocked_by.join(", ")));
    }
    for group in target
        .get("any_of")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let values = group
            .as_array()
            .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>())
            .unwrap_or_default();
        lines.push(format!("Any Of: {}", values.join(", ")));
    }
    for fact_id in list(target, "required_fact_ids") {
        let fact = facts.iter().find(|row| field(row, "id", "") == fact_id);
        lines.push(format!(
            "Required Fact: {fact_id} ({}; {})",
            fact.map(|row| field(row, "summary", ""))
                .unwrap_or("missing"),
            if fact.is_some_and(|row| row
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false))
            {
                "verified"
            } else {
                "waiting"
            }
        ));
    }
    if let Some(parent) = target
        .get("parent_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    {
        lines.push(format!("Parent: {parent}"));
    }
    let children = objectives
        .iter()
        .filter(|row| field(row, "parent_id", "") == objective_id)
        .map(|row| field(row, "id", "?"))
        .collect::<Vec<_>>();
    if !children.is_empty() {
        lines.push(format!("Children: {}", children.join(", ")));
    }
    for (key, label) in [
        ("owner", "Owner"),
        ("outcome", "Outcome"),
        ("opsec_notes", "OPSEC Notes"),
        ("notes", "Notes"),
    ] {
        if let Some(value) = target
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        {
            lines.push(format!("{label}: {value}"));
        }
        if key == "outcome" {
            let evidence = list(target, "evidence_refs");
            if !evidence.is_empty() {
                lines.push(format!("Evidence: {}", evidence.join(", ")));
            }
        }
        if key == "opsec_notes" {
            let concessions = list(target, "concessions");
            if !concessions.is_empty() {
                lines.push("Concessions:".into());
                lines.extend(concessions.iter().map(|value| format!("  - {value}")));
            }
        }
    }
    Ok(lines.join("\n"))
}

pub fn tools() -> Vec<ToolRef> {
    let list_tool = tool_fn(
        "list_objectives",
        "List OPPLAN objectives, progress and the next ready candidate. Call OPPLAN tools sequentially.",
        json!({"type":"object","properties":{}}),
        |_, runtime| async move {
            let state = runtime.state;
            let objectives = state.get("objectives").and_then(Value::as_array).cloned().unwrap_or_default();
            if objectives.is_empty() {
                return Ok::<_, Fail>("No objectives defined yet. Use `commit_opplan` to create a versioned DAG.".to_owned());
            }
            let parsed = objectives.iter().cloned().map(serde_json::from_value::<Objective>).collect::<Result<Vec<_>, _>>().map_err(|error| Fail::Py("ValueError", error.to_string()))?;
            let facts = state.get("plan_facts").and_then(Value::as_array).cloned().unwrap_or_default().into_iter().map(serde_json::from_value::<PlanFact>).collect::<Result<Vec<_>, _>>().map_err(|error| Fail::Py("ValueError", error.to_string()))?;
            let inspection = inspect_plan(&parsed, &facts);
            let mut content = format_overview(&objectives, field(&state, "engagement_name", ""), field(&state, "threat_profile", ""), Some(&inspection.status_ready_ids));
            if inspection.issues.is_empty() {
                let ready = if inspection.status_ready_ids.is_empty() { "none".into() } else { inspection.status_ready_ids.join(", ") };
                content.push_str(&format!("\nStatus-ready candidates: {ready} (RoE and evidence not checked)"));
            } else {
                let warnings = inspection.issues.iter().map(|issue| issue.describe()).collect::<Vec<_>>().join("; ");
                content.push_str(&format!("\nGraph integrity warnings: {warnings}"));
            }
            Ok(content)
        },
    ).into_ref();
    let get_tool = tool_fn(
        "get_objective",
        "Read one objective's details by ID before updating it. Call OPPLAN tools sequentially.",
        json!({"type":"object","properties":{"objective_id":{"type":"string"}},"required":["objective_id"]}),
        |args, runtime| async move {
            let id = args.get("objective_id").and_then(Value::as_str).unwrap_or("");
            let objectives = runtime.state.get("objectives").and_then(Value::as_array).cloned().unwrap_or_default();
            let facts = runtime.state.get("plan_facts").and_then(Value::as_array).cloned().unwrap_or_default();
            match format_detail(&objectives, &facts, id) {
                Ok(content) => Ok::<_, Fail>(quantum_agent_harness::quantum_agent_llm::tool::ToolOutput::Content(json!(content))),
                Err(error) => Ok(quantum_agent_harness::quantum_agent_llm::tool::ToolOutput::Message(
                    quantum_agent_harness::agents::messages::tool_message(json!(error), &runtime.tool_call_id, None, "error")
                )),
            }
        },
    ).into_ref();
    vec![list_tool, get_tool]
}

#[cfg(test)]
mod tests;
