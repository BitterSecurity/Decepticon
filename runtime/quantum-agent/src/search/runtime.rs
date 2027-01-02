use std::borrow::Cow;
use std::num::NonZeroU64;
use std::sync::Arc;

use chrono::{SecondsFormat, Utc};
use indexmap::IndexMap;
use quantum_agent_harness::agents::{
    Fut, HookOut, Middleware, ModelCall, ModelResult, Next, append_to_system,
};
use quantum_agent_harness::prelude::{
    BackendRef, CVal, Channel, Fail, NodeCtx, StateKey, ToolRef, messages, tool_fn,
};
use quantum_agent_harness::quantum_agent_llm::tool::ToolOutput;
use quantum_agent_harness::quantum_agent_llm::tool_node::{
    ToolCallRequest, ToolCallWrapper, ToolExecute,
};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{SearchEvents, SearchSession, SearchStatus, merge_search_events};
use crate::artifact::{ArtifactRegistry, get_artifact};
use crate::workflow::{WorkflowCatalog, WorkflowSelection, WorkflowSnapshot};

pub struct SearchCheckpointMiddleware {
    backend: BackendRef,
}

impl SearchCheckpointMiddleware {
    pub fn new(backend: BackendRef) -> Self {
        Self { backend }
    }
}

mod artifact_tools;
mod finalize;
mod review;

pub use finalize::check_search_exhausted_candidates;

pub(crate) fn artifact_mutation_tools(backend: BackendRef) -> Vec<ToolRef> {
    let mut tools = artifact_tools::artifact_mutation_tools(backend.clone());
    tools.push(review::review_search_tool());
    tools.push(finalize::finalize_search_tool(backend));
    tools
}

const SEARCH_SESSION_TOOLS: [&str; 7] = [
    "inspect_artifacts",
    "create_artifact",
    "edit_artifact",
    "commit_artifact",
    "publish_artifacts",
    "review_search",
    "finalize_search",
];
const ARTIFACT_MUTATIONS: [&str; 3] = ["create_artifact", "edit_artifact", "commit_artifact"];

const SERIALIZED_MUTATIONS: [&str; 13] = [
    "select_workflow",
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

const PROTECTED: [&str; 7] = [
    "artifact_registry",
    "search_state",
    "search_turn_active",
    "search_receipt",
    "search_last_review",
    "search_task_events",
    "search_recovery_events",
];

const CONVERSATION_TOOLS: [&str; 8] = [
    "select_workflow",
    "load_opplan",
    "inspect_artifacts",
    "ls",
    "read_file",
    "glob",
    "grep",
    "ask_user_question",
];
const PREMATURE_DIRECTIVE: &str = "The search has no validated terminal receipt. Inspect prior recon, hypothesis/path UUIDs and new results, replan through OPPLAN, then review_search. Continue useful discriminating experiments; finalize_search only when its evidence and stopping conditions hold.";
const PREMATURE_CLOSURE: &str = "Repeated premature closure: OPPLAN search remains unfinished; preserve checkpoint for resumption";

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

fn eligible_session(state: &Map<String, Value>, context: Option<&Value>) -> Option<SearchSession> {
    let config = configurable(context);
    let policy = config.and_then(|values| values.get("search_policy_version"));
    let allowed_policy = policy.is_none_or(|value| value.is_null() || value == 2);
    if !allowed_policy {
        return None;
    }
    state
        .get("search_state")
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_str(raw).ok())
}

fn inspection_enabled(state: &Map<String, Value>, context: Option<&Value>) -> bool {
    eligible_session(state, context).is_some()
}

