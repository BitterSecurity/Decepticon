use quantum_agent_harness::agents::messages::tool_message;
use std::sync::Arc;

use quantum_agent_harness::backends::{BackendCx, DownloadResponse, Fut, UploadResponse};
use quantum_agent_harness::prelude::{BackendRef, CVal, Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent::types::Command;
use quantum_agent_harness::quantum_agent_llm::tool::{ToolOutput, ToolRuntime};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use super::runtime::{inspection_enabled, inspection_registry};
use crate::artifact::{
    ActorContext, ArtifactDraft, ArtifactKind, ArtifactRegistry, CommitRequest, DraftUpdate,
    InformationLogEntry, InformationLogProjection, commit, create, render_info_log, sha256_hex,
    update_draft,
};
use crate::sandbox::client::ImmutablePublishStatus;

const REGISTRY_PATH: &str = "plan/artifact-registry.json";
const INFO_PATH: &str = "findings/info_observations-and-negative-results.md";

pub trait ImmutableSnapshotPublisher: Send + Sync {
    fn put_immutable<'a>(
        &'a self,
        cx: &'a BackendCx,
        relative: &'a str,
        content: &'a [u8],
    ) -> Fut<'a, Result<ImmutablePublishStatus, String>>;
}

pub type SnapshotPublisherRef = Arc<dyn ImmutableSnapshotPublisher>;

fn response(runtime: &ToolRuntime, message: impl Into<String>, status: &str) -> ToolOutput {
    ToolOutput::Message(tool_message(
        json!(message.into()),
        &runtime.tool_call_id,
        None,
        status,
    ))
}

fn input<T: DeserializeOwned>(args: &Map<String, Value>, key: &str) -> Result<T, String> {
    serde_json::from_value(
        args.get(key)
            .cloned()
            .ok_or_else(|| format!("Missing {key}"))?,
    )
    .map_err(|error| format!("Invalid {key}: {error}"))
}

fn actor() -> ActorContext {
    ActorContext {
        actor: "decepticon".into(),
        role: "decepticon".into(),
        objective_id: None,
    }
}

fn draft_schema() -> Value {
    json!({
        "type":"object",
        "required":["kind","title","slug","body"],
        "properties":{
            "kind":{"type":"string","enum":["finding","hypothesis","attack_plan","attack_path","info_entry","assessment_report"]},
            "title":{"type":"string"},
            "slug":{"type":"string"},
            "body":{"type":"string"},
            "severity":{"enum":["critical","high","medium","low",null]},
            "metadata":{"type":"object"},
            "links":{"type":"array","items":{"type":"object"}}
        },
        "additionalProperties":false
    })
}

