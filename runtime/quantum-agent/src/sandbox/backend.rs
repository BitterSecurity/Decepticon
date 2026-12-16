//! Connect the admitted OpenShell daemon to the Harness sandbox backend.

use std::sync::Arc;

use quantum_agent_harness::backends::{
    BackendCx, BackendRef, DownloadResponse, ExecuteResponse, Fut, SandboxBackend,
    SandboxTransport, UploadResponse,
};

use crate::engagement_backend::{BackendResolver, EngagementBackend, workspace_from_run};
use crate::search::artifact_tools::{ImmutableSnapshotPublisher, SnapshotPublisherRef};
use crate::workspace::NO_WORKSPACE_ERROR;
use crate::workspace::WorkspaceScope;

use super::client::ImmutablePublishStatus;
use super::local::{LocalBinding, LocalBindingResolver};
use super::work::{WorkBinding, WorkToolScope};
use uuid::Uuid;

/// File tools use the sandbox's private `/workspace`, never the host work path.
pub fn work_engagement_backend(scope: WorkToolScope) -> BackendRef {
    let resolve: BackendResolver = Arc::new(move |cx| {
        let scope = scope.clone();
        Box::pin(async move {
            let workspace = cx
                .state
                .get("workspace_path")
                .and_then(serde_json::Value::as_str);
            WorkToolScope::require_workspace_path(workspace)?;
            Ok(Arc::new(SandboxBackend::new(scope.binding())) as BackendRef)
        })
    });
    Arc::new(EngagementBackend::with_resolver(resolve, false, false))
}

struct AdmittedArtifactPublisher {
    resolver: Arc<LocalBindingResolver>,
}

pub fn admitted_artifact_publisher(resolver: Arc<LocalBindingResolver>) -> SnapshotPublisherRef {
    Arc::new(AdmittedArtifactPublisher { resolver })
}

/// Publish immutable revisions only through the claimed work's admitted daemon.
pub fn work_artifact_publisher(scope: WorkToolScope) -> SnapshotPublisherRef {
    Arc::new(WorkArtifactPublisher { scope })
}

struct WorkArtifactPublisher {
    scope: WorkToolScope,
}

fn work_snapshot_path(relative: &str) -> Result<String, String> {
    let parts: Vec<_> = relative.split('/').collect();
    let ["plan", "artifacts", document, revision] = parts.as_slice() else {
        return Err("Invalid work artifact snapshot path".into());
    };
    let uuid = Uuid::parse_str(document).map_err(|_| "Invalid work artifact UUID")?;
    if uuid.to_string() != *document
        || *revision == "000000.json"
        || revision.len() != 11
        || !revision.ends_with(".json")
        || !revision.as_bytes()[..6].iter().all(u8::is_ascii_digit)
    {
        return Err("Invalid work artifact snapshot path".into());
    }
    Ok(format!("/workspace/{relative}"))
}

impl ImmutableSnapshotPublisher for WorkArtifactPublisher {
    fn put_immutable<'a>(
        &'a self,
        cx: &'a BackendCx,
        relative: &'a str,
        content: &'a [u8],
    ) -> Fut<'a, Result<ImmutablePublishStatus, String>> {
        Box::pin(async move {
            let workspace = cx
                .state
                .get("workspace_path")
                .and_then(serde_json::Value::as_str);
            WorkToolScope::require_workspace_path(workspace)?;
            let path = work_snapshot_path(relative)?;
            let snapshot: serde_json::Value = serde_json::from_slice(content)
                .map_err(|_| "Invalid work artifact snapshot content")?;
            let parts: Vec<_> = relative.split('/').collect();
            let expected_revision: u64 = parts[3][..6]
                .parse()
                .map_err(|_| "Invalid work artifact snapshot path")?;
            if snapshot
                .get("document_uuid")
                .and_then(serde_json::Value::as_str)
                != Some(parts[2])
                || snapshot.get("revision").and_then(serde_json::Value::as_u64)
                    != Some(expected_revision)
            {
                return Err("Work artifact snapshot content does not match its path".into());
            }
            let daemon = self
                .scope
                .daemon_for_workspace(WorkToolScope::GRAPH_WORKSPACE)?;
            daemon.put_immutable(&path, content).await
        })
    }
}

#[cfg(test)]
mod work_publisher_tests {
    use super::work_snapshot_path;

