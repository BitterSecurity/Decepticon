//! Specialist task-return handling: import assigned finding edits, rematerialize,
//! restore on failure, and record search task and recovery events.

use indexmap::IndexMap;
use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::{BackendRef, CVal, Fail, messages};
use quantum_agent_harness::quantum_agent::types::Command;
use quantum_agent_harness::quantum_agent_llm::tool::ToolOutput;
use quantum_agent_harness::quantum_agent_llm::tool_node::ToolCallRequest;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::runtime::inspection_registry;
use super::{SearchEvents, SearchSession};
use crate::artifact::{
    ActorContext, ArtifactDraft, ArtifactError, ArtifactKind, ArtifactRegistry, CommitRequest,
    DraftUpdate, Severity, canonical_content, commit, materialize, pending_files, sha256_hex,
    update_draft,
};

pub(crate) const DOCUMENT_WRITERS: [&str; 7] = [
    "verifier",
    "finding_verifier",
    "validator",
    "bugclaw_validator",
    "report",
    "finding_reporter",
    "report_drafter",
];
pub(crate) const VERIFIER_WRITERS: [&str; 4] = [
    "verifier",
    "finding_verifier",
    "validator",
    "bugclaw_validator",
];
const REPORTERS: [&str; 3] = ["report", "finding_reporter", "report_drafter"];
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
const ATTESTATION: &str = "__decepticon_candidate_attestation";
const CHILD_DROPPED: [&str; 5] = [
    "artifact_registry",
    "search_state",
    "search_receipt",
    "search_last_review",
    "search_turn_active",
];
const EVIDENCE_ROOTS: [&str; 4] = [
    "findings/evidence/",
    "recon/evidence/",
    "exploit/evidence/",
    "evidence/",
];

fn artifact_error(message: impl Into<String>) -> ArtifactError {
    ArtifactError(message.into())
}

pub(crate) fn is_document_writer(role: &str) -> bool {
    DOCUMENT_WRITERS.contains(&role)
}

pub(crate) fn is_verifier_writer(role: &str) -> bool {
    VERIFIER_WRITERS.contains(&role)
}

fn import_role(role: &str) -> Option<&'static str> {
    if REPORTERS.contains(&role) {
        Some("reporter")
    } else if VERIFIER_WRITERS.contains(&role) {
        Some("finding_verifier")
    } else {
        None
    }
}

fn backend_cx(request: &ToolCallRequest) -> BackendCx {
    BackendCx::new(
        &request.state,
        request.runtime.store(),
        request.runtime.ctx.context().cloned(),
    )
}

fn workspace_file(relative: &str) -> String {
    format!("/workspace/{relative}")
}

