//! Per-run engagement filesystem adapter over a Harness backend.

use std::sync::Arc;

use quantum_agent_harness::backends::utils::string_replacement;
use quantum_agent_harness::backends::{
    Backend, BackendCx, DeleteResult, DownloadResponse, EditResult, FileInfo, Fut, GlobResult,
    GrepResult, LsResult, ReadResult, UploadResponse, WriteResult,
};
use quantum_agent_harness::prelude::{BackendRef, Fail};
use serde_json::Value;

use crate::workspace::{LOCKED_APPROVALS_ERROR, LOCKED_ROE_ERROR, WorkspaceScope};

const BACKEND_TRANSFER_ERROR: &str = "workspace backend file transfer failed";

pub struct EngagementBackend {
    source: BackendSource,
    plan_only: bool,
    uses_state: bool,
    development_state: bool,
}

pub type BackendResolver =
    Arc<dyn for<'a> Fn(&'a BackendCx) -> Fut<'a, Result<BackendRef, String>> + Send + Sync>;

enum BackendSource {
    Fixed(BackendRef),
    PerRun(BackendResolver),
}

impl EngagementBackend {
    pub fn new(inner: BackendRef, plan_only: bool) -> Self {
        Self {
            uses_state: inner.uses_state(),
            source: BackendSource::Fixed(inner),
            plan_only,
            development_state: false,
        }
    }

    pub fn development_state() -> Self {
        let inner: BackendRef = Arc::new(quantum_agent_harness::prelude::StateBackend);
        Self {
            uses_state: inner.uses_state(),
            source: BackendSource::Fixed(inner),
            plan_only: false,
            development_state: true,
        }
    }

    pub fn with_resolver(resolver: BackendResolver, plan_only: bool, uses_state: bool) -> Self {
        Self {
            source: BackendSource::PerRun(resolver),
            plan_only,
            uses_state,
            development_state: false,
        }
    }

    async fn backend_for(&self, cx: &BackendCx) -> Result<BackendRef, String> {
        match &self.source {
            BackendSource::Fixed(backend) => Ok(backend.clone()),
            BackendSource::PerRun(resolve) => resolve(cx).await,
        }
    }

    fn scope(&self, cx: &BackendCx) -> Result<WorkspaceScope, String> {
        if self.development_state {
            WorkspaceScope::development_state(workspace_from_run(cx)).map_err(str::to_string)
        } else {
            WorkspaceScope::new(workspace_from_run(cx), self.plan_only).map_err(str::to_string)
        }
    }

    async fn scoped_backend(&self, cx: &BackendCx) -> Result<(WorkspaceScope, BackendRef), String> {
        let scope = self.scope(cx)?;
        let backend = self.backend_for(cx).await?;
        Ok((scope, backend))
    }

    async fn ensure_root(&self, backend: &BackendRef, cx: &mut BackendCx, scope: &WorkspaceScope) {
        if !self.plan_only {
            let marker = format!("{}/.engagement", scope.root());
            let _ = backend.write(cx, &marker, "").await;
        }
    }

    fn mask(scope: &WorkspaceScope, error: &str, real_path: &str) -> String {
        error.replace(
            real_path,
            &scope
                .virtual_path(real_path)
                .unwrap_or_else(|| real_path.to_string()),
        )
    }

    fn masked_fail(scope: &WorkspaceScope, error: Fail, real_path: &str) -> Fail {
        match error {
            Fail::Py(kind, message) => Fail::Py(kind, Self::mask(scope, &message, real_path)),
            other => other,
        }
    }

    /// Edits through `/workspace` transfers, matching the line ending variants
    /// of the Harness sandbox edit script.
    async fn edit_by_transfer(
        &self,
        cx: &mut BackendCx,
        path: &str,
        old: &str,
        new: &str,
        replace_all: bool,
    ) -> EditResult {
        let fail = |error: String| EditResult {
            error: Some(error),
            ..Default::default()
        };
        let file = self
            .download_files(cx, &[path.to_owned()])
            .await
            .swap_remove(0);
        match file.error.as_deref() {
            Some("file_not_found") => return fail(format!("Error: File '{path}' not found")),
            Some(error) => return fail(format!("Error editing file '{path}': {error}")),
            None => {}
        }
        let Ok(content) = String::from_utf8(file.content.unwrap_or_default()) else {
            return fail(format!("Error: File '{path}' is not a text file"));
        };
        let unix = |text: &str| text.replace("\r\n", "\n");
        let dos = |text: &str| unix(text).replace('\n', "\r\n");
        let (old, new) = [
            (old.to_owned(), new.to_owned()),
            (dos(old), dos(new)),
            (unix(old), unix(new)),
        ]
        .into_iter()
        .find(|(old, _)| content.contains(old.as_str()))
        .unwrap_or_else(|| (old.to_owned(), new.to_owned()));
        let (updated, occurrences) = match string_replacement(&content, &old, &new, replace_all) {
            Ok(replaced) => replaced,
            Err(error) => return fail(error),
        };
        let files = [(path.to_owned(), updated.into_bytes())];
        let uploaded = match self.upload_files(cx, &files) {
            Some(upload) => upload.await.swap_remove(0).error,
            None => Some("upload_files unsupported".into()),
        };
        match uploaded {
            Some(error) => fail(format!("Error editing file '{path}': {error}")),
            None => EditResult {
                path: Some(path.to_owned()),
                occurrences: Some(occurrences),
                ..Default::default()
            },
        }
    }

