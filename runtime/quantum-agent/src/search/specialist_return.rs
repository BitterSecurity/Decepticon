//! Server-owned state boundary for specialist task returns.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::{SecondsFormat, Utc};
use quantum_agent_harness::agents::HookOut;
use quantum_agent_harness::agents::messages::tool_message;
use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::{BackendRef, CVal, Fail, NodeCtx, messages};
use quantum_agent_harness::quantum_agent::types::Command;
use quantum_agent_harness::quantum_agent_llm::tool::{ToolOutput, ToolRuntime};
use quantum_agent_harness::quantum_agent_llm::tool_node::ToolCallRequest;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use uuid::Uuid;

use super::SearchSession;
use super::artifact_tools;
use super::runtime::PROTECTED;
use super::runtime::inspection_registry;
use crate::artifact::{
    ActorContext, Artifact, ArtifactDraft, ArtifactKind, ArtifactRegistry, CommitRequest,
    DraftUpdate, commit, get_artifact, sha256_hex, update_draft,
};
use crate::opplan::runtime::PROTECTED as OPPLAN_PROTECTED;
use crate::opplan::{Opplan, dispatch, graph, persist};

const WORKFLOW_PINS: [&str; 2] = ["workflow_snapshot", "planning_workflow_snapshot"];
pub(super) const OPPLAN_BASELINE: &str = "search_opplan_baseline";
const OPPLAN_PATH: &str = "plan/opplan.json";

#[derive(Deserialize, Serialize)]
struct OpplanBaseline {
    run_id: String,
    call_ids: Vec<String>,
    content_base64: String,
}

impl OpplanBaseline {
    fn recovery_key(&self) -> String {
        format!(
            "{}:opplan:{}",
            self.run_id,
            self.call_ids
                .first()
                .map(String::as_str)
                .unwrap_or("unknown")
        )
    }
}

fn baseline_error(error: impl Into<String>) -> Fail {
    Fail::Py("ValueError", error.into())
}

fn same_plan(mut disk: Opplan, mut checkpoint: Opplan) -> bool {
    disk.objectives
        .sort_by(|left, right| left.id.cmp(&right.id));
    checkpoint
        .objectives
        .sort_by(|left, right| left.id.cmp(&right.id));
    disk.facts.sort_by(|left, right| left.id.cmp(&right.id));
    checkpoint
        .facts
        .sort_by(|left, right| left.id.cmp(&right.id));
    disk == checkpoint
}

fn task_call_ids(calls: &[messages::ToolCall]) -> Result<Vec<String>, Fail> {
    calls
        .iter()
        .filter(|call| call.name == "task")
        .map(|call| {
            call.id
                .as_ref()
                .filter(|id| !id.is_empty())
                .cloned()
                .ok_or_else(|| baseline_error("Task dispatch requires a tool call identity"))
        })
        .collect()
}

pub(super) async fn capture_opplan_baseline(
    state: &Map<String, Value>,
    ctx: &NodeCtx,
    backend: &BackendRef,
) -> Result<HookOut, Fail> {
    let calls = state
        .get("messages")
        .map(messages::as_list)
        .and_then(|history| {
            history
                .iter()
                .rev()
                .find(|message| messages::is_ai(message))
                .cloned()
        })
        .map(|message| messages::tool_calls(&message))
        .unwrap_or_default();
    let call_ids = task_call_ids(&calls)?;
    if call_ids.is_empty() {
        return Ok(None);
    }
    if state
        .get(OPPLAN_BASELINE)
        .is_some_and(|value| !value.is_null())
    {
        return Err(baseline_error(
            "Previous OPPLAN restoration remains pending",
        ));
    }
    let snapshot = Value::Object(state.clone());
    let plan = persist::from_state(&snapshot).map_err(baseline_error)?;
    let valid_plan = !plan.objectives.is_empty()
        && graph::inspect_plan(&plan.objectives, &plan.facts)
            .issues
            .is_empty();
    let mut cx = BackendCx::new(&snapshot, ctx.store(), ctx.context().cloned());
    if crate::engagement_backend::workspace_from_run(&cx).is_none() {
        if valid_plan {
            return Err(baseline_error(
                "Task dispatch requires an engagement workspace",
            ));
        }
        // The planned task tool will reject this unplanned, unscoped call.
        return Ok(None);
    }
    if !valid_plan {
        return Err(baseline_error(
            "Task dispatch requires a valid protected OPPLAN",
        ));
    }
    let content = artifact_tools::download(backend, &mut cx, OPPLAN_PATH)
        .await
        .map_err(baseline_error)?;
    let run_id = state
        .get("search_state")
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_str::<SearchSession>(raw).ok())
        .map(|session| session.run_id)
        .unwrap_or_else(|| ctx.info().thread_id.clone());
    let content = match content {
        Some(bytes) => {
            let compatible =
                serde_json::from_slice::<Opplan>(&bytes).is_ok_and(|disk| same_plan(disk, plan));
            if !compatible {
                let key = format!("{run_id}:opplan:{}", call_ids[0]);
                return Ok(Some(vec![
                    ("search_recovery_events".into(), json!({(key):false})),
                    (
                        "messages".into(),
                        json!([messages::ai(
                            "OPPLAN file conflicts with the protected checkpoint; task dispatch stopped until the file is repaired.",
                            None,
                            &[],
                        )]),
                    ),
                    ("jump_to".into(), json!("end")),
                ]));
            }
            bytes
        }
        None => {
            let saved_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, false);
            let bytes = persist::file_text(&plan, &saved_at)
                .map_err(|error| baseline_error(error.to_string()))?
                .into_bytes();
            artifact_tools::upload(backend, &mut cx, OPPLAN_PATH, &bytes)
                .await
                .map_err(baseline_error)?;
            bytes
        }
    };
    let baseline = OpplanBaseline {
        run_id,
        call_ids,
        content_base64: STANDARD.encode(content),
    };
    let mut updates = vec![(
        OPPLAN_BASELINE.into(),
        serde_json::to_value(baseline).map_err(|error| baseline_error(error.to_string()))?,
    )];
    if !cx.pending.is_empty() {
        updates.push(("files".into(), Value::Object(cx.pending)));
    }
    Ok(Some(updates))
}

