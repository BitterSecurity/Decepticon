//! Tool calls and their results.

use std::sync::LazyLock;

use serde_json::Value;

use super::diff::{Edit, diff_result};
use crate::components::plan::{parse_todos, todo_list};
use crate::components::{Look, dim, entry, plain, tinted};
use crate::js;
use crate::types::{AgentEvent, Args, Status};
use crate::ui::{BoxNode, Node, Text};
use crate::utils::format::{arg_text, ellipsize, extract_skill_name, short_path, truncate_lines};
use crate::utils::theme::{ERROR, GLYPH_DOT, GLYPH_ELLIPSIS, GLYPH_HOOK, MUTED, SUCCESS};
use crate::utils::untrusted::parse_untrusted_envelope;

const MAX_LINES: usize = 5;
const MAX_LINES_TRANSCRIPT: usize = 50;

static NO_ARGS: LazyLock<Args> = LazyLock::new(Args::new);

/// Shown by the plan panel instead.
const PLAN_TOOLS: [&str; 4] = [
    "add_objective",
    "get_objective",
    "list_objectives",
    "update_objective",
];

fn label(tool: &str) -> Option<&'static str> {
    Some(match tool {
        "read_file" => "Read",
        "write_file" => "Write",
        "edit_file" => "Edit",
        "ls" => "List",
        "glob" => "Glob",
        "grep" => "Grep",
        "execute" => "Execute",
        "write_todos" => "Todos",
        "ask_user_question" => "Ask",
        "complete_engagement_planning" => "Plan complete",
        "load_skill" => "Skill",
        "find_skill" => "Find skill",
        "traverse" => "Traverse skills",
        _ => return None,
    })
}

fn title(name: &str, status: Option<Status>) -> Text {
    let (glyph, color) = match status {
        Some(Status::Error) => ("✗", ERROR),
        _ => (GLYPH_DOT, SUCCESS),
    };
    plain(tinted(format!("{glyph} "), color)).span(plain(name).bold())
}

fn aside(content: String) -> Text {
    tinted(content, MUTED).italic()
}

/// All arguments of a tool without a friendly label.
fn all_args(args: &Args) -> String {
    let shown = args
        .iter()
        .filter(|(_, value)| !value.is_null() && value.as_str() != Some(""));
    let parts: Vec<String> = shown
        .map(|(name, value)| {
            let raw = js::stringify(value);
            if js::len(&raw) > 240 {
                format!("{name}={}{GLYPH_ELLIPSIS}", js::slice(&raw, 0, 237))
            } else {
                format!("{name}={raw}")
            }
        })
        .collect();
    js::slice(&parts.join(", "), 0, 600)
}

fn number_arg(args: &Args, name: &str, default: f64) -> f64 {
    arg_text(args, name).map_or(default, |text| js::to_number(&text))
}

/// The main argument and a note about the others.
fn detail(tool: &str, args: &Args) -> (String, String) {
    let get = |name: &str| arg_text(args, name).unwrap_or_default();
    let none = String::new();
    match tool {
        "read_file" => {
            let offset = number_arg(args, "offset", 0.0);
            let limit = number_arg(args, "limit", 100.0);
            let part = offset > 0.0 || limit != 100.0;
            let (first, last) = (js::number(offset + 1.0), js::number(offset + limit));
            let note = part.then(|| format!(" lines {first}-{last}"));
            (short_path(&get("file_path")).into(), note.unwrap_or(none))
        }
        "load_skill" => {
            let siblings = args.get("include_siblings") == Some(&Value::Bool(true));
            let note = if siblings { " +siblings" } else { "" };
            (get("skill_path"), note.into())
        }
        "write_file" | "edit_file" => (short_path(&get("file_path")).into(), none),
        "ls" => {
            let path = arg_text(args, "path").unwrap_or_else(|| "/".into());
            (short_path(&path).into(), none)
        }
        "glob" => {
            let path = arg_text(args, "path").unwrap_or_else(|| "/".into());
            let note = (path != "/").then(|| format!(" in {}", short_path(&path)));
            (get("pattern"), note.unwrap_or(none))
        }
        "grep" => {
            let filled = |name| Some(get(name)).filter(|text| !text.is_empty());
            let path = filled("path").map(|path| format!(" in {}", short_path(&path)));
            let glob = filled("glob").map(|glob| format!(" [{glob}]"));
            let note = path.unwrap_or_default() + &glob.unwrap_or_default();
            (get("pattern"), note)
        }
        "execute" => (ellipsize(&get("command"), 80), none),
        _ => (none.clone(), none),
    }
}

