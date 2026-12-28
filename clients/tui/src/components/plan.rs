//! Objectives and todo lists.

use serde_json::Value;

use super::{dim, entry, plain, tinted};
use crate::hooks::opplan::{Objective, Opplan};
use crate::js;
use crate::types::Args;
use crate::ui::{BoxNode, column, text};
use crate::utils::theme::{
    GLYPH_DOT, GLYPH_ELLIPSIS, GLYPH_HOOK, INFO, MUTED, SUCCESS, TEXT, status_icon, todo_icon,
};

const MAX_VISIBLE: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Todo {
    pub content: String,
    pub status: String,
}

/// The entries of a `write_todos` call.
pub fn parse_todos(args: &Args) -> Vec<Todo> {
    let items = args.get("todos").and_then(Value::as_array);
    let entries = items.into_iter().flatten().filter_map(Value::as_object);
    entries
        .filter(|entry| entry.contains_key("content"))
        .map(|entry| {
            let get = |name: &str| entry.get(name).filter(|value| !value.is_null());
            Todo {
                content: get("content").map(js::string).unwrap_or_default(),
                status: get("status").map_or_else(|| "pending".into(), js::string),
            }
        })
        .collect()
}

pub fn todo_list(todos: &[Todo]) -> BoxNode {
    let pending = ("\u{2610}", MUTED);
    column().children(todos.iter().map(|todo| {
        let (icon, color) = todo_icon(&todo.status).unwrap_or(pending);
        let done = todo.status == "completed";
        plain("  ").span(tinted(icon, color)).span(tinted(
            format!(" {}", todo.content),
            if done { MUTED } else { TEXT },
        ))
    }))
}

fn prefix(index: usize) -> String {
    if index == 0 {
        format!("  {GLYPH_HOOK}  ")
    } else {
        "     ".into()
    }
}

fn icon(objective: &Objective) -> crate::ui::Text {
    let (icon, color) = status_icon(&objective.status).unwrap_or(("\u{25FB}", MUTED));
    tinted(icon, color)
}

fn summary(objectives: &[Objective]) -> String {
    let count = |status: &str| {
        objectives
            .iter()
            .filter(|item| item.status == status)
            .count()
    };
    let (done, active, blocked) = (count("completed"), count("in-progress"), count("blocked"));
    let pending = objectives.len() - done - active - blocked;
    [
        (done, "completed"),
        (active, "active"),
        (blocked, "blocked"),
        (pending, "pending"),
    ]
    .iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, label)| format!("{count} {label}"))
    .collect::<Vec<_>>()
    .join(", ")
}

/// The current plan; `None` without objectives.
pub fn opplan_status(plan: &Opplan) -> Option<BoxNode> {
    let objectives = &plan.objectives;
    if objectives.is_empty() {
        return None;
    }
    let all_done = objectives.iter().all(|item| item.status == "completed");
    let color = if all_done { SUCCESS } else { INFO };
    let header = plain(tinted(format!("{GLYPH_DOT} "), color))
        .span(plain(super::count(objectives.len(), "objective")))
        .span(dim(format!(" ({})", summary(objectives))));
    let shown = objectives.iter().take(MAX_VISIBLE).enumerate();
    let lines = shown.map(|(index, objective)| {
        let done = objective.status == "completed";
        let title = plain(format!(" {}", objective.title))
            .when(objective.status == "in-progress", |text| text.bold())
            .when(done, |text| text.strikethrough())
            .when(done || objective.status == "blocked", |text| text.dim());
        plain(dim(prefix(index))).span(icon(objective)).span(title)
    });
    let hidden = objectives.len().saturating_sub(MAX_VISIBLE);
    let more = dim(format!("     {GLYPH_ELLIPSIS} +\u{200A}{hidden} more"));
    Some(
        entry()
            .child(header)
            .children(lines)
            .children((hidden > 0).then_some(more)),
    )
}

/// Every objective on a line of its own.
pub fn objective_list(objectives: &[Objective]) -> BoxNode {
    let lines = objectives.iter().enumerate().map(|(index, objective)| {
        let done = objective.status == "completed";
        let color = if done { MUTED } else { TEXT };
        plain(prefix(index))
            .span(icon(objective))
            .span(text(format!(" {}", objective.title)).color(color))
    });
    column().children(lines)
}
