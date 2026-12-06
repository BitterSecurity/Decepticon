//! Candidate ranking for the vulnerability research scanner.

use indexmap::IndexMap;
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde_json::{Value, json};

type HitKey = (String, i64, String);

fn shard_blobs(raw: &str) -> Vec<Value> {
    if let Ok(value) = serde_json::from_str::<Value>(raw) {
        return match value {
            Value::Object(_) => vec![value],
            Value::Array(items) => items.into_iter().filter(Value::is_object).collect(),
            _ => Vec::new(),
        };
    }

    // The legacy scanner also accepts adjacent JSON objects. Track strings so
    // braces in a hit snippet do not split an otherwise valid shard.
    let mut blobs = Vec::new();
    let mut depth = 0;
    let mut start = None;
    let mut in_string = false;
    let mut escaped = false;
    for (index, ch) in raw.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' if depth > 0 => in_string = true,
            '{' => {
                if depth == 0 {
                    start = Some(index);
                }
                depth += 1;
            }
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0
                    && let Some(begin) = start.take()
                    && let Ok(value @ Value::Object(_)) =
                        serde_json::from_str::<Value>(&raw[begin..index + 1])
                {
                    blobs.push(value);
                }
            }
            _ => {}
        }
    }
    blobs
}

fn line_number(hit: &Value) -> i64 {
    match hit.get("line") {
        Some(Value::Number(value)) => value
            .as_i64()
            .or_else(|| value.as_f64().map(|line| line as i64))
            .unwrap_or(0),
        Some(Value::String(value)) => value.trim().parse::<i64>().unwrap_or(0),
        Some(Value::Bool(value)) => i64::from(*value),
        _ => 0,
    }
}

fn hit_key(hit: &Value) -> HitKey {
    (
        hit.get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        line_number(hit),
        hit.get("sink_kind")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    )
}

fn score(hit: &Value) -> f64 {
    hit.get("score").and_then(Value::as_f64).unwrap_or(0.0)
}

/// Merge scanner shard outputs without reading target files or writing the graph.
pub fn rank_candidates(shard_results: &str, top_k: i64) -> Value {
    let mut total_hits = 0;
    let mut hits: IndexMap<HitKey, Value> = IndexMap::new();
    for blob in shard_blobs(shard_results.trim()) {
        let Some(shard_hits) = blob.get("hits").and_then(Value::as_array) else {
            continue;
        };
        for hit in shard_hits {
            total_hits += 1;
            let key = hit_key(hit);
            match hits.entry(key) {
                indexmap::map::Entry::Occupied(mut entry) if score(hit) > score(entry.get()) => {
                    entry.insert(hit.clone());
                }
                indexmap::map::Entry::Vacant(entry) => {
                    entry.insert(hit.clone());
                }
                _ => {}
            }
        }
    }
    let unique_hits = hits.len();
    let mut candidates: Vec<_> = hits.into_values().collect();
    candidates.sort_by(|left, right| {
        score(right)
            .partial_cmp(&score(left))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    candidates.truncate(top_k.max(0) as usize);
    json!({
        "total_hits": total_hits,
        "unique_hits": unique_hits,
        "candidates": candidates,
    })
}

/// Available to the future plugin scanner graph. No live role registers it yet.
pub fn tool() -> ToolRef {
    tool_fn(
        "rank_candidates",
        "Merge scanner shard results, deduplicate hits, and return the highest-scored candidates.",
        json!({
            "type": "object",
            "properties": {
                "shard_results": {"type": "string"},
                "top_k": {"type": "integer", "default": 50}
            },
            "required": ["shard_results"]
        }),
        |args, _runtime| async move {
            let raw = args
                .get("shard_results")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let top_k = args.get("top_k").and_then(Value::as_i64).unwrap_or(50);
            Ok::<_, Fail>(Value::String(rank_candidates(raw, top_k).to_string()))
        },
    )
    .into_ref()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };

    use super::*;
    use crate::{AgentBuild, build_agent};

    #[test]
    fn merges_legacy_input_shapes_and_preserves_stable_order() {
        let first = json!({"hits":[
            {"path":"a.py","line":3,"sink_kind":"sql","score":0.5,"extra":{"source":"first"}},
            {"path":"b.py","line":5,"sink_kind":"xss","score":0.8,"extra":"tie"}
        ]});
        let second = json!({"hits":[
            {"path":"a.py","line":"3","sink_kind":"sql","score":0.9,"extra":{"source":"replacement"}},
            {"path":"c.py","line":7,"sink_kind":"os_exec","score":0.8,"snippet":"x = {\"y\": 1}"}
        ]});
        let expected = json!({
            "total_hits": 4,
            "unique_hits": 3,
            "candidates": [second["hits"][0], first["hits"][1], second["hits"][1]]
        });
        for input in [
            json!([first, second]).to_string(),
            format!("{}\n{}", first, second),
            format!("{first}{second}"),
        ] {
            assert_eq!(rank_candidates(&input, 50), expected);
            assert_eq!(
                rank_candidates(&input, 1)["candidates"],
                json!([second["hits"][0]])
            );
            assert_eq!(rank_candidates(&input, -1)["candidates"], json!([]));
        }
        assert_eq!(rank_candidates(&first.to_string(), 50)["total_hits"], 2);
        let invalid_lines = json!({"hits":[
            {"path":"bad.py","line":"unknown","sink_kind":"sql","score":0.1},
            {"path":"bad.py","line":0,"sink_kind":"sql","score":0.7}
        ]});
        assert_eq!(
            rank_candidates(&invalid_lines.to_string(), 50)["unique_hits"],
            1
        );
        assert_eq!(
            rank_candidates(&invalid_lines.to_string(), 50)["candidates"][0]["score"],
            0.7
        );
        assert_eq!(
            rank_candidates("invalid", 50),
            json!({"total_hits":0,"unique_hits":0,"candidates":[]})
        );
    }

    #[tokio::test]
    async fn quantum_agent_invokes_ranker_and_returns_legacy_json_envelope() {
        let shards = json!({"hits":[
            {"path":"/workspace/target/api/a.py","line":9,"sink_kind":"sql","score":0.8,"source_hits":["http_param"],"snippet":"query(request.args)"},
            {"path":"/workspace/target/api/a.py","line":9,"sink_kind":"sql","score":0.9,"source_hits":["http_param"],"snippet":"query(request.args)","note":"kept"}
        ]});
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "rank_candidates",
                        json!({"shard_results":shards.to_string()}),
                        "rank-1",
                    )],
                ),
                json!("Ranked."),
            ])),
            role: "scanner".into(),
            system_prompt: "Rank candidates.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: vec![tool()],
            model_info: ModelInfo::default(),
            step_budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .unwrap();
        let state = Arc::new(graph)
            .invoke(json!({"messages":[{"role":"user","content":"Rank candidates"}]}))
            .await
            .unwrap()
            .value;
        let reply = state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("rank-1"))
            .unwrap();
        let text = messages::content_text(reply);
        let (wrapper, body) = text.split_once('\n').unwrap();
        assert!(wrapper.starts_with("<UNTRUSTED_TOOL_OUTPUT origin=\"rank_candidates\""));
        let body = body.strip_suffix("\n</UNTRUSTED_TOOL_OUTPUT>").unwrap();
        let output: Value = serde_json::from_str(body).unwrap();
        assert_eq!(output["total_hits"], 2);
        assert_eq!(output["unique_hits"], 1);
        assert_eq!(output["candidates"][0]["score"], 0.9);
        assert_eq!(output["candidates"][0]["note"], "kept");
    }
}