pub(super) fn tools(backend: BackendRef, publisher: Option<SnapshotPublisherRef>) -> Vec<ToolRef> {
    let create_backend = backend.clone();
    let create_publisher = publisher.clone();
    let create_tool = tool_fn(
        "create_artifact",
        "Create a UUID document draft. Kinds: finding, hypothesis, attack_plan, attack_path, info_entry, assessment_report. Commit separately at a handoff.",
        json!({"type":"object","required":["draft","operation_key"],"properties":{"draft":draft_schema(),"operation_key":{"type":"string"}},"additionalProperties":false}),
        move |args, runtime| {
            let backend = create_backend.clone();
            let publisher = create_publisher.clone();
            async move {
                mutate(&backend, publisher.as_ref(), args, runtime, |registry, args| {
                    let draft: ArtifactDraft = input(&args, "draft")?;
                    let key: String = input(&args, "operation_key")?;
                    create(&registry, draft, &key).map_err(|error| error.to_string())
                }).await
            }
        },
    ).into_ref();
    let edit_backend = backend.clone();
    let edit_publisher = publisher.clone();
    let edit_tool = tool_fn(
        "edit_artifact",
        "Edit a working draft by UUID and expected_draft_version; commit at a semantic milestone.",
        json!({"type":"object","required":["update"],"properties":{"update":{"type":"object","required":["document_uuid","expected_draft_version","draft"],"properties":{"document_uuid":{"type":"string"},"expected_draft_version":{"type":"integer"},"draft":draft_schema()},"additionalProperties":false}},"additionalProperties":false}),
        move |args, runtime| {
            let backend = edit_backend.clone();
            let publisher = edit_publisher.clone();
            async move {
                mutate(&backend, publisher.as_ref(), args, runtime, |registry, args| {
                    let update: DraftUpdate = input(&args, "update")?;
                    update_draft(&registry, update, &actor()).map_err(|error| error.to_string())
                }).await
            }
        },
    ).into_ref();
    let commit_backend = backend.clone();
    let commit_publisher = publisher.clone();
    let commit_tool = tool_fn(
        "commit_artifact",
        "Commit a document by UUID and expected_revision with a unique operation_key and reason; unchanged content creates no revision.",
        json!({"type":"object","required":["request"],"properties":{"request":{"type":"object","required":["document_uuid","expected_revision","operation_key","reason"],"properties":{"document_uuid":{"type":"string"},"expected_revision":{"type":"integer"},"operation_key":{"type":"string"},"reason":{"type":"string"}},"additionalProperties":false}},"additionalProperties":false}),
        move |args, runtime| {
            let backend = commit_backend.clone();
            let publisher = commit_publisher.clone();
            async move {
                mutate(&backend, publisher.as_ref(), args, runtime, |registry, args| {
                    let request: CommitRequest = input(&args, "request")?;
                    commit(&registry, &request, &actor()).map_err(|error| error.to_string())
                }).await
            }
        },
    ).into_ref();
    let publish_tool = tool_fn(
        "publish_artifacts",
        "Retry publication of the checkpoint registry after a storage failure without recreating document identities or revisions.",
        json!({"type":"object","properties":{},"additionalProperties":false}),
        move |_args, runtime| {
            let backend = backend.clone();
            let publisher = publisher.clone();
            async move {
                let registry = match eligible_registry(&runtime) {
                    Ok(registry) => registry,
                    Err(error) => return Ok::<_, Fail>(response(&runtime, error, "error")),
                };
                publish_and_respond(&backend, publisher.as_ref(), registry, runtime).await
            }
        },
    ).into_ref();
    vec![create_tool, edit_tool, commit_tool, publish_tool]
}

fn eligible_registry(runtime: &ToolRuntime) -> Result<ArtifactRegistry, String> {
    let state = runtime
        .state
        .as_object()
        .ok_or_else(|| "Invalid search state".to_string())?;
    if !inspection_enabled(state, runtime.ctx.context()) {
        return Err("Artifact mutations unavailable outside an eligible search session".into());
    }
    inspection_registry(&runtime.state)
}

async fn mutate(
    backend: &BackendRef,
    publisher: Option<&SnapshotPublisherRef>,
    args: Map<String, Value>,
    runtime: ToolRuntime,
    operation: impl FnOnce(ArtifactRegistry, Map<String, Value>) -> Result<ArtifactRegistry, String>
    + Send,
) -> Result<ToolOutput, Fail> {
    let registry = match eligible_registry(&runtime) {
        Ok(registry) => registry,
        Err(error) => return Ok(response(&runtime, error, "error")),
    };
    match operation(registry, args) {
        Ok(updated) => publish_and_respond(backend, publisher, updated, runtime).await,
        Err(error) => Ok(response(&runtime, error, "error")),
    }
}