fn load_events(state: &Value) -> SearchEvents {
    state
        .get("search_task_events")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

pub(crate) fn load_recovery(state: &Value) -> IndexMap<String, bool> {
    state
        .get("search_recovery_events")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

pub(crate) fn restoration_pending(session: &SearchSession, state: &Value) -> bool {
    let prefix = format!("{}:", session.run_id);
    load_recovery(state)
        .iter()
        .any(|(key, resolved)| key.starts_with(&prefix) && !*resolved)
}

fn sibling_task_ids(state: &Value) -> Vec<String> {
    state
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages_in_state| {
            messages_in_state
                .iter()
                .rev()
                .find(|message| messages::msg_type(message) == "ai")
        })
        .map(messages::tool_calls)
        .unwrap_or_default()
        .into_iter()
        .filter(|call| call.name == "task")
        .map(|call| call.id_str().to_owned())
        .collect()
}

pub(crate) fn review_required(session: &SearchSession, state: &Value) -> bool {
    let events = super::current_events(session, &load_events(state));
    let siblings = sibling_task_ids(state);
    let prefix = format!("{}:", session.run_id);
    events.keys().any(|key| {
        if session
            .reviewed_task_ids
            .iter()
            .any(|reviewed| reviewed == key)
        {
            return false;
        }
        let call_id = key.strip_prefix(&prefix).unwrap_or(key);
        !siblings.iter().any(|sibling| sibling == call_id)
    })
}

fn assignment_text(args: &Value) -> String {
    serde_json::to_string(args).unwrap_or_else(|_| args.to_string())
}

fn assigned(artifact_uuid: &str, path: &str, assignment: &str) -> bool {
    assignment.contains(artifact_uuid) || assignment.contains(path)
}

fn evidence_relative(path: &str) -> Result<String, ArtifactError> {
    let trimmed = path.trim().trim_start_matches('/');
    let relative = trimmed
        .strip_prefix("workspace/")
        .unwrap_or(trimmed)
        .replace('\\', "/");
    if relative.is_empty()
        || relative
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || !EVIDENCE_ROOTS.iter().any(|root| relative.starts_with(root))
    {
        return Err(artifact_error(
            "path must be inside an engagement evidence directory",
        ));
    }
    Ok(relative)
}

async fn download_bytes(
    backend: &BackendRef,
    cx: &mut BackendCx,
    path: &str,
) -> Result<Vec<u8>, ArtifactError> {
    let paths = [path.to_string()];
    let responses = backend.download_files(cx, &paths).await;
    if responses.len() != 1 || responses[0].error.is_some() {
        return Err(artifact_error(format!(
            "Missing exact evidence bytes: {path}"
        )));
    }
    responses[0]
        .content
        .clone()
        .ok_or_else(|| artifact_error(format!("Missing exact evidence bytes: {path}")))
}

async fn read_text(backend: &BackendRef, cx: &mut BackendCx, path: &str) -> Option<String> {
    let result = backend.read(cx, path, 0, 10_000).await.ok()?;
    if result.error.is_some() {
        return None;
    }
    result.content
}

async fn evidence_hashes(
    draft: &ArtifactDraft,
    backend: &BackendRef,
    cx: &mut BackendCx,
) -> Result<IndexMap<String, String>, ArtifactError> {
    let mut paths = Vec::new();
    if let Some(pointer) = draft
        .metadata
        .get("evidence_pointer")
        .and_then(Value::as_str)
    {
        paths.push(pointer.to_string());
    }
    if let Some(manifest) = draft
        .metadata
        .get("evidence_manifest")
        .and_then(Value::as_array)
    {
        for item in manifest {
            if let Some(path) = item.get("path").and_then(Value::as_str) {
                paths.push(path.to_string());
            }
        }
    }
    let mut hashes = IndexMap::new();
    for path in paths {
        let relative = evidence_relative(&path)?;
        if hashes.contains_key(&relative) {
            continue;
        }
        let bytes = download_bytes(backend, cx, &workspace_file(&relative)).await?;
        hashes.insert(relative, format!("{:x}", Sha256::digest(&bytes)));
    }
    Ok(hashes)
}

fn candidate_claim_hash(draft: &ArtifactDraft) -> Result<String, ArtifactError> {
    let mut claim = draft.clone();
    claim.metadata.shift_remove("status");
    Ok(sha256_hex(&canonical_content(&claim)?))
}

fn new_candidate_attestation(
    registry: &ArtifactRegistry,
    artifact: &crate::artifact::Artifact,
    draft: &ArtifactDraft,
    scope_digest: Option<&str>,
) -> Result<Option<Value>, ArtifactError> {
    let Some(raw_reference) = draft.metadata.get("candidate_verification") else {
        return Ok(None);
    };
    if raw_reference
        == artifact
            .draft
            .metadata
            .get("candidate_verification")
            .unwrap_or(&Value::Null)
        && artifact
            .draft
            .metadata
            .contains_key("candidate_verification")
    {
        return Ok(None);
    }
    if artifact
        .revisions
        .last()
        .and_then(|revision| revision.draft.metadata.get("candidate_verification"))
        == Some(raw_reference)
    {
        return Ok(None);
    }
    let reference = raw_reference.as_object().ok_or_else(|| {
        artifact_error("Verifier candidate_verification must pin UUID, revision and hash")
    })?;
    let document_uuid = reference
        .get("document_uuid")
        .and_then(Value::as_str)
        .and_then(|raw| Uuid::parse_str(raw).ok())
        .ok_or_else(|| {
            artifact_error("Verifier candidate_verification must pin UUID, revision and hash")
        })?;
    let revision = reference
        .get("revision")
        .and_then(Value::as_u64)
        .filter(|value| *value >= 1)
        .ok_or_else(|| {
            artifact_error("Verifier candidate_verification must pin UUID, revision and hash")
        })?;
    let content_hash = reference
        .get("content_hash")
        .and_then(Value::as_str)
        .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| {
            artifact_error("Verifier candidate_verification must pin UUID, revision and hash")
        })?;
    let Some(candidate) = registry.artifacts.get(&document_uuid.to_string()) else {
        return Err(artifact_error(
            "Verifier candidate reference must identify a registered HYP/AP",
        ));
    };
    if !matches!(
        candidate.draft.kind,
        ArtifactKind::Hypothesis | ArtifactKind::AttackPlan
    ) {
        return Err(artifact_error(
            "Verifier candidate reference must identify a registered HYP/AP",
        ));
    }
    if candidate.revision() != revision || candidate.content_hash() != Some(content_hash) {
        return Err(artifact_error(
            "Verifier candidate reference must pin the current committed revision",
        ));
    }
    if candidate
        .revisions
        .last()
        .is_none_or(|latest| candidate.draft != latest.draft)
    {
        return Err(artifact_error(
            "Commit candidate edits before independent verification",
        ));
    }
    if draft.metadata.get("result_kind") != Some(&json!("vulnerability"))
        || draft.metadata.get("verification_status") != Some(&json!("verified"))
    {
        return Ok(None);
    }
    let hashes_present = match draft.metadata.get("verified_evidence_hashes") {
        Some(Value::Object(map)) => !map.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Null) | None => false,
        Some(_) => true,
    };
    if scope_digest.is_none() || !hashes_present {
        return Ok(None);
    }
    Ok(Some(json!({
        "version": 1,
        "candidate": {
            "document_uuid": document_uuid,
            "revision": revision,
            "content_hash": content_hash,
        },
        "claim_sha256": candidate_claim_hash(&candidate.draft)?,
    })))
}

