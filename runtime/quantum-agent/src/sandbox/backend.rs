//! Connect the admitted OpenShell daemon to the Harness sandbox backend.

use std::sync::Arc;

use quantum_agent_harness::backends::{
    BackendRef, DownloadResponse, ExecuteResponse, Fut, SandboxBackend, SandboxTransport,
    UploadResponse,
};

use crate::engagement_backend::{BackendResolver, EngagementBackend, workspace_from_run};
use crate::workspace::NO_WORKSPACE_ERROR;

use super::local::{LocalBinding, LocalBindingResolver};
use super::work::{WorkBinding, WorkToolScope};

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