fn search_model_guidance(session: &SearchSession, state: &Map<String, Value>) -> String {
    let status = match session.status {
        SearchStatus::Searching => "searching",
        SearchStatus::Terminal => "terminal",
    };
    let turn = if state
        .get("search_turn_active")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        "active search"
    } else {
        "conversational"
    };
    format!(
        "<artifact-search-v2>\n\
Greetings, explanations and read-only status questions are conversational turns,\n\
not instructions to start or finish an assessment. Answer them without mission\n\
bootstrap or target-facing work. A conversational answer leaves the search pending;\n\
it never establishes goal completion. Once assessment tools run in this turn, the\n\
validated receipt and continuation rules below apply. Explicit runtime search\n\
requests retain those rules from the start.\n\
The runtime owns document UUIDs, filenames, numbers and committed revisions.\n\
Use create_artifact/edit_artifact for working drafts, commit_artifact at a plan,\n\
experiment, verification or publication milestone; inspect_artifacts to reuse work.\n\
HYP_01_title.md hypotheses, AP_01_title.md candidate paths and PATH_01_title.md\n\
executed paths have UUID links. Preserve supported/refuted/unresolved hypotheses.\n\
For search_exhausted, every hypothesis and attack_plan must have a committed\n\
metadata.status of {}. Supported or\n\
unresolved candidates remain valid during the search, but cannot close it.\n\
Use edit_artifact to record the evidence-backed status and commit_artifact to\n\
save each changed candidate before retrying finalize_search.\n\
Informational observations, negatives, blocked and untested coverage belong to\n\
info_entry records in one information log; only vulnerabilities get finding files.\n\
On a coverage entry set metadata.coverage to an object with surface, risk_area and\n\
outcome: reported, no_issue_found, ruled_out, not_applicable or needs_follow_up. Use\n\
needs_follow_up for blocked or untested work. goal_met and search_exhausted require the\n\
report to link each needs_follow_up entry at its latest committed revision.\n\
The orchestrator is the single registry writer. Specialists edit their assigned\n\
committed finding in place; runtime imports verifier/reporter edits with their role.\n\
For a candidate marked independently_verified, dispatch finding_verifier with the\n\
current committed HYP/AP UUID, revision, content hash, specific claim and finding\n\
path. The verifier must newly add candidate_verification to that finding after\n\
independently checking the claim; a prefilled reference is not an attestation.\n\
Never overwrite raw evidence: capture a new file for each independent experiment.\n\
After every specialist return inspect recon, prior experiments, HYP/AP/PATH and\n\
current reviewed research facts. Reuse capabilities and negative results, propose\n\
discriminating alternatives, commit OPPLAN changes and call review_search with the\n\
current revision and next ready objective. Declaring a task no-finding is not the\n\
whole search goal. Continue until independently verified High/Critical and required\n\
coverage/mission completion, or a supported budget/scope/infrastructure/search stop.\n\
Do not repeat identical failed payloads as new hypotheses or inflate severity.\n\
Publish one assessment_report at report/security-assessment-report.md with summary,\n\
scope/limits, vulnerability links, observed paths, Info/coverage and remediation.\n\
Reconcile OPPLAN and review_search before finalize_search. File existence alone\n\
never closes the run. All target activity remains bounded by the approved RoE.\n\
Current session status: {status}; current turn: {turn}; plan revision: {}.\n\
</artifact-search-v2>",
        crate::search::TERMINAL_CANDIDATE_STATUS_TEXT,
        session.plan_revision
    )
}

pub(crate) fn inspection_registry(state: &Value) -> Result<ArtifactRegistry, String> {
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
        "Read the protected artifact registry: UUID, label, path, draft, committed revisions, hashes and links. Optionally select one document UUID. This tool does not write the registry or publish files.",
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

fn latest_ai(state: &Map<String, Value>) -> Option<&Value> {
    state
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages_in_state| {
            messages_in_state
                .iter()
                .rev()
                .find(|message| messages::msg_type(message) == "ai")
        })
}

fn latest_tool_calls(state: &Value) -> Vec<messages::ToolCall> {
    state
        .as_object()
        .and_then(latest_ai)
        .map(messages::tool_calls)
        .unwrap_or_default()
}

