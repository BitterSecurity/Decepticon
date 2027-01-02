use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::{BackendRef, CVal, Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent::types::Command;
use quantum_agent_harness::quantum_agent_llm::tool::{ToolOutput, ToolRuntime};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{inspection_enabled, inspection_registry};
use crate::artifact::{
    ActorContext, ArtifactDraft, ArtifactError, ArtifactRegistry, CommitRequest, DraftUpdate,
    commit, create, materialize, pending_files, update_draft,
};
use crate::search::TERMINAL_CANDIDATE_STATUS_TEXT;
use crate::search::coverage::check_coverage_metadata;

const PUBLICATION_PENDING: &str =
    "Publication pending; retry publish_artifacts without recreating the document: ";
pub(super) const SERVER_OWNED_ACTOR: &str = "The actor is server-owned and must not be supplied. Do not retry this call with an actor field.";

fn server_actor() -> ActorContext {
    ActorContext {
        actor: "decepticon".into(),
        role: "decepticon".into(),
        objective_id: None,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateArgs {
    draft: ArtifactDraft,
    operation_key: String,
}

fn tool_error(message: impl Into<String>, id: &str) -> ToolOutput {
    ToolOutput::Message(quantum_agent_harness::agents::messages::tool_message(
        json!(message.into()),
        id,
        None,
        "error",
    ))
}

fn mutation_error(error: ArtifactError) -> String {
    error.to_string()
}

fn reject_model_actor(args: &Map<String, Value>) -> Result<(), String> {
    if args.contains_key("actor") {
        Err(SERVER_OWNED_ACTOR.into())
    } else {
        Ok(())
    }
}

fn apply_create(state: &Value, args: &Map<String, Value>) -> Result<ArtifactRegistry, String> {
    reject_model_actor(args)?;
    let registry = inspection_registry(state)?;
    let parsed: CreateArgs = serde_json::from_value(Value::Object(args.clone()))
        .map_err(|error| format!("Invalid create_artifact arguments: {error}"))?;
    check_coverage_metadata(&parsed.draft)?;
    create(&registry, parsed.draft, &parsed.operation_key).map_err(mutation_error)
}

fn apply_edit(state: &Value, args: &Map<String, Value>) -> Result<ArtifactRegistry, String> {
    reject_model_actor(args)?;
    let registry = inspection_registry(state)?;
    let update: DraftUpdate = serde_json::from_value(Value::Object(args.clone()))
        .map_err(|error| format!("Invalid edit_artifact arguments: {error}"))?;
    check_coverage_metadata(&update.draft)?;
    update_draft(&registry, update, &server_actor()).map_err(mutation_error)
}

fn apply_commit(state: &Value, args: &Map<String, Value>) -> Result<ArtifactRegistry, String> {
    reject_model_actor(args)?;
    let registry = inspection_registry(state)?;
    let request: CommitRequest = serde_json::from_value(Value::Object(args.clone()))
        .map_err(|error| format!("Invalid commit_artifact arguments: {error}"))?;
    commit(&registry, &request, &server_actor()).map_err(mutation_error)
}

fn session_open(state: &Value, context: Option<&Value>) -> bool {
    state
        .as_object()
        .is_some_and(|state| inspection_enabled(state, context))
}

fn command_with_files(
    registry: &ArtifactRegistry,
    files: Option<Value>,
    message: Value,
) -> Result<ToolOutput, Fail> {
    let raw = serde_json::to_string(registry)
        .map_err(|error| Fail::Py("ValueError", error.to_string()))?;
    let mut updates = vec![
        ("artifact_registry".into(), CVal::json(json!(raw))),
        ("messages".into(), CVal::json(json!([message]))),
    ];
    if let Some(files) = files {
        updates.push(("files".into(), CVal::json(files)));
    }
    Ok(ToolOutput::Command(Command::new(updates, Vec::new())))
}

fn success_message(registry: &ArtifactRegistry, id: &str) -> Result<Value, Fail> {
    let documents = registry
        .artifacts
        .values()
        .map(|artifact| {
            Ok(json!({
                "document_uuid": artifact.document_uuid,
                "label": artifact.label,
                "path": artifact.current_path().map_err(|error| Fail::Py("ValueError", error.to_string()))?,
                "revision": artifact.revision(),
                "draft_version": artifact.draft_version,
            }))
        })
        .collect::<Result<Vec<_>, Fail>>()?;
    let content = serde_json::to_string(&json!({
        "materialized": true,
        "documents": documents,
    }))
    .map_err(|error| Fail::Py("ValueError", error.to_string()))?;
    Ok(quantum_agent_harness::agents::messages::tool_message(
        json!(content),
        id,
        None,
        "success",
    ))
}

async fn publish_registry(
    backend: &BackendRef,
    runtime: &ToolRuntime,
    registry: ArtifactRegistry,
) -> Result<ToolOutput, Fail> {
    let mut cx = BackendCx::new(
        &runtime.state,
        runtime.store(),
        runtime.ctx.context().cloned(),
    );
    match materialize(&registry, backend, &mut cx).await {
        Ok(published) => command_with_files(
            &published,
            pending_files(&cx),
            success_message(&published, &runtime.tool_call_id)?,
        ),
        Err(error) => command_with_files(
            &registry,
            pending_files(&cx),
            quantum_agent_harness::agents::messages::tool_message(
                json!(format!("{PUBLICATION_PENDING}{error}")),
                &runtime.tool_call_id,
                None,
                "error",
            ),
        ),
    }
}

async fn guarded(
    name: &'static str,
    backend: &BackendRef,
    runtime: &ToolRuntime,
    mutate: impl FnOnce() -> Result<ArtifactRegistry, String>,
) -> Result<ToolOutput, Fail> {
    if !session_open(&runtime.state, runtime.ctx.context()) {
        return Ok(tool_error(
            format!("{name} unavailable outside an eligible search session"),
            &runtime.tool_call_id,
        ));
    }
    match mutate() {
        Ok(registry) => publish_registry(backend, runtime, registry).await,
        Err(error) => Ok(tool_error(error, &runtime.tool_call_id)),
    }
}

pub(crate) fn artifact_mutation_tools(backend: BackendRef) -> Vec<ToolRef> {
    let create_backend = backend.clone();
    let create_description = format!(
        "Create a UUID document draft. Kinds: finding, hypothesis, attack_plan, attack_path, info_entry, assessment_report. Names and numbers are system assigned. For hypothesis and attack_plan, metadata.status records the candidate state; use {TERMINAL_CANDIDATE_STATUS_TEXT} only when evidence supports a terminal outcome. Commit separately at a handoff; do not create a file per informational result."
    );
    let create_tool = tool_fn(
        "create_artifact",
        &create_description,
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["draft", "operation_key"],
            "properties": {
                "operation_key": {"type": "string"},
                "draft": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["kind", "title", "slug", "body"],
                    "properties": {
                        "kind": {"type": "string", "enum": ["finding", "hypothesis", "attack_plan", "attack_path", "info_entry", "assessment_report"]},
                        "title": {"type": "string"},
                        "slug": {"type": "string"},
                        "body": {"type": "string"},
                        "severity": {"type": "string", "enum": ["critical", "high", "medium", "low"]},
                        "metadata": {"type": "object"},
                        "links": {"type": "array"}
                    }
                }
            }
        }),
        move |args, runtime| {
            let backend = create_backend.clone();
            async move {
                guarded("create_artifact", &backend, &runtime, || {
                    apply_create(&runtime.state, &args)
                })
                .await
            }
        },
    );
    let edit_backend = backend.clone();
    let edit_description = format!(
        "Edit a working draft by UUID and expected_draft_version. Many edits remain one draft. Preserve evidence and use links with UUIDs; a pinned link needs revision and content_hash. To resolve a hypothesis or attack_plan for search_exhausted, set metadata.status to {TERMINAL_CANDIDATE_STATUS_TEXT} when the evidence supports it, then commit the edit."
    );
    let edit_tool = tool_fn(
        "edit_artifact",
        &edit_description,
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["document_uuid", "expected_draft_version", "draft"],
            "properties": {
                "document_uuid": {"type": "string"},
                "expected_draft_version": {"type": "integer", "minimum": 1},
                "draft": {"type": "object"}
            }
        }),
        move |args, runtime| {
            let backend = edit_backend.clone();
            async move {
                guarded("edit_artifact", &backend, &runtime, || {
                    apply_edit(&runtime.state, &args)
                })
                .await
            }
        },
    );
    let commit_backend = backend.clone();
    let commit_tool = tool_fn(
        "commit_artifact",
        "Commit a document at a semantic milestone: plan ready, experiment result, independent verdict or report publication. Pass UUID, expected_revision, unique operation_key and reason. Unchanged content creates no revision; snapshots preserve earlier content.",
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["document_uuid", "expected_revision", "operation_key", "reason"],
            "properties": {
                "document_uuid": {"type": "string"},
                "expected_revision": {"type": "integer", "minimum": 0},
                "operation_key": {"type": "string"},
                "reason": {"type": "string"}
            }
        }),
        move |args, runtime| {
            let backend = commit_backend.clone();
            async move {
                guarded("commit_artifact", &backend, &runtime, || {
                    apply_commit(&runtime.state, &args)
                })
                .await
            }
        },
    );
    let publish_tool = tool_fn(
        "publish_artifacts",
        "Retry materialization of the current checkpoint registry after a storage failure. Reuses all reserved UUIDs, numbers and revisions; never recreates documents.",
        json!({"type": "object", "additionalProperties": true}),
        move |args, runtime| {
            let backend = backend.clone();
            async move {
                if !args.is_empty() {
                    return Ok(tool_error(
                        "publish_artifacts accepts no arguments",
                        &runtime.tool_call_id,
                    ));
                }
                if !session_open(&runtime.state, runtime.ctx.context()) {
                    return Ok(tool_error(
                        "publish_artifacts unavailable outside an eligible search session",
                        &runtime.tool_call_id,
                    ));
                }
                match inspection_registry(&runtime.state) {
                    Ok(registry) => publish_registry(&backend, &runtime, registry).await,
                    Err(error) => Ok(tool_error(error, &runtime.tool_call_id)),
                }
            }
        },
    );
    vec![
        create_tool.into_ref(),
        edit_tool.into_ref(),
        commit_tool.into_ref(),
        publish_tool.into_ref(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn create_rejects_a_model_supplied_actor() {
        let state = json!({"artifact_registry": serde_json::to_string(&ArtifactRegistry::default()).unwrap()});
        let args = json!({
            "operation_key": "create-1",
            "actor": {"actor": "model", "role": "model"},
            "draft": {
                "kind": "finding",
                "title": "Exposed admin",
                "slug": "exposed-admin",
                "body": "Default credential.",
                "severity": "high"
            }
        });
        let error = apply_create(&state, args.as_object().unwrap()).unwrap_err();
        assert_eq!(error, SERVER_OWNED_ACTOR);
    }

    fn create_info(metadata: Value, body: &str) -> Result<ArtifactRegistry, String> {
        let state = json!({"artifact_registry": serde_json::to_string(&ArtifactRegistry::default()).unwrap()});
        let args = json!({
            "operation_key": "coverage-1",
            "draft": {
                "kind": "info_entry",
                "title": "Login authorization",
                "slug": "login-authorization",
                "body": body,
                "metadata": metadata
            }
        });
        apply_create(&state, args.as_object().unwrap())
    }

    #[test]
    fn coverage_metadata_is_checked_on_create_and_edit() {
        let covered = |outcome: Value| json!({"coverage": {"surface": "/login", "risk_area": "authz", "outcome": outcome}});
        create_info(json!({}), "").expect("coverage is optional");
        create_info(covered(json!("no_issue_found")), "").expect("clean result");
        let registry =
            create_info(covered(json!("needs_follow_up")), "No test account.").expect("open work");

        for metadata in [
            json!({"coverage": "blocked"}),
            json!({"coverage": null}),
            json!({"coverage": {"surface": "/login", "outcome": "reported"}}),
            json!({"coverage": {"surface": " ", "risk_area": "authz", "outcome": "reported"}}),
            covered(json!("untested")),
            covered(json!(["reported"])),
        ] {
            let error = create_info(metadata.clone(), "Body").unwrap_err();
            assert!(
                error.starts_with("metadata.coverage on an info_entry"),
                "{metadata}"
            );
        }
        for outcome in ["ruled_out", "not_applicable", "needs_follow_up"] {
            assert_eq!(
                create_info(covered(json!(outcome)), "  ").unwrap_err(),
                format!(
                    "Coverage outcome {outcome} needs its evidence or reason in the entry body"
                )
            );
        }

        let item = registry.artifacts.values().next().unwrap();
        let mut draft = serde_json::to_value(&item.draft).unwrap();
        draft["metadata"]["coverage"]["outcome"] = json!("done");
        let state = json!({"artifact_registry": serde_json::to_string(&registry).unwrap()});
        let args = json!({"document_uuid": item.document_uuid, "expected_draft_version": 1, "draft": draft});
        let error = apply_edit(&state, args.as_object().unwrap()).unwrap_err();
        assert!(
            error.starts_with("metadata.coverage on an info_entry"),
            "{error}"
        );
    }
}