async fn publish_and_respond(
    backend: &BackendRef,
    publisher: Option<&SnapshotPublisherRef>,
    registry: ArtifactRegistry,
    runtime: ToolRuntime,
) -> Result<ToolOutput, Fail> {
    let missing_workspace = runtime
        .state
        .get("workspace_path")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty);
    let mut cx = BackendCx::new(
        &runtime.state,
        runtime.store(),
        runtime.ctx.context().cloned(),
    );
    let result = if missing_workspace {
        Err("No engagement workspace backend is configured".into())
    } else {
        materialize(backend, &mut cx, publisher.map(Arc::as_ref), &registry).await
    };
    let (published, message, status) = match result {
        Ok(published) => {
            let documents = published
                .artifacts
                .values()
                .map(|item| {
                    Ok(json!({
                        "document_uuid": item.document_uuid,
                        "label": item.label,
                        "path": item.current_path().map_err(|error| error.to_string())?,
                        "revision": item.revision(),
                        "draft_version": item.draft_version
                    }))
                })
                .collect::<Result<Vec<Value>, String>>()
                .map_err(|error| Fail::Py("ValueError", error))?;
            (
                published,
                json!({"materialized":true,"documents":documents}).to_string(),
                "success",
            )
        }
        Err(error) => (
            ArtifactRegistry {
                materialized: false,
                ..registry
            },
            format!(
                "Publication pending; retry publish_artifacts without recreating the document: {error}"
            ),
            "error",
        ),
    };
    let raw = serde_json::to_string(&published)
        .map_err(|error| Fail::Py("ValueError", error.to_string()))?;
    let mut updates = vec![
        ("artifact_registry".into(), CVal::json(json!(raw))),
        (
            "messages".into(),
            CVal::json(json!([tool_message(
                json!(message),
                &runtime.tool_call_id,
                None,
                status
            )])),
        ),
    ];
    if !cx.pending.is_empty() {
        updates.push(("files".into(), CVal::json(Value::Object(cx.pending))));
    }
    Ok(ToolOutput::Command(Command::new(updates, Vec::new())))
}

fn path(relative: &str) -> String {
    format!("/workspace/{relative}")
}

pub(super) async fn download(
    backend: &BackendRef,
    cx: &mut BackendCx,
    relative: &str,
) -> Result<Option<Vec<u8>>, String> {
    let requested = path(relative);
    let paths = [requested.clone()];
    let responses = backend.download_files(cx, &paths).await;
    downloaded(&requested, relative, &responses)
}

fn downloaded(
    requested: &str,
    relative: &str,
    responses: &[DownloadResponse],
) -> Result<Option<Vec<u8>>, String> {
    if responses.len() != 1 {
        return Err(format!(
            "Cannot materialize {relative}: missing download response"
        ));
    }
    let response = &responses[0];
    if response.path != requested {
        return Err(format!(
            "Cannot materialize {relative}: backend returned a different path"
        ));
    }
    if let Some(error) = &response.error {
        if error == "file_not_found" {
            return Ok(None);
        }
        return Err(format!(
            "Cannot materialize {relative}: backend download failed"
        ));
    }
    response
        .content
        .clone()
        .map(Some)
        .ok_or_else(|| format!("Cannot materialize {relative}: backend returned no file data"))
}

pub(super) async fn upload(
    backend: &BackendRef,
    cx: &mut BackendCx,
    relative: &str,
    content: &[u8],
) -> Result<(), String> {
    let requested = path(relative);
    let files = [(requested.clone(), content.to_vec())];
    if let Some(upload) = backend.upload_files(cx, &files)
        && upload_result(&requested, relative, &upload.await)?
    {
        return Ok(());
    }
    let new = std::str::from_utf8(content)
        .map_err(|error| format!("Cannot materialize {relative}: {error}"))?;
    let old = download(backend, cx, relative).await?;
    let result = if let Some(old) = old {
        let old = std::str::from_utf8(&old)
            .map_err(|error| format!("Cannot materialize {relative}: {error}"))?;
        if old == new {
            return Ok(());
        }
        if old.is_empty() {
            return Err(format!(
                "Cannot materialize {relative}: backend cannot replace an empty file without upload_files"
            ));
        }
        let result = backend.edit(cx, &requested, old, new, false).await;
        (result.path, result.error)
    } else {
        let result = backend.write(cx, &requested, new).await;
        (result.path, result.error)
    };
    fallback_result(
        &requested,
        relative,
        result.0.as_deref(),
        result.1.as_deref(),
    )
}

fn fallback_result(
    requested: &str,
    relative: &str,
    path: Option<&str>,
    error: Option<&str>,
) -> Result<(), String> {
    if error.is_some() {
        return Err(format!(
            "Cannot materialize {relative}: backend write failed"
        ));
    }
    if path != Some(requested) {
        return Err(format!(
            "Cannot materialize {relative}: backend write response mismatch"
        ));
    }
    Ok(())
}

