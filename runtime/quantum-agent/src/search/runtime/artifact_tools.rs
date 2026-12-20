use quantum_agent_harness::prelude::{CVal, Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent::types::Command;
use quantum_agent_harness::quantum_agent_llm::tool::ToolOutput;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{inspection_enabled, inspection_registry};
use crate::artifact::{
    ActorContext, ArtifactDraft, ArtifactError, ArtifactRegistry, CommitRequest, DraftUpdate,
    commit, create, update_draft,
};

const CHECKPOINT_SAVED: &str = "Checkpoint updated. Files were not written: admitted OpenShell workspace is not available. Do not recreate the document. Do not retry this mutation.";
const PUBLICATION_UNAVAILABLE: &str = "Publication unavailable: admitted OpenShell workspace is not available. No document was created. Do not retry this call.";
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

fn registry_update(registry: &ArtifactRegistry, id: &str) -> Result<ToolOutput, Fail> {
    let raw = serde_json::to_string(registry)
        .map_err(|error| Fail::Py("ValueError", error.to_string()))?;
    Ok(ToolOutput::Command(Command::new(
        vec![
            ("artifact_registry".into(), CVal::json(json!(raw))),
            (
                "messages".into(),
                CVal::json(json!([
                    quantum_agent_harness::agents::messages::tool_message(
                        json!(CHECKPOINT_SAVED),
                        id,
                        None,
                        "error",
                    )
                ])),
            ),
        ],
        Vec::new(),
    )))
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
    create(&registry, parsed.draft, &parsed.operation_key).map_err(mutation_error)
}

fn apply_edit(state: &Value, args: &Map<String, Value>) -> Result<ArtifactRegistry, String> {
    reject_model_actor(args)?;
    let registry = inspection_registry(state)?;
    let update: DraftUpdate = serde_json::from_value(Value::Object(args.clone()))
        .map_err(|error| format!("Invalid edit_artifact arguments: {error}"))?;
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

fn guarded(
    name: &'static str,
    state: &Value,
    context: Option<&Value>,
    id: &str,
    mutate: impl FnOnce() -> Result<ArtifactRegistry, String>,
) -> Result<ToolOutput, Fail> {
    if !session_open(state, context) {
        return Ok(tool_error(
            format!("{name} unavailable outside an eligible search session"),
            id,
        ));
    }
    match mutate() {
        Ok(registry) => registry_update(&registry, id),
        Err(error) => Ok(tool_error(error, id)),
    }
}

pub(crate) fn artifact_mutation_tools() -> Vec<ToolRef> {
    let create_tool = tool_fn(
        "create_artifact",
        "Create a UUID document draft in the protected checkpoint. Kinds: finding, hypothesis, attack_plan, attack_path, info_entry, assessment_report. Names and numbers are system assigned. Commit separately at a handoff. This does not publish files. Do not recreate the document if files were not written.",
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
        |args, runtime| async move {
            guarded(
                "create_artifact",
                &runtime.state,
                runtime.ctx.context(),
                &runtime.tool_call_id,
                || apply_create(&runtime.state, &args),
            )
        },
    );
    let edit_tool = tool_fn(
        "edit_artifact",
        "Edit a working draft by UUID and expected_draft_version. The server owns the actor. This updates the checkpoint only. Do not recreate the document if files were not written.",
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
        |args, runtime| async move {
            guarded(
                "edit_artifact",
                &runtime.state,
                runtime.ctx.context(),
                &runtime.tool_call_id,
                || apply_edit(&runtime.state, &args),
            )
        },
    );
    let commit_tool = tool_fn(
        "commit_artifact",
        "Commit a checkpoint document at a semantic milestone. Pass UUID, expected_revision, unique operation_key and reason. The server owns the actor. This does not publish files.",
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
        |args, runtime| async move {
            guarded(
                "commit_artifact",
                &runtime.state,
                runtime.ctx.context(),
                &runtime.tool_call_id,
                || apply_commit(&runtime.state, &args),
            )
        },
    );
    let publish_tool = tool_fn(
        "publish_artifacts",
        "Request materialization of the current checkpoint registry. This runtime has no admitted OpenShell publisher, so the call cannot publish files and must not be retried or treated as a new document.",
        json!({"type": "object", "additionalProperties": false, "properties": {}}),
        |args, runtime| async move {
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
            if let Err(error) = inspection_registry(&runtime.state) {
                return Ok(tool_error(error, &runtime.tool_call_id));
            }
            Ok(tool_error(PUBLICATION_UNAVAILABLE, &runtime.tool_call_id))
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
}
