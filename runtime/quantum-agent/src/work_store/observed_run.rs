use std::{collections::HashMap, sync::Arc};

use chrono::Utc;
use quantum_agent::runtime::RunControl;
use quantum_agent::stream::state_json;
use quantum_agent_harness::prelude::{
    Event, Graph, Input, RunOpts, StreamCfg, StreamMode, invoke, messages,
};
use serde_json::Value;
use tokio::sync::mpsc;

use super::{Result, WorkCheckpoint, WorkRunEventData, WorkStoreError};

const EVENT_QUEUE_CAPACITY: usize = 64;
const MAX_TEXT_BYTES: usize = 16 * 1024;

impl WorkCheckpoint {
    pub(crate) async fn invoke_observed(
        &self,
        graph: &Arc<Graph>,
        input: Input,
        mut opts: RunOpts,
        control: Arc<RunControl>,
    ) -> Result<()> {
        let claim = &self.claim;
        if self
            ._store
            .claimed_run_at(
                &claim.intent.work_id,
                &claim.intent.id,
                &claim.generation,
                Utc::now(),
            )
            .await?
            != *claim
        {
            return Err(WorkStoreError::NeedsAttention);
        }

        if control.cancel_requested() || opts.control.is_some() {
            return Err(WorkStoreError::InvalidInput(
                "run control must be fresh and owned by this invocation",
            ));
        }
        if !self._store.begin_claim_execution(claim).await? {
            return Err(WorkStoreError::RequestConflict);
        }
        opts.control = Some(control.clone());
        opts.stream = StreamCfg::new(&[StreamMode::Values, StreamMode::Tools]).with_subgraphs(true);
        let (sender, mut receiver) = mpsc::channel(EVENT_QUEUE_CAPACITY);
        let store = self._store.clone();
        let writer_claim = claim.clone();
        let writer_control = control.clone();
        let writer = tokio::spawn(async move {
            while let Some(data) = receiver.recv().await {
                if store
                    .claimed_run_at(
                        &writer_claim.intent.work_id,
                        &writer_claim.intent.id,
                        &writer_claim.generation,
                        Utc::now(),
                    )
                    .await
                    .ok()
                    .as_ref()
                    != Some(&writer_claim)
                {
                    writer_control.request_cancel("work run admission changed");
                    return Err(WorkStoreError::NeedsAttention);
                }
                if let Err(error) = store.append_run_event(&writer_claim, &data).await {
                    writer_control.request_cancel("work event persistence failed");
                    return Err(error);
                }
            }
            Ok::<(), WorkStoreError>(())
        });

        let mut tools = HashMap::new();
        let mut final_reply = None;
        let mut callback_failed = false;
        let run = invoke(
            graph,
            &self.saver,
            &self.thread_id,
            input,
            &opts,
            &mut |event| {
                if callback_failed {
                    return;
                }
                match project_event(event, &mut tools, &mut final_reply) {
                    Ok(Some(data)) => {
                        if sender.try_send(data).is_err() {
                            callback_failed = true;
                            control.request_cancel("work event queue is unavailable");
                        }
                    }
                    Ok(None) => {}
                    Err(()) => {
                        callback_failed = true;
                        control.request_cancel("work event projection failed");
                    }
                }
            },
        )
        .await;

        if run.is_ok() && !callback_failed {
            if let Some(text) = final_reply {
                if sender
                    .send(WorkRunEventData::Assistant {
                        role: "decepticon".into(),
                        text,
                    })
                    .await
                    .is_err()
                {
                    callback_failed = true;
                }
            }
        }
        drop(sender);
        let written = writer
            .await
            .unwrap_or_else(|error| Err(WorkStoreError::Checkpoint(error.to_string())));
        let current = self
            ._store
            .claimed_run_at(
                &claim.intent.work_id,
                &claim.intent.id,
                &claim.generation,
                Utc::now(),
            )
            .await
            .ok()
            .as_ref()
            == Some(claim);
        if run.is_err()
            || callback_failed
            || written.is_err()
            || control.cancel_requested()
            || !current
        {
            self._store
                .mark_claim_attention(&claim.intent.work_id, &claim.intent.id, &claim.generation)
                .await?;
            return Err(written.err().unwrap_or_else(|| {
                WorkStoreError::Checkpoint(match run {
                    Err(error) => error.to_string(),
                    Ok(()) => "work event queue or projection failed".into(),
                })
            }));
        }
        Ok(())
    }
}