pub(super) async fn restore_opplan_baseline(
    state: &Map<String, Value>,
    ctx: &NodeCtx,
    backend: &BackendRef,
    publisher: Option<&artifact_tools::SnapshotPublisherRef>,
    before_model: bool,
) -> Result<HookOut, Fail> {
    let Some(value) = state.get(OPPLAN_BASELINE).filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let baseline: OpplanBaseline = serde_json::from_value(value.clone())
        .map_err(|_| baseline_error("Invalid OPPLAN restoration baseline"))?;
    let expected = STANDARD
        .decode(&baseline.content_base64)
        .map_err(|_| baseline_error("Invalid OPPLAN baseline bytes"))?;
    let snapshot = Value::Object(state.clone());
    let mut cx = BackendCx::new(&snapshot, ctx.store(), ctx.context().cloned());
    let mut error = None;
    match artifact_tools::download(backend, &mut cx, OPPLAN_PATH).await {
        Ok(Some(current)) if current == expected => {}
        Ok(_) => {
            if let Err(reason) =
                artifact_tools::upload(backend, &mut cx, OPPLAN_PATH, &expected).await
            {
                error = Some(reason);
            }
        }
        Err(reason) => error = Some(reason),
    }
    let mut updates = Vec::new();
    if error.is_none() {
        let registry = inspection_registry(&snapshot).map_err(baseline_error)?;
        if !registry.artifacts.is_empty() {
            match artifact_tools::materialize(
                backend,
                &mut cx,
                publisher.map(|item| item.as_ref()),
                &registry,
            )
            .await
            {
                Ok(published) => {
                    if published != registry {
                        updates.push((
                            "artifact_registry".into(),
                            json!(
                                serde_json::to_string(&published)
                                    .map_err(|reason| baseline_error(reason.to_string()))?
                            ),
                        ));
                    }
                }
                Err(reason) => {
                    error = Some(reason);
                    let mut pending = registry;
                    pending.materialized = false;
                    updates.push((
                        "artifact_registry".into(),
                        json!(
                            serde_json::to_string(&pending)
                                .map_err(|reason| baseline_error(reason.to_string()))?
                        ),
                    ));
                }
            }
        }
    }
    if !cx.pending.is_empty() {
        updates.push(("files".into(), Value::Object(cx.pending)));
    }
    let key = baseline.recovery_key();
    if error.is_some() {
        updates.push(("search_recovery_events".into(), json!({(key):false})));
        updates.push((
            "messages".into(),
            json!([messages::ai(
                "Protected workspace restoration pending; retry after workspace storage recovers.",
                None,
                &[]
            )]),
        ));
        if before_model {
            updates.push(("jump_to".into(), json!("end")));
        }
    } else {
        updates.push((OPPLAN_BASELINE.into(), Value::Null));
        let resolved = state
            .get("search_recovery_events")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|events| events.iter())
            .filter(|(event, pending)| {
                event.contains(":opplan:") && **pending == Value::Bool(false)
            })
            .map(|(event, _)| (event.clone(), Value::Bool(true)))
            .collect::<Map<String, Value>>();
        if !resolved.is_empty() {
            updates.push(("search_recovery_events".into(), Value::Object(resolved)));
        }
    }
    Ok(Some(updates))
}
const SERVER_FIELDS: [&str; 10] = [
    "schema_version",
    "document_type",
    "document_uuid",
    "id",
    "revision",
    "content_hash",
    "title",
    "slug",
    "links",
    "severity",
];

