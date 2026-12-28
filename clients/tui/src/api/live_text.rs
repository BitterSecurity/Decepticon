//! Live assistant text assembled from the "messages" stream mode.

use std::collections::HashSet;

use indexmap::IndexMap;
use serde_json::Value;

#[derive(Default)]
pub struct LiveMessageText {
    pending: IndexMap<String, String>,
    finalized: HashSet<String>,
}

struct Message<'a> {
    id: Option<&'a str>,
    kind: &'a str,
    text: String,
}

impl LiveMessageText {
    pub fn text(&self) -> String {
        let parts: Vec<&str> = self
            .pending
            .values()
            .map(String::as_str)
            .filter(|text| !text.is_empty())
            .collect();
        parts.join("\n\n")
    }

    /// The updated text, or `None` when the event is not a valid message event.
    pub fn update(&mut self, event: &str, data: &Value) -> Option<String> {
        let append = event == "messages";
        let messages = match event {
            // `[chunk, metadata]`: exactly one delta.
            "messages" => match data.as_array()?.as_slice() {
                [chunk, _] => vec![parse(chunk)?],
                _ => return None,
            },
            "messages/partial" | "messages/complete" => data
                .as_array()?
                .iter()
                .map(parse)
                .collect::<Option<Vec<_>>>()?,
            _ => return None,
        };
        for message in messages {
            self.apply(&message, append);
        }
        Some(self.text())
    }

    fn apply(&mut self, message: &Message<'_>, append: bool) {
        if message.kind != "ai" && message.kind != "AIMessageChunk" {
            return;
        }
        let id = message.id.unwrap_or_default();
        if self.finalized.contains(id) {
            return;
        }
        let entry = self.pending.entry(id.into()).or_default();
        if !append {
            entry.clear();
        }
        entry.push_str(&message.text);
    }

    /// Drop messages that arrived in a full state snapshot.
    pub fn finalize(&mut self, messages: &[Value]) -> String {
        for message in messages.iter().filter(|message| message["type"] == "ai") {
            let id = message["id"].as_str().unwrap_or_default();
            self.pending.shift_remove(id);
            if !id.is_empty() {
                self.finalized.insert(id.into());
            }
        }
        self.text()
    }
}

/// Validate like the original schema: any malformed member rejects the event.
fn parse(value: &Value) -> Option<Message<'_>> {
    let object = value.as_object()?;
    let id = object
        .get("id")
        .map(|id| id.as_str().ok_or(()))
        .transpose()
        .ok()?;
    let text = match object.get("content") {
        None => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks.iter().map(block_text).collect::<Option<String>>()?,
        Some(_) => return None,
    };
    Some(Message {
        id,
        kind: object.get("type")?.as_str()?,
        text,
    })
}

fn block_text(block: &Value) -> Option<String> {
    match block {
        Value::String(text) => Some(text.clone()),
        Value::Object(fields) => match fields.get("text") {
            None => Some(String::new()),
            Some(text) => text.as_str().map(Into::into),
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn appends_tuple_deltas_and_replaces_snapshots() {
        let mut live = LiveMessageText::default();
        let chunk =
            |text: &str| json!([{"type": "AIMessageChunk", "id": "a", "content": text}, {}]);
        assert_eq!(
            live.update("messages", &chunk("Hel")).as_deref(),
            Some("Hel")
        );
        assert_eq!(
            live.update("messages", &chunk("lo")).as_deref(),
            Some("Hello")
        );
        let snapshot =
            json!([{"type": "ai", "id": "b", "content": [{"text": "By"}, "e", {"type": "x"}]}]);
        assert_eq!(
            live.update("messages/partial", &snapshot).as_deref(),
            Some("Hello\n\nBye")
        );
        assert_eq!(live.finalize(&[json!({"type": "ai", "id": "a"})]), "Bye");
        assert_eq!(
            live.update("messages", &chunk("late")).as_deref(),
            Some("Bye")
        );
    }

    #[test]
    fn rejects_malformed_events() {
        let mut live = LiveMessageText::default();
        assert_eq!(
            live.update("messages|child", &json!([{"type": "ai"}, {}])),
            None
        );
        assert_eq!(live.update("messages", &json!([{"type": "ai"}])), None);
        assert_eq!(
            live.update("messages/partial", &json!([{"type": "ai", "content": 1}])),
            None
        );
        assert_eq!(
            live.update("messages/partial", &json!([{"type": "tool"}]))
                .as_deref(),
            Some("")
        );
    }
}