fn project_event(
    event: Event,
    tools: &mut HashMap<String, String>,
    final_reply: &mut Option<String>,
) -> std::result::Result<Option<WorkRunEventData>, ()> {
    match event {
        Event::Sub { event, .. } => match *event {
            Event::Tools(value) => project_event(Event::Tools(value), tools, final_reply),
            _ => Ok(None),
        },
        Event::Values { state, .. } => project_root_reply(&state_json(&state), final_reply),
        Event::Tools(value) => {
            let Some(id) = value.get("tool_call_id").and_then(Value::as_str) else {
                return Ok(None);
            };
            match value.get("event").and_then(Value::as_str) {
                Some("tool-started") => {
                    let Some(name) = value.get("tool_name").and_then(Value::as_str) else {
                        return Ok(None);
                    };
                    if !valid_tool_name(name) || id.len() > 128 {
                        return Err(());
                    }
                    if !tools.contains_key(id) && tools.len() >= EVENT_QUEUE_CAPACITY {
                        return Err(());
                    }
                    tools.insert(id.to_string(), name.to_string());
                    Ok(Some(progress(format!("{name} started"))))
                }
                Some("tool-finished") | Some("tool-error") => {
                    let Some(name) = tools.remove(id) else {
                        return Ok(None);
                    };
                    let state = if value["event"] == "tool-error" {
                        "failed"
                    } else {
                        "finished"
                    };
                    Ok(Some(progress(format!("{name} {state}"))))
                }
                _ => Ok(None),
            }
        }
        _ => Ok(None),
    }
}

fn project_root_reply(
    value: &Value,
    final_reply: &mut Option<String>,
) -> std::result::Result<Option<WorkRunEventData>, ()> {
    *final_reply = None;
    if let Some(message) = value
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| messages.last())
    {
        let assistant = message.get("role").and_then(Value::as_str) == Some("assistant")
            || message.get("type").and_then(Value::as_str) == Some("ai");
        if assistant
            && message
                .get("content")
                .is_some_and(|content| content.is_string() || content.is_array())
        {
            let text = messages::content_text(message);
            if text.len() > MAX_TEXT_BYTES {
                return Err(());
            }
            *final_reply = Some(text);
        }
    }
    Ok(None)
}

fn valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn progress(summary: String) -> WorkRunEventData {
    WorkRunEventData::Progress {
        role: "decepticon".into(),
        summary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn root_reply_uses_only_latest_state_and_array_text() {
        let mut reply = None;
        project_root_reply(&json!({"messages":[{"type":"ai","content":[{"type":"text","text":"final "}, {"text":"answer"}]}]}), &mut reply).unwrap();
        assert_eq!(reply.as_deref(), Some("final answer"));
        project_root_reply(
            &json!({"messages":[{"type":"tool","content":"tool output"}]}),
            &mut reply,
        )
        .unwrap();
        assert!(reply.is_none());
    }

    #[test]
    fn tool_projection_never_copies_input_or_output() {
        let mut tools = HashMap::new();
        let mut reply = None;
        let start = project_event(
            Event::Tools(Box::new(json!({"event":"tool-started","tool_call_id":"one","tool_name":"shell_tool","input":{"secret":"do-not-copy"}}))),
            &mut tools,
            &mut reply,
        )
        .unwrap()
        .unwrap();
        assert_eq!(start, progress("shell_tool started".into()));
        let finish = project_event(
            Event::Tools(Box::new(
                json!({"event":"tool-finished","tool_call_id":"one","output":"do-not-copy"}),
            )),
            &mut tools,
            &mut reply,
        )
        .unwrap()
        .unwrap();
        assert_eq!(finish, progress("shell_tool finished".into()));
        assert!(
            !serde_json::to_string(&[start, finish])
                .unwrap()
                .contains("do-not-copy")
        );
    }

    #[test]
    fn unsafe_tool_name_fails_projection() {
        let mut tools = HashMap::new();
        let mut reply = None;
        assert!(
            project_event(
                Event::Tools(Box::new(
                    json!({"event":"tool-started","tool_call_id":"one","tool_name":"token=secret"})
                )),
                &mut tools,
                &mut reply,
            )
            .is_err()
        );
    }
}
