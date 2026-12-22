//! Graph-facing tools scoped to one exact live Work runtime binding.

use std::sync::Arc;

use quantum_agent_harness::backends::{
    DownloadResponse, ExecuteResponse, Fut, SandboxTransport, UploadResponse,
};

use super::{client::SandboxDaemonClient, work_runtime::WorkRuntimeBinding};

#[derive(Clone)]
pub(crate) struct WorkGraphScope {
    binding: Arc<WorkRuntimeBinding>,
}

impl WorkGraphScope {
    pub(crate) const WORKSPACE: &'static str = "/workspace";

    pub(crate) fn new(binding: Arc<WorkRuntimeBinding>) -> Self {
        Self { binding }
    }

    pub(crate) fn require_workspace(workspace: Option<&str>) -> Result<(), String> {
        if workspace == Some(Self::WORKSPACE) {
            Ok(())
        } else {
            Err("Work graph workspace does not match the bound sandbox".into())
        }
    }

    pub(crate) fn daemon_for_workspace(
        &self,
        workspace: &str,
    ) -> Result<Arc<SandboxDaemonClient>, String> {
        Self::require_workspace(Some(workspace))?;
        Ok(self.binding.daemon())
    }
}

impl SandboxTransport for WorkGraphScope {
    fn id(&self) -> String {
        self.binding.key().binding_digest.clone()
    }

    fn execute<'a>(
        &'a self,
        command: &'a str,
        timeout: Option<i64>,
    ) -> Fut<'a, Result<ExecuteResponse, String>> {
        let daemon = self.binding.daemon();
        Box::pin(async move { daemon.execute(command, timeout).await })
    }

    fn upload_files<'a>(
        &'a self,
        files: &'a [(String, Vec<u8>)],
    ) -> Fut<'a, Result<Vec<UploadResponse>, String>> {
        let daemon = self.binding.daemon();
        Box::pin(async move { daemon.upload_files(files).await })
    }

    fn download_files<'a>(
        &'a self,
        paths: &'a [String],
    ) -> Fut<'a, Result<Vec<DownloadResponse>, String>> {
        let daemon = self.binding.daemon();
        Box::pin(async move { daemon.download_files(paths).await })
    }
}

#[cfg(test)]
mod tests {
    use super::WorkGraphScope;

    #[test]
    fn work_graph_accepts_only_the_exact_workspace_root() {
        assert!(WorkGraphScope::require_workspace(Some("/workspace")).is_ok());
        for workspace in [
            None,
            Some("/workspace/child"),
            Some("/workspace/../other"),
            Some(" /workspace"),
            Some("/workspace "),
            Some("/tmp/workspace"),
        ] {
            assert!(
                WorkGraphScope::require_workspace(workspace).is_err(),
                "unexpected accepted workspace: {workspace:?}"
            );
        }
    }
}