fn configured_run_id(context: Option<&Value>) -> Option<&str> {
    configurable(context)
        .and_then(|values| values.get("search_run_id"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

fn restarted_session(context: Option<&Value>) -> Result<SearchSession, Fail> {
    let config = configurable(context);
    let thread_id = config
        .and_then(|values| values.get("thread_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mut session = SearchSession::new(
        thread_id,
        Uuid::new_v4().to_string(),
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
    Ok(session)
}

fn encode_session(session: &SearchSession) -> Result<Value, Fail> {
    Ok(json!(
        serde_json::to_string(session).map_err(|error| search_error(error.to_string()))?
    ))
}

fn tool_call_update(
    session: &SearchSession,
    calls: &[messages::ToolCall],
    context: Option<&Value>,
) -> Result<HookOut, Fail> {
    if !calls
        .iter()
        .any(|call| !CONVERSATION_TOOLS.contains(&call.name.as_str()))
    {
        return Ok(None);
    }
    if session.disposition.is_some() && configured_run_id(context).is_none() {
        let session = restarted_session(context)?;
        return Ok(Some(vec![
            ("search_turn_active".into(), json!(true)),
            ("search_state".into(), encode_session(&session)?),
            ("search_receipt".into(), json!("")),
        ]));
    }
    Ok(Some(vec![("search_turn_active".into(), json!(true))]))
}

fn unfinished_close_update(
    state: &Map<String, Value>,
    mut session: SearchSession,
) -> Result<HookOut, Fail> {
    if !state
        .get("search_turn_active")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Ok(None);
    }
    if session.disposition.is_some() && state.get("search_receipt").is_some_and(truthy) {
        return Ok(None);
    }
    if session.final_attempts >= 3 {
        return Err(search_error(PREMATURE_CLOSURE));
    }
    session.final_attempts += 1;
    let mut directive = messages::human(PREMATURE_DIRECTIVE, None);
    directive["additional_kwargs"] = json!({"decepticon_internal": true});
    Ok(Some(vec![
        ("search_state".into(), encode_session(&session)?),
        ("jump_to".into(), json!("model")),
        ("messages".into(), json!([directive])),
    ]))
}

fn after_model_update(
    state: &Map<String, Value>,
    context: Option<&Value>,
) -> Result<HookOut, Fail> {
    let Some(session) = eligible_session(state, context) else {
        return Ok(None);
    };
    let Some(latest) = latest_ai(state) else {
        return Ok(None);
    };
    let calls = messages::tool_calls(latest);
    if !calls.is_empty() {
        return tool_call_update(&session, &calls, context);
    }
    unfinished_close_update(state, session)
}

fn guard_error(id: &str, reason: &str, detail: &str) -> ToolOutput {
    let mut message = quantum_agent_harness::agents::messages::tool_message(
        json!(format!("[SEARCH_GUARD:{reason}] {detail}")),
        id,
        None,
        "error",
    );
    message["additional_kwargs"] = json!({"search_guard":{"reason":reason}});
    ToolOutput::Message(message)
}

fn search_tool_guard(request: &ToolCallRequest) -> Option<ToolOutput> {
    if !request
        .state
        .as_object()
        .is_some_and(|state| inspection_enabled(state, request.runtime.ctx.context()))
    {
        return None;
    }
    if ARTIFACT_MUTATIONS.contains(&request.tool_call.name.as_str())
        && request.tool_call.args.get("actor").is_some()
    {
        return Some(guard_error(
            &request.runtime.tool_call_id,
            "server_owned_actor",
            artifact_tools::SERVER_OWNED_ACTOR,
        ));
    }
    let calls = latest_tool_calls(&request.state);
    let mutation_count = calls
        .iter()
        .filter(|call| SERIALIZED_MUTATIONS.contains(&call.name.as_str()))
        .count();
    if mutation_count > 0 && (mutation_count > 1 || calls.iter().any(|call| call.name == "task")) {
        return Some(guard_error(
            &request.runtime.tool_call_id,
            "serialize_mutation",
            "Serialize document/search mutations separately from task dispatch.",
        ));
    }
    if request.tool_call.name == "task" {
        let writer = request
            .tool_call
            .args
            .get("subagent_type")
            .and_then(Value::as_str)
            .unwrap_or("");
        if crate::search::specialist_return::is_verifier_writer(writer) && calls.len() > 1 {
            return Some(guard_error(
                &request.runtime.tool_call_id,
                "serialize_verifier",
                "Serialize verifier tasks separately from all other tool calls.",
            ));
        }
        let session = request
            .state
            .as_object()
            .and_then(|state| eligible_session(state, request.runtime.ctx.context()));
        if let Some(session) = &session
            && crate::search::specialist_return::restoration_pending(session, &request.state)
        {
            return Some(guard_error(
                &request.runtime.tool_call_id,
                "restoration_pending",
                "Document restoration pending; retry publish_artifacts before task dispatch.",
            ));
        }
        match inspection_registry(&request.state) {
            Ok(registry) if !registry.artifacts.is_empty() && !registry.materialized => {
                return Some(guard_error(
                    &request.runtime.tool_call_id,
                    "publication_pending",
                    "Document publication pending; retry publish_artifacts before task dispatch.",
                ));
            }
            Err(_) => {
                return Some(guard_error(
                    &request.runtime.tool_call_id,
                    "invalid_artifact_registry",
                    "The protected artifact registry is invalid; task dispatch is blocked.",
                ));
            }
            _ => {}
        }
        if let Some(session) = &session
            && crate::search::specialist_return::review_required(session, &request.state)
        {
            return Some(guard_error(
                &request.runtime.tool_call_id,
                "review_required",
                "Review returned results and revise OPPLAN through review_search before the next task.",
            ));
        }
        let task_count = calls.iter().filter(|call| call.name == "task").count();
        if task_count > 1
            && calls.iter().any(|call| {
                call.name == "task"
                    && call
                        .args
                        .get("subagent_type")
                        .and_then(Value::as_str)
                        .is_some_and(crate::search::specialist_return::is_document_writer)
            })
        {
            return Some(guard_error(
                &request.runtime.tool_call_id,
                "serialize_writer",
                "Serialize verifier/reporter tasks because they commit shared document revisions.",
            ));
        }
        if let Some(session) = &session {
            let events = super::current_events(
                session,
                &request
                    .state
                    .get("search_task_events")
                    .cloned()
                    .and_then(|value| serde_json::from_value(value).ok())
                    .unwrap_or_default(),
            );
            if session.disposition.is_some()
                || session
                    .max_dispatches
                    .is_some_and(|limit| events.len() as u64 + task_count as u64 > limit.get())
            {
                let reason = if session.disposition.is_some() {
                    "terminal"
                } else {
                    "dispatch_budget_exhausted"
                };
                return Some(guard_error(
                    &request.runtime.tool_call_id,
                    reason,
                    "Search is terminal or its runtime dispatch budget is exhausted.",
                ));
            }
        }
    }
    None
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
        let Some(workflow_id) = selection.workflow_id.as_deref() else {
            return Ok(false);
        };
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
    let has_pin = pinned.is_some()
        || state
            .get("workflow_snapshot")
            .and_then(Value::as_str)
            .is_some_and(|pin| !pin.is_empty());
    // A pinned workflow decides its own eligibility. Only an unselected
    // conversation may search on run configuration or saved search state alone.
    let unselected_search =
        !has_pin && (explicit_search || state.get("search_state").is_some_and(truthy));
    if !explicit_policy && !unselected_search && !eligible_workflow(state, config, pinned)? {
        return Ok(None);
    }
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

    fn has_after_model(&self) -> bool {
        true
    }

    fn after_model<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move { after_model_update(state, ctx.context()) })
    }

    fn can_jump_to(&self, hook: &str) -> Vec<&'static str> {
        if hook == "after_model" {
            vec!["model"]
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
        if let Some(session) = eligible_session(&request.state, request.ctx.context()) {
            request.system = Some(append_to_system(
                request.system.as_ref(),
                &search_model_guidance(&session, &request.state),
            ));
        } else {
            request
                .tools
                .retain(|tool| !SEARCH_SESSION_TOOLS.contains(&tool.name()));
        }
        next.run(request)
    }

    fn tool_wrapper(&self) -> Option<ToolCallWrapper> {
        let backend = self.backend.clone();
        Some(Arc::new(
            move |request: ToolCallRequest, execute: ToolExecute| {
                let backend = backend.clone();
                Box::pin(async move {
                    if let Some(error) = search_tool_guard(&request) {
                        return Ok(error);
                    }
                    if SEARCH_SESSION_TOOLS.contains(&request.tool_call.name.as_str())
                        && !request.state.as_object().is_some_and(|state| {
                            inspection_enabled(state, request.runtime.ctx.context())
                        })
                    {
                        return Ok(ToolOutput::Message(
                            quantum_agent_harness::agents::messages::tool_message(
                                json!(format!(
                                    "{} unavailable outside an eligible search session",
                                    request.tool_call.name
                                )),
                                &request.runtime.tool_call_id,
                                None,
                                "error",
                            ),
                        ));
                    }
                    let session = request
                        .state
                        .as_object()
                        .and_then(|state| eligible_session(state, request.runtime.ctx.context()));
                    let baselines = if session.is_some() {
                        match crate::search::specialist_return::verifier_baselines(
                            &request, &backend,
                        )
                        .await
                        {
                            Ok(baselines) => baselines,
                            Err(error) => {
                                return Ok(ToolOutput::Message(
                                    quantum_agent_harness::agents::messages::tool_message(
                                        json!(error.to_string()),
                                        &request.runtime.tool_call_id,
                                        None,
                                        "error",
                                    ),
                                ));
                            }
                        }
                    } else {
                        Vec::new()
                    };
                    let result = match execute(request.clone()).await {
                        Ok(result) => result,
                        Err(error)
                            if request.tool_call.name == "task"
                                && session.is_some()
                                && !matches!(error, Fail::Interrupt(_) | Fail::Parent(_)) =>
                        {
                            // Harness task always stamps success. A specialist
                            // crash must still reach the failed-return restore.
                            ToolOutput::Message(
                                quantum_agent_harness::agents::messages::tool_message(
                                    json!(error.str_py()),
                                    &request.runtime.tool_call_id,
                                    None,
                                    "error",
                                ),
                            )
                        }
                        Err(error) => return Err(error),
                    };
                    let Some(session) = session else {
                        return Ok(result);
                    };
                    crate::search::specialist_return::handle_task_return(
                        &request, &backend, &session, result, &baselines,
                    )
                    .await
                })
            },
        ))
    }
}

#[cfg(test)]
pub(crate) mod unfinished_close {
    use std::sync::Arc;

    use quantum_agent_harness::prelude::{Graph, RunOpts, Saver, get_state, invoke_v2, messages};
    use quantum_agent_harness::quantum_agent::pregel::Input;
    use serde_json::{Value, json};

    use super::{Fail, PREMATURE_CLOSURE, PREMATURE_DIRECTIVE, SearchSession};

    pub(crate) fn is_premature(error: &Fail) -> bool {
        matches!(error, Fail::Py(_, message) if message.contains(PREMATURE_CLOSURE))
    }

    fn with_limit(mut opts: RunOpts) -> RunOpts {
        if opts.recursion_limit < 80 {
            opts.recursion_limit = 80;
        }
        opts
    }

    pub(crate) async fn checkpoint(
        graph: &Arc<Graph>,
        saver: &Saver,
        thread: &str,
        input: Value,
        opts: RunOpts,
    ) -> Value {
        let error = invoke_v2(graph, saver, thread, Input::Value(input), &with_limit(opts))
            .await
            .expect_err("unfinished search must not close");
        assert!(is_premature(&error), "{error:?}");
        let state = get_state(graph, saver, thread, None, false)
            .await
            .expect("preserved checkpoint")
            .values_json();
        let messages_in_state = state["messages"].as_array().expect("messages");
        let turn_start = messages_in_state
            .iter()
            .rposition(|message| {
                messages::msg_type(message) == "human"
                    && message.pointer("/additional_kwargs/decepticon_internal")
                        != Some(&json!(true))
            })
            .unwrap_or(0);
        let directives = messages_in_state[turn_start..]
            .iter()
            .filter(|message| {
                messages::msg_type(message) == "human"
                    && messages::content_text(message).starts_with(PREMATURE_DIRECTIVE)
                    && message.pointer("/additional_kwargs/decepticon_internal")
                        == Some(&json!(true))
            })
            .count();
        if directives == 0 {
            let session: SearchSession =
                serde_json::from_str(state["search_state"].as_str().expect("search session"))
                    .expect("search session JSON");
            assert_eq!(session.final_attempts, 3, "{}", state["messages"]);
        } else {
            assert_eq!(directives, 3, "{}", state["messages"]);
        }
        state
    }

    pub(crate) async fn observe(
        graph: &Arc<Graph>,
        saver: &Saver,
        thread: &str,
        input: Value,
        opts: RunOpts,
    ) -> Value {
        match invoke_v2(graph, saver, thread, Input::Value(input), &with_limit(opts)).await {
            Ok(result) => {
                let receipt = result
                    .value
                    .get("search_receipt")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                assert!(
                    !receipt.is_empty(),
                    "unfinished search closed without a receipt: {}",
                    result.value
                );
                result.value
            }
            Err(error) if is_premature(&error) => get_state(graph, saver, thread, None, false)
                .await
                .expect("preserved checkpoint")
                .values_json(),
            Err(error) => panic!("{error:?}"),
        }
    }

    pub(crate) async fn from_graph(graph: Graph, thread: &str, input: Value) -> Value {
        let graph = Arc::new(graph);
        checkpoint(
            &graph,
            &Saver::memory(),
            thread,
            input,
            RunOpts {
                context: Some(json!({"workflow_id":"red-team"})),
                ..Default::default()
            },
        )
        .await
    }
}

#[cfg(test)]
mod tests;
