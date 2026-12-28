//! The pending question of a paused checkpoint.

use serde_json::{Map, Value};

use crate::types::{ActiveQuestion, AskUserOption};

/// The first valid question interrupt; `None` when the state is malformed.
pub fn restored_question(state: &Value) -> Option<ActiveQuestion> {
    let mut interrupts = Vec::new();
    for task in list(state.as_object()?, "tasks")? {
        for interrupt in list(task.as_object()?, "interrupts")? {
            interrupts.push(interrupt.as_object()?.get("value").unwrap_or(&Value::Null));
        }
    }
    interrupts.into_iter().find_map(question)
}

/// A missing list is empty; any other type is invalid.
fn list<'a>(object: &'a Map<String, Value>, name: &str) -> Option<&'a [Value]> {
    object
        .get(name)
        .map_or(Some(&[]), |value| value.as_array().map(Vec::as_slice))
}

fn question(value: &Value) -> Option<ActiveQuestion> {
    let fields = value.as_object()?;
    if fields.get("type")? != "ask_user_question" {
        return None;
    }
    let options = list(fields, "options")?
        .iter()
        .map(option)
        .collect::<Option<Vec<_>>>()?;
    Some(ActiveQuestion {
        source_id: text(fields, "id")?,
        question: fields.get("question")?.as_str()?.into(),
        header: text(fields, "header")?,
        options,
        multi_select: flag(fields, "multi_select")?,
        allow_other: flag(fields, "allow_other")?,
    })
}

fn option(value: &Value) -> Option<AskUserOption> {
    let fields = value.as_object()?;
    Some(AskUserOption {
        label: fields.get("label")?.as_str()?.into(),
        description: text(fields, "description")?,
    })
}

fn text(fields: &Map<String, Value>, name: &str) -> Option<String> {
    fields
        .get(name)
        .map_or(Some(String::new()), |value| value.as_str().map(Into::into))
}

fn flag(fields: &Map<String, Value>, name: &str) -> Option<bool> {
    fields.get(name).map_or(Some(false), Value::as_bool)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn restores_the_first_valid_question() {
        let state = json!({ "tasks": [{}, { "interrupts": [
            { "value": { "type": "other", "id": "x", "question": "No?" } },
            { "value": { "type": "ask_user_question", "id": "q", "question": "Which?", "options": [{ "label": "A" }] } },
        ] }] });
        let question = restored_question(&state).expect("question");
        assert_eq!(
            (question.source_id.as_str(), question.question.as_str()),
            ("q", "Which?")
        );
        assert_eq!(question.options[0].label, "A");
        assert_eq!(restored_question(&json!({ "tasks": 1 })), None);
        assert_eq!(restored_question(&json!({ "values": {} })), None);
    }
}
