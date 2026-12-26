//! Ends an engagement, or refuses while work is still open.

use std::fs;
use std::path::Path;

use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};

use crate::python_tool::{
    UNBOUND, error_json, item, list, now_seconds, object, os_error, pretty, python_tool, read_json,
    strip, text_arg, truthy,
};

const SECTIONS: [&str; 4] = [
    "executive_summary",
    "methodology",
    "technical_analysis",
    "recommendations",
];

fn or_default(map: &Map<String, Value>, key: &str, default: Value) -> Value {
    map.get(key).cloned().unwrap_or(default)
}

fn active_agents(workspace: &Path) -> Result<Vec<Value>, Fail> {
    let Some(graph) = read_json(&workspace.join("agents").join("graph.json"))? else {
        return Ok(Vec::new());
    };
    let mut active = Vec::new();
    if let Some(agents) = object(&graph)?.get("agents") {
        for agent in object(agents)?.values() {
            let agent = object(agent)?;
            if agent
                .get("status")
                .is_some_and(|status| status == "running")
            {
                active.push(json!({
                    "id": item(agent, "id")?,
                    "name": or_default(agent, "name", Value::Null),
                }));
            }
        }
    }
    Ok(active)
}

/// Unresolved coverage follow-ups, then frontier cells nobody has closed.
fn open_coverage(workspace: &Path) -> Result<(Vec<Value>, Vec<Value>), Fail> {
    let Some(coverage) = read_json(&workspace.join("coverage.json"))? else {
        return Ok((Vec::new(), Vec::new()));
    };
    let coverage = object(&coverage)?;
    let mut gaps = Vec::new();
    for entry in list(coverage.get("entries"))? {
        let entry = object(entry)?;
        if entry
            .get("outcome")
            .is_some_and(|outcome| outcome == "needs_follow_up")
        {
            gaps.push(json!({
                "surface": item(entry, "surface")?,
                "risk_area": item(entry, "risk_area")?,
            }));
        }
    }
    let cells = match coverage.get("frontier") {
        Some(frontier) => object(frontier)?.get("cells").and_then(Value::as_object),
        None => None,
    };
    let frontier = cells
        .into_iter()
        .flat_map(Map::values)
        .filter_map(Value::as_object)
        .filter_map(|cell| {
            let state = or_default(cell, "state", json!("untested"));
            (state == "untested" || state == "running").then(|| {
                json!({
                    "id": cell.get("id"),
                    "surface": cell.get("surface"),
                    "risk_area": cell.get("risk_area"),
                    "vector": or_default(cell, "vector", json!("")),
                    "actor": or_default(cell, "actor", json!("")),
                    "state": state,
                })
            })
        })
        .collect();
    Ok((gaps, frontier))
}

/// Counts live findings by severity. Like Python, it skips unreadable files.
fn count_findings(workspace: &Path) -> (u64, Map<String, Value>) {
    let mut paths: Vec<_> = fs::read_dir(workspace.join("findings"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("vuln-") && name.ends_with(".json"))
        })
        .collect();
    paths.sort();
    let mut total = 0;
    let mut severities = Map::new();
    for path in paths {
        let Ok(Some(Value::Object(finding))) = read_json(&path) else {
            continue;
        };
        if finding.get("deleted").is_some_and(truthy) {
            continue;
        }
        total += 1;
        let severity = match or_default(&finding, "severity", json!("unknown")) {
            Value::String(severity) => severity,
            // Python counts the finding, then fails to use these as a key.
            Value::Array(_) | Value::Object(_) => continue,
            scalar => scalar.to_string(),
        };
        let count = severities.get(&severity).and_then(Value::as_u64);
        severities.insert(severity, json!(count.unwrap_or(0) + 1));
    }
    (total, severities)
}