fn upload_result(
    requested: &str,
    relative: &str,
    responses: &[UploadResponse],
) -> Result<bool, String> {
    if responses.len() != 1 || responses[0].path != requested {
        return Err(format!(
            "Cannot materialize {relative}: backend upload response mismatch"
        ));
    }
    match responses[0].error.as_deref() {
        None => Ok(true),
        Some("upload_files unsupported") => Ok(false),
        Some(_) => Err(format!(
            "Cannot materialize {relative}: backend upload failed"
        )),
    }
}

async fn snapshot(
    backend: &BackendRef,
    cx: &mut BackendCx,
    publisher: Option<&dyn ImmutableSnapshotPublisher>,
    relative: &str,
    content: &[u8],
) -> Result<(), String> {
    if let Some(publisher) = publisher {
        let status = publisher
            .put_immutable(cx, relative, content)
            .await
            .map_err(|_| format!("Cannot materialize {relative}: immutable publication failed"))?;
        return match status {
            ImmutablePublishStatus::Created | ImmutablePublishStatus::AlreadyIdentical => Ok(()),
            ImmutablePublishStatus::Conflict => Err(format!(
                "Cannot materialize {relative}: immutable snapshot differs"
            )),
            _ => Err(format!(
                "Cannot materialize {relative}: immutable publication failed"
            )),
        };
    }
    match download(backend, cx, relative).await? {
        None => upload(backend, cx, relative, content).await,
        Some(existing) if existing == content => Ok(()),
        Some(_) => Err(format!(
            "Cannot materialize {relative}: immutable snapshot differs"
        )),
    }
}

fn alias_target(alias: &str, target: &str) -> String {
    let directory = alias
        .rsplit_once('/')
        .map_or("", |(directory, _)| directory);
    let left: Vec<&str> = directory
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let right: Vec<&str> = target.split('/').filter(|part| !part.is_empty()).collect();
    let shared = left.iter().zip(&right).take_while(|(a, b)| a == b).count();
    std::iter::repeat_n("..", left.len() - shared)
        .chain(right[shared..].iter().copied())
        .collect::<Vec<_>>()
        .join("/")
}

