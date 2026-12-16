use quantum_agent_harness::backends::utils::{self, Files};
use quantum_agent_harness::backends::{BackendCx, GlobResult, GrepResult, LsResult, ReadResult};
use quantum_agent_harness::prelude::BackendRef;
use sha2::{Digest, Sha256};

use super::workspace_authority::{Authority, ReadyPublication, WorkspaceKey};
use crate::workspace::WorkspaceScope;

const PROTECTED_ERROR: &str = "Artifact path is absent from the ready manifest";

pub struct ManagedArtifactReader {
    ready: ReadyPublication,
    scope: WorkspaceScope,
    backend: BackendRef,
}

impl ManagedArtifactReader {
    pub async fn pin(
        authority: &Authority,
        key: &WorkspaceKey,
        scope: WorkspaceScope,
        backend: BackendRef,
    ) -> Result<Self, String> {
        if scope.root() != key.workspace_path() {
            return Err("Artifact reader workspace does not match authority key".into());
        }
        let ready = authority
            .read_ready(key)
            .await?
            .ok_or("Artifact workspace has no ready revision")?;
        Ok(Self {
            ready,
            scope,
            backend,
        })
    }

    pub fn revision(&self) -> i64 {
        self.ready.snapshot.revision
    }

    pub fn is_protected(&self, path: &str) -> Result<bool, String> {
        let relative = self.relative(path)?;
        Ok(protected(&relative) || mixed(&relative))
    }

    pub async fn read(
        &self,
        cx: &mut BackendCx,
        path: &str,
        offset: i64,
        limit: i64,
    ) -> Result<Option<ReadResult>, String> {
        let relative = self.relative(path)?;
        if !protected(&relative) && !mixed(&relative) {
            return Ok(None);
        }
        if mixed(&relative) {
            return Err(
                "Mixed artifact and ordinary workspace paths require a cutover overlay".into(),
            );
        }
        if relative == ".decepticon-artifact-views"
            || relative.starts_with(".decepticon-artifact-views/")
        {
            return Err(PROTECTED_ERROR.into());
        }
        let digest = self
            .ready
            .manifest
            .views()
            .iter()
            .find(|view| view.relative_path == relative)
            .ok_or(PROTECTED_ERROR)?;
        let content = self
            .verified(cx, &digest.relative_path, &digest.sha256)
            .await?;
        let text = String::from_utf8(content)
            .map_err(|_| "Artifact view is not UTF-8 text".to_string())?;
        Ok(Some(utils::slice_read_response(
            &utils::create_file_data(&text),
            offset,
            limit,
        )))
    }

    pub async fn ls(&self, cx: &mut BackendCx, path: &str) -> Result<Option<LsResult>, String> {
        let relative = self.relative(path)?;
        if !protected(&relative) && !mixed(&relative) {
            return Ok(None);
        }
        if mixed(&relative) {
            return Err(
                "Mixed artifact and ordinary workspace paths require a cutover overlay".into(),
            );
        }
        self.require_manifest_scope(&relative)?;
        let files = self.verified_files(cx, &relative).await?;
        let path = self.virtual_path(path)?;
        Ok(Some(LsResult {
            entries: Some(utils::ls(&files, &path)),
            ..Default::default()
        }))
    }

    pub async fn glob(
        &self,
        cx: &mut BackendCx,
        pattern: &str,
        path: &str,
    ) -> Result<Option<GlobResult>, String> {
        let relative = self.relative(path)?;
        if !protected(&relative) && !mixed(&relative) {
            return Ok(None);
        }
        if mixed(&relative) {
            return Err(
                "Mixed artifact and ordinary workspace paths require a cutover overlay".into(),
            );
        }
        self.require_manifest_scope(&relative)?;
        let files = self.verified_files(cx, &relative).await?;
        let path = self.virtual_path(path)?;
        let matches = utils::glob(&files, pattern, Some(&path))?;
        Ok(Some(GlobResult {
            matches,
            ..Default::default()
        }))
    }