    #[test]
    fn accepts_only_canonical_revision_snapshots() {
        let uuid = "123e4567-e89b-42d3-a456-426614174000";
        assert_eq!(
            work_snapshot_path(&format!("plan/artifacts/{uuid}/000001.json")).unwrap(),
            format!("/workspace/plan/artifacts/{uuid}/000001.json")
        );
        for path in [
            format!("plan/artifacts/{uuid}/1.json"),
            format!("plan/artifacts/{uuid}/000000.json"),
            format!("plan/artifacts/{uuid}/000001.json/extra"),
            format!("plan/artifacts/{uuid}/../000001.json"),
            format!("plan/artifacts/{}/000001.json", uuid.to_uppercase()),
            "plan/artifacts/not-a-uuid/000001.json".into(),
            format!("plan/artifacts/{uuid}/000001.jsonx"),
            "plan/artifact-registry.json".into(),
            format!("/workspace/plan/artifacts/{uuid}/000001.json"),
        ] {
            assert!(work_snapshot_path(&path).is_err(), "accepted {path}");
        }
    }
}

impl ImmutableSnapshotPublisher for AdmittedArtifactPublisher {
    fn put_immutable<'a>(
        &'a self,
        cx: &'a BackendCx,
        relative: &'a str,
        content: &'a [u8],
    ) -> Fut<'a, Result<ImmutablePublishStatus, String>> {
        Box::pin(async move {
            if !relative.starts_with("plan/artifacts/") {
                return Err("immutable publication path is outside artifacts".into());
            }
            let workspace = workspace_from_run(cx).ok_or(NO_WORKSPACE_ERROR)?;
            let scope = WorkspaceScope::new(Some(workspace), false).map_err(str::to_string)?;
            let real = scope.real(Some(&format!("/workspace/{relative}")))?;
            let binding = self.resolver.resolve(workspace).await?;
            binding.daemon.put_immutable(&real, content).await
        })
    }
}

/// Resolve each run's approved workspace before allowing Harness file tools
/// to use its OpenShell sandbox. Plan-only graphs must use a separate backend
/// until an operator has materialized and approved their RoE.
pub fn admitted_engagement_backend(resolver: Arc<LocalBindingResolver>) -> BackendRef {
    let resolve: BackendResolver = Arc::new(move |cx| {
        let resolver = resolver.clone();
        Box::pin(async move {
            let workspace = workspace_from_run(cx).ok_or(NO_WORKSPACE_ERROR.to_owned())?;
            let binding = resolver.resolve(workspace).await?;
            Ok(binding.filesystem_backend())
        })
    });
    Arc::new(EngagementBackend::with_resolver(resolve, false, false))
}

impl LocalBinding {
    pub fn filesystem_backend(self: &Arc<Self>) -> BackendRef {
        Arc::new(SandboxBackend::new(self.clone()))
    }
}

impl SandboxTransport for LocalBinding {
    fn id(&self) -> String {
        self.source.sandbox_name().to_owned()
    }

    fn execute<'a>(
        &'a self,
        command: &'a str,
        timeout: Option<i64>,
    ) -> Fut<'a, Result<ExecuteResponse, String>> {
        Box::pin(self.daemon.execute(command, timeout))
    }

    fn upload_files<'a>(
        &'a self,
        files: &'a [(String, Vec<u8>)],
    ) -> Fut<'a, Result<Vec<UploadResponse>, String>> {
        Box::pin(self.daemon.upload_files(files))
    }

    fn download_files<'a>(
        &'a self,
        paths: &'a [String],
    ) -> Fut<'a, Result<Vec<DownloadResponse>, String>> {
        Box::pin(self.daemon.download_files(paths))
    }
}

impl SandboxTransport for WorkBinding {
    fn id(&self) -> String {
        self.sandbox_name.clone()
    }

    fn execute<'a>(
        &'a self,
        command: &'a str,
        timeout: Option<i64>,
    ) -> Fut<'a, Result<ExecuteResponse, String>> {
        Box::pin(self.daemon.execute(command, timeout))
    }

    fn upload_files<'a>(
        &'a self,
        files: &'a [(String, Vec<u8>)],
    ) -> Fut<'a, Result<Vec<UploadResponse>, String>> {
        Box::pin(self.daemon.upload_files(files))
    }

    fn download_files<'a>(
        &'a self,
        paths: &'a [String],
    ) -> Fut<'a, Result<Vec<DownloadResponse>, String>> {
        Box::pin(self.daemon.download_files(paths))
    }
}
