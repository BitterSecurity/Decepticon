//! Structured, resumable question tool used by Soundwave in Plan mode.

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde_json::{Map, Value, json};

const RECOMMENDED_SUFFIX: &str = " (Recommended)";

fn python_literal_json(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut quote = None;
    while let Some(character) = chars.next() {
        match quote {
            None if character == '\'' => {
                output.push('"');
                quote = Some('\'');
            }
            None if character == '"' => {
                output.push('"');
                quote = Some('"');
            }
            None => output.push(character),
            Some('\'') if character == '\\' => {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    output.push('\'');
                } else {
                    output.push('\\');
                }
            }
            Some('\'') if character == '"' => output.push_str("\\\""),
            Some('\'') if character == '\'' => {
                output.push('"');
                quote = None;
            }
            Some('"') if character == '\\' => {
                output.push('\\');
                if let Some(next) = chars.next() {
                    output.push(next);
                }
            }
            Some('"') if character == '"' => {
                output.push('"');
                quote = None;
            }
            Some(_) => output.push(character),
        }
    }
    output
}

fn options(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::Array(items)) => items.clone(),
        Some(value @ Value::Object(_)) => vec![value.clone()],
        Some(Value::String(source)) => {
            let parsed = serde_json::from_str::<Value>(source)
                .or_else(|_| serde_json::from_str(&python_literal_json(source)))
                .or_else(|_| {
                    let escaped = source.replace("\r\n", "\\n").replace(['\r', '\n'], "\\n");
                    serde_json::from_str(&escaped)
                });
            match parsed.ok() {
                Some(Value::Array(items)) => items,
                Some(Value::Object(item)) => vec![Value::Object(item)],
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

fn normalized_payload(args: &Map<String, Value>, tool_call_id: &str) -> Result<Value, String> {
    let question = args
        .get("question")
        .and_then(Value::as_str)
        .ok_or("question must be a string")?;
    let header = args
        .get("header")
        .and_then(Value::as_str)
        .ok_or("header must be a string")?;
    let choices = options(args.get("options"));
    if choices.len() > 6 {
        return Err("options cannot contain more than six choices".into());
    }
    for choice in &choices {
        let Some(row) = choice.as_object() else {
            return Err("each option must be an object".into());
        };
        if row.len() != 2
            || row.get("label").and_then(Value::as_str).is_none()
            || row.get("description").and_then(Value::as_str).is_none()
        {
            return Err("each option needs only string label and description fields".into());
        }
    }
    let multi_select = args
        .get("multi_select")
        .map(Value::as_bool)
        .unwrap_or(Some(false))
        .ok_or("multi_select must be a boolean")?;
    let allow_other = args
        .get("allow_other")
        .map(Value::as_bool)
        .unwrap_or(Some(true))
        .ok_or("allow_other must be a boolean")?;
    Ok(json!({
        "type":"ask_user_question",
        "agent":"soundwave",
        "id":tool_call_id,
        "question":question,
        "header":header.chars().take(60).collect::<String>(),
        "options":choices,
        "multi_select":multi_select,
        "allow_other":allow_other,
    }))
}

fn strip_recommended(answer: Value) -> Value {
    fn strip(value: Value) -> Value {
        match value {
            Value::String(text) => Value::String(
                text.strip_suffix(RECOMMENDED_SUFFIX)
                    .unwrap_or(&text)
                    .to_owned(),
            ),
            other => other,
        }
    }
    match answer {
        Value::Array(values) => Value::Array(values.into_iter().map(strip).collect()),
        other => strip(other),
    }
}

pub fn tool() -> ToolRef {
    tool_fn(
        "ask_user_question",
        "Ask the operator one structured Plan-mode question and wait for their answer.",
        json!({
            "type":"object",
            "properties":{
                "question":{"type":"string"},
                "header":{"type":"string","description":"Short picker label, truncated to 60 characters"},
                "options":{"description":"Prefer 0–6 objects with label and description. Local-model JSON or Python-literal strings are accepted.","anyOf":[
                    {"type":"array","maxItems":6,"items":{
                        "type":"object","additionalProperties":false,
                        "properties":{"label":{"type":"string"},"description":{"type":"string"}},
                        "required":["label","description"]
                    }},
                    {"type":"string"},{"type":"object"},{"type":"null"},{"type":"boolean"},{"type":"number"}
                ]},
                "multi_select":{"type":"boolean","default":false},
                "allow_other":{"type":"boolean","default":true}
            },
            "required":["question","header"]
        }),
        |args, runtime| async move {
            let payload = normalized_payload(&args, &runtime.tool_call_id)
                .map_err(|message| Fail::Py("ValueError", message))?;
            runtime.ctx.write(payload.clone());
            let answer = runtime.ctx.interrupt(payload)?;
            let answer = answer.as_ref().clone();
            Ok::<_, Fail>(strip_recommended(answer))
        },
    )
    .into_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantum_agent_harness::agents::{AgentOpts, create_quantum_agent};
    use quantum_agent_harness::prelude::{
        GenericFakeChatModel, Input, RunOpts, Saver, invoke_v2, messages,
    };
    use serde::Deserialize;
    use std::sync::Arc;

    #[derive(Deserialize)]
    struct Case {
        name: String,
        args: Value,
        answer: Value,
        expected_payload: Value,
        expected_answer: Value,
    }

    #[test]
    fn python_recorded_questions_match() {
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../../fixtures/ask_user_cases.json"))
                .expect("Python question cases");
        assert_eq!(cases.len(), 8);
        for case in cases {
            assert_eq!(
                normalized_payload(case.args.as_object().expect("question object"), "ask-1")
                    .expect("valid question"),
                case.expected_payload,
                "{} payload",
                case.name
            );
            assert_eq!(
                strip_recommended(case.answer),
                case.expected_answer,
                "{} answer",
                case.name
            );
        }
    }

    #[test]
    fn invalid_options_fail_before_interrupt() {
        let args = json!({"question":"Pick","header":"Pick","options":[
            {"label":"A","description":"Valid"},
            {"label":"B","description":"Valid"},
            {"label":"C","description":"Valid"},
            {"label":"D","description":"Valid"},
            {"label":"E","description":"Valid"},
            {"label":"F","description":"Valid"},
            {"label":"G","description":"Valid"}
        ]});
        assert!(normalized_payload(args.as_object().unwrap(), "ask-1").is_err());
        let extra = json!({"question":"Pick","header":"Pick","options":[{
            "label":"A","description":"Valid","value":"unexpected"
        }]});
        assert!(normalized_payload(extra.as_object().unwrap(), "ask-1").is_err());
    }

    #[tokio::test]
    async fn question_interrupts_and_resumes_with_clean_answer() {
        let graph = Arc::new(
            create_quantum_agent(
                Arc::new(GenericFakeChatModel::new([
                    messages::ai(
                        "",
                        None,
                        &[messages::ToolCall::new(
                            "ask_user_question",
                            json!({
                                "question":"Choose the engagement mode",
                                "header":"Mode",
                                "options":"[{\"label\":\"Internal (Recommended)\",\"description\":\"Internal only\"}]"
                            }),
                            "ask-1",
                        )],
                    ),
                    json!("Mode received."),
                ])),
                AgentOpts {
                    tools: vec![tool()],
                    ..Default::default()
                },
            )
            .expect("question graph"),
        );
        let saver = Saver::memory();
        let paused = invoke_v2(
            &graph,
            &saver,
            "soundwave-question",
            Input::Value(json!({"messages":[{"role":"user","content":"Plan the engagement"}]})),
            &RunOpts::default(),
        )
        .await
        .expect("question interrupts");
        assert_eq!(paused.typed_interrupts().len(), 1);
        assert_eq!(
            paused.typed_interrupts()[0].value["type"],
            "ask_user_question"
        );
        assert_eq!(paused.typed_interrupts()[0].value["id"], "ask-1");
        assert_eq!(
            paused.typed_interrupts()[0].value["options"][0]["label"],
            "Internal (Recommended)"
        );
        let resumed = invoke_v2(
            &graph,
            &saver,
            "soundwave-question",
            Input::Resume(json!("Internal (Recommended)")),
            &RunOpts::default(),
        )
        .await
        .expect("question resumes");
        assert!(resumed.typed_interrupts().is_empty());
        let response = resumed.value["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("ask-1"))
            .expect("question tool reply");
        assert_eq!(messages::content_text(response), "Internal");
    }
}