pub(crate) async fn candidate_handoff_baselines(
    registry: &ArtifactRegistry,
    backend: &BackendRef,
    cx: &mut BackendCx,
    assignment: &str,
) -> Result<Vec<(String, String)>, ArtifactError> {
    let mut baselines = Vec::new();
    for artifact in registry.artifacts.values() {
        if artifact.draft.kind != ArtifactKind::Finding || artifact.revisions.is_empty() {
            continue;
        }
        let path = artifact.current_path()?;
        if !assigned(&artifact.document_uuid.to_string(), &path, assignment) {
            continue;
        }
        let bytes = match download_bytes(backend, cx, &workspace_file(&path)).await {
            Ok(bytes) => bytes,
            Err(_) => {
                return Err(artifact_error(
                    "Cannot read assigned finding; call publish_artifacts before verifier task",
                ));
            }
        };
        let committed = artifact
            .revisions
            .last()
            .expect("checked revisions")
            .markdown
            .as_bytes();
        if bytes != committed {
            return Err(artifact_error(
                "Assigned finding differs from committed revision; call publish_artifacts before verifier task",
            ));
        }
        baselines.push((
            artifact.document_uuid.to_string(),
            format!("{:x}", Sha256::digest(&bytes)),
        ));
    }
    Ok(baselines)
}

type ParsedFrontmatter = (Map<String, Value>, String);

fn parse_frontmatter(raw: &str) -> Result<Option<ParsedFrontmatter>, ArtifactError> {
    let parts: Vec<&str> = raw.splitn(3, "---").collect();
    if parts.len() != 3 || !parts[0].trim().is_empty() {
        return Ok(None);
    }
    let parsed: Value = serde_yaml::from_str(parts[1])
        .map_err(|_| artifact_error("Specialist frontmatter is invalid YAML"))?;
    let metadata = parsed
        .as_object()
        .cloned()
        .ok_or_else(|| artifact_error("Specialist frontmatter is invalid YAML"))?;
    Ok(Some((metadata, parts[2].to_string())))
}