    fn mapped_info(scope: &WorkspaceScope, mut info: FileInfo) -> Option<FileInfo> {
        info.path = scope.virtual_path(&info.path)?;
        Some(info)
    }
}

/// The same run-owned workspace identity used by the scoped backend and the
/// trusted local OpenShell binding resolver.
pub(crate) fn workspace_from_run(cx: &BackendCx) -> Option<&str> {
    let state_path = cx
        .state
        .get("workspace_path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty());
    let config_path = cx.context.as_ref().and_then(|context| {
        context
            .pointer("/configurable/workspace_path")
            .or_else(|| context.get("workspace_path"))
            .and_then(Value::as_str)
            .filter(|path| !path.is_empty())
    });
    state_path.or(config_path)
}

impl Backend for EngagementBackend {
    fn ls<'a>(&'a self, cx: &'a mut BackendCx, path: &'a str) -> Fut<'a, Result<LsResult, Fail>> {
        Box::pin(async move {
            let (scope, backend) = match self.scoped_backend(cx).await {
                Ok(scoped) => scoped,
                Err(error) => {
                    return Ok(LsResult {
                        error: Some(error),
                        ..Default::default()
                    });
                }
            };
            self.ensure_root(&backend, cx, &scope).await;
            let real = match scope.real(Some(path)) {
                Ok(real) => real,
                Err(error) => {
                    return Ok(LsResult {
                        error: Some(error),
                        ..Default::default()
                    });
                }
            };
            let mut result = backend
                .ls(cx, &real)
                .await
                .map_err(|error| Self::masked_fail(&scope, error, &real))?;
            if let Some(error) = result.error.as_mut() {
                *error = Self::mask(&scope, error, &real);
            } else {
                result.entries = result.entries.map(|entries| {
                    entries
                        .into_iter()
                        .filter_map(|info| Self::mapped_info(&scope, info))
                        .collect()
                });
            }
            Ok(result)
        })
    }

    fn read<'a>(
        &'a self,
        cx: &'a mut BackendCx,
        path: &'a str,
        offset: i64,
        limit: i64,
    ) -> Fut<'a, Result<ReadResult, Fail>> {
        Box::pin(async move {
            let (scope, backend) = match self.scoped_backend(cx).await {
                Ok(scoped) => scoped,
                Err(error) => {
                    return Ok(ReadResult {
                        error: Some(error),
                        ..Default::default()
                    });
                }
            };
            self.ensure_root(&backend, cx, &scope).await;
            let real = match scope.real(Some(path)) {
                Ok(real) => real,
                Err(error) => {
                    return Ok(ReadResult {
                        error: Some(error),
                        ..Default::default()
                    });
                }
            };
            let mut result = backend
                .read(cx, &real, offset, limit)
                .await
                .map_err(|error| Self::masked_fail(&scope, error, &real))?;
            if let Some(error) = result.error.as_mut() {
                *error = Self::mask(&scope, error, &real);
            }
            Ok(result)
        })
    }

    fn write<'a>(
        &'a self,
        cx: &'a mut BackendCx,
        path: &'a str,
        content: &'a str,
    ) -> Fut<'a, WriteResult> {
        Box::pin(async move {
            let (scope, backend) = match self.scoped_backend(cx).await {
                Ok(scoped) => scoped,
                Err(error) => {
                    return WriteResult {
                        error: Some(error),
                        ..Default::default()
                    };
                }
            };
            self.ensure_root(&backend, cx, &scope).await;
            let real = match scope.real(Some(path)) {
                Ok(real) => real,
                Err(error) => {
                    return WriteResult {
                        error: Some(error),
                        ..Default::default()
                    };
                }
            };
            if scope.roe_locked(&real) {
                return WriteResult {
                    error: Some(LOCKED_ROE_ERROR.into()),
                    ..Default::default()
                };
            }
            if scope.approvals_locked(&real) {
                return WriteResult {
                    error: Some(LOCKED_APPROVALS_ERROR.into()),
                    ..Default::default()
                };
            }
            let mut result = backend.write(cx, &real, content).await;
            if let Some(error) = result.error.as_mut() {
                let masked = Self::mask(&scope, error, &real);
                if masked.to_ascii_lowercase().contains("already exists") {
                    let virtual_path = scope.virtual_path(&real).unwrap_or_else(|| path.into());
                    *error = format!(
                        "{virtual_path} already exists — use edit_file to modify it, or delete it first if you intend to replace it."
                    );
                } else {
                    *error = masked;
                }
            } else if let Some(real_path) = result.path.as_deref() {
                result.path = scope.virtual_path(real_path);
            }
            result
        })
    }

    fn edit<'a>(
        &'a self,
        cx: &'a mut BackendCx,
        path: &'a str,
        old: &'a str,
        new: &'a str,
        replace_all: bool,
    ) -> Fut<'a, EditResult> {
        Box::pin(async move {
            let (scope, backend) = match self.scoped_backend(cx).await {
                Ok(scoped) => scoped,
                Err(error) => {
                    return EditResult {
                        error: Some(error),
                        ..Default::default()
                    };
                }
            };
            self.ensure_root(&backend, cx, &scope).await;
            let real = match scope.real(Some(path)) {
                Ok(real) => real,
                Err(error) => {
                    return EditResult {
                        error: Some(error),
                        ..Default::default()
                    };
                }
            };
            if scope.roe_locked(&real) {
                return EditResult {
                    error: Some(LOCKED_ROE_ERROR.into()),
                    ..Default::default()
                };
            }
            if scope.approvals_locked(&real) {
                return EditResult {
                    error: Some(LOCKED_APPROVALS_ERROR.into()),
                    ..Default::default()
                };
            }
            let mut result = backend.edit(cx, &real, old, new, replace_all).await;
            // The Harness stages large edit strings in /tmp, which the sandbox
            // daemon refuses before the target is touched.
            let staging_refused = format!("Error editing file '{real}': invalid_path");
            if result.error.as_ref() == Some(&staging_refused) {
                let path = scope.virtual_path(&real).unwrap_or_else(|| path.into());
                return self
                    .edit_by_transfer(cx, &path, old, new, replace_all)
                    .await;
            }
            if let Some(error) = result.error.as_mut() {
                *error = Self::mask(&scope, error, &real);
            } else if let Some(real_path) = result.path.as_deref() {
                result.path = scope.virtual_path(real_path);
            }
            result
        })
    }

    fn delete<'a>(&'a self, _cx: &'a mut BackendCx, _path: &'a str) -> Fut<'a, DeleteResult> {
        Box::pin(async {
            DeleteResult {
                error: Some("Recursive delete is not available for engagement files.".into()),
                ..Default::default()
            }
        })
    }

    fn grep<'a>(
        &'a self,
        cx: &'a mut BackendCx,
        pattern: &'a str,
        path: Option<&'a str>,
        glob: Option<&'a str>,
        max_count: Option<usize>,
    ) -> Fut<'a, GrepResult> {
        Box::pin(async move {
            let (scope, backend) = match self.scoped_backend(cx).await {
                Ok(scoped) => scoped,
                Err(error) => {
                    return GrepResult {
                        error: Some(error),
                        ..Default::default()
                    };
                }
            };
            self.ensure_root(&backend, cx, &scope).await;
            let real = match scope.real(path) {
                Ok(real) => real,
                Err(error) => {
                    return GrepResult {
                        error: Some(error),
                        ..Default::default()
                    };
                }
            };
            let safe_glob = if self.plan_only {
                match glob.map(|pattern| scope.glob_pattern(pattern)).transpose() {
                    Ok(glob) => glob,
                    Err(error) => {
                        return GrepResult {
                            error: Some(error),
                            ..Default::default()
                        };
                    }
                }
            } else {
                glob.map(str::to_string)
            };
            let mut result = backend
                .grep(cx, pattern, Some(&real), safe_glob.as_deref(), max_count)
                .await;
            if let Some(error) = result.error.as_mut() {
                *error = Self::mask(&scope, error, &real);
            } else {
                result.matches.retain_mut(|item| {
                    if let Some(path) = scope.virtual_path(&item.path) {
                        item.path = path;
                        true
                    } else {
                        false
                    }
                });
            }
            result
        })
    }

    fn glob<'a>(
        &'a self,
        cx: &'a mut BackendCx,
        pattern: &'a str,
        path: Option<&'a str>,
    ) -> Fut<'a, Result<GlobResult, Fail>> {
        Box::pin(async move {
            let (scope, backend) = match self.scoped_backend(cx).await {
                Ok(scoped) => scoped,
                Err(error) => {
                    return Ok(GlobResult {
                        error: Some(error),
                        ..Default::default()
                    });
                }
            };
            self.ensure_root(&backend, cx, &scope).await;
            let real_pattern = match scope.glob_pattern(pattern) {
                Ok(pattern) => pattern,
                Err(error) => {
                    return Ok(GlobResult {
                        error: Some(error),
                        ..Default::default()
                    });
                }
            };
            let real = match scope.real(path.or(Some("/"))) {
                Ok(real) => real,
                Err(error) => {
                    return Ok(GlobResult {
                        error: Some(error),
                        ..Default::default()
                    });
                }
            };
            let mut result = backend
                .glob(cx, &real_pattern, Some(&real))
                .await
                .map_err(|error| Self::masked_fail(&scope, error, &real))?;
            if let Some(error) = result.error.as_mut() {
                *error = Self::mask(&scope, error, &real);
            } else {
                result.matches = result
                    .matches
                    .into_iter()
                    .filter_map(|info| Self::mapped_info(&scope, info))
                    .collect();
            }
            Ok(result)
        })
    }

    fn download_files<'a>(
        &'a self,
        cx: &'a mut BackendCx,
        paths: &'a [String],
    ) -> Fut<'a, Vec<DownloadResponse>> {
        Box::pin(async move {
            let (scope, backend) = match self.scoped_backend(cx).await {
                Ok(scoped) => scoped,
                Err(_) => {
                    return paths
                        .iter()
                        .map(|path| DownloadResponse {
                            path: path.clone(),
                            error: Some("invalid_path".into()),
                            ..Default::default()
                        })
                        .collect();
                }
            };
            let real_paths: Vec<String> =
                match paths.iter().map(|path| scope.real(Some(path))).collect() {
                    Ok(paths) => paths,
                    Err(_) => {
                        return paths
                            .iter()
                            .map(|path| DownloadResponse {
                                path: path.clone(),
                                error: Some("invalid_path".into()),
                                ..Default::default()
                            })
                            .collect();
                    }
                };
            let responses = backend.download_files(cx, &real_paths).await;
            if responses.len() != real_paths.len()
                || responses.iter().zip(&real_paths).any(|(response, real)| {
                    response.path != *real
                        || (response.error.is_none() && response.content.is_none())
                })
            {
                return paths
                    .iter()
                    .map(|path| DownloadResponse {
                        path: path.clone(),
                        error: Some("workspace backend returned different paths or count".into()),
                        ..Default::default()
                    })
                    .collect();
            }
            responses
                .into_iter()
                .zip(paths)
                .map(|(mut response, requested)| {
                    if let Some(error) = response.error.as_deref() {
                        if error != "file_not_found" {
                            response.error = Some(BACKEND_TRANSFER_ERROR.into());
                        }
                        response.content = None;
                    }
                    response.path = requested.clone();
                    response
                })
                .collect()
        })
    }

    fn upload_files<'a>(
        &'a self,
        cx: &'a mut BackendCx,
        files: &'a [(String, Vec<u8>)],
    ) -> Option<Fut<'a, Vec<UploadResponse>>> {
        Some(Box::pin(async move {
            let (scope, backend) = match self.scoped_backend(cx).await {
                Ok(scoped) => scoped,
                Err(_) => {
                    return files
                        .iter()
                        .map(|(path, _)| UploadResponse {
                            path: path.clone(),
                            error: Some("invalid_path".into()),
                        })
                        .collect();
                }
            };
            let mapped: Result<Vec<_>, String> = files
                .iter()
                .map(|(path, content)| {
                    let real = scope.real(Some(path)).map_err(|_| "invalid_path")?;
                    if scope.roe_locked(&real) {
                        return Err(LOCKED_ROE_ERROR.into());
                    }
                    if scope.approvals_locked(&real) {
                        return Err(LOCKED_APPROVALS_ERROR.into());
                    }
                    Ok((real, content.clone()))
                })
                .collect();
            let mapped = match mapped {
                Ok(mapped) => mapped,
                Err(error) => {
                    return files
                        .iter()
                        .map(|(path, _)| UploadResponse {
                            path: path.clone(),
                            error: Some(error.clone()),
                        })
                        .collect();
                }
            };
            self.ensure_root(&backend, cx, &scope).await;
            let responses = match backend.upload_files(cx, &mapped) {
                Some(upload) => upload.await,
                None => {
                    return files
                        .iter()
                        .map(|(path, _)| UploadResponse {
                            path: path.clone(),
                            error: Some("upload_files unsupported".into()),
                        })
                        .collect();
                }
            };
            if responses.len() != mapped.len()
                || responses
                    .iter()
                    .zip(&mapped)
                    .any(|(response, (real, _))| response.path != *real)
            {
                return files
                    .iter()
                    .map(|(requested, _)| UploadResponse {
                        path: requested.clone(),
                        error: Some("workspace backend returned different paths or count".into()),
                    })
                    .collect();
            }
            responses
                .into_iter()
                .zip(files)
                .map(|(mut response, (requested, _))| {
                    if response.error.is_some() {
                        response.error = Some(BACKEND_TRANSFER_ERROR.into());
                    }
                    response.path = requested.clone();
                    response
                })
                .collect()
        }))
    }

    fn uses_state(&self) -> bool {
        self.uses_state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantum_agent_harness::backends::{ExecuteResponse, SandboxBackend, SandboxTransport};
    use quantum_agent_harness::prelude::FilesystemBackend;
    use serde_json::json;
    use std::sync::Arc;

    #[derive(Clone, Copy)]
    enum UploadReply {
        WrongPath,
        Missing,
        Extra,
        Reordered,
        ErrorWithRealPath,
        ErrorWithOtherRealPath,
    }

    #[derive(Clone, Copy)]
    enum DownloadReply {
        MissingBytes,
        WrongPath,
        Missing,
        Extra,
        Reordered,
        ErrorWithRealPath,
        ErrorWithOtherRealPath,
        CanonicalMissing,
    }

    struct ScriptedUploadBackend {
        inner: FilesystemBackend,
        reply: UploadReply,
        download_reply: Option<DownloadReply>,
    }

    impl Backend for ScriptedUploadBackend {
        fn ls<'a>(
            &'a self,
            cx: &'a mut BackendCx,
            path: &'a str,
        ) -> Fut<'a, Result<LsResult, Fail>> {
            self.inner.ls(cx, path)
        }

        fn read<'a>(
            &'a self,
            cx: &'a mut BackendCx,
            path: &'a str,
            offset: i64,
            limit: i64,
        ) -> Fut<'a, Result<ReadResult, Fail>> {
            self.inner.read(cx, path, offset, limit)
        }

        fn write<'a>(
            &'a self,
            cx: &'a mut BackendCx,
            path: &'a str,
            content: &'a str,
        ) -> Fut<'a, WriteResult> {
            self.inner.write(cx, path, content)
        }

        fn edit<'a>(
            &'a self,
            cx: &'a mut BackendCx,
            path: &'a str,
            old: &'a str,
            new: &'a str,
            replace_all: bool,
        ) -> Fut<'a, EditResult> {
            self.inner.edit(cx, path, old, new, replace_all)
        }

        fn delete<'a>(&'a self, cx: &'a mut BackendCx, path: &'a str) -> Fut<'a, DeleteResult> {
            self.inner.delete(cx, path)
        }

        fn grep<'a>(
            &'a self,
            cx: &'a mut BackendCx,
            pattern: &'a str,
            path: Option<&'a str>,
            glob: Option<&'a str>,
            max_count: Option<usize>,
        ) -> Fut<'a, GrepResult> {
            self.inner.grep(cx, pattern, path, glob, max_count)
        }

        fn glob<'a>(
            &'a self,
            cx: &'a mut BackendCx,
            pattern: &'a str,
            path: Option<&'a str>,
        ) -> Fut<'a, Result<GlobResult, Fail>> {
            self.inner.glob(cx, pattern, path)
        }

        fn download_files<'a>(
            &'a self,
            cx: &'a mut BackendCx,
            paths: &'a [String],
        ) -> Fut<'a, Vec<DownloadResponse>> {
            let Some(reply) = self.download_reply else {
                return self.inner.download_files(cx, paths);
            };
            Box::pin(async move {
                let mut responses: Vec<_> = paths
                    .iter()
                    .map(|path| DownloadResponse {
                        path: path.clone(),
                        content: Some(b"data".to_vec()),
                        ..Default::default()
                    })
                    .collect();
                match reply {
                    DownloadReply::WrongPath => {
                        responses[0].path = "/workspace/eng/wrong.txt".into()
                    }
                    DownloadReply::Missing => {
                        responses.pop();
                    }
                    DownloadReply::Extra => responses.push(DownloadResponse {
                        path: "/workspace/eng/extra.txt".into(),
                        content: Some(b"other data".to_vec()),
                        ..Default::default()
                    }),
                    DownloadReply::Reordered => responses.reverse(),
                    DownloadReply::MissingBytes => responses[0].content = None,
                    DownloadReply::ErrorWithRealPath => {
                        responses[0].error =
                            Some(format!("permission denied: {}", responses[0].path));
                    }
                    DownloadReply::ErrorWithOtherRealPath => {
                        responses[0].error = Some(format!(
                            "permission denied: {}; sibling: /workspace/eng/reports/c.txt; workspace: /workspace/eng.next; host: /mnt/private/secret",
                            responses[1].path
                        ));
                        responses[1].error = Some(
                            "No access to /workspace/eng. Retry /workspace/eng-next; host: /mnt/private/secret"
                                .into(),
                        );
                    }
                    DownloadReply::CanonicalMissing => {
                        responses[0].error = Some("file_not_found".into());
                        responses[1].error =
                            Some("file_not_found: /workspace/eng/reports/b.txt".into());
                    }
                }
                responses
            })
        }

        fn upload_files<'a>(
            &'a self,
            _cx: &'a mut BackendCx,
            files: &'a [(String, Vec<u8>)],
        ) -> Option<Fut<'a, Vec<UploadResponse>>> {
            let reply = self.reply;
            Some(Box::pin(async move {
                let mut responses: Vec<_> = files
                    .iter()
                    .map(|(path, _)| UploadResponse {
                        path: path.clone(),
                        error: None,
                    })
                    .collect();
                match reply {
                    UploadReply::WrongPath => responses[0].path = "/workspace/eng/wrong.txt".into(),
                    UploadReply::Missing => {
                        responses.pop();
                    }
                    UploadReply::Extra => responses.push(UploadResponse {
                        path: "/workspace/eng/extra.txt".into(),
                        error: None,
                    }),
                    UploadReply::Reordered => responses.reverse(),
                    UploadReply::ErrorWithRealPath => {
                        responses[0].error =
                            Some(format!("permission denied: {}", responses[0].path));
                    }
                    UploadReply::ErrorWithOtherRealPath => {
                        responses[0].error = Some(format!(
                            "permission denied: {}; sibling: /workspace/eng/reports/c.txt; workspace: /workspace/eng.next; host: /mnt/private/secret",
                            responses[1].path
                        ));
                        responses[1].error = Some(
                            "No access to /workspace/eng. Retry /workspace/eng-next; host: /mnt/private/secret"
                                .into(),
                        );
                    }
                }
                responses
            }))
        }
    }

    #[tokio::test]
    async fn upload_rejects_misrouted_or_incomplete_backend_replies() {
        for reply in [
            UploadReply::WrongPath,
            UploadReply::Missing,
            UploadReply::Extra,
            UploadReply::Reordered,
        ] {
            let root = tempfile::tempdir().unwrap();
            let backend = EngagementBackend::new(
                Arc::new(ScriptedUploadBackend {
                    inner: FilesystemBackend::new(root.path(), true),
                    reply,
                    download_reply: None,
                }),
                false,
            );
            let state = json!({"workspace_path": "/workspace/eng"});
            let mut cx = BackendCx::new(&state, None, None);
            let files = [
                ("/workspace/reports/a.txt".into(), b"a".to_vec()),
                ("/workspace/reports/b.txt".into(), b"b".to_vec()),
            ];
            let results = backend.upload_files(&mut cx, &files).unwrap().await;
            assert_eq!(results.len(), files.len());
            assert!(results.iter().all(|result| result.error.is_some()));
        }
    }

    #[tokio::test]
    async fn download_rejects_misrouted_or_incomplete_backend_replies() {
        for reply in [
            DownloadReply::WrongPath,
            DownloadReply::Missing,
            DownloadReply::Extra,
            DownloadReply::Reordered,
            DownloadReply::MissingBytes,
        ] {
            let root = tempfile::tempdir().unwrap();
            let backend = EngagementBackend::new(
                Arc::new(ScriptedUploadBackend {
                    inner: FilesystemBackend::new(root.path(), true),
                    reply: UploadReply::WrongPath,
                    download_reply: Some(reply),
                }),
                false,
            );
            let state = json!({"workspace_path": "/workspace/eng"});
            let mut cx = BackendCx::new(&state, None, None);
            let paths = [
                "/workspace/reports/a.txt".into(),
                "/workspace/reports/b.txt".into(),
            ];
            let results = backend.download_files(&mut cx, &paths).await;
            assert_eq!(results.len(), paths.len());
            assert!(results.iter().all(|result| result.error.is_some()));
            assert!(results.iter().all(|result| result.content.is_none()));
        }
    }

    #[tokio::test]
    async fn matched_transfer_errors_use_virtual_paths() {
        let root = tempfile::tempdir().unwrap();
        let backend = EngagementBackend::new(
            Arc::new(ScriptedUploadBackend {
                inner: FilesystemBackend::new(root.path(), true),
                reply: UploadReply::ErrorWithRealPath,
                download_reply: Some(DownloadReply::ErrorWithRealPath),
            }),
            false,
        );
        let state = json!({"workspace_path": "/workspace/eng"});
        let mut cx = BackendCx::new(&state, None, None);
        let virtual_path = "/workspace/reports/a.txt";
        let real_path = "/workspace/eng/reports/a.txt";
        let files = [(virtual_path.into(), b"data".to_vec())];

        let uploaded = backend.upload_files(&mut cx, &files).unwrap().await;
        assert_eq!(uploaded[0].path, virtual_path);
        assert_eq!(
            uploaded[0].error.as_deref(),
            Some("workspace backend file transfer failed")
        );
        assert!(!uploaded[0].error.as_ref().unwrap().contains(real_path));

        let downloaded = backend
            .download_files(&mut cx, &[virtual_path.into()])
            .await;
        assert_eq!(downloaded[0].path, virtual_path);
        assert_eq!(
            downloaded[0].error.as_deref(),
            Some("workspace backend file transfer failed")
        );
        assert!(!downloaded[0].error.as_ref().unwrap().contains(real_path));
        assert!(downloaded[0].content.is_none());
    }

    #[tokio::test]
    async fn transfer_errors_hide_arbitrary_backend_text_and_discard_content() {
        let root = tempfile::tempdir().unwrap();
        let backend = EngagementBackend::new(
            Arc::new(ScriptedUploadBackend {
                inner: FilesystemBackend::new(root.path(), true),
                reply: UploadReply::ErrorWithOtherRealPath,
                download_reply: Some(DownloadReply::ErrorWithOtherRealPath),
            }),
            false,
        );
        let state = json!({"workspace_path": "/workspace/eng"});
        let mut cx = BackendCx::new(&state, None, None);
        let paths: [String; 2] = [
            "/workspace/reports/a.txt".into(),
            "/workspace/reports/b.txt".into(),
        ];
        let expected = "workspace backend file transfer failed";

        let files = [
            (paths[0].clone(), b"a".to_vec()),
            (paths[1].clone(), b"b".to_vec()),
        ];
        let uploaded = backend.upload_files(&mut cx, &files).unwrap().await;
        assert_eq!(uploaded[0].path, paths[0]);
        assert_eq!(uploaded[0].error.as_deref(), Some(expected));
        assert_eq!(uploaded[1].error.as_deref(), Some(expected));

        let downloaded = backend.download_files(&mut cx, &paths).await;
        assert_eq!(downloaded[0].path, paths[0]);
        assert_eq!(downloaded[0].error.as_deref(), Some(expected));
        assert_eq!(downloaded[1].error.as_deref(), Some(expected));
        assert!(downloaded[0].content.is_none());
        assert!(downloaded[1].content.is_none());
    }

    #[tokio::test]
    async fn download_preserves_only_exact_missing_file_code() {
        let root = tempfile::tempdir().unwrap();
        let backend = EngagementBackend::new(
            Arc::new(ScriptedUploadBackend {
                inner: FilesystemBackend::new(root.path(), true),
                reply: UploadReply::WrongPath,
                download_reply: Some(DownloadReply::CanonicalMissing),
            }),
            false,
        );
        let state = json!({"workspace_path": "/workspace/eng"});
        let mut cx = BackendCx::new(&state, None, None);
        let paths: [String; 2] = [
            "/workspace/reports/a.txt".into(),
            "/workspace/reports/b.txt".into(),
        ];

        let downloaded = backend.download_files(&mut cx, &paths).await;
        assert_eq!(downloaded.len(), paths.len());
        assert_eq!(downloaded[0].path, paths[0]);
        assert_eq!(downloaded[0].error.as_deref(), Some("file_not_found"));
        assert!(downloaded[0].content.is_none());
        assert_eq!(downloaded[1].path, paths[1]);
        assert_eq!(
            downloaded[1].error.as_deref(),
            Some("workspace backend file transfer failed")
        );
        assert!(downloaded[1].content.is_none());
    }

    #[tokio::test]
    async fn binary_upload_stays_in_engagement_and_preserves_operator_files() {
        let root = tempfile::tempdir().unwrap();
        let roe = root.path().join("workspace/eng/plan/roe.json");
        std::fs::create_dir_all(roe.parent().unwrap()).unwrap();
        std::fs::write(&roe, b"approved").unwrap();
        let backend =
            EngagementBackend::new(Arc::new(FilesystemBackend::new(root.path(), true)), false);
        let state = json!({"workspace_path": "/workspace/eng"});
        let mut cx = BackendCx::new(&state, None, None);
        let files = vec![
            ("/workspace/reports/proof.bin".into(), vec![0, 255, 1]),
            ("/workspace/plan/roe.json".into(), b"changed".to_vec()),
        ];
        let rejected = backend.upload_files(&mut cx, &files).unwrap().await;
        assert!(
            rejected
                .iter()
                .all(|result| result.error.as_deref() == Some(LOCKED_ROE_ERROR))
        );
        assert_eq!(std::fs::read(&roe).unwrap(), b"approved");
        assert!(!root.path().join("workspace/eng/reports/proof.bin").exists());

        let approvals = [(
            "/workspace/approvals/decision.json".into(),
            b"forged".to_vec(),
        )];
        let rejected = backend.upload_files(&mut cx, &approvals).unwrap().await;
        assert_eq!(rejected[0].error.as_deref(), Some(LOCKED_APPROVALS_ERROR));

        let uploaded = backend.upload_files(&mut cx, &files[..1]).unwrap().await;
        assert_eq!(uploaded[0].path, "/workspace/reports/proof.bin");
        assert_eq!(uploaded[0].error, None);
        assert_eq!(
            std::fs::read(root.path().join("workspace/eng/reports/proof.bin")).unwrap(),
            vec![0, 255, 1]
        );
    }

    #[tokio::test]
    async fn simultaneous_runs_use_their_own_workspace_and_state_wins() {
        let root = tempfile::tempdir().unwrap();
        for (name, content) in [("first", "first run"), ("second", "second run")] {
            let dir = root.path().join("workspace").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("note.txt"), content).unwrap();
        }
        let backend =
            EngagementBackend::new(Arc::new(FilesystemBackend::new(root.path(), true)), false);
        let mut first = BackendCx::new(
            &json!({"workspace_path": "/workspace/first"}),
            None,
            Some(json!({"configurable": {"workspace_path": "/workspace/second"}})),
        );
        let mut second =
            BackendCx::new(&json!({"workspace_path": "/workspace/second"}), None, None);
        let (a, b) = tokio::join!(
            backend.read(&mut first, "/workspace/note.txt", 0, 2000),
            backend.read(&mut second, "/workspace/note.txt", 0, 2000)
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(a.content.as_deref(), Some("first run"));
        assert_eq!(b.content.as_deref(), Some("second run"));
        assert!(a.error.is_none() && b.error.is_none());

        let mut unbound = BackendCx::new(&json!({}), None, None);
        assert!(
            backend
                .read(&mut unbound, "/workspace/note.txt", 0, 2000)
                .await
                .unwrap()
                .error
                .as_deref()
                .unwrap()
                .contains("No engagement workspace")
        );
    }

    #[tokio::test]
    async fn resolver_selects_the_runs_backend_without_shared_mutation() {
        let first_root = tempfile::tempdir().unwrap();
        let second_root = tempfile::tempdir().unwrap();
        for (root, content) in [(&first_root, "sandbox A"), (&second_root, "sandbox B")] {
            let workspace = root.path().join("workspace");
            std::fs::create_dir_all(&workspace).unwrap();
            std::fs::write(workspace.join("note.txt"), content).unwrap();
        }
        let a: BackendRef = Arc::new(FilesystemBackend::new(first_root.path(), true));
        let b: BackendRef = Arc::new(FilesystemBackend::new(second_root.path(), true));
        let resolver: BackendResolver = Arc::new(move |cx| {
            let a = a.clone();
            let b = b.clone();
            Box::pin(async move {
                tokio::task::yield_now().await;
                match cx.state.get("sandbox_id").and_then(Value::as_str) {
                    Some("a") => Ok(a),
                    Some("b") => Ok(b),
                    _ => Err("No sandbox binding for this run".into()),
                }
            })
        });
        let backend = EngagementBackend::with_resolver(resolver, false, false);
        let mut first = BackendCx::new(
            &json!({"workspace_path": "/workspace", "sandbox_id": "a"}),
            None,
            None,
        );
        let mut second = BackendCx::new(
            &json!({"workspace_path": "/workspace", "sandbox_id": "b"}),
            None,
            None,
        );
        let (a_result, b_result) = tokio::join!(
            backend.read(&mut first, "/workspace/note.txt", 0, 2000),
            backend.read(&mut second, "/workspace/note.txt", 0, 2000)
        );
        let (a_result, b_result) = (a_result.unwrap(), b_result.unwrap());
        assert_eq!(a_result.content.as_deref(), Some("sandbox A"));
        assert_eq!(b_result.content.as_deref(), Some("sandbox B"));
        let mut missing = BackendCx::new(&json!({"workspace_path": "/workspace"}), None, None);
        assert_eq!(
            backend
                .read(&mut missing, "/workspace/note.txt", 0, 2000)
                .await
                .unwrap()
                .error
                .as_deref(),
            Some("No sandbox binding for this run")
        );
    }

    #[tokio::test]
    async fn plan_scope_preserves_roe_and_masks_paths() {
        let root = tempfile::tempdir().unwrap();
        let plan = root.path().join("workspace/test/plan");
        std::fs::create_dir_all(&plan).unwrap();
        std::fs::write(plan.join("roe.json"), "{}\n").unwrap();
        let backend =
            EngagementBackend::new(Arc::new(FilesystemBackend::new(root.path(), true)), true);
        let mut cx = BackendCx::new(&json!({"workspace_path": "/workspace/test"}), None, None);
        assert_eq!(
            backend
                .read(&mut cx, "/workspace/plan/roe.json", 0, 2000)
                .await
                .unwrap()
                .content
                .as_deref(),
            Some("{}\n")
        );
        assert!(
            backend
                .write(&mut cx, "/workspace/plan/roe.json", "changed")
                .await
                .error
                .unwrap()
                .contains("read-only")
        );
        assert!(
            backend
                .edit(&mut cx, "/workspace/plan/roe.json", "{}", "changed", false)
                .await
                .error
                .unwrap()
                .contains("read-only")
        );
        assert!(
            backend
                .read(&mut cx, "/workspace/private.txt", 0, 2000)
                .await
                .unwrap()
                .error
                .is_some()
        );
        let listing = backend.ls(&mut cx, "/workspace").await.unwrap();
        assert!(listing.error.is_none());
        assert!(
            listing
                .entries
                .unwrap()
                .iter()
                .any(|info| info.path == "/workspace/plan/roe.json")
        );
        assert!(
            backend
                .delete(&mut cx, "/workspace/plan/roe.json")
                .await
                .error
                .is_some()
        );
    }

    #[tokio::test]
    async fn agent_file_tools_cannot_change_operator_approval_records() {
        let root = tempfile::tempdir().expect("root");
        let approvals = root.path().join("workspace/test/approvals");
        std::fs::create_dir_all(&approvals).expect("approvals");
        std::fs::write(approvals.join("decisions.jsonl"), "operator decision\n").expect("decision");
        let backend =
            EngagementBackend::new(Arc::new(FilesystemBackend::new(root.path(), true)), false);
        let mut cx = BackendCx::new(&json!({"workspace_path": "/workspace/test"}), None, None);
        for name in ["requests.jsonl", "decisions.jsonl"] {
            let path = format!("/workspace/approvals/{name}");
            assert_eq!(
                backend
                    .write(&mut cx, &path, "agent content")
                    .await
                    .error
                    .as_deref(),
                Some(LOCKED_APPROVALS_ERROR)
            );
            assert_eq!(
                backend
                    .edit(&mut cx, &path, "operator", "agent", false)
                    .await
                    .error
                    .as_deref(),
                Some(LOCKED_APPROVALS_ERROR)
            );
        }
        assert_eq!(
            std::fs::read_to_string(approvals.join("decisions.jsonl")).expect("decision"),
            "operator decision\n"
        );
    }

    /// Confines transfers to `/workspace`, as the sandbox daemon does.
    #[derive(Default)]
    struct WorkspaceTransport(std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>);

    impl SandboxTransport for WorkspaceTransport {
        fn id(&self) -> String {
            "workspace-only".into()
        }

        fn execute<'a>(
            &'a self,
            _command: &'a str,
            _timeout: Option<i64>,
        ) -> Fut<'a, Result<ExecuteResponse, String>> {
            Box::pin(async {
                Ok(ExecuteResponse {
                    output: String::new(),
                    exit_code: Some(0),
                    truncated: false,
                })
            })
        }

        fn upload_files<'a>(
            &'a self,
            files: &'a [(String, Vec<u8>)],
        ) -> Fut<'a, Result<Vec<UploadResponse>, String>> {
            Box::pin(async move {
                Ok(files
                    .iter()
                    .map(|(path, content)| {
                        let confined = path.starts_with("/workspace/");
                        if confined {
                            self.0.lock().unwrap().insert(path.clone(), content.clone());
                        }
                        UploadResponse {
                            path: path.clone(),
                            error: (!confined).then(|| "invalid_path".into()),
                        }
                    })
                    .collect())
            })
        }

        fn download_files<'a>(
            &'a self,
            paths: &'a [String],
        ) -> Fut<'a, Result<Vec<DownloadResponse>, String>> {
            Box::pin(async move {
                Ok(paths
                    .iter()
                    .map(|path| {
                        let content = self.0.lock().unwrap().get(path).cloned();
                        DownloadResponse {
                            path: path.clone(),
                            error: content.is_none().then(|| "file_not_found".into()),
                            content,
                        }
                    })
                    .collect())
            })
        }
    }

    #[tokio::test]
    async fn large_edits_succeed_when_the_sandbox_only_accepts_workspace_uploads() {
        let transport = Arc::new(WorkspaceTransport::default());
        let real = "/workspace/eng/plan/opplan.json";
        let backend =
            EngagementBackend::new(Arc::new(SandboxBackend::new(transport.clone())), false);
        let state = json!({"workspace_path": "/workspace/eng"});
        let mut cx = BackendCx::new(&state, None, None);
        let seed = |content: &str| {
            transport
                .0
                .lock()
                .unwrap()
                .insert(real.into(), content.as_bytes().to_vec());
        };
        let stored = || String::from_utf8(transport.0.lock().unwrap()[real].clone()).unwrap();
        let old = "a".repeat(30_000);
        let new = "b".repeat(30_000);

        for (before, replace_all, after, occurrences) in [
            (format!("<{old}>"), false, format!("<{new}>"), 1),
            (format!("{old}|{old}"), true, format!("{new}|{new}"), 2),
        ] {
            seed(&before);
            let result = backend
                .edit(
                    &mut cx,
                    "/workspace/plan/opplan.json",
                    &old,
                    &new,
                    replace_all,
                )
                .await;
            assert_eq!(result.error, None);
            assert_eq!(result.path.as_deref(), Some("/workspace/plan/opplan.json"));
            assert_eq!(result.occurrences, Some(occurrences));
            assert_eq!(stored(), after);
        }

        seed(&format!("{old}\r\nend"));
        let result = backend
            .edit(
                &mut cx,
                "/workspace/plan/opplan.json",
                &format!("{old}\nend"),
                &format!("{new}\nend"),
                false,
            )
            .await;
        assert_eq!(result.error, None);
        assert_eq!(stored(), format!("{new}\r\nend"));

        for (before, expected) in [
            (format!("{old}|{old}"), "appears 2 times"),
            ("unrelated".into(), "String not found"),
        ] {
            seed(&before);
            let result = backend
                .edit(&mut cx, "/workspace/plan/opplan.json", &old, &new, false)
                .await;
            assert!(result.error.unwrap().contains(expected));
            assert_eq!(stored(), before);
        }
    }
}
