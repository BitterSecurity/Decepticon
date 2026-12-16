use std::{collections::HashMap, sync::Arc};

use chrono::Utc;
use quantum_agent::runtime::RunControl;
use quantum_agent::stream::state_json;
use quantum_agent_harness::prelude::{
    Event, Graph, Input, RunOpts, StreamCfg, StreamMode, get_state, invoke, messages,
};
use serde_json::Value;
use tokio::sync::mpsc;

use super::artifact_revision::MAX_REGISTRY_BYTES;
use super::{
    ClaimedWorkRun, Result, SpecialistPhase, WorkCheckpoint, WorkRunEventData, WorkStore,
    WorkStoreError,
};
use crate::artifact::ArtifactRegistry;

const EVENT_QUEUE_CAPACITY: usize = 64;
const MAX_TEXT_BYTES: usize = 16 * 1024;

struct InvocationGuard {
    store: WorkStore,
    claim: ClaimedWorkRun,
    control: Arc<RunControl>,
    writer: Option<tokio::task::JoinHandle<Result<()>>>,
    armed: bool,
}

impl Drop for InvocationGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.control
            .request_cancel("work invocation stopped before completion");
        if let Some(writer) = self.writer.take() {
            writer.abort();
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let store = self.store.clone();
            let claim = self.claim.clone();
            runtime.spawn(async move {
                let _ = store
                    .mark_claim_attention(
                        &claim.intent.work_id,
                        &claim.intent.id,
                        &claim.generation,
                    )
                    .await;
            });
        }
    }
}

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
        opts.stream = StreamCfg::new(&[StreamMode::Values, StreamMode::Tools, StreamMode::Custom])
            .with_subgraphs(true);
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
        let mut guard = InvocationGuard {
            store: self._store.clone(),
            claim: claim.clone(),
            control: control.clone(),
            writer: Some(writer),
            armed: true,
        };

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
        let written = guard
            .writer
            .as_mut()
            .expect("writer belongs to guard")
            .await
            .unwrap_or_else(|error| Err(WorkStoreError::Checkpoint(error.to_string())));
        guard.writer.take();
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
            guard.armed = false;
            return Err(written.err().unwrap_or_else(|| {
                WorkStoreError::Checkpoint(match run {
                    Err(error) => error.to_string(),
                    Ok(()) => "work event queue or projection failed".into(),
                })
            }));
        }
        let saved = get_state(graph, &self.saver, &self.thread_id, None, false)
            .await
            .map_err(|error| WorkStoreError::Checkpoint(error.to_string()))?;
        if saved.checkpoint_id.is_none() || !saved.next.is_empty() {
            return Err(WorkStoreError::Checkpoint(
                "work checkpoint is incomplete".into(),
            ));
        }
        let registry = final_registry(&saved.values_json())?;
        self._store
            .finish_claim_success_with_artifacts(claim, &registry)
            .await?;
        guard.armed = false;
        Ok(())
    }
}

fn final_registry(state: &Value) -> Result<ArtifactRegistry> {
    match state.get("artifact_registry") {
        None | Some(Value::Null) => Ok(ArtifactRegistry::default()),
        Some(Value::String(raw)) if raw.is_empty() => Ok(ArtifactRegistry::default()),
        Some(Value::String(raw)) if raw.len() <= MAX_REGISTRY_BYTES => serde_json::from_str(raw)
            .map_err(|_| WorkStoreError::Checkpoint("invalid artifact registry checkpoint".into())),
        _ => Err(WorkStoreError::Checkpoint(
            "invalid artifact registry checkpoint".into(),
        )),
    }
}