fn draft_from_frontmatter(
    artifact: &crate::artifact::Artifact,
    metadata: &Map<String, Value>,
    body: &str,
) -> Result<ArtifactDraft, ArtifactError> {
    let title = metadata
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or(&artifact.draft.title)
        .to_string();
    let severity = match metadata.get("severity") {
        Some(Value::String(raw)) => Some(
            serde_json::from_value::<Severity>(json!(raw))
                .map_err(|error| artifact_error(error.to_string()))?,
        ),
        Some(value) if !value.is_null() => Some(
            serde_json::from_value::<Severity>(value.clone())
                .map_err(|error| artifact_error(error.to_string()))?,
        ),
        _ => artifact.draft.severity,
    };
    let mut next_metadata = IndexMap::new();
    for (key, value) in metadata {
        if SERVER_FIELDS.contains(&key.as_str()) || key == ATTESTATION {
            continue;
        }
        next_metadata.insert(key.clone(), value.clone());
    }
    let draft = ArtifactDraft {
        kind: artifact.draft.kind,
        title,
        slug: artifact.draft.slug.clone(),
        body: body.trim().to_string(),
        severity,
        metadata: next_metadata,
        links: artifact.draft.links.clone(),
    };
    draft.validate()?;
    Ok(draft)
}

pub(crate) async fn import_specialist_edits(
    mut registry: ArtifactRegistry,
    backend: &BackendRef,
    cx: &mut BackendCx,
    context: &ActorContext,
    assignment: &str,
    scope_digest: Option<&str>,
    baseline_hashes: &[(String, String)],
) -> Result<ArtifactRegistry, ArtifactError> {
    let Some(role) = import_role(&context.role) else {
        return Ok(registry);
    };
    let artifacts: Vec<_> = registry.artifacts.values().cloned().collect();
    for artifact in artifacts {
        if artifact.draft.kind != ArtifactKind::Finding || artifact.revisions.is_empty() {
            continue;
        }
        let path = artifact.current_path()?;
        if !assigned(&artifact.document_uuid.to_string(), &path, assignment) {
            continue;
        }
        let Some(raw) = read_text(backend, cx, &workspace_file(&path)).await else {
            continue;
        };
        let committed = &artifact
            .revisions
            .last()
            .expect("checked revisions")
            .markdown;
        if raw == *committed {
            continue;
        }
        let operation_key = format!(
            "{}:{}:{}",
            context.actor,
            artifact.document_uuid,
            sha256_hex(raw.as_bytes())
        );
        if registry.operations.contains_key(&operation_key) {
            continue;
        }
        let Some((metadata, body)) = parse_frontmatter(&raw)? else {
            continue;
        };
        if metadata.get("document_uuid") != Some(&json!(artifact.document_uuid.to_string())) {
            continue;
        }
        let mut draft = draft_from_frontmatter(&artifact, &metadata, &body)?;
        if role == "finding_verifier" {
            let hashes = evidence_hashes(&draft, backend, cx).await?;
            if draft.metadata.get("verification_status") == Some(&json!("verified"))
                && hashes.is_empty()
            {
                return Err(artifact_error(
                    "Verified finding has no evidence_pointer or evidence_manifest; record evidence files before sealing the verification verdict.",
                ));
            }
            draft.metadata.insert(
                "verified_evidence_hashes".into(),
                serde_json::to_value(&hashes).map_err(|error| artifact_error(error.to_string()))?,
            );
            draft.metadata.insert(
                "verified_scope_digest".into(),
                scope_digest.map_or(Value::Null, |value| json!(value)),
            );
            let baseline = baseline_hashes
                .iter()
                .find(|(uuid, _)| uuid == &artifact.document_uuid.to_string())
                .map(|(_, hash)| hash.as_str());
            let committed_hash = sha256_hex(committed.as_bytes());
            if baseline == Some(committed_hash.as_str())
                && let Some(attestation) =
                    new_candidate_attestation(&registry, &artifact, &draft, scope_digest)?
            {
                draft.metadata.insert(ATTESTATION.into(), attestation);
            }
        }
        let actor = ActorContext {
            actor: context.actor.clone(),
            role: role.into(),
            objective_id: context.objective_id.clone(),
        };
        registry = update_draft(
            &registry,
            DraftUpdate {
                document_uuid: artifact.document_uuid,
                expected_draft_version: artifact.draft_version,
                draft,
            },
            &actor,
        )?;
        registry = commit(
            &registry,
            &CommitRequest {
                document_uuid: artifact.document_uuid,
                expected_revision: artifact.revision(),
                operation_key,
                reason: "Capture independently returned specialist document".into(),
            },
            &actor,
        )?;
    }
    Ok(registry)
}