fn specialist_draft(artifact: &Artifact, raw: &str) -> Result<ArtifactDraft, String> {
    let rest = raw
        .strip_prefix("---\n")
        .ok_or("Specialist document has no canonical frontmatter")?;
    let (header, body) = rest
        .split_once("\n---\n")
        .ok_or("Specialist document has no closed frontmatter")?;
    let mut seen = HashSet::new();
    for line in header.lines() {
        let (key, _) = line
            .split_once(':')
            .ok_or("Specialist frontmatter must have one key per line")?;
        let key = serde_json::from_str::<String>(key).unwrap_or_else(|_| key.to_owned());
        if !seen.insert(key) {
            return Err("Specialist frontmatter has duplicate keys".into());
        }
    }
    let parsed: Value = serde_yaml::from_str(header)
        .map_err(|_| "Specialist frontmatter is invalid YAML".to_string())?;
    let metadata = parsed
        .as_object()
        .ok_or("Specialist frontmatter must be an object")?;
    let latest = artifact
        .revisions
        .last()
        .ok_or("Finding has no committed revision")?;
    for (key, expected) in [
        ("schema_version", json!(2)),
        ("document_type", json!("finding")),
        ("document_uuid", json!(artifact.document_uuid)),
        ("id", json!(artifact.label)),
        ("revision", json!(latest.revision)),
        ("content_hash", json!(latest.content_hash)),
        ("slug", json!(artifact.draft.slug)),
        ("links", json!(artifact.draft.links)),
    ] {
        if metadata.get(key) != Some(&expected) {
            return Err(format!(
                "Specialist frontmatter {key} does not match the committed finding"
            ));
        }
    }
    let mut draft = artifact.draft.clone();
    if let Some(title) = metadata.get("title") {
        draft.title = title
            .as_str()
            .ok_or("Specialist title must be text")?
            .to_owned();
    }
    if let Some(severity) = metadata.get("severity") {
        draft.severity = serde_json::from_value(severity.clone())
            .map_err(|_| "Specialist severity is invalid")?;
    }
    draft.body = body.trim().to_owned();
    draft.metadata = metadata
        .iter()
        .filter(|(key, _)| !SERVER_FIELDS.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    draft.validate().map_err(|error| error.to_string())?;
    Ok(draft)
}

fn evidence_path(raw: &str) -> Result<&str, String> {
    if raw.is_empty()
        || raw.len() > 1024
        || raw.chars().any(|character| {
            character.is_whitespace()
                || matches!(character, '\\' | '?' | '#' | '%' | ':')
                || character <= '\u{1f}'
                || character == '\u{7f}'
        })
        || raw.split('/').any(|part| matches!(part, "" | "." | ".."))
        || ![
            "findings/evidence/",
            "recon/evidence/",
            "exploit/evidence/",
            "evidence/",
        ]
        .iter()
        .any(|root| raw.starts_with(root))
    {
        return Err("Evidence path is not canonical and engagement-relative".into());
    }
    Ok(raw)
}

async fn evidence_hashes(
    backend: &BackendRef,
    cx: &mut BackendCx,
    draft: &ArtifactDraft,
) -> Result<Map<String, Value>, String> {
    let mut paths = Vec::<String>::new();
    if let Some(pointer) = draft.metadata.get("evidence_pointer") {
        let path = pointer.as_str().ok_or("Evidence pointer must be a path")?;
        paths.push(evidence_path(path)?.to_owned());
    }
    if let Some(manifest) = draft.metadata.get("evidence_manifest") {
        let entries = manifest
            .as_array()
            .ok_or("Evidence manifest must be an array")?;
        for entry in entries {
            if let Some(path) = entry.get("path") {
                let path = path.as_str().ok_or("Evidence manifest path must be text")?;
                paths.push(evidence_path(path)?.to_owned());
            }
        }
    }
    let mut hashes = Map::new();
    for path in paths {
        if hashes.contains_key(&path) {
            continue;
        }
        let content = artifact_tools::download(backend, cx, &path)
            .await?
            .ok_or_else(|| format!("Missing exact evidence bytes: {path}"))?;
        hashes.insert(path, json!(sha256_hex(&content)));
    }
    Ok(hashes)
}

pub(super) struct TaskHandoff {
    pub run_id: String,
    pub call_id: String,
    pub task_id: String,
    pub plan_revision: u64,
    pub role: String,
    pub assigned_document_uuids: Vec<Uuid>,
    pub registry: ArtifactRegistry,
    pub scope_digest: Option<String>,
}

impl TaskHandoff {
    /// Capture from the parent checkpoint before Harness runs the child. Raw
    /// task arguments select an objective; only its committed OPPLAN row grants
    /// document access. The planned task tool performs the full preflight.
    pub(super) fn capture(request: &ToolCallRequest) -> Option<Self> {
        let session: SearchSession =
            serde_json::from_str(request.state.get("search_state")?.as_str()?).ok()?;
        let task_id = request.tool_call.args.get("task_id")?.as_str()?;
        let role = request.tool_call.args.get("subagent_type")?.as_str()?;
        let revision = request.tool_call.args.get("plan_revision")?.as_u64()?;
        if request
            .tool_call
            .args
            .get("assigned_document_uuids")
            .is_some()
        {
            return None;
        }
        let plan = persist::from_state(&request.state).ok()?;
        if revision != plan.revision {
            return None;
        }
        if !matches!(
            dispatch::validate_dispatch(&plan, task_id, revision, role, None, |_| None),
            Ok(None)
        ) {
            return None;
        }
        let assigned_document_uuids =
            dispatch::validated_document_assignment(&plan, task_id, role, &request.state).ok()?;
        let registry = inspection_registry(&request.state).ok()?;
        let scope_digest = request
            .runtime
            .ctx
            .context()
            .and_then(|value| value.get("configurable").or(Some(value)))
            .and_then(|value| value.get("research_scope_digest"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        Some(Self {
            run_id: session.run_id,
            call_id: request.runtime.tool_call_id.clone(),
            task_id: task_id.to_owned(),
            plan_revision: revision,
            role: role.to_owned(),
            assigned_document_uuids,
            registry,
            scope_digest,
        })
    }

    /// Check the call snapshot for internal consistency. The API serializes
    /// runs on one thread and the search wrapper forbids same-turn writers;
    /// this is not a durable CAS across threads sharing a workspace (#1436).
    fn still_current(&self, state: &Value) -> bool {
        let Ok(plan) = persist::from_state(state) else {
            return false;
        };
        if plan.revision != self.plan_revision {
            return false;
        }
        if dispatch::validated_document_assignment(&plan, &self.task_id, &self.role, state)
            .ok()
            .as_deref()
            != Some(self.assigned_document_uuids.as_slice())
        {
            return false;
        }
        self.registry.artifacts.is_empty()
            || inspection_registry(state).is_ok_and(|registry| registry == self.registry)
    }
}

async fn import_documents(
    handoff: &TaskHandoff,
    backend: &BackendRef,
    cx: &mut BackendCx,
) -> Result<ArtifactRegistry, String> {
    let role = match handoff.role.as_str() {
        "verifier" | "finding_verifier" => "finding_verifier",
        "finding_reporter" | "report_drafter" => "reporter",
        _ => return Ok(handoff.registry.clone()),
    };
    let context = ActorContext {
        actor: format!("{}:{}", handoff.run_id, handoff.call_id),
        role: role.to_owned(),
        objective_id: Some(handoff.task_id.clone()),
    };
    let mut registry = handoff.registry.clone();
    for id in &handoff.assigned_document_uuids {
        let artifact = get_artifact(&registry, *id).map_err(|error| error.to_string())?;
        if artifact.draft.kind != ArtifactKind::Finding || artifact.revisions.is_empty() {
            return Err(format!(
                "Assigned document is not a committed finding: {id}"
            ));
        }
        let path = artifact.current_path().map_err(|error| error.to_string())?;
        let Some(bytes) = artifact_tools::download(backend, cx, &path).await? else {
            return Err(format!("Assigned finding file is missing: {path}"));
        };
        let raw = std::str::from_utf8(&bytes)
            .map_err(|_| format!("Assigned finding is not UTF-8: {path}"))?;
        if raw == artifact.revisions.last().expect("committed").markdown {
            continue;
        }
        let mut draft = specialist_draft(artifact, raw)?;
        if role == "finding_verifier" {
            let hashes = evidence_hashes(backend, cx, &draft).await?;
            draft
                .metadata
                .insert("verified_evidence_hashes".into(), Value::Object(hashes));
            draft
                .metadata
                .insert("verified_scope_digest".into(), json!(handoff.scope_digest));
        }
        let prior_revision = artifact.revision();
        let prior_draft_version = artifact.draft_version;
        registry = update_draft(
            &registry,
            DraftUpdate {
                document_uuid: *id,
                expected_draft_version: prior_draft_version,
                draft,
            },
            &context,
        )
        .map_err(|error| error.to_string())?;
        registry = commit(
            &registry,
            &CommitRequest {
                document_uuid: *id,
                expected_revision: prior_revision,
                operation_key: format!(
                    "{}:{}:{}:{}",
                    handoff.run_id,
                    handoff.call_id,
                    id,
                    sha256_hex(&bytes)
                ),
                reason: "Capture independently returned specialist document".into(),
            },
            &context,
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(registry)
}

fn task_event(handoff: &TaskHandoff) -> (String, CVal) {
    (
        "search_task_events".into(),
        CVal::json(json!({(format!("{}:{}", handoff.run_id, handoff.call_id)): handoff.task_id})),
    )
}

fn return_status(command: &Command, call_id: &str) -> Option<String> {
    command.update.iter().find_map(|(key, value)| {
        if key != "messages" {
            return None;
        }
        value.to_value().as_array()?.iter().find_map(|message| {
            (message.get("tool_call_id").and_then(Value::as_str) == Some(call_id))
                .then(|| message.get("status")?.as_str().map(str::to_owned))
                .flatten()
        })
    })
}

pub(super) fn clear_recovery_after_publish(
    output: ToolOutput,
    state: &Value,
    call_id: &str,
) -> ToolOutput {
    let ToolOutput::Command(mut command) = output else {
        return output;
    };
    if return_status(&command, call_id).as_deref() != Some("success") {
        return ToolOutput::Command(command);
    }
    let materialized = command.update.iter().any(|(key, value)| {
        key == "artifact_registry"
            && value
                .to_value()
                .as_str()
                .and_then(|raw| serde_json::from_str::<ArtifactRegistry>(raw).ok())
                .is_some_and(|registry| registry.materialized)
    });
    if !materialized {
        return ToolOutput::Command(command);
    }
    let cleared = state
        .get("search_recovery_events")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|events| events.iter())
        .filter(|(key, resolved)| !key.contains(":opplan:") && *resolved == &Value::Bool(false))
        .map(|(key, _)| (key.clone(), Value::Bool(true)))
        .collect::<Map<String, Value>>();
    if !cleared.is_empty() {
        command.update.push((
            "search_recovery_events".into(),
            CVal::json(Value::Object(cleared)),
        ));
    }
    ToolOutput::Command(command)
}

fn replace_message(command: &mut Command, call_id: &str, detail: String) {
    let mut messages = command
        .update
        .iter()
        .filter(|(key, _)| key == "messages")
        .flat_map(|(_, value)| value.to_value().as_array().cloned().unwrap_or_default())
        .filter(|message| message.get("tool_call_id").and_then(Value::as_str) != Some(call_id))
        .collect::<Vec<_>>();
    messages.push(tool_message(json!(detail), call_id, None, "error"));
    command.update.retain(|(key, _)| key != "messages");
    command
        .update
        .push(("messages".into(), CVal::json(json!(messages))));
}

fn child_file_overlay(state: &Value, command: &Command) -> Value {
    let mut merged = state.clone();
    let Some(files) = command
        .update
        .iter()
        .find(|(key, _)| key == "files")
        .and_then(|(_, value)| value.to_value().as_object().cloned())
    else {
        return merged;
    };
    let Some(root) = merged.as_object_mut() else {
        return merged;
    };
    let target = root.entry("files".to_owned()).or_insert_with(|| json!({}));
    if let Some(target) = target.as_object_mut() {
        target.extend(files);
    }
    merged
}

fn protected_file(path: &str, registry: &ArtifactRegistry) -> bool {
    if path == "plan"
        || path.starts_with("plan/")
        || path == "/workspace/plan"
        || path.starts_with("/workspace/plan/")
        || path.ends_with("/workspace/plan")
        || path.contains("/workspace/plan/")
        || path.split('/').any(|part| matches!(part, "." | ".."))
    {
        return true;
    }
    let mut protected = vec![
        "plan/artifact-registry.json".to_owned(),
        "plan/opplan.json".to_owned(),
    ];
    for artifact in registry.artifacts.values() {
        if let Ok(path) = artifact.current_path() {
            protected.push(path);
        }
        protected.extend(artifact.aliases.iter().cloned());
        for revision in &artifact.revisions {
            protected.push(revision.relative_path.clone());
            protected.push(format!(
                "plan/artifacts/{}/{:06}.json",
                artifact.document_uuid, revision.revision
            ));
        }
    }
    protected.iter().any(|relative| {
        path == format!("/workspace/{relative}") || path.ends_with(&format!("/{relative}"))
    })
}

fn merge_returned_files(
    command: &mut Command,
    registry: &ArtifactRegistry,
    pending: Map<String, Value>,
) {
    let mut child = command
        .update
        .iter()
        .find(|(key, _)| key == "files")
        .and_then(|(_, value)| value.to_value().as_object().cloned())
        .unwrap_or_default();
    child.retain(|path, _| !protected_file(path, registry));
    child.extend(pending);
    command.update.retain(|(key, _)| key != "files");
    if !child.is_empty() {
        command
            .update
            .push(("files".into(), CVal::json(Value::Object(child))));
    }
}

/// Apply a task's authorized document edit and republish canonical files. A
/// failed task keeps the parent checkpoint registry; the graph barrier restores
/// canonical files. A publication failure retains the imported revision for retry.
pub(super) async fn import_return(
    output: ToolOutput,
    handoff: Option<&TaskHandoff>,
    backend: &BackendRef,
    publisher: Option<&artifact_tools::SnapshotPublisherRef>,
    runtime: &ToolRuntime,
) -> ToolOutput {
    let ToolOutput::Command(mut command) = output else {
        return output;
    };
    let Some(handoff) = handoff else {
        return ToolOutput::Command(command);
    };
    let status = return_status(&command, &handoff.call_id);
    if !dispatch::is_document_writer(&handoff.role) {
        merge_returned_files(&mut command, &handoff.registry, Map::new());
        return ToolOutput::Command(command);
    }
    let mut diagnostic = None;
    let active = handoff.still_current(&runtime.state);
    if !active {
        diagnostic = Some("Specialist return has a stale plan or artifact revision".to_owned());
    }
    let overlay = child_file_overlay(&runtime.state, &command);
    let mut cx = BackendCx::new(&overlay, runtime.store(), runtime.ctx.context().cloned());
    let registry = if active && status.as_deref() == Some("success") {
        match import_documents(handoff, backend, &mut cx).await {
            Ok(registry) => registry,
            Err(error) => {
                diagnostic = Some(format!("Specialist document commit rejected: {error}"));
                handoff.registry.clone()
            }
        }
    } else {
        handoff.registry.clone()
    };
    let (published, recovery) = if registry.artifacts.is_empty() {
        (registry, None)
    } else {
        match artifact_tools::materialize(
            backend,
            &mut cx,
            publisher.map(|item| item.as_ref()),
            &registry,
        )
        .await
        {
            Ok(published) => (published, Some(true)),
            Err(error) => {
                diagnostic = Some(format!(
                    "Document publication pending; call publish_artifacts: {error}"
                ));
                (
                    ArtifactRegistry {
                        materialized: false,
                        ..registry
                    },
                    Some(false),
                )
            }
        }
    };
    if (published != handoff.registry || recovery == Some(false))
        && let Ok(raw) = serde_json::to_string(&published)
    {
        command
            .update
            .push(("artifact_registry".into(), CVal::json(json!(raw))));
    }
    if let Some(recovered) = recovery {
        let key = format!("{}:{}", handoff.run_id, handoff.call_id);
        if !recovered
            || runtime
                .state
                .get("search_recovery_events")
                .and_then(|value| value.get(&key))
                == Some(&Value::Bool(false))
        {
            command.update.push((
                "search_recovery_events".into(),
                CVal::json(json!({(key):recovered})),
            ));
        }
    }
    merge_returned_files(&mut command, &published, cx.pending);
    if let Some(detail) = diagnostic {
        replace_message(&mut command, &handoff.call_id, detail);
    }
    ToolOutput::Command(command)
}

/// A specialist may return files, but cannot replace coordinator-owned state.
/// A completed task or a failed specialist return records its task identity.
pub(super) fn accept_return(output: ToolOutput, handoff: Option<&TaskHandoff>) -> ToolOutput {
    match output {
        ToolOutput::Command(mut command) => {
            command.update.retain(|(key, _)| {
                !PROTECTED.contains(&key.as_str())
                    && !OPPLAN_PROTECTED.contains(&key.as_str())
                    && !WORKFLOW_PINS.contains(&key.as_str())
            });
            if let Some(handoff) = handoff {
                command.update.push(task_event(handoff));
            }
            ToolOutput::Command(command)
        }
        ToolOutput::Message(message) => {
            if let Some(handoff) = handoff
                && message.get("status").and_then(serde_json::Value::as_str) == Some("error")
                && !message
                    .get("content")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|content| content.starts_with("OPPLAN dispatch rejected:"))
            {
                ToolOutput::Command(Command::new(
                    vec![
                        ("messages".into(), CVal::json(json!([message]))),
                        task_event(handoff),
                    ],
                    Vec::new(),
                ))
            } else {
                ToolOutput::Message(message)
            }
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use quantum_agent_harness::backends::BackendCx;
    use quantum_agent_harness::prelude::{BackendRef, StateBackend};
    use quantum_agent_harness::quantum_agent::types::Command;
    use quantum_agent_harness::quantum_agent_llm::tool::ToolOutput;
    use serde_json::json;

    use super::*;

    fn handoff() -> TaskHandoff {
        TaskHandoff {
            run_id: "run".into(),
            call_id: "call".into(),
            task_id: "OBJ-1".into(),
            plan_revision: 1,
            role: "finding_verifier".into(),
            assigned_document_uuids: Vec::new(),
            registry: ArtifactRegistry::default(),
            scope_digest: None,
        }
    }

    fn committed_finding() -> (ArtifactRegistry, Uuid) {
        let cases: Value =
            serde_json::from_str(include_str!("../../fixtures/artifact_registry_cases.json"))
                .unwrap();
        let registry: ArtifactRegistry =
            serde_json::from_value(cases["committed_registry"].clone()).unwrap();
        let id = registry.artifacts.values().next().unwrap().document_uuid;
        (registry, id)
    }

    #[test]
    fn task_call_identity_is_required_before_baseline_capture() {
        let mut missing = messages::ToolCall::new("task", json!({}), "present");
        missing.id = None;
        assert!(task_call_ids(&[missing]).is_err());
        let empty = messages::ToolCall::new("task", json!({}), "");
        assert!(task_call_ids(&[empty]).is_err());
        let ordinary = messages::ToolCall::new("read_file", json!({}), "");
        assert!(task_call_ids(&[ordinary]).unwrap().is_empty());
    }

    #[test]
    fn baseline_workspace_resolution_accepts_context_only_identity() {
        let state = json!({});
        let cx = BackendCx::new(
            &state,
            None,
            Some(json!({"configurable":{"workspace_path":"/workspace/run-a"}})),
        );
        assert_eq!(
            crate::engagement_backend::workspace_from_run(&cx),
            Some("/workspace/run-a")
        );
    }

    #[test]
    fn return_snapshot_rejects_swapped_or_stale_objective_binding() {
        let (registry, id) = committed_finding();
        let fixture: Value =
            serde_json::from_str(include_str!("../../fixtures/opplan_model_cases.json")).unwrap();
        let mut objective = fixture["objectives"][0]["expected"].clone();
        objective["id"] = json!("OBJ-1");
        objective["owner"] = json!("finding_verifier");
        objective["assigned_document_uuids"] = json!([id]);
        let state = json!({
            "search_state":"active",
            "plan_revision":1,
            "objectives":[objective],
            "artifact_registry":serde_json::to_string(&registry).unwrap()
        });
        let mut handoff = handoff();
        handoff.assigned_document_uuids = vec![id];
        handoff.registry = registry;
        assert!(handoff.still_current(&state));
        let mut stale = state.clone();
        stale["plan_revision"] = json!(2);
        assert!(!handoff.still_current(&stale));
        let mut swapped = state.clone();
        swapped["objectives"][0]["assigned_document_uuids"] = json!([]);
        assert!(!handoff.still_current(&swapped));
        let mut unknown = state;
        unknown["artifact_registry"] =
            json!(serde_json::to_string(&ArtifactRegistry::default()).unwrap());
        assert!(!handoff.still_current(&unknown));
    }

    #[test]
    fn nonwriter_without_registry_does_not_compare_random_empty_defaults() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../fixtures/opplan_model_cases.json")).unwrap();
        let mut objective = fixture["objectives"][0]["expected"].clone();
        objective["id"] = json!("OBJ-1");
        objective["owner"] = json!("recon");
        let state = json!({"plan_revision":1,"objectives":[objective]});
        let mut handoff = handoff();
        handoff.role = "recon".into();
        assert!(handoff.still_current(&state));
    }

    #[test]
    fn specialist_frontmatter_requires_exact_committed_identity() {
        let (registry, id) = committed_finding();
        let artifact = get_artifact(&registry, id).unwrap();
        let canonical = &artifact.revisions[0].markdown;
        let edited = canonical.replace("Evidence body", "Specialist body");
        let draft = specialist_draft(artifact, &edited).unwrap();
        assert_eq!(draft.body, "Specialist body");
        assert_eq!(draft.kind, ArtifactKind::Finding);
        assert!(
            specialist_draft(
                artifact,
                &edited.replace(&id.to_string(), "00000000-0000-4000-8000-000000000099")
            )
            .is_err()
        );
        assert!(
            specialist_draft(
                artifact,
                &edited.replace("\"revision\": 1", "\"revision\": 2")
            )
            .is_err()
        );
        assert!(
            specialist_draft(
                artifact,
                &edited.replacen("---\n", "---\n\"document_uuid\": \"forged\"\n", 1)
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn assigned_verifier_imports_exact_evidence_bytes_with_role_provenance() {
        let (registry, id) = committed_finding();
        let artifact = get_artifact(&registry, id).unwrap();
        let path = artifact.current_path().unwrap();
        let edited = artifact.revisions[0]
            .markdown
            .replace("Evidence body", "Specialist body")
            .replacen(
                "---\n",
                "---\n\"evidence_pointer\": \"evidence/response.http\"\n",
                1,
            );
        let state = json!({"files":{
            (format!("/workspace/{path}")): {"content":edited},
            "/workspace/evidence/response.http":{"content":"exact evidence bytes"}
        }});
        let mut cx = BackendCx::new(&state, None, None);
        let backend: BackendRef = Arc::new(StateBackend);
        let mut handoff = handoff();
        handoff.registry = registry;
        handoff.assigned_document_uuids = vec![id];
        handoff.scope_digest = Some("scope-1".into());
        let imported = import_documents(&handoff, &backend, &mut cx).await.unwrap();
        let latest = imported.artifacts[&id.to_string()]
            .revisions
            .last()
            .unwrap();
        assert_eq!(latest.revision, 2);
        assert_eq!(latest.author.role, "finding_verifier");
        assert_eq!(latest.author.objective_id.as_deref(), Some("OBJ-1"));
        assert_eq!(latest.draft.metadata["verified_scope_digest"], "scope-1");
        assert_eq!(
            latest.draft.metadata["verified_evidence_hashes"]["evidence/response.http"],
            sha256_hex(b"exact evidence bytes")
        );
        assert_eq!(
            import_documents(&handoff, &backend, &mut cx).await.unwrap(),
            imported
        );

        let mut missing = state.clone();
        missing["files"]
            .as_object_mut()
            .unwrap()
            .remove("/workspace/evidence/response.http");
        let mut cx = BackendCx::new(&missing, None, None);
        assert!(
            import_documents(&handoff, &backend, &mut cx)
                .await
                .unwrap_err()
                .contains("Missing exact evidence bytes")
        );
    }

    #[tokio::test]
    async fn reporter_cannot_erase_independent_verdict() {
        let (registry, id) = committed_finding();
        let artifact = get_artifact(&registry, id).unwrap();
        let path = artifact.current_path().unwrap();
        let edited = artifact.revisions[0]
            .markdown
            .replace("Evidence body", "Reporter prose")
            .replace(
                "\"verification_status\": \"verified\"",
                "\"verification_status\": \"rejected\"",
            );
        assert!(edited.contains("\"verification_status\": \"rejected\""));
        let state = json!({"files":{(format!("/workspace/{path}")):{"content":edited}}});
        let mut cx = BackendCx::new(&state, None, None);
        let backend: BackendRef = Arc::new(StateBackend);
        let mut handoff = handoff();
        handoff.role = "finding_reporter".into();
        handoff.registry = registry;
        handoff.assigned_document_uuids = vec![id];
        let imported = import_documents(&handoff, &backend, &mut cx).await.unwrap();
        let latest = imported.artifacts[&id.to_string()]
            .revisions
            .last()
            .unwrap();
        assert_eq!(latest.author.role, "reporter");
        assert_eq!(latest.draft.metadata["verification_status"], "verified");
    }

    #[test]
    fn successful_equal_publication_clears_only_pending_recovery_events() {
        let (mut registry, _) = committed_finding();
        registry.materialized = true;
        let output = ToolOutput::Command(Command::new(
            vec![
                (
                    "artifact_registry".into(),
                    CVal::json(json!(serde_json::to_string(&registry).unwrap())),
                ),
                (
                    "messages".into(),
                    CVal::json(json!([tool_message(
                        json!("done"),
                        "publish",
                        None,
                        "success"
                    )])),
                ),
            ],
            Vec::new(),
        ));
        let state = json!({"search_recovery_events":{"run:a":false,"run:b":true}});
        let ToolOutput::Command(command) = clear_recovery_after_publish(output, &state, "publish")
        else {
            panic!("publication must keep command");
        };
        let event = command
            .update
            .iter()
            .find(|(key, _)| key == "search_recovery_events")
            .unwrap()
            .1
            .to_value();
        assert_eq!(event, json!({"run:a":true}));
    }

    #[test]
    fn canonical_file_updates_override_child_without_erasing_evidence() {
        let (registry, id) = committed_finding();
        let path = registry.artifacts[&id.to_string()].current_path().unwrap();
        let mut command = Command::new(
            vec![(
                "files".into(),
                CVal::json(json!({
                    (format!("/workspace/{path}")):{"content":"forged"},
                    "/workspace/evidence/kept.txt":{"content":"keep"},
                    "/workspace/plan/opplan.json":{"content":"forged plan"},
                    "/workspace/plan/artifacts/00000000-0000-4000-8000-000000000099/000001.json":{"content":"forged unregistered artifact"},
                    "plan/artifacts/unregistered/000002.json":{"content":"forged relative artifact"}
                })),
            )],
            Vec::new(),
        );
        merge_returned_files(
            &mut command,
            &registry,
            serde_json::from_value(json!({
                (format!("/workspace/{path}")):{"content":"canonical"}
            }))
            .unwrap(),
        );
        let files = command
            .update
            .iter()
            .find(|(key, _)| key == "files")
            .unwrap()
            .1
            .to_value();
        assert_eq!(files[format!("/workspace/{path}")]["content"], "canonical");
        assert_eq!(files["/workspace/evidence/kept.txt"]["content"], "keep");
        assert!(files.get("/workspace/plan/opplan.json").is_none());
        assert!(
            files
                .get("/workspace/plan/artifacts/00000000-0000-4000-8000-000000000099/000001.json")
                .is_none()
        );
        assert!(
            files
                .get("plan/artifacts/unregistered/000002.json")
                .is_none()
        );
    }

    #[test]
    fn task_result_discards_specialist_owned_search_state_but_keeps_files() {
        let output = ToolOutput::Command(Command::new(
            vec![
                ("messages".into(), CVal::json(json!([{"type":"tool"}]))),
                (
                    "files".into(),
                    CVal::json(json!({"/workspace/evidence":"bytes"})),
                ),
                ("artifact_registry".into(), CVal::json(json!("forged"))),
                ("search_state".into(), CVal::json(json!("forged"))),
                ("objectives".into(), CVal::json(json!([{"id":"forged"}]))),
                ("threat_profile".into(), CVal::json(json!("forged"))),
                ("plan_revision".into(), CVal::json(json!(99))),
                ("plan_facts".into(), CVal::json(json!([{"id":"forged"}]))),
                ("workflow_snapshot".into(), CVal::json(json!("forged"))),
                (
                    "planning_workflow_snapshot".into(),
                    CVal::json(json!("forged")),
                ),
            ],
            Vec::new(),
        ));
        let ToolOutput::Command(command) = accept_return(output, Some(&handoff())) else {
            panic!("task must return a command");
        };
        let keys = command
            .update
            .iter()
            .map(|(key, _)| key.as_str())
            .collect::<Vec<_>>();
        assert_eq!(keys, ["messages", "files", "search_task_events"]);
    }

    #[test]
    fn invalid_handoff_still_discards_protected_updates() {
        let output = ToolOutput::Command(Command::new(
            vec![
                ("messages".into(), CVal::json(json!([]))),
                (
                    "search_recovery_events".into(),
                    CVal::json(json!({"forged":true})),
                ),
            ],
            Vec::new(),
        ));
        let ToolOutput::Command(command) = accept_return(output, None) else {
            panic!("task must return a command");
        };
        assert_eq!(command.update.len(), 1);
        assert_eq!(command.update[0].0, "messages");
    }

    #[test]
    fn failed_specialist_records_a_terminal_event_without_registry_update() {
        let handoff = handoff();
        let failure = ToolOutput::Message(json!({
            "type":"tool", "status":"error", "content":"specialist failed", "tool_call_id":"call"
        }));
        let ToolOutput::Command(command) = accept_return(failure, Some(&handoff)) else {
            panic!("failed specialist must leave a task event");
        };
        let keys = command
            .update
            .iter()
            .map(|(key, _)| key.as_str())
            .collect::<Vec<_>>();
        assert_eq!(keys, ["messages", "search_task_events"]);

        let rejection = ToolOutput::Message(json!({
            "type":"tool", "status":"error", "content":"OPPLAN dispatch rejected: stale revision"
        }));
        assert!(matches!(
            accept_return(rejection, Some(&handoff)),
            ToolOutput::Message(_)
        ));
    }
}
