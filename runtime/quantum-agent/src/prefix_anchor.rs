//! Append-only replay of dynamic middleware snapshots without mutating earlier messages.

use std::sync::Arc;

use quantum_agent_harness::prelude::{Channel, StateKey, messages};
use serde_json::{Map, Value, json};

pub(crate) fn channel() -> StateKey {
    Channel::BinOp {
        reducer: Arc::new(|current, update| {
            Ok(if update.to_value().is_null() {
                current.clone()
            } else {
                update.clone()
            })
        }),
        init: None,
    }
    .into()
}

fn message_id(message: &Value) -> Option<&str> {
    message
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
}

fn compaction_cutoff(state: &Map<String, Value>, msgs: &[Value]) -> usize {
    let Some(event) = state.get("_summarization_event").filter(|v| !v.is_null()) else {
        return 0;
    };
    if let Some(id) = event
        .get("cutoff_message_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        && let Some(pos) = msgs.iter().position(|msg| message_id(msg) == Some(id))
    {
        return pos;
    }
    event
        .get("cutoff_index")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize
}

fn resolve_slot(msgs: &[Value], anchor: &Value) -> Option<usize> {
    let at = anchor.get("at").and_then(Value::as_u64)? as usize;
    if let Some(after_id) = anchor
        .get("after_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    {
        return msgs
            .iter()
            .position(|msg| message_id(msg) == Some(after_id))
            .map(|pos| pos + 1);
    }
    (at <= msgs.len()).then_some(at)
}

fn anchor_entry(msgs: &[Value], text: String) -> Value {
    let after_id = msgs
        .last()
        .and_then(message_id)
        .map(|id| json!(id))
        .unwrap_or(Value::Null);
    json!({
        "at": msgs.len(),
        "after_id": after_id,
        "text": text,
    })
}

pub(crate) fn fresh_anchor(state: &Map<String, Value>, key: &str, text: String) -> (String, Value) {
    let msgs = state
        .get("messages")
        .map(messages::as_list)
        .unwrap_or_default();
    (key.into(), Value::Array(vec![anchor_entry(&msgs, text)]))
}

pub(crate) fn record_anchor(
    state: &Map<String, Value>,
    key: &str,
    text: String,
) -> Option<(String, Value)> {
    let mut anchors = state
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let msgs = state
        .get("messages")
        .map(messages::as_list)
        .unwrap_or_default();
    let cutoff = compaction_cutoff(state, &msgs);
    let latest_visible = anchors.last().is_some_and(|last| {
        last.get("text").and_then(Value::as_str) == Some(text.as_str())
            && resolve_slot(&msgs, last).is_some_and(|slot| cutoff == 0 || slot > cutoff)
    });
    if latest_visible {
        return None;
    }
    anchors.push(anchor_entry(&msgs, text));
    Some((key.into(), Value::Array(anchors)))
}

pub(crate) fn replay_anchors(
    state: &Map<String, Value>,
    base: &[Value],
    key: &str,
    latest_fallback: Option<&str>,
) -> Vec<Value> {
    let cutoff = compaction_cutoff(state, base);
    let mut placements: Vec<(usize, &str)> = Vec::new();
    if let Some(anchors) = state.get(key).and_then(Value::as_array) {
        for anchor in anchors {
            let Some(text) = anchor
                .get("text")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
            else {
                continue;
            };
            if let Some(slot) = resolve_slot(base, anchor)
                && (cutoff == 0 || slot > cutoff)
            {
                placements.push((slot, text));
            }
        }
    }
    if placements.is_empty()
        && let Some(fallback) = latest_fallback.filter(|t| !t.is_empty())
    {
        placements.push((base.len(), fallback));
    }
    if placements.is_empty() {
        return base.to_vec();
    }
    placements.sort_by_key(|(slot, _)| *slot);
    let mut out = Vec::with_capacity(base.len() + placements.len());
    let mut next_idx = 0usize;
    for (idx, message) in base.iter().enumerate() {
        while next_idx < placements.len() && placements[next_idx].0 == idx {
            out.push(messages::human(placements[next_idx].1, None));
            next_idx += 1;
        }
        out.push(message.clone());
    }
    while next_idx < placements.len() {
        out.push(messages::human(placements[next_idx].1, None));
        next_idx += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replays_after_compaction_and_reanchors_compacted_snapshots() {
        let mut state = Map::new();
        let m0 = messages::human("turn 0", Some("m0"));
        let m1 = messages::ai("reply 0", Some("m1"), &[]);
        let m2 = messages::human("turn 1", Some("m2"));
        let m3 = messages::ai("reply 1", Some("m3"), &[]);

        state.insert("messages".into(), json!([m0.clone()]));
        let (k, v) = record_anchor(&state, "anchors", "snap-1".into()).unwrap();
        state.insert(k, v);
        assert!(record_anchor(&state, "anchors", "snap-1".into()).is_none());

        state.insert(
            "messages".into(),
            json!([m0.clone(), m1.clone(), m2.clone(), m3.clone()]),
        );
        state.insert(
            "_summarization_event".into(),
            json!({"cutoff_index": 2, "cutoff_message_id": "m2"}),
        );

        let base = vec![m0.clone(), m1.clone(), m2.clone(), m3.clone()];
        let fallback_only = replay_anchors(&state, &base, "anchors", Some("snap-1"));
        assert_eq!(fallback_only.len(), 5);
        assert_eq!(messages::content_text(&fallback_only[4]), "snap-1");

        let (k, v) = record_anchor(&state, "anchors", "snap-1".into()).unwrap();
        state.insert(k, v);
        let replayed = replay_anchors(&state, &base, "anchors", Some("snap-1"));
        assert_eq!(replayed.len(), 5);
        assert_eq!(messages::content_text(&replayed[0]), "turn 0");
        assert_eq!(messages::content_text(&replayed[4]), "snap-1");
    }
}
