//! Objectives derived from planning tool results.

use std::sync::LazyLock;

use regex::Regex;

use crate::js;
use crate::types::{AgentEvent, Args, EventKind};
use crate::utils::format::arg_text;

static OBJECTIVE_ID: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new("OBJ-[0-9]+").ok());

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Objective {
    pub id: String,
    pub title: String,
    pub phase: String,
    pub status: String,
    pub priority: f64,
    pub owner: Option<String>,
    pub blocked_by: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Opplan {
    pub engagement: String,
    pub objectives: Vec<Objective>,
}

/// The plan table printed by `list_objectives`.
pub fn parse_objectives(content: &str) -> Opplan {
    let lines: Vec<&str> = content.split('\n').collect();
    let engagement = lines
        .iter()
        .find_map(|line| line.strip_prefix("# OPPLAN:"))
        .map(js::trim)
        .unwrap_or_default();
    let table = lines
        .iter()
        .position(|line| line.starts_with("| ID"))
        .map_or(lines.len(), |start| start + 2);
    let rows = lines
        .iter()
        .skip(table)
        .take_while(|line| line.starts_with('|'));
    Opplan {
        engagement: engagement.into(),
        objectives: rows.filter_map(|row| parse_row(row)).collect(),
    }
}

fn parse_row(row: &str) -> Option<Objective> {
    let cells: Vec<&str> = row
        .split('|')
        .map(js::trim)
        .filter(|cell| !cell.is_empty())
        .collect();
    if cells.len() < 6 {
        return None;
    }
    let blocked = cells.get(6).filter(|cell| **cell != "-");
    Some(Objective {
        id: cells[0].into(),
        phase: cells[1].into(),
        title: cells[2].into(),
        status: cells[3].into(),
        priority: parse_int(cells[4]),
        owner: (cells[5] != "-").then(|| cells[5].into()),
        blocked_by: blocked.map(|cell| cell.split(',').map(|id| js::trim(id).into()).collect()),
    })
}

/// `parseInt(text, 10) || 0`.
fn parse_int(text: &str) -> f64 {
    let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
    let end = digits
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(digits.len());
    let value: f64 = digits[..end].parse().unwrap_or_default();
    if text.starts_with('-') { -value } else { value }
}

/// The current plan, or `None` before any objective is known.
pub fn derive_opplan(events: &[AgentEvent]) -> Option<Opplan> {
    let mut plan = None;
    let empty = Args::new();
    for event in events
        .iter()
        .filter(|event| event.kind == EventKind::ToolResult)
    {
        let args = event.tool_args.as_ref().unwrap_or(&empty);
        match event.tool_name.as_deref() {
            Some("list_objectives") => {
                let listed = parse_objectives(&event.content);
                if !listed.objectives.is_empty() {
                    plan = Some(listed);
                }
            }
            Some("add_objective") => add(&mut plan, args, &event.content),
            Some("update_objective") => update(plan.as_mut(), args),
            _ => {}
        }
    }
    plan
}

/// The server generates the ID, so it comes from the result text.
fn add(plan: &mut Option<Opplan>, args: &Args, content: &str) {
    let title = arg_text(args, "title").filter(|title| !title.is_empty());
    let id = OBJECTIVE_ID
        .as_ref()
        .and_then(|pattern| pattern.find(content));
    let (Some(title), Some(id)) = (title, id) else {
        return;
    };
    let objective = Objective {
        id: id.as_str().into(),
        title,
        phase: arg_text(args, "phase").unwrap_or_default(),
        status: "pending".into(),
        priority: args
            .get("priority")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or_default(),
        ..Objective::default()
    };
    let plan = plan.get_or_insert_default();
    if let Some(engagement) = arg_text(args, "engagement_name").filter(|name| !name.is_empty()) {
        plan.engagement = engagement;
    }
    match plan
        .objectives
        .iter_mut()
        .find(|known| known.id == objective.id)
    {
        Some(known) => *known = objective,
        None => plan.objectives.push(objective),
    }
}

fn update(plan: Option<&mut Opplan>, args: &Args) {
    let text = |name| arg_text(args, name).filter(|value| !value.is_empty());
    let (Some(plan), Some(id)) = (plan, text("objective_id")) else {
        return;
    };
    for objective in plan
        .objectives
        .iter_mut()
        .filter(|objective| objective.id == id)
    {
        if let Some(status) = text("status") {
            objective.status = status;
        }
        if let Some(owner) = text("owner") {
            objective.owner = Some(owner);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn tool(name: &str, args: Value, content: &str) -> AgentEvent {
        AgentEvent {
            tool_name: Some(name.into()),
            tool_args: args.as_object().cloned(),
            ..AgentEvent::new(EventKind::ToolResult, content)
        }
    }

    #[test]
    fn lists_adds_and_updates_objectives() {
        let table = "# OPPLAN: demo\n\n| ID | Phase | Title | Status | Priority | Owner | Blocked |\n|---|\n\
            | OBJ-001 | recon | Scan | pending | 2nd | - | OBJ-009, OBJ-010 |\n| bad | row |\n| OBJ-002 | x | Two | completed | z | me | - |\nend";
        let mut events = vec![tool("list_objectives", json!({}), table)];
        let plan = derive_opplan(&events).expect("plan");
        assert_eq!(
            (plan.engagement.as_str(), plan.objectives.len()),
            ("demo", 2)
        );
        assert_eq!(
            (
                plan.objectives[0].priority,
                plan.objectives[0].owner.as_deref()
            ),
            (2.0, None)
        );
        assert_eq!(
            plan.objectives[0].blocked_by,
            Some(vec!["OBJ-009".into(), "OBJ-010".into()])
        );
        assert_eq!(plan.objectives[1].owner.as_deref(), Some("me"));
        events.push(tool(
            "add_objective",
            json!({ "title": "Three", "priority": 3 }),
            "Added OBJ-003.",
        ));
        events.push(tool("add_objective", json!({ "title": "No ID" }), "Added."));
        events.push(tool(
            "update_objective",
            json!({ "objective_id": "OBJ-001", "status": "blocked" }),
            "",
        ));
        events.push(tool("list_objectives", json!({}), "nothing"));
        let plan = derive_opplan(&events).expect("plan");
        let status: Vec<_> = plan
            .objectives
            .iter()
            .map(|item| (item.id.as_str(), item.status.as_str()))
            .collect();
        assert_eq!(
            status,
            [
                ("OBJ-001", "blocked"),
                ("OBJ-002", "completed"),
                ("OBJ-003", "pending")
            ]
        );
        assert_eq!(derive_opplan(&events[3..]), None);
    }
}
