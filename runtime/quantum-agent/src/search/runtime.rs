use std::borrow::Cow;
use std::num::NonZeroU64;
use std::sync::Arc;

use chrono::{SecondsFormat, Utc};
use indexmap::IndexMap;
use quantum_agent_harness::agents::{
    Fut, HookOut, Middleware, ModelCall, ModelResult, Next, content_blocks, system_message,
};
use quantum_agent_harness::prelude::BackendRef;
use quantum_agent_harness::prelude::{
    CVal, Channel, Fail, NodeCtx, StateKey, ToolRef, messages, tool_fn,
};
use quantum_agent_harness::quantum_agent_llm::tool::ToolOutput;
use quantum_agent_harness::quantum_agent_llm::tool_node::{
    ToolCallRequest, ToolCallWrapper, ToolExecute,
};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{SearchEvents, SearchSession, merge_search_events};
use super::{artifact_tools, specialist_return};
use crate::artifact::{ArtifactRegistry, get_artifact};
use crate::workflow::{WorkflowCatalog, WorkflowSelection, WorkflowSnapshot};

pub struct SearchCheckpointMiddleware {
    backend: BackendRef,
    publisher: Option<artifact_tools::SnapshotPublisherRef>,
}

impl SearchCheckpointMiddleware {
    pub fn new(
        backend: BackendRef,
        publisher: Option<artifact_tools::SnapshotPublisherRef>,
    ) -> Self {
        Self { backend, publisher }
    }
}

pub(super) const PROTECTED: [&str; 8] = [
    "artifact_registry",
    "search_state",
    "search_turn_active",
    "search_receipt",
    "search_last_review",
    "search_task_events",
    "search_recovery_events",
    specialist_return::OPPLAN_BASELINE,
];

const CONVERSATION_TOOLS: [&str; 7] = [
    "load_opplan",
    "inspect_artifacts",
    "ls",
    "read_file",
    "glob",
    "grep",
    "ask_user_question",
];

const ARTIFACT_MUTATIONS: [&str; 4] = [
    "create_artifact",
    "edit_artifact",
    "commit_artifact",
    "publish_artifacts",
];

const SERIAL_MUTATIONS: [&str; 12] = [
    "create_artifact",
    "edit_artifact",
    "commit_artifact",
    "publish_artifacts",
    "review_search",
    "finalize_search",
    "commit_opplan",
    "update_objective",
    "record_plan_fact",
    "revoke_plan_fact",
    "load_opplan",
    "bind_workflow_task",
];

fn concurrent_writer_handoff(calls: &[messages::ToolCall]) -> bool {
    let tasks = calls
        .iter()
        .filter(|call| call.name == "task")
        .collect::<Vec<_>>();
    tasks.len() > 1
        && tasks.iter().any(|call| {
            call.args
                .get("subagent_type")
                .and_then(Value::as_str)
                .is_some_and(crate::opplan::dispatch::is_document_writer)
        })
}

pub(crate) fn artifact_mutation_tools(
    backend: BackendRef,
    publisher: Option<artifact_tools::SnapshotPublisherRef>,
) -> Vec<ToolRef> {
    artifact_tools::tools(backend, publisher)
}

fn search_error(message: impl Into<String>) -> Fail {
    Fail::Py("ValueError", message.into())
}

fn configurable(context: Option<&Value>) -> Option<&Map<String, Value>> {
    let context = context?.as_object()?;
    match context.get("configurable") {
        Some(value) => value.as_object(),
        None => Some(context),
    }
}

pub(super) fn inspection_enabled(state: &Map<String, Value>, context: Option<&Value>) -> bool {
    let config = configurable(context);
    let policy = config.and_then(|values| values.get("search_policy_version"));
    let allowed_policy = policy.is_none_or(|value| value.is_null() || value == 2);
    allowed_policy
        && state
            .get("search_state")
            .and_then(Value::as_str)
            .is_some_and(|raw| serde_json::from_str::<SearchSession>(raw).is_ok())
}