fn command_from_output(result: ToolOutput, call_id: &str) -> Command {
    match result {
        ToolOutput::Command(command) => command,
        ToolOutput::Message(message) => Command {
            update: vec![("messages".into(), CVal::json(json!([message])))],
            update_dict: true,
            ..Default::default()
        },
        ToolOutput::Content(content) => Command {
            update: vec![(
                "messages".into(),
                CVal::json(json!([
                    quantum_agent_harness::agents::messages::tool_message(
                        content, call_id, None, "success",
                    )
                ])),
            )],
            update_dict: true,
            ..Default::default()
        },
        ToolOutput::Many(outputs) => {
            let mut command = Command {
                update_dict: true,
                ..Default::default()
            };
            for output in outputs {
                let nested = command_from_output(output, call_id);
                command.update.extend(nested.update);
            }
            command
        }
    }
}

fn update_value(command: &Command, key: &str) -> Option<Value> {
    command
        .update
        .iter()
        .rev()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.to_value())
}

fn set_update(command: &mut Command, key: &str, value: Value) {
    command.update.retain(|(name, _)| name != key);
    command.update.push((key.into(), CVal::json(value)));
}

fn drop_child_owned(command: &mut Command) {
    command
        .update
        .retain(|(key, _)| !CHILD_DROPPED.contains(&key.as_str()));
}

fn messages_failed(command: &Command) -> bool {
    update_value(command, "messages")
        .and_then(|value| value.as_array().cloned())
        .is_some_and(|messages| {
            messages
                .iter()
                .any(|message| message.get("status").and_then(Value::as_str) == Some("error"))
        })
}