pub(super) async fn materialize(
    backend: &BackendRef,
    cx: &mut BackendCx,
    publisher: Option<&dyn ImmutableSnapshotPublisher>,
    registry: &ArtifactRegistry,
) -> Result<ArtifactRegistry, String> {
    for artifact in registry.artifacts.values() {
        for revision in &artifact.revisions {
            let relative = format!(
                "plan/artifacts/{}/{:06}.json",
                artifact.document_uuid, revision.revision
            );
            let raw = serde_json::to_string_pretty(revision).map_err(|error| error.to_string())?;
            snapshot(backend, cx, publisher, &relative, raw.as_bytes()).await?;
        }
        if artifact.draft.kind != ArtifactKind::InfoEntry
            && let Some(revision) = artifact.revisions.last()
        {
            upload(
                backend,
                cx,
                &revision.relative_path,
                revision.markdown.as_bytes(),
            )
            .await?;
            for alias in &artifact.aliases {
                let target = alias_target(alias, &revision.relative_path);
                upload(
                    backend,
                    cx,
                    alias,
                    format!("Moved to [{}]({target}).\n", artifact.label).as_bytes(),
                )
                .await?;
            }
        }
    }
    let mut entries: Vec<InformationLogEntry> = registry
        .artifacts
        .values()
        .filter(|item| item.draft.kind == ArtifactKind::InfoEntry)
        .filter_map(|item| {
            item.revisions.last().map(|revision| InformationLogEntry {
                document_uuid: item.document_uuid,
                revision: revision.revision,
                content_hash: revision.content_hash.clone(),
            })
        })
        .collect();
    entries.sort_by_key(|entry| registry.artifacts[&entry.document_uuid.to_string()].number);
    let projection = if entries.is_empty() {
        None
    } else {
        let markdown = render_info_log(registry);
        let projection = InformationLogProjection {
            schema_version: 2,
            document_type: "information_log".into(),
            document_uuid: registry.information_log_uuid,
            revision: entries.iter().map(|entry| entry.revision).sum(),
            markdown_sha256: sha256_hex(markdown.as_bytes()),
            markdown,
            entries,
        };
        let relative = format!(
            "plan/artifacts/{}/{:06}.json",
            projection.document_uuid, projection.revision
        );
        let raw = serde_json::to_string_pretty(&projection).map_err(|error| error.to_string())?;
        snapshot(backend, cx, publisher, &relative, raw.as_bytes()).await?;
        upload(backend, cx, INFO_PATH, projection.markdown.as_bytes()).await?;
        Some(projection)
    };
    let mut published = registry.clone();
    if let Some(previous) = &registry.information_log
        && !published
            .information_log_history
            .iter()
            .any(|item| item.revision == previous.revision)
    {
        published.information_log_history.push(previous.clone());
    }
    if let Some(current) = &projection
        && !published
            .information_log_history
            .iter()
            .any(|item| item.revision == current.revision)
    {
        published.information_log_history.push(current.clone());
    }
    published.information_log = projection;
    published.materialized = true;
    let raw = serde_json::to_string_pretty(&published).map_err(|error| error.to_string())?;
    upload(backend, cx, REGISTRY_PATH, raw.as_bytes()).await?;
    Ok(published)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use quantum_agent_harness::prelude::StateBackend;
    use serde_json::json;

    use super::*;
    use crate::artifact::prepare_artifact_views;
    use crate::engagement_backend::EngagementBackend;

    struct RecordingPublisher {
        status: ImmutablePublishStatus,
        paths: Mutex<Vec<String>>,
    }

    impl ImmutableSnapshotPublisher for RecordingPublisher {
        fn put_immutable<'a>(
            &'a self,
            _cx: &'a BackendCx,
            relative: &'a str,
            _content: &'a [u8],
        ) -> quantum_agent_harness::backends::Fut<'a, Result<ImmutablePublishStatus, String>>
        {
            Box::pin(async move {
                self.paths.lock().unwrap().push(relative.into());
                Ok(self.status)
            })
        }
    }

    #[tokio::test]
    async fn admitted_snapshot_uses_create_only_publisher_without_backend_upload() {
        let backend: BackendRef = Arc::new(EngagementBackend::new(Arc::new(StateBackend), false));
        let state = json!({"workspace_path":"/workspace/run-a"});
        let mut cx = BackendCx::new(&state, None, None);
        let publisher = RecordingPublisher {
            status: ImmutablePublishStatus::Created,
            paths: Mutex::new(Vec::new()),
        };
        snapshot(
            &backend,
            &mut cx,
            Some(&publisher),
            "plan/artifacts/id/000001.json",
            b"complete",
        )
        .await
        .unwrap();
        assert_eq!(
            publisher.paths.lock().unwrap().as_slice(),
            &["plan/artifacts/id/000001.json"]
        );
        assert!(cx.files.is_empty());
    }

    #[tokio::test]
    async fn admitted_snapshot_retries_idempotently_and_fails_closed() {
        let backend: BackendRef = Arc::new(EngagementBackend::new(Arc::new(StateBackend), false));
        let state = json!({"workspace_path":"/workspace/run-a"});
        let relative = "plan/artifacts/id/000001.json";
        for status in [
            ImmutablePublishStatus::AlreadyIdentical,
            ImmutablePublishStatus::Conflict,
            ImmutablePublishStatus::Unsupported,
            ImmutablePublishStatus::IoError,
        ] {
            let publisher = RecordingPublisher {
                status,
                paths: Mutex::new(Vec::new()),
            };
            let mut cx = BackendCx::new(&state, None, None);
            let result = snapshot(&backend, &mut cx, Some(&publisher), relative, b"complete").await;
            if status == ImmutablePublishStatus::AlreadyIdentical {
                assert!(result.is_ok());
            } else {
                assert!(result.is_err());
            }
            assert!(
                cx.files.is_empty(),
                "generic backend write after {status:?}"
            );
        }
    }

    #[test]
    fn unsupported_upload_must_echo_the_requested_path_before_fallback() {
        let requested = "/workspace/plan/artifact-registry.json";
        let relative = "plan/artifact-registry.json";
        let response = UploadResponse {
            path: "/workspace/other.json".into(),
            error: Some("upload_files unsupported".into()),
        };
        assert_eq!(
            upload_result(requested, relative, &[response]).unwrap_err(),
            "Cannot materialize plan/artifact-registry.json: backend upload response mismatch"
        );
        let response = UploadResponse {
            path: requested.into(),
            error: Some("upload_files unsupported".into()),
        };
        assert!(!upload_result(requested, relative, &[response]).unwrap());
    }

    #[test]
    fn fallback_write_must_confirm_the_requested_virtual_path() {
        let requested = "/workspace/plan/artifact-registry.json";
        let relative = "plan/artifact-registry.json";
        assert!(fallback_result(requested, relative, Some("/foreign"), None).is_err());
        assert!(fallback_result(requested, relative, None, None).is_err());
        assert!(fallback_result(requested, relative, Some(requested), None).is_ok());
    }

    #[test]
    fn non_missing_download_error_does_not_create_an_immutable_snapshot() {
        let requested = "/workspace/plan/artifacts/example/000001.json";
        let error = downloaded(
            requested,
            "plan/artifacts/example/000001.json",
            &[DownloadResponse {
                path: requested.into(),
                content: None,
                error: Some("workspace not found because access was denied".into()),
            }],
        )
        .unwrap_err();
        assert_eq!(
            error,
            "Cannot materialize plan/artifacts/example/000001.json: backend download failed"
        );
        assert!(
            downloaded(
                requested,
                "plan/artifacts/example/000001.json",
                &[DownloadResponse {
                    path: requested.into(),
                    content: None,
                    error: Some("file_not_found".into()),
                }]
            )
            .unwrap()
            .is_none()
        );
    }

    #[tokio::test]
    async fn committed_revision_snapshot_matches_recorded_python_bytes() {
        let cases: Value =
            serde_json::from_str(include_str!("../../fixtures/artifact_registry_cases.json"))
                .unwrap();
        let registry: ArtifactRegistry =
            serde_json::from_value(cases["committed_registry"].clone()).unwrap();
        let revision = &registry.artifacts.values().next().unwrap().revisions[0];
        let rendered = serde_json::to_string_pretty(revision).unwrap();
        assert_eq!(
            sha256_hex(rendered.as_bytes()),
            "eafb3fd8a0a1727d096ae5ec84a7eb68ff90edf9b969b287e521a1f269a4611a"
        );
        let backend: BackendRef = Arc::new(EngagementBackend::new(Arc::new(StateBackend), false));
        let state = json!({"workspace_path":"/workspace/run-a"});
        let mut cx = BackendCx::new(&state, None, None);
        let published = materialize(&backend, &mut cx, None, &registry)
            .await
            .unwrap();
        assert!(published.materialized);
        assert_eq!(
            sha256_hex(serde_json::to_string(&published).unwrap().as_bytes()),
            "d44fe036e432087b7c6329d1553f222cba5dc4e22d3e6cf1365f6e15e0fca669"
        );
        let path = format!(
            "/workspace/run-a/plan/artifacts/{}/{:06}.json",
            revision.document_uuid, revision.revision
        );
        assert_eq!(cx.files[&path]["content"], rendered);
        assert!(cx.files["/workspace/run-a/findings/high_01_tenant-read.md"].is_object());
        let envelope = cx.files["/workspace/run-a/plan/artifact-registry.json"]["content"]
            .as_str()
            .unwrap();
        assert_eq!(
            sha256_hex(envelope.as_bytes()),
            "f885309249fceeb4dc0e986b3ed2da616f3c208f255cc7bd10434fc2eb0dd8f1"
        );
        cx.files.get_mut(&path).unwrap()["content"] = json!("tampered snapshot");
        let error = materialize(&backend, &mut cx, None, &registry)
            .await
            .unwrap_err();
        assert!(error.contains("immutable snapshot differs"));
    }

    #[tokio::test]
    async fn immutable_projection_matches_legacy_materialization_bytes() {
        let cases: Value =
            serde_json::from_str(include_str!("../../fixtures/artifact_registry_cases.json"))
                .unwrap();
        let information: Value = serde_json::from_str(include_str!(
            "../../fixtures/artifact_info_projection_python.json"
        ))
        .unwrap();
        for source in [
            cases["initial_registry"].clone(),
            cases["committed_registry"].clone(),
            cases["renamed_committed_registry"].clone(),
            information["registry"].clone(),
        ] {
            let registry: ArtifactRegistry = serde_json::from_value(source).unwrap();
            let (projected, views) = prepare_artifact_views(&registry).unwrap();
            let (recovered, retry_views) = prepare_artifact_views(&projected).unwrap();
            assert_eq!(recovered, projected);
            assert_eq!(retry_views.manifest(), views.manifest());
            let backend: BackendRef =
                Arc::new(EngagementBackend::new(Arc::new(StateBackend), false));
            let state = json!({"workspace_path":"/workspace/run-a"});
            let mut cx = BackendCx::new(&state, None, None);
            let legacy = materialize(&backend, &mut cx, None, &registry)
                .await
                .unwrap();
            assert_eq!(projected, legacy);
            assert_eq!(
                views.views().len(),
                cx.files
                    .keys()
                    .filter(|path| !path.ends_with("/.engagement"))
                    .count()
            );
            for view in views.views() {
                let path = format!("/workspace/run-a/{}", view.relative_path);
                assert_eq!(
                    cx.files[&path]["content"].as_str().unwrap().as_bytes(),
                    view.content.as_slice(),
                    "{}",
                    view.relative_path
                );
            }
        }
    }

    #[tokio::test]
    async fn renamed_finding_publishes_redirect_without_duplicate_finding() {
        let cases: Value =
            serde_json::from_str(include_str!("../../fixtures/artifact_registry_cases.json"))
                .unwrap();
        let registry: ArtifactRegistry =
            serde_json::from_value(cases["renamed_committed_registry"].clone()).unwrap();
        let backend: BackendRef = Arc::new(EngagementBackend::new(Arc::new(StateBackend), false));
        let state = json!({"workspace_path":"/workspace/run-a"});
        let mut cx = BackendCx::new(&state, None, None);
        materialize(&backend, &mut cx, None, &registry)
            .await
            .unwrap();
        assert_eq!(
            cx.files["/workspace/run-a/findings/high_01_tenant-read.md"]["content"],
            "Moved to [FIND-01](medium_01_tenant-read-renamed.md).\n"
        );
        assert!(cx.files["/workspace/run-a/findings/medium_01_tenant-read-renamed.md"].is_object());
    }

    #[tokio::test]
    async fn committed_info_entry_updates_aggregate_projection() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../fixtures/artifact_info_projection_python.json"
        ))
        .unwrap();
        let registry: ArtifactRegistry =
            serde_json::from_value(fixture["registry"].clone()).unwrap();
        let id = registry.artifacts.values().next().unwrap().document_uuid;
        let backend: BackendRef = Arc::new(EngagementBackend::new(Arc::new(StateBackend), false));
        let state = json!({"workspace_path":"/workspace/run-a"});
        let mut cx = BackendCx::new(&state, None, None);
        let published = materialize(&backend, &mut cx, None, &registry)
            .await
            .unwrap();
        let projection = published.information_log.unwrap();
        assert_eq!(projection.entries.len(), 1);
        assert_eq!(projection.entries[0].document_uuid, id);
        assert_eq!(
            projection.markdown_sha256,
            fixture["markdown_sha256"].as_str().unwrap()
        );
        assert_eq!(
            cx.files["/workspace/run-a/findings/info_observations-and-negative-results.md"]["content"],
            projection.markdown
        );
        let snapshot = format!(
            "/workspace/run-a/plan/artifacts/{}/{:06}.json",
            projection.document_uuid, projection.revision
        );
        let published_bytes = cx.files[&snapshot]["content"].as_str().unwrap();
        assert_eq!(
            sha256_hex(published_bytes.as_bytes()),
            fixture["projection_sha256"].as_str().unwrap()
        );
        assert_eq!(published.information_log_history.len(), 1);
    }
}