    pub async fn grep(
        &self,
        cx: &mut BackendCx,
        pattern: &str,
        path: &str,
        glob: Option<&str>,
        max_count: Option<usize>,
    ) -> Result<Option<GrepResult>, String> {
        let relative = self.relative(path)?;
        if !protected(&relative) && !mixed(&relative) {
            return Ok(None);
        }
        if mixed(&relative) {
            return Err(
                "Mixed artifact and ordinary workspace paths require a cutover overlay".into(),
            );
        }
        self.require_manifest_scope(&relative)?;
        let files = self.verified_files(cx, &relative).await?;
        let path = self.virtual_path(path)?;
        Ok(Some(utils::grep(
            &files,
            pattern,
            Some(&path),
            glob,
            max_count,
        )))
    }

    fn relative(&self, path: &str) -> Result<String, String> {
        let virtual_path = self.virtual_path(path)?;
        Ok(virtual_path
            .strip_prefix("/workspace/")
            .unwrap_or("")
            .to_string())
    }

    fn virtual_path(&self, path: &str) -> Result<String, String> {
        let real = self.scope.real(Some(path))?;
        self.scope
            .virtual_path(&real)
            .ok_or("Invalid artifact path".into())
    }

    fn require_manifest_scope(&self, relative: &str) -> Result<(), String> {
        if self.ready.manifest.views().iter().any(|view| {
            view.relative_path == relative
                || view.relative_path.starts_with(&format!("{relative}/"))
        }) {
            Ok(())
        } else {
            Err(PROTECTED_ERROR.into())
        }
    }

    async fn verified_files(&self, cx: &mut BackendCx, scope: &str) -> Result<Files, String> {
        let mut files = Files::new();
        let prefix = format!("{scope}/");
        for view in self.ready.manifest.views() {
            if view.relative_path != scope && !view.relative_path.starts_with(&prefix) {
                continue;
            }
            let content = self.verified(cx, &view.relative_path, &view.sha256).await?;
            let text = String::from_utf8(content)
                .map_err(|_| "Artifact view is not UTF-8 text".to_string())?;
            files.insert(
                format!("/workspace/{}", view.relative_path),
                utils::create_file_data(&text),
            );
        }
        Ok(files)
    }

    async fn verified(
        &self,
        cx: &mut BackendCx,
        relative: &str,
        expected: &str,
    ) -> Result<Vec<u8>, String> {
        let path = format!(
            "{}/.decepticon-artifact-views/{:020}/{relative}",
            self.scope.root(),
            self.revision()
        );
        let result = self
            .backend
            .download_files(cx, std::slice::from_ref(&path))
            .await;
        let [response] = result.as_slice() else {
            return Err("Artifact view download returned an invalid response count".into());
        };
        if response.path != path || response.error.is_some() {
            return Err("Artifact view is missing or inaccessible".into());
        }
        let content = response
            .content
            .as_ref()
            .ok_or("Artifact view is missing or inaccessible")?;
        let actual = format!("{:x}", Sha256::digest(content));
        if !actual.eq_ignore_ascii_case(expected) {
            return Err("Artifact view hash does not match the ready manifest".into());
        }
        Ok(content.clone())
    }
}

fn protected(relative: &str) -> bool {
    relative == "findings"
        || relative.starts_with("findings/")
        || relative == "plan/artifacts"
        || relative.starts_with("plan/artifacts/")
        || relative == "plan/hypotheses"
        || relative.starts_with("plan/hypotheses/")
        || relative == "plan/attack-plans"
        || relative.starts_with("plan/attack-plans/")
        || relative == "plan/artifact-registry.json"
        || relative.starts_with("plan/artifact-registry.json/")
        || relative == "report/security-assessment-report.md"
        || relative.starts_with("report/security-assessment-report.md/")
        || relative == ".decepticon-artifact-views"
        || relative.starts_with(".decepticon-artifact-views/")
}