fn header(tool: &str, args: &Args, status: Option<Status>) -> Text {
    let Some(label) = label(tool) else {
        return title(tool, status).span(aside(format!(" ({})", all_args(args))));
    };
    let (main, note) = detail(tool, args);
    let mut line = title(label, status);
    if !main.is_empty() {
        line = line.span(aside(format!(" ({main})")));
    }
    if !note.is_empty() {
        line = line.span(aside(note));
    }
    line
}

/// The markers around untrusted output are for the model; show a badge.
fn result(node: BoxNode, content: &str, look: &Look) -> BoxNode {
    let max = if look.is_transcript() {
        MAX_LINES_TRANSCRIPT
    } else {
        MAX_LINES
    };
    let envelope = parse_untrusted_envelope(content);
    let badge = envelope.as_ref().map(|envelope| {
        let note = |label: &str, text: &str| match text {
            "" => String::new(),
            text => format!(" · {label}{text}"),
        };
        let origin = note("", &envelope.origin);
        let risk = note("risk=", &envelope.risk);
        tinted(format!("  ⚠ untrusted output{origin}{risk}"), MUTED)
    });
    let body = envelope.map_or_else(|| content.to_owned(), |envelope| envelope.inner);
    let shown = truncate_lines(&body, max);
    let lines = shown.into_iter().enumerate().map(|(index, line)| {
        if index == 0 {
            dim(format!("  {GLYPH_HOOK}  {line}"))
        } else {
            dim(format!("     {line}"))
        }
    });
    let cut = body.split('\n').count() > max;
    node.children(badge)
        .children(lines)
        .children(look.expand_hint().filter(|_| cut))
}

/// What a skill lookup is about.
fn lookup_hint(tool: &str, args: &Args) -> String {
    if tool == "find_skill" {
        let names = ["query", "subdomain", "mitre_id", "tag", "tactic_id"];
        let mut values = names.iter().filter_map(|name| arg_text(args, name));
        return values.next().unwrap_or_default();
    }
    let from = arg_text(args, "from_path").unwrap_or_default();
    let mut parts = from.rsplit('/').skip(1);
    parts.next().map_or_else(|| from.clone(), str::to_owned)
}

/// `None` for calls that another panel shows. `content` is the cleaned text.
pub fn tool_call(event: &AgentEvent, content: &str, look: &Look) -> Option<Node> {
    let args = event.tool_args.as_ref().unwrap_or(&NO_ARGS);
    let tool = event.tool_name.as_deref().unwrap_or_default();
    let status = event.status;
    if let Some(skill) = extract_skill_name(args) {
        let line = title("Skill", None).span(aside(format!(" ({skill})")));
        return Some(entry().child(line).into());
    }
    match tool {
        "find_skill" | "traverse" => {
            let hint = lookup_hint(tool, args);
            let mut line = title(label(tool).unwrap_or_default(), status);
            if !hint.is_empty() {
                line = line.span(aside(format!(" ({hint})")));
            }
            return Some(entry().child(line).into());
        }
        "write_todos" => {
            let todos = parse_todos(args);
            if !todos.is_empty() {
                let node = entry().child(header(tool, args, status));
                return Some(node.child(todo_list(&todos)).into());
            }
        }
        "edit_file" => {
            if let Some(node) = edit(args, status, content, look) {
                return Some(node.into());
            }
        }
        tool if PLAN_TOOLS.contains(&tool) => return None,
        _ => {}
    }
    let node = entry().child(header(tool, args, status));
    Some(result(node, content, look).into())
}

fn edit(args: &Args, status: Option<Status>, content: &str, look: &Look) -> Option<BoxNode> {
    let get = |name| arg_text(args, name).unwrap_or_default();
    let (path, old, new) = (get("file_path"), get("old_string"), get("new_string"));
    if path.is_empty() || (old.is_empty() && new.is_empty()) {
        return None;
    }
    let edit = Edit {
        path: &path,
        old: &old,
        new: &new,
    };
    Some(diff_result(&edit, status, content, look))
}