pub(super) fn inspection_registry(state: &Value) -> Result<ArtifactRegistry, String> {
    let registry = match state.get("artifact_registry") {
        None | Some(Value::Null) => ArtifactRegistry::default(),
        Some(Value::String(raw)) if raw.is_empty() => ArtifactRegistry::default(),
        Some(Value::String(raw)) => serde_json::from_str(raw)
            .map_err(|error| format!("Invalid artifact registry: {error}"))?,
        Some(_) => return Err("Invalid artifact registry: expected a JSON string".into()),
    };
    registry.validate().map_err(|error| error.to_string())?;
    Ok(registry)
}

fn inspect_artifacts(state: &Value, document_uuid: Option<&str>) -> Result<String, String> {
    let registry = inspection_registry(state)?;
    if let Some(raw) = document_uuid {
        let uuid =
            Uuid::parse_str(raw).map_err(|error| format!("Invalid document UUID: {error}"))?;
        if uuid == registry.information_log_uuid
            && let Some(projection) = &registry.information_log
        {
            return serde_json::to_string(projection).map_err(|error| error.to_string());
        }
        return serde_json::to_string(
            get_artifact(&registry, uuid).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string());
    }
    let documents = registry
        .artifacts
        .values()
        .map(|artifact| {
            Ok(json!({
                "document_uuid": artifact.document_uuid,
                "label": artifact.label,
                "kind": artifact.draft.kind,
                "title": artifact.draft.title,
                "relative_path": artifact.current_path().map_err(|error| error.to_string())?,
                "revision": artifact.revision(),
                "draft_version": artifact.draft_version,
                "metadata": artifact.draft.metadata,
                "links": artifact.draft.links,
            }))
        })
        .collect::<Result<Vec<Value>, String>>()?;
    serde_json::to_string(&json!({
        "information_log": registry.information_log,
        "documents": documents,
    }))
    .map_err(|error| error.to_string())
}