fn mixed(relative: &str) -> bool {
    relative.is_empty() || relative == "plan" || relative == "report"
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use quantum_agent_harness::backends::BackendCx;
    use quantum_agent_harness::prelude::StateBackend;
    use serde_json::{Map, json};

    use super::*;
    use crate::artifact::ArtifactRegistry;
    use crate::artifact::workspace_authority::{Snapshot, ViewDigest, ViewManifest};

    fn fixture(content: Option<&str>) -> (ManagedArtifactReader, BackendCx) {
        let relative = "findings/information-log.md";
        let digest = format!("{:x}", Sha256::digest(b"verified finding\n"));
        let ready = ReadyPublication {
            snapshot: Snapshot {
                revision: 7,
                registry: ArtifactRegistry::default(),
            },
            manifest: ViewManifest::new(vec![ViewDigest {
                relative_path: relative.into(),
                sha256: digest,
            }])
            .unwrap(),
        };
        let mut files = Map::new();
        if let Some(content) = content {
            files.insert(
                format!(
                    "/workspace/eng/.decepticon-artifact-views/{:020}/{relative}",
                    7
                ),
                utils::create_file_data(content),
            );
        }
        let cx = BackendCx::new(&json!({"files": files}), None, None);
        (
            ManagedArtifactReader {
                ready,
                scope: WorkspaceScope::new(Some("/workspace/eng"), false).unwrap(),
                backend: Arc::new(StateBackend),
            },
            cx,
        )
    }

    #[tokio::test]
    async fn reads_pinned_verified_content_and_lists_only_manifest_paths() {
        let (reader, mut cx) = fixture(Some("verified finding\n"));
        cx.files.insert(
            "/workspace/eng/findings/unregistered.md".into(),
            utils::create_file_data("unregistered"),
        );
        let read = reader
            .read(&mut cx, "/workspace/findings/information-log.md", 0, 10)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(read.content.as_deref(), Some("verified finding\n"));
        assert_eq!(reader.revision(), 7);
        let listed = reader
            .ls(&mut cx, "/workspace/findings")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(listed.entries.unwrap().len(), 1);
        let globbed = reader
            .glob(&mut cx, "*.md", "/workspace/findings")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(globbed.matches.len(), 1);
        let searched = reader
            .grep(&mut cx, "verified", "/workspace/findings", None, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(searched.matches.len(), 1);
    }

    #[tokio::test]
    async fn missing_or_altered_ready_file_fails_every_protected_operation() {
        for content in [None, Some("tampered finding\n")] {
            let (reader, mut cx) = fixture(content);
            assert!(
                reader
                    .read(&mut cx, "/workspace/findings/information-log.md", 0, 10)
                    .await
                    .is_err()
            );
            assert!(reader.ls(&mut cx, "/workspace/findings").await.is_err());
            assert!(
                reader
                    .glob(&mut cx, "*.md", "/workspace/findings")
                    .await
                    .is_err()
            );
            assert!(
                reader
                    .grep(&mut cx, "finding", "/workspace/findings", None, None)
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn unregistered_artifact_snapshot_and_internal_paths_are_denied() {
        let (reader, mut cx) = fixture(Some("verified finding\n"));
        assert!(
            reader
                .read(
                    &mut cx,
                    "/workspace/plan/artifacts/unregistered/1.json",
                    0,
                    10
                )
                .await
                .is_err()
        );
        assert!(reader
            .read(
                &mut cx,
                "/workspace/.decepticon-artifact-views/00000000000000000007/findings/information-log.md",
                0,
                10
            )
            .await
            .is_err());
        assert!(reader.ls(&mut cx, "/workspace/plan").await.is_err());
        assert!(reader.is_protected("/workspace").unwrap());
        assert!(!reader.is_protected("/workspace/plan/opplan.json").unwrap());
    }
}
