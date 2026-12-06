//! Policy-only compatibility pins for OPPLAN checkpoints without stage bindings.

use serde_json::{Map, Value};

use super::{WorkflowSnapshot, parse_workflow};

const PRECEDENCE: &str = include_str!("../../assets/workflows/compatibility/LEGACY.md");

fn wrap_plain_description(yaml: &str, description: &str) -> String {
    let original = format!("description: {description}\n");
    if !yaml.contains(&original)
        || description.split_whitespace().collect::<Vec<_>>().join(" ") != description
    {
        return yaml.into();
    }
    let mut lines = Vec::new();
    let mut current = String::from("description:");
    for word in description.split_whitespace() {
        // PyYAML's plain-scalar emitter wraps before the next word after
        // the current line exceeds its default width of 80 columns.
        if current.chars().count() > 80 {
            lines.push(current);
            current = "  ".into();
        }
        if current != "  " {
            current.push(' ');
        }
        current.push_str(word);
    }
    lines.push(current);
    yaml.replacen(&original, &format!("{}\n", lines.join("\n")), 1)
}

pub fn unbound_checkpoint(state: &Map<String, Value>) -> bool {
    let Some(objectives) = state.get("objectives").and_then(Value::as_array) else {
        return false;
    };
    if objectives.is_empty() {
        return false;
    }
    let bindings_empty = state
        .get("workflow_task_bindings")
        .and_then(Value::as_object)
        .is_none_or(Map::is_empty);
    bindings_empty
        && objectives
            .iter()
            .all(|row| row.get("workflow_stage").is_none_or(Value::is_null))
}

pub fn legacy_snapshot(selected: &WorkflowSnapshot) -> Result<WorkflowSnapshot, String> {
    let document = selected.validate()?;
    let mut metadata = document.metadata;
    metadata.version.push_str("-legacy");
    metadata.stages.clear();
    metadata.search_goal = None;
    let yaml = serde_yaml::to_string(&metadata).map_err(|error| error.to_string())?;
    let yaml = wrap_plain_description(&yaml, &metadata.description);
    let yaml = yaml.strip_prefix("---\n").unwrap_or(&yaml);
    let mut sections = vec![format!("## Common\n{PRECEDENCE}\n{}", document.common)];
    sections.extend(
        document
            .agents
            .iter()
            .map(|(role, text)| format!("## Agent: {role}\n{text}")),
    );
    let source = format!("---\n{yaml}---\n{}", sections.join("\n\n"));
    parse_workflow(&source)?;
    WorkflowSnapshot::from_source(source)
}

#[cfg(test)]
mod tests;