pub(crate) fn inspect_artifacts_tool() -> ToolRef {
    tool_fn(
        "inspect_artifacts",
        "Read the protected artifact registry: UUID, label, path, draft, committed revisions, hashes and links. Optionally select one document UUID. Use it before reusing or editing a document.",
        json!({"type":"object","properties":{"document_uuid":{"type":"string"}}}),
        |args, runtime| async move {
            let result = if !runtime.state.as_object().is_some_and(|state| {
                inspection_enabled(state, runtime.ctx.context())
            }) {
                Err("inspect_artifacts unavailable outside an eligible search session".into())
            } else {
                match args.get("document_uuid") {
                    None | Some(Value::Null) => inspect_artifacts(&runtime.state, None),
                    Some(Value::String(uuid)) => inspect_artifacts(&runtime.state, Some(uuid)),
                    Some(_) => Err("Invalid document UUID: expected a UUID string".into()),
                }
            };
            Ok::<_, Fail>(match result {
                Ok(content) => ToolOutput::Content(json!(content)),
                Err(error) => ToolOutput::Message(quantum_agent_harness::agents::messages::tool_message(
                    json!(error), &runtime.tool_call_id, None, "error",
                )),
            })
        },
    ).into_ref()
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|number| number != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

fn internal_human(message: &Value) -> bool {
    messages::msg_type(message) == "human"
        && message
            .pointer("/additional_kwargs/decepticon_internal")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

fn search_work_in_turn(messages_in_state: &[Value]) -> bool {
    for message in messages_in_state.iter().rev() {
        if messages::msg_type(message) == "human" && !internal_human(message) {
            break;
        }
        if messages::msg_type(message) == "ai"
            && messages::tool_calls(message)
                .iter()
                .any(|call| !CONVERSATION_TOOLS.contains(&call.name.as_str()))
        {
            return true;
        }
    }
    false
}

fn eligible_workflow(
    state: &Map<String, Value>,
    config: Option<&Map<String, Value>>,
    pinned: Option<&WorkflowSnapshot>,
) -> Result<bool, Fail> {
    let snapshot = if let Some(snapshot) = pinned {
        Cow::Borrowed(snapshot)
    } else if let Some(pin) = state
        .get("workflow_snapshot")
        .and_then(Value::as_str)
        .filter(|pin| !pin.is_empty())
    {
        let snapshot: WorkflowSnapshot = serde_json::from_str(pin)
            .map_err(|error| search_error(format!("invalid workflow snapshot: {error}")))?;
        Cow::Owned(snapshot)
    } else if state.get("objectives").is_some_and(truthy) {
        return Ok(false);
    } else {
        let selection: WorkflowSelection =
            serde_json::from_value(Value::Object(config.cloned().unwrap_or_default()))
                .map_err(|error| search_error(format!("invalid workflow selection: {error}")))?;
        let catalog = WorkflowCatalog::bundled().map_err(search_error)?;
        let workflow_id = selection.workflow_id.as_deref().unwrap_or("red-team");
        Cow::Owned(
            catalog
                .resolve(workflow_id, selection.workflow_version.as_deref())
                .map_err(search_error)?
                .clone(),
        )
    };
    let document = snapshot.validate().map_err(search_error)?;
    Ok(document.metadata.search_goal.as_deref() == Some("verified-high"))
}

pub(crate) fn session_update(
    state: &Map<String, Value>,
    config: Option<&Map<String, Value>>,
    pinned: Option<&WorkflowSnapshot>,
) -> Result<HookOut, Fail> {
    let policy = config.and_then(|values| values.get("search_policy_version"));
    let explicit_policy = policy == Some(&json!(2));
    if policy.is_some_and(|version| !version.is_null() && !explicit_policy) {
        return Ok(None);
    }
    if !explicit_policy && !eligible_workflow(state, config, pinned)? {
        return Ok(None);
    }

    let messages_in_state = state
        .get("messages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let new_operator_turn = messages_in_state
        .last()
        .is_some_and(|message| messages::msg_type(message) == "human" && !internal_human(message));
    let run_id = config
        .and_then(|values| values.get("search_run_id"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let target_value = config
        .and_then(|values| values.get("target_value"))
        .is_some_and(truthy);
    let target_type = config
        .and_then(|values| values.get("target_type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let autohunt = target_value && !matches!(target_type, "" | "direct_scope");
    let explicit_search = explicit_policy || run_id.is_some() || autohunt;
    let turn_active = explicit_search
        || (!new_operator_turn
            && (state
                .get("search_turn_active")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || search_work_in_turn(messages_in_state)));
    let mut updates = vec![("search_turn_active".into(), json!(turn_active))];

    let previous = match state.get("search_state") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) if raw.is_empty() => None,
        Some(Value::String(raw)) => Some(
            serde_json::from_str::<SearchSession>(raw)
                .map_err(|error| search_error(format!("invalid search session: {error}")))?,
        ),
        Some(_) => return Err(search_error("invalid search session checkpoint")),
    };
    let selected_run_id = run_id
        .map(str::to_owned)
        .or_else(|| {
            previous.as_ref().and_then(|prior| {
                (!explicit_search || prior.disposition.is_none()).then(|| prior.run_id.clone())
            })
        })
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    if previous
        .as_ref()
        .is_some_and(|prior| prior.run_id == selected_run_id)
    {
        return Ok(Some(updates));
    }
    let thread_id = config
        .and_then(|values| values.get("thread_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mut session = SearchSession::new(
        thread_id,
        selected_run_id,
        Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false),
    );
    session.max_dispatches = match config.and_then(|values| values.get("search_max_dispatches")) {
        None | Some(Value::Null) => None,
        Some(value) => value
            .as_u64()
            .and_then(NonZeroU64::new)
            .ok_or_else(|| search_error("search_max_dispatches must be positive"))
            .map(Some)?,
    };
    updates.push((
        "search_state".into(),
        json!(serde_json::to_string(&session).map_err(|error| search_error(error.to_string()))?),
    ));
    updates.push(("search_receipt".into(), json!("")));
    Ok(Some(updates))
}

fn decode_map<T: DeserializeOwned>(value: &CVal) -> Result<Option<T>, Fail> {
    match value.to_value() {
        Value::Null => Ok(None),
        value => serde_json::from_value(value)
            .map(Some)
            .map_err(|error| Fail::Py("ValueError", error.to_string())),
    }
}

fn event_channel() -> StateKey {
    Channel::BinOp {
        reducer: Arc::new(|current: &CVal, update: &CVal| {
            let left: Option<SearchEvents> = decode_map(current)?;
            let right: Option<SearchEvents> = decode_map(update)?;
            let merged = merge_search_events(left.as_ref(), right.as_ref())
                .map_err(|error| Fail::Py("ValueError", error.to_string()))?;
            Ok(CVal::json(json!(merged)))
        }),
        init: None,
    }
    .into()
}

fn recovery_channel() -> StateKey {
    Channel::BinOp {
        reducer: Arc::new(|current: &CVal, update: &CVal| {
            let mut merged: IndexMap<String, bool> = decode_map(current)?.unwrap_or_default();
            let incoming: IndexMap<String, bool> = decode_map(update)?.unwrap_or_default();
            merged.extend(incoming);
            Ok(CVal::json(json!(merged)))
        }),
        init: None,
    }
    .into()
}

impl Middleware for SearchCheckpointMiddleware {
    fn name(&self) -> String {
        "SearchCheckpointMiddleware".into()
    }

    fn channels(&self) -> Vec<(String, StateKey)> {
        PROTECTED
            .into_iter()
            .map(|key| {
                let channel = match key {
                    "search_task_events" => event_channel(),
                    "search_recovery_events" => recovery_channel(),
                    _ => Channel::LastValue.into(),
                };
                (key.into(), channel)
            })
            .collect()
    }

    fn omit_from_input(&self) -> Vec<String> {
        PROTECTED.into_iter().map(str::to_owned).collect()
    }

    fn private_keys(&self) -> Vec<String> {
        vec![specialist_return::OPPLAN_BASELINE.into()]
    }

    fn has_after_model(&self) -> bool {
        true
    }

    fn after_model<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move {
            specialist_return::capture_opplan_baseline(state, ctx, &self.backend).await
        })
    }

    fn has_before_model(&self) -> bool {
        true
    }

    fn before_model<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move {
            specialist_return::restore_opplan_baseline(
                state,
                ctx,
                &self.backend,
                self.publisher.as_ref(),
                true,
            )
            .await
        })
    }

    fn has_after_agent(&self) -> bool {
        true
    }

    fn after_agent<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move {
            specialist_return::restore_opplan_baseline(
                state,
                ctx,
                &self.backend,
                self.publisher.as_ref(),
                false,
            )
            .await
        })
    }

    fn can_jump_to(&self, hook: &str) -> Vec<&'static str> {
        if hook == "before_model" || hook == "after_model" {
            vec!["end"]
        } else {
            Vec::new()
        }
    }

    fn has_wrap_model_call(&self) -> bool {
        true
    }

    fn wrap_model_call<'a>(
        &'a self,
        mut request: ModelCall,
        next: Next<'a>,
    ) -> Fut<'a, Result<ModelResult, Fail>> {
        if !inspection_enabled(&request.state, request.ctx.context()) {
            request.tools.retain(|tool| {
                tool.name() != "inspect_artifacts" && !ARTIFACT_MUTATIONS.contains(&tool.name())
            });
        } else {
            let mut blocks = content_blocks(request.system.as_ref());
            blocks.push(json!({"type":"text","text":"The artifact registry owns document UUIDs, labels, filenames and committed revisions. Use create_artifact for a draft, edit_artifact with the current draft version, and commit_artifact at a semantic milestone. Inspect before reuse. If publication reports pending, retry publish_artifacts without recreating the document. Artifact file paths are bound to the admitted engagement workspace. Verifier import and search finalization are not available in this Rust runtime yet."}));
            request.system = Some(system_message(json!(blocks)));
        }
        next.run(request)
    }

    fn tool_wrapper(&self) -> Option<ToolCallWrapper> {
        let backend = self.backend.clone();
        let publisher = self.publisher.clone();
        Some(Arc::new(
            move |request: ToolCallRequest, execute: ToolExecute| {
                let backend = backend.clone();
                let publisher = publisher.clone();
                Box::pin(async move {
                    let protected = request.tool_call.name == "inspect_artifacts"
                        || ARTIFACT_MUTATIONS.contains(&request.tool_call.name.as_str());
                    if protected
                        && !request.state.as_object().is_some_and(|state| {
                            inspection_enabled(state, request.runtime.ctx.context())
                        })
                    {
                        let message = if request.tool_call.name == "inspect_artifacts" {
                            "inspect_artifacts unavailable outside an eligible search session"
                        } else {
                            "artifact mutations unavailable outside an eligible search session"
                        };
                        return Ok(ToolOutput::Message(
                            quantum_agent_harness::agents::messages::tool_message(
                                json!(message),
                                &request.runtime.tool_call_id,
                                None,
                                "error",
                            ),
                        ));
                    }
                    let calls = request
                        .state
                        .get("messages")
                        .and_then(Value::as_array)
                        .and_then(|history| {
                            history
                                .iter()
                                .rev()
                                .find(|message| messages::msg_type(message) == "ai")
                        })
                        .map(messages::tool_calls)
                        .unwrap_or_default();
                    let mutations = calls
                        .iter()
                        .filter(|call| SERIAL_MUTATIONS.contains(&call.name.as_str()))
                        .count();
                    if calls.iter().any(|call| call.name == "task")
                        && calls.iter().any(|call| call.name != "task")
                    {
                        return Ok(ToolOutput::Message(
                            quantum_agent_harness::agents::messages::tool_message(
                                json!(
                                    "Task calls cannot share a turn with other tools; dispatch the calls in separate turns."
                                ),
                                &request.runtime.tool_call_id,
                                None,
                                "error",
                            ),
                        ));
                    }
                    if request.tool_call.name == "task" && concurrent_writer_handoff(&calls) {
                        return Ok(ToolOutput::Message(
                            quantum_agent_harness::agents::messages::tool_message(
                                json!(
                                    "Parallel document-writer tasks are rejected; dispatch them in separate turns after each artifact revision is committed."
                                ),
                                &request.runtime.tool_call_id,
                                None,
                                "error",
                            ),
                        ));
                    }
                    if mutations > 0
                        && (mutations > 1 || calls.iter().any(|call| call.name == "task"))
                    {
                        return Ok(ToolOutput::Message(
                            quantum_agent_harness::agents::messages::tool_message(
                                json!(
                                    "Serialize artifact mutations separately from task dispatch."
                                ),
                                &request.runtime.tool_call_id,
                                None,
                                "error",
                            ),
                        ));
                    }
                    if request.tool_call.name == "task" {
                        match inspection_registry(&request.state) {
                            Ok(registry)
                                if !registry.artifacts.is_empty() && !registry.materialized =>
                            {
                                return Ok(ToolOutput::Message(
                                    quantum_agent_harness::agents::messages::tool_message(
                                        json!(
                                            "Artifact publication pending; retry publish_artifacts before task dispatch."
                                        ),
                                        &request.runtime.tool_call_id,
                                        None,
                                        "error",
                                    ),
                                ));
                            }
                            Err(error) => {
                                return Ok(ToolOutput::Message(
                                    quantum_agent_harness::agents::messages::tool_message(
                                        json!(error),
                                        &request.runtime.tool_call_id,
                                        None,
                                        "error",
                                    ),
                                ));
                            }
                            _ => {}
                        }
                    }
                    let request_is_task = request.tool_call.name == "task";
                    let request_is_publish = request.tool_call.name == "publish_artifacts";
                    let handoff = if request_is_task {
                        specialist_return::TaskHandoff::capture(&request)
                    } else {
                        None
                    };
                    let runtime = request.runtime.clone();
                    let result = execute(request).await?;
                    Ok(if request_is_task {
                        specialist_return::import_return(
                            specialist_return::accept_return(result, handoff.as_ref()),
                            handoff.as_ref(),
                            &backend,
                            publisher.as_ref(),
                            &runtime,
                        )
                        .await
                    } else if request_is_publish {
                        specialist_return::clear_recovery_after_publish(
                            result,
                            &runtime.state,
                            &runtime.tool_call_id,
                        )
                    } else {
                        result
                    })
                })
            },
        ))
    }
}

#[cfg(test)]
mod tests;