fn project_event(
    event: Event,
    tools: &mut HashMap<String, String>,
    final_reply: &mut Option<String>,
) -> std::result::Result<Option<WorkRunEventData>, ()> {
    if has_interrupt(&event) {
        return Err(());
    }
    match event {
        Event::Sub { event, .. } => match *event {
            Event::Tools(value) => project_event(Event::Tools(value), tools, final_reply),
            Event::Custom(value) => Ok(project_specialist(&value)),
            nested @ Event::Sub { .. } => project_event(nested, tools, final_reply),
            _ => Ok(None),
        },
        Event::Values { state, .. } => project_root_reply(&state_json(&state), final_reply),
        Event::Custom(value) => Ok(project_specialist(&value)),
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

fn project_specialist(value: &Value) -> Option<WorkRunEventData> {
    let phase = match value.get("type").and_then(Value::as_str) {
        Some("subagent_start") => SpecialistPhase::Started,
        Some("subagent_end") => SpecialistPhase::Ended,
        _ => return None,
    };
    let Some(agent) = value.get("agent").and_then(Value::as_str) else {
        return None;
    };
    let Some(session_id) = value.get("session_id").and_then(Value::as_str) else {
        return None;
    };
    if session_id.len() != 12
        || !session_id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return None;
    }
    let roster = crate::roles::builtin_roster();
    if !roster.specs.iter().any(|spec| {
        spec.name == agent
            && spec
                .parent_agents
                .iter()
                .any(|parent| parent == "decepticon")
            && spec
                .bundle
                .as_deref()
                .is_none_or(|bundle| bundle == "standard")
    }) {
        return None;
    }
    Some(WorkRunEventData::Specialist {
        agent: agent.to_owned(),
        session_id: session_id.to_owned(),
        phase,
    })
}

fn has_interrupt(event: &Event) -> bool {
    match event {
        Event::Interrupt(_) => true,
        Event::Values {
            interrupts: Some(interrupts),
            ..
        } => !interrupts.is_empty(),
        Event::Sub { event, .. } => has_interrupt(event),
        _ => false,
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
    use crate::work_store::{WorkRunIntent, WorkRunIntentState};
    use serde_json::json;

    #[test]
    fn final_registry_requires_bounded_checkpoint_encoding() {
        assert!(final_registry(&json!({})).unwrap().artifacts.is_empty());
        let cases: Value =
            serde_json::from_str(include_str!("../../fixtures/artifact_registry_cases.json"))
                .unwrap();
        let raw = serde_json::to_string(&cases["committed_registry"]).unwrap();
        assert_eq!(
            final_registry(&json!({"artifact_registry":raw}))
                .unwrap()
                .artifacts
                .len(),
            1
        );
        assert!(final_registry(&json!({"artifact_registry":{}})).is_err());
        assert!(
            final_registry(&json!({"artifact_registry":"x".repeat(MAX_REGISTRY_BYTES + 1)}))
                .is_err()
        );
    }

    #[test]
    fn specialist_projection_keeps_only_valid_identity_and_phase() {
        let mut tools = HashMap::new();
        let mut reply = None;
        let event = Event::Sub {
            ns: vec!["untrusted-namespace".into()],
            event: Box::new(Event::Sub {
                ns: vec!["also-untrusted".into()],
                event: Box::new(Event::Custom(Arc::new(json!({
                    "type":"subagent_start", "agent":"recon", "session_id":"a1b2c3d4e5f6",
                    "prompt":"secret prompt", "content":"secret tool output"
                })))),
            }),
        };
        let projected = project_event(event, &mut tools, &mut reply)
            .unwrap()
            .unwrap();
        assert_eq!(
            projected,
            WorkRunEventData::Specialist {
                agent: "recon".into(),
                session_id: "a1b2c3d4e5f6".into(),
                phase: SpecialistPhase::Started
            }
        );
        let encoded = serde_json::to_string(&projected).unwrap();
        assert!(!encoded.contains("secret"));
        assert!(!encoded.contains("namespace"));
        let ended = project_event(Event::Custom(Arc::new(json!({
            "type":"subagent_end", "agent":"recon", "session_id":"a1b2c3d4e5f6", "error":"private"
        }))), &mut tools, &mut reply).unwrap().unwrap();
        assert_eq!(
            ended,
            WorkRunEventData::Specialist {
                agent: "recon".into(),
                session_id: "a1b2c3d4e5f6".into(),
                phase: SpecialistPhase::Ended
            }
        );
    }

    #[test]
    fn unexpected_custom_events_do_not_create_specialist_records() {
        let mut tools = HashMap::new();
        let mut reply = None;
        for payload in [
            json!({"type":"subagent_message","agent":"recon","session_id":"a1b2c3d4e5f6","text":"secret"}),
            json!({"type":"subagent_start","agent":"unknown","session_id":"a1b2c3d4e5f6"}),
            json!({"type":"subagent_end","agent":"recon","session_id":"../../outside"}),
            json!({"type":"subagent_start","agent":"recon","session_id":"A1B2C3D4E5F6"}),
        ] {
            assert!(
                project_event(Event::Custom(Arc::new(payload)), &mut tools, &mut reply)
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[test]
    fn graph_interrupt_cannot_be_projected_as_completion() {
        let mut tools = HashMap::new();
        let mut reply = None;
        assert!(project_event(Event::Interrupt(vec![]), &mut tools, &mut reply).is_err());
        assert!(
            project_event(
                Event::Sub {
                    ns: vec!["specialist".into()],
                    event: Box::new(Event::Interrupt(vec![])),
                },
                &mut tools,
                &mut reply,
            )
            .is_err()
        );
        assert!(
            project_event(
                Event::Values {
                    state: vec![],
                    interrupts: Some(vec![Arc::new(json!("pause"))]),
                },
                &mut tools,
                &mut reply,
            )
            .is_err()
        );
        assert!(
            project_event(
                Event::Values {
                    state: vec![],
                    interrupts: Some(vec![]),
                },
                &mut tools,
                &mut reply,
            )
            .is_ok()
        );
    }

    #[tokio::test]
    async fn aborted_started_invocation_marks_exact_generation_for_attention() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("abort-work", "Assess example.test")
            .await
            .unwrap();
        let candidate_id = uuid::Uuid::new_v4().to_string();
        let intent_id = uuid::Uuid::new_v4().to_string();
        let generation = uuid::Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO roe_candidates (id, work_id, version, document, sha256, policy_sha256, created_at, context_turn_sequence) VALUES (?, ?, 1, ?, 'roe', 'policy', '2026-12-16T00:00:00Z', 1)")
            .bind(&candidate_id).bind(work.id.as_str()).bind(b"fixture".as_slice()).execute(&store.pool).await.unwrap();
        sqlx::query("INSERT INTO work_run_intents (id, work_id, client_request_id, candidate_id, roe_sha256, policy_sha256, context_turn_sequence, created_at, state, run_generation, claimed_at) VALUES (?, ?, 'abort-intent', ?, 'roe', 'policy', 1, '2026-12-16T00:00:00Z', 'claimed', ?, '2026-12-16T00:00:00Z')")
            .bind(&intent_id).bind(work.id.as_str()).bind(&candidate_id).bind(&generation).execute(&store.pool).await.unwrap();
        let claim = ClaimedWorkRun {
            intent: WorkRunIntent {
                id: intent_id.clone(),
                work_id: work.id,
                client_request_id: "abort-intent".into(),
                candidate_id,
                roe_sha256: "roe".into(),
                policy_sha256: "policy".into(),
                context_turn_sequence: 1,
                created_at: "2026-12-16T00:00:00Z".into(),
                state: WorkRunIntentState::Claimed,
            },
            generation,
        };
        let (started, ready) = tokio::sync::oneshot::channel();
        let running_store = store.clone();
        let running_claim = claim.clone();
        let task = tokio::spawn(async move {
            assert!(
                running_store
                    .begin_claim_execution(&running_claim)
                    .await
                    .unwrap()
            );
            let _guard = InvocationGuard {
                store: running_store,
                claim: running_claim,
                control: Arc::new(RunControl::default()),
                writer: Some(tokio::spawn(std::future::pending::<Result<()>>())),
                armed: true,
            };
            started.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        ready.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let state: String =
                    sqlx::query_scalar("SELECT state FROM work_run_intents WHERE id = ?")
                        .bind(&intent_id)
                        .fetch_one(&store.pool)
                        .await
                        .unwrap();
                if state == "needs_attention" {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(!store.begin_claim_execution(&claim).await.unwrap());
    }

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