fn message_text(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

fn admission_rejected(result: &ToolOutput) -> bool {
    let messages = match result {
        ToolOutput::Message(message) => vec![message.clone()],
        ToolOutput::Command(command) => update_value(command, "messages")
            .and_then(|value| value.as_array().cloned())
            .unwrap_or_default(),
        ToolOutput::Content(_) | ToolOutput::Many(_) => return false,
    };
    messages.iter().any(|message| {
        message.get("status").and_then(Value::as_str) == Some("error")
            && message_text(message).starts_with("OPPLAN dispatch rejected:")
    })
}

fn document_error(command: &mut Command, call_id: &str, detail: String) {
    let mut messages = update_value(command, "messages")
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    let mut replaced = false;
    for message in &mut messages {
        if message.get("tool_call_id") == Some(&json!(call_id)) {
            message["status"] = json!("error");
            message["content"] = json!(detail);
            replaced = true;
        }
    }
    if !replaced {
        messages.push(quantum_agent_harness::agents::messages::tool_message(
            json!(detail),
            call_id,
            None,
            "error",
        ));
    }
    set_update(command, "messages", json!(messages));
}

fn merge_files(command: &mut Command, files: Option<Value>) {
    let Some(Value::Object(incoming)) = files else {
        return;
    };
    let mut merged = update_value(command, "files")
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    merged.extend(incoming);
    set_update(command, "files", Value::Object(merged));
}

fn overlay_command_files(cx: &mut BackendCx, command: &Command) {
    let Some(Value::Object(files)) = update_value(command, "files") else {
        return;
    };
    cx.files.extend(files);
    if let Some(state) = cx.state.as_object_mut() {
        state.insert("files".into(), Value::Object(cx.files.clone()));
    }
}

fn registry_json(registry: &ArtifactRegistry) -> Result<String, Fail> {
    serde_json::to_string(registry).map_err(|error| Fail::Py("ValueError", error.to_string()))
}

async fn rematerialize(
    registry: &ArtifactRegistry,
    backend: &BackendRef,
    cx: &mut BackendCx,
) -> Result<ArtifactRegistry, crate::artifact::MaterializationError> {
    materialize(registry, backend, cx).await
}

fn scope_digest(request: &ToolCallRequest) -> Option<String> {
    request
        .runtime
        .ctx
        .context()
        .and_then(|context| {
            context
                .pointer("/configurable/research_scope_digest")
                .or_else(|| context.get("research_scope_digest"))
        })
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn call_id(request: &ToolCallRequest) -> Result<String, Fail> {
    let id = request
        .tool_call
        .id
        .clone()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| request.runtime.tool_call_id.clone());
    if id.is_empty() {
        Err(Fail::Py(
            "ValueError",
            "Task return requires a tool call identity".into(),
        ))
    } else {
        Ok(id)
    }
}

pub(crate) async fn verifier_baselines(
    request: &ToolCallRequest,
    backend: &BackendRef,
) -> Result<Vec<(String, String)>, Fail> {
    if request.tool_call.name != "task" {
        return Ok(Vec::new());
    }
    let role = request
        .tool_call
        .args
        .get("subagent_type")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !is_verifier_writer(role) {
        return Ok(Vec::new());
    }
    let registry =
        inspection_registry(&request.state).map_err(|error| Fail::Py("ValueError", error))?;
    let mut cx = backend_cx(request);
    candidate_handoff_baselines(
        &registry,
        backend,
        &mut cx,
        &assignment_text(&request.tool_call.args),
    )
    .await
    .map_err(|error| Fail::Py("ValueError", error.to_string()))
}

fn publish_succeeded(result: &ToolOutput) -> Option<ArtifactRegistry> {
    let ToolOutput::Command(command) = result else {
        return None;
    };
    let raw = update_value(command, "artifact_registry")?;
    let registry: ArtifactRegistry = match raw {
        Value::String(text) => serde_json::from_str(&text).ok()?,
        other => serde_json::from_value(other).ok()?,
    };
    let messages = update_value(command, "messages")?.as_array()?.clone();
    let succeeded = !messages.is_empty()
        && messages
            .iter()
            .all(|message| message.get("status").and_then(Value::as_str) != Some("error"));
    (succeeded && registry.materialized).then_some(registry)
}

pub(crate) fn clear_recovery_after_publish(
    request: &ToolCallRequest,
    result: ToolOutput,
) -> ToolOutput {
    if request.tool_call.name != "publish_artifacts" {
        return result;
    }
    if publish_succeeded(&result).is_none() {
        return result;
    }
    let cleared: IndexMap<String, bool> = load_recovery(&request.state)
        .into_iter()
        .filter(|(_, resolved)| !*resolved)
        .map(|(key, _)| (key, true))
        .collect();
    if cleared.is_empty() {
        return result;
    }
    let mut command = command_from_output(result, &request.runtime.tool_call_id);
    set_update(&mut command, "search_recovery_events", json!(cleared));
    ToolOutput::Command(command)
}

pub(crate) async fn handle_task_return(
    request: &ToolCallRequest,
    backend: &BackendRef,
    session: &SearchSession,
    result: ToolOutput,
    baseline_hashes: &[(String, String)],
) -> Result<ToolOutput, Fail> {
    if request.tool_call.name == "publish_artifacts" {
        return Ok(clear_recovery_after_publish(request, result));
    }
    if request.tool_call.name != "task" {
        return Ok(result);
    }
    // OPPLAN admission runs inside the task tool. A rejection never starts the
    // specialist, so it is not a specialist return and must not require review.
    if admission_rejected(&result) {
        return Ok(result);
    }
    let call_id = call_id(request)?;
    let args = request.tool_call.args.clone();
    let specialist_role = args
        .get("subagent_type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let task_id = args
        .get("task_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut command = command_from_output(result, &call_id);
    drop_child_owned(&mut command);
    let failed = messages_failed(&command);
    let role = if failed {
        String::new()
    } else {
        specialist_role.clone()
    };
    let registry =
        inspection_registry(&request.state).map_err(|error| Fail::Py("ValueError", error))?;
    let mut cx = backend_cx(request);
    overlay_command_files(&mut cx, &command);
    let assignment = assignment_text(&args);
    let actor = ActorContext {
        actor: format!("{}:{call_id}", session.run_id),
        role,
        objective_id: if task_id.is_empty() {
            None
        } else {
            Some(task_id.clone())
        },
    };

    if failed {
        if !registry.artifacts.is_empty() {
            match rematerialize(&registry, backend, &mut cx).await {
                Ok(restored) => {
                    merge_files(&mut command, pending_files(&cx));
                    if is_document_writer(&specialist_role) {
                        set_update(
                            &mut command,
                            "artifact_registry",
                            json!(registry_json(&restored)?),
                        );
                    }
                }
                Err(error) => {
                    merge_files(&mut command, pending_files(&cx));
                    if is_document_writer(&specialist_role) {
                        let mut pending = registry.clone();
                        pending.materialized = false;
                        set_update(
                            &mut command,
                            "artifact_registry",
                            json!(registry_json(&pending)?),
                        );
                    }
                    set_update(
                        &mut command,
                        "search_recovery_events",
                        json!({format!("{}:{call_id}", session.run_id): false}),
                    );
                    let _ = error;
                }
            }
        }
        set_update(
            &mut command,
            "search_task_events",
            json!({format!("{}:{call_id}", session.run_id): task_id}),
        );
        command.update_dict = true;
        return Ok(ToolOutput::Command(command));
    }

    match import_specialist_edits(
        registry.clone(),
        backend,
        &mut cx,
        &actor,
        &assignment,
        scope_digest(request).as_deref(),
        baseline_hashes,
    )
    .await
    {
        Ok(imported) if imported != registry => {
            set_update(
                &mut command,
                "artifact_registry",
                json!(registry_json(&imported)?),
            );
            match rematerialize(&imported, backend, &mut cx).await {
                Ok(published) => {
                    merge_files(&mut command, pending_files(&cx));
                    set_update(
                        &mut command,
                        "artifact_registry",
                        json!(registry_json(&published)?),
                    );
                }
                Err(error) => {
                    merge_files(&mut command, pending_files(&cx));
                    set_update(
                        &mut command,
                        "search_recovery_events",
                        json!({format!("{}:{call_id}", session.run_id): false}),
                    );
                    document_error(
                        &mut command,
                        &call_id,
                        format!("Document publication pending; call publish_artifacts: {error}"),
                    );
                }
            }
        }
        Ok(_) => {}
        Err(error) => {
            let mut detail =
                format!("Specialist result returned; document commit rejected: {error}");
            if !registry.artifacts.is_empty() {
                match rematerialize(&registry, backend, &mut cx).await {
                    Ok(restored) => {
                        merge_files(&mut command, pending_files(&cx));
                        if is_document_writer(&specialist_role) {
                            set_update(
                                &mut command,
                                "artifact_registry",
                                json!(registry_json(&restored)?),
                            );
                        }
                    }
                    Err(restore_error) => {
                        merge_files(&mut command, pending_files(&cx));
                        if is_document_writer(&specialist_role) {
                            let mut pending = registry.clone();
                            pending.materialized = false;
                            set_update(
                                &mut command,
                                "artifact_registry",
                                json!(registry_json(&pending)?),
                            );
                        }
                        set_update(
                            &mut command,
                            "search_recovery_events",
                            json!({format!("{}:{call_id}", session.run_id): false}),
                        );
                        detail.push_str(&format!(
                            "; restoration pending; call publish_artifacts: {restore_error}"
                        ));
                    }
                }
            }
            document_error(&mut command, &call_id, detail);
        }
    }

    set_update(
        &mut command,
        "search_task_events",
        json!({format!("{}:{call_id}", session.run_id): task_id}),
    );
    command.update_dict = true;
    Ok(ToolOutput::Command(command))
}

#[cfg(test)]
mod tests;