fn refusal(workspace: &Path, args: &Map<String, Value>) -> Result<Option<Value>, Fail> {
    let empty: Vec<_> = SECTIONS
        .into_iter()
        .filter(|section| strip(text_arg(args, section, "")).is_empty())
        .collect();
    if !empty.is_empty() {
        return Ok(Some(
            json!({"error": "required sections are empty", "empty_sections": empty}),
        ));
    }
    if args.get("attack_chaining_considered") != Some(&Value::Bool(true)) {
        return Ok(Some(json!({
            "error": "attack_chaining_considered must be True",
            "hint": "Before finishing, review all confirmed findings and genuinely consider whether any can be chained for higher impact. Set attack_chaining_considered=True and provide notes.",
        })));
    }
    let active = active_agents(workspace)?;
    if !active.is_empty() {
        return Ok(Some(json!({
            "error": format!("{} agents still active", active.len()),
            "active_agents": active,
            "hint": "Stop or wait for all agents to complete before finishing.",
        })));
    }
    let (gaps, frontier) = open_coverage(workspace)?;
    if !frontier.is_empty() {
        return Ok(Some(json!({
            "error": "coverage frontier has open cells",
            "coverage_gaps": gaps,
            "open_frontier": frontier,
            "hint": "Record evidence for each open cell with record_coverage, or waive it with waive_coverage_cell before finishing.",
        })));
    }
    Ok((!gaps.is_empty())
        .then(|| json!({"error": "coverage follow-ups remain", "coverage_gaps": gaps})))
}

fn call(_name: &str, workspace: Option<&Path>, args: &Map<String, Value>) -> Result<String, Fail> {
    let Some(workspace) = workspace else {
        return Ok(error_json(UNBOUND));
    };
    if let Some(refusal) = refusal(workspace, args)? {
        return Ok(pretty(&refusal));
    }
    let (total, severities) = count_findings(workspace);
    let sections: Map<String, Value> = SECTIONS
        .into_iter()
        .map(|section| (section.into(), json!(text_arg(args, section, ""))))
        .collect();
    let report = json!({
        "status": "completed",
        "completed_at": now_seconds(),
        "completed_at_iso": chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "report": sections,
        "attack_chaining": {
            "considered": true,
            "notes": text_arg(args, "attack_chaining_notes", ""),
        },
        "findings_summary": {"total": total, "severity_counts": severities},
        "coverage_gaps": [],
        "open_frontier": [],
    });
    let report_path = workspace.join("final_report.json");
    fs::write(&report_path, pretty(&report)).map_err(os_error)?;
    Ok(pretty(&json!({
        "finished": true,
        "findings": total,
        "severity_counts": severities,
        "coverage_gaps_remaining": 0,
        "open_frontier_remaining": 0,
        "report_path": report_path.to_string_lossy(),
    })))
}

pub fn tools() -> Vec<ToolRef> {
    vec![python_tool(
        "finish_engagement",
        "Complete the engagement with a structured final report.\n\nWHEN TO USE: Only when ALL testing is complete. This is the ONLY\nway to properly end an engagement. Will REFUSE to complete if:\n- Child agents are still active\n- Coverage has gaps\n- Attack chaining was not considered\n- Required report sections are empty\n\nArgs:\n    executive_summary: High-level summary for leadership\n    methodology: Testing methodology and scope\n    technical_analysis: Detailed technical findings analysis\n    recommendations: Prioritized remediation recommendations\n    attack_chaining_considered: Must be True — confirms you considered chaining findings\n    attack_chaining_notes: How you evaluated chaining confirmed findings",
        &[
            ("executive_summary", None),
            ("methodology", None),
            ("technical_analysis", None),
            ("recommendations", None),
            ("attack_chaining_considered", Some(json!(false))),
            ("attack_chaining_notes", Some(json!(""))),
        ],
        call,
    )]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_tool::parity;

    #[test]
    fn finish_engagement_matches_recorded_python_calls() {
        parity::assert_matches(
            include_str!("../../fixtures/parity/orchestration.json"),
            &tools(),
            call,
        );
    }

    #[tokio::test]
    async fn graph_call_refuses_while_an_agent_runs_then_finishes() {
        let workspace = tempfile::tempdir().unwrap();
        let agents = workspace.path().join("agents");
        fs::create_dir(&agents).unwrap();
        let write_status = |status: &str| {
            let graph = json!({"agents": {"a": {"id": "a", "status": status}}});
            fs::write(agents.join("graph.json"), graph.to_string()).unwrap();
        };
        let args = json!({
            "executive_summary": "s", "methodology": "m", "technical_analysis": "t",
            "recommendations": "r", "attack_chaining_considered": true,
        });
        let finish = || {
            parity::invoke_in_graph(
                tools(),
                "finish_engagement",
                args.clone(),
                Some(workspace.path()),
            )
        };
        let report = workspace.path().join("final_report.json");
        write_status("running");
        let refused = finish().await;
        assert!(refused.contains("1 agents still active"), "{refused}");
        assert!(!report.exists());
        write_status("completed");
        let finished = finish().await;
        assert!(finished.contains("\"finished\": true"), "{finished}");
        assert!(report.is_file());
    }
}
