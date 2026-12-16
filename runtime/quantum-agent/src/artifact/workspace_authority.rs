//! Workspace-wide artifact authority for an explicitly inventoried migration.

use super::ArtifactRegistry;
use crate::sandbox::client::{ImmutablePublishStatus, SandboxDaemonClient};
use crate::workspace::WorkspaceScope;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_postgres::{Client, NoTls};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceKey {
    installation_id: String,
    engagement_id: String,
    workspace_path: String,
}

impl WorkspaceKey {
    pub fn new(
        installation_id: &str,
        engagement_id: &str,
        workspace_path: &str,
    ) -> Result<Self, String> {
        fn identity(value: &str) -> Result<String, String> {
            let value = value.trim();
            if value.is_empty() || value.len() > 128 || value.chars().any(char::is_control) {
                return Err("Missing or invalid artifact workspace identity".into());
            }
            Ok(value.into())
        }
        let path = WorkspaceScope::new(Some(workspace_path), false).map_err(str::to_owned)?;
        if path.root() == "/workspace" {
            return Err("Shared workspace root cannot own an artifact registry".into());
        }
        Ok(Self {
            installation_id: identity(installation_id)?,
            engagement_id: identity(engagement_id)?,
            workspace_path: path.root().into(),
        })
    }

    pub fn workspace_path(&self) -> &str {
        &self.workspace_path
    }
}

#[derive(Clone, Debug)]
pub struct LegacyCandidate {
    pub source: String,
    pub registry: ArtifactRegistry,
}

#[derive(Clone, Debug)]
pub struct Inventory {
    sources: Vec<String>,
    registry: ArtifactRegistry,
}

impl Inventory {
    pub fn sources(&self) -> &[String] {
        &self.sources
    }

    pub fn reconcile(candidates: Vec<LegacyCandidate>) -> Result<Self, String> {
        let mut iter = candidates.into_iter();
        let first = iter
            .next()
            .ok_or("No legacy artifact candidates were inventoried")?;
        first.registry.validate().map_err(|err| err.to_string())?;
        let mut sources = vec![source_name(&first.source)?];
        for candidate in iter {
            candidate
                .registry
                .validate()
                .map_err(|err| err.to_string())?;
            let source = source_name(&candidate.source)?;
            if sources.contains(&source) {
                return Err(format!("Duplicate artifact inventory source: {source}"));
            }
            if candidate.registry != first.registry {
                return Err(format!(
                    "Divergent artifact histories: {} and {source}; manual reconciliation required",
                    sources[0]
                ));
            }
            sources.push(source);
        }
        sources.sort();
        Ok(Self {
            sources,
            registry: first.registry,
        })
    }
}

fn source_name(source: &str) -> Result<String, String> {
    let source = source.trim();
    if source.is_empty() || source.len() > 256 || source.chars().any(char::is_control) {
        return Err("Invalid artifact inventory source".into());
    }
    Ok(source.into())
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub revision: i64,
    pub registry: ArtifactRegistry,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct ViewDigest {
    pub relative_path: String,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewManifest {
    views: Vec<ViewDigest>,
    digest: String,
}

impl ViewManifest {
    pub fn new(mut views: Vec<ViewDigest>) -> Result<Self, String> {
        if views.is_empty() {
            return Err("Artifact view manifest must contain a view".into());
        }
        views.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
        for (index, view) in views.iter().enumerate() {
            if !managed_view_path(&view.relative_path)
                || view.sha256.len() != 64
                || !view.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
                || index > 0 && views[index - 1].relative_path == view.relative_path
            {
                return Err("Invalid artifact view manifest".into());
            }
        }
        let raw = serde_json::to_string(&views).map_err(|error| error.to_string())?;
        Ok(Self {
            views,
            digest: format!("{:x}", Sha256::digest(raw.as_bytes())),
        })
    }

    pub fn views(&self) -> &[ViewDigest] {
        &self.views
    }
    pub fn digest(&self) -> &str {
        &self.digest
    }
    fn raw(&self) -> Result<String, String> {
        serde_json::to_string(&self.views).map_err(|error| error.to_string())
    }
}

fn managed_view_path(path: &str) -> bool {
    if path.len() > 512
        || path.starts_with('/')
        || path.split('/').any(|part| {
            part.is_empty()
                || part.len() > 128
                || part == "."
                || part == ".."
                || !part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
        })
    {
        return false;
    }
    let parts: Vec<_> = path.split('/').collect();
    match parts.as_slice() {
        ["plan", "artifact-registry.json"] | ["report", "security-assessment-report.md"] => true,
        ["findings", name] => name.ends_with(".md") && *name != ".md",
        ["findings", "attack-paths", name]
        | ["plan", "hypotheses", name]
        | ["plan", "attack-plans", name] => name.ends_with(".md") && *name != ".md",
        ["plan", "artifacts", document_uuid, revision] => {
            uuid::Uuid::parse_str(document_uuid).is_ok()
                && revision.len() == 11
                && revision.ends_with(".json")
                && revision[..6].bytes().all(|byte| byte.is_ascii_digit())
        }
        _ => false,
    }
}

#[derive(Clone, Debug)]
pub enum BeginPublication {
    Pending(Box<Snapshot>),
    AlreadyReady(i64),
}

#[derive(Clone, Debug)]
pub struct ReadyPublication {
    pub snapshot: Snapshot,
    pub manifest: ViewManifest,
}

#[derive(Clone, Debug)]
pub struct PendingPublication {
    pub snapshot: Snapshot,
    pub manifest: ViewManifest,
    pub operation_key: String,
}

#[derive(Clone, Debug)]
pub struct PreparedView {
    pub relative_path: String,
    pub content: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct PreparedViews {
    views: Vec<PreparedView>,
    manifest: ViewManifest,
}

impl PreparedViews {
    pub fn new(views: Vec<PreparedView>) -> Result<Self, String> {
        if views
            .iter()
            .any(|view| view.content.len() > 5 * 1024 * 1024)
        {
            return Err("Artifact view exceeds per-file publication size limit".into());
        }
        let hashes = views
            .iter()
            .map(|view| ViewDigest {
                relative_path: view.relative_path.clone(),
                sha256: format!("{:x}", Sha256::digest(&view.content)),
            })
            .collect();
        let manifest = ViewManifest::new(hashes)?;
        Ok(Self { views, manifest })
    }

    pub fn manifest(&self) -> &ViewManifest {
        &self.manifest
    }

    pub fn views(&self) -> &[PreparedView] {
        &self.views
    }

    pub async fn publish_immutable(
        &self,
        client: &SandboxDaemonClient,
        key: &WorkspaceKey,
        revision: i64,
    ) -> Result<(), String> {
        if revision < 1 {
            return Err("Invalid artifact publication revision".into());
        }
        for view in &self.views {
            let path = format!(
                "{}/.decepticon-artifact-views/{revision:020}/{}",
                key.workspace_path, view.relative_path
            );
            match client.put_immutable(&path, &view.content).await? {
                ImmutablePublishStatus::Created | ImmutablePublishStatus::AlreadyIdentical => {}
                status => {
                    return Err(format!(
                        "Immutable artifact view publication failed: {status:?}"
                    ));
                }
            }
            let downloaded = client.download_files(std::slice::from_ref(&path)).await?;
            if downloaded.len() != 1
                || downloaded[0].path != path
                || downloaded[0].content.as_deref() != Some(view.content.as_slice())
                || downloaded[0].error.is_some()
            {
                return Err("Immutable artifact view verification failed".into());
            }
        }
        Ok(())
    }
}

pub struct Authority {
    client: Client,
}

impl Authority {
    pub async fn connect(database_uri: &str) -> Result<Self, String> {
        if database_uri.trim().is_empty() {
            return Err("Durable PostgreSQL artifact authority is not configured".into());
        }
        let (client, connection) = tokio_postgres::connect(database_uri, NoTls)
            .await
            .map_err(|error| format!("Artifact authority connection failed: {error}"))?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok(Self { client })
    }

    pub async fn install_schema(&self) -> Result<(), String> {
        self.client
            .batch_execute(include_str!("workspace_authority.sql"))
            .await
            .map_err(|error| format!("Artifact authority schema failed: {error}"))
    }

    pub async fn read(&self, key: &WorkspaceKey) -> Result<Option<Snapshot>, String> {
        let row = self.client.query_opt(
            "SELECT revision, registry FROM decepticon_artifact_workspace WHERE installation_id=$1 AND engagement_id=$2 AND workspace_path=$3",
            &[&key.installation_id, &key.engagement_id, &key.workspace_path],
        ).await.map_err(db_error)?;
        row.map(|row| decode(row.get(0), row.get(1))).transpose()
    }

    pub async fn import(
        &mut self,
        key: &WorkspaceKey,
        inventory: &Inventory,
    ) -> Result<Snapshot, String> {
        inventory
            .registry
            .validate()
            .map_err(|error| error.to_string())?;
        if inventory.sources.is_empty() {
            return Err("No artifact migration inventory sources".into());
        }
        let registry =
            serde_json::to_string(&inventory.registry).map_err(|error| error.to_string())?;
        let sources =
            serde_json::to_string(&inventory.sources).map_err(|error| error.to_string())?;
        let tx = self.client.transaction().await.map_err(db_error)?;
        tx.execute(
            "INSERT INTO decepticon_artifact_workspace (installation_id, engagement_id, workspace_path, revision, registry, migration_sources) VALUES ($1,$2,$3,1,$4,$5) ON CONFLICT DO NOTHING",
            &[&key.installation_id, &key.engagement_id, &key.workspace_path, &registry, &sources],
        ).await.map_err(db_error)?;
        let row = tx.query_one(
            "SELECT revision, registry, migration_sources FROM decepticon_artifact_workspace WHERE installation_id=$1 AND engagement_id=$2 AND workspace_path=$3 FOR UPDATE",
            &[&key.installation_id, &key.engagement_id, &key.workspace_path],
        ).await.map_err(db_error)?;
        let existing = decode(row.get(0), row.get(1))?;
        if existing.registry != inventory.registry {
            return Err("Durable artifact registry conflicts with migration inventory".into());
        }
        let existing_sources: String = row.get(2);
        if existing_sources != sources {
            return Err(
                "Durable artifact inventory source list conflicts with migration inventory".into(),
            );
        }
        tx.commit().await.map_err(db_error)?;
        Ok(existing)
    }

    pub async fn begin_publication(
        &mut self,
        key: &WorkspaceKey,
        expected_revision: i64,
        operation_key: &str,
        registry: &ArtifactRegistry,
        manifest: &ViewManifest,
    ) -> Result<BeginPublication, String> {
        if operation_key.trim().is_empty() || operation_key.len() > 256 {
            return Err("Invalid artifact operation key".into());
        }
        registry.validate().map_err(|error| error.to_string())?;
        let value = serde_json::to_string(registry).map_err(|error| error.to_string())?;
        let manifest_raw = manifest.raw()?;
        let payload = serde_json::to_string(&(registry, manifest.views()))
            .map_err(|error| error.to_string())?;
        let digest = format!("{:x}", Sha256::digest(payload.as_bytes()));
        let tx = self.client.transaction().await.map_err(db_error)?;
        let row = tx.query_opt(
            "SELECT revision, registry FROM decepticon_artifact_workspace WHERE installation_id=$1 AND engagement_id=$2 AND workspace_path=$3 FOR UPDATE",
            &[&key.installation_id, &key.engagement_id, &key.workspace_path],
        ).await.map_err(db_error)?.ok_or("Artifact workspace has not been inventoried and imported")?;
        let current = decode(row.get(0), row.get(1))?;
        if let Some(prior) = tx.query_opt(
            "SELECT payload_sha256, revision FROM decepticon_artifact_operation WHERE installation_id=$1 AND engagement_id=$2 AND workspace_path=$3 AND operation_key=$4",
            &[&key.installation_id, &key.engagement_id, &key.workspace_path, &operation_key],
        ).await.map_err(db_error)? {
            let old_digest: String = prior.get(0);
            if old_digest != digest {
                return Err("Artifact operation key reused with different payload".into());
            }
            let prior_revision: i64 = prior.get(1);
            if prior_revision != current.revision {
                return Err("Artifact operation replay was superseded by a newer head".into());
            }
            let publication = tx.query_one(
                "SELECT status, manifest_sha256 FROM decepticon_artifact_publication WHERE installation_id=$1 AND engagement_id=$2 AND workspace_path=$3 AND revision=$4",
                &[&key.installation_id, &key.engagement_id, &key.workspace_path, &prior_revision],
            ).await.map_err(db_error)?;
            let stored_digest: String = publication.get(1);
            if stored_digest != manifest.digest() {
                return Err("Artifact operation replay has a different manifest".into());
            }
            let status: String = publication.get(0);
            tx.commit().await.map_err(db_error)?;
            return match status.as_str() {
                "pending" => Ok(BeginPublication::Pending(Box::new(current))),
                "ready" => Ok(BeginPublication::AlreadyReady(prior_revision)),
                _ => Err("Invalid artifact publication status".into()),
            };
        }
        if current.revision != expected_revision {
            return Err(format!(
                "Artifact revision conflict: expected {expected_revision}, current {}",
                current.revision
            ));
        }
        let pending = tx.query_opt(
            "SELECT revision FROM decepticon_artifact_publication WHERE installation_id=$1 AND engagement_id=$2 AND workspace_path=$3 AND status='pending'",
            &[&key.installation_id, &key.engagement_id, &key.workspace_path],
        ).await.map_err(db_error)?;
        if pending.is_some() {
            return Err(
                "Artifact publication pending; finish or recover it before another mutation".into(),
            );
        }
        let next = current
            .revision
            .checked_add(1)
            .ok_or("Artifact revision exhausted")?;
        tx.execute(
            "UPDATE decepticon_artifact_workspace SET revision=$4, registry=$5 WHERE installation_id=$1 AND engagement_id=$2 AND workspace_path=$3",
            &[&key.installation_id, &key.engagement_id, &key.workspace_path, &next, &value],
        ).await.map_err(db_error)?;
        tx.execute(
            "INSERT INTO decepticon_artifact_operation (installation_id, engagement_id, workspace_path, operation_key, payload_sha256, revision, registry) VALUES ($1,$2,$3,$4,$5,$6,$7)",
            &[&key.installation_id, &key.engagement_id, &key.workspace_path, &operation_key, &digest, &next, &value],
        ).await.map_err(db_error)?;
        tx.execute(
            "INSERT INTO decepticon_artifact_publication (installation_id, engagement_id, workspace_path, revision, registry, manifest, manifest_sha256, status) VALUES ($1,$2,$3,$4,$5,$6,$7,'pending')",
            &[&key.installation_id, &key.engagement_id, &key.workspace_path, &next, &value, &manifest_raw, &manifest.digest],
        ).await.map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
        Ok(BeginPublication::Pending(Box::new(Snapshot {
            revision: next,
            registry: registry.clone(),
        })))
    }

    pub async fn publish_and_mark_ready(
        &mut self,
        key: &WorkspaceKey,
        revision: i64,
        views: &PreparedViews,
        client: &SandboxDaemonClient,
    ) -> Result<(), String> {
        views.publish_immutable(client, key, revision).await?;
        self.mark_ready(key, revision, views.manifest().digest())
            .await
    }

    async fn mark_ready(
        &mut self,
        key: &WorkspaceKey,
        revision: i64,
        manifest_sha256: &str,
    ) -> Result<(), String> {
        let tx = self.client.transaction().await.map_err(db_error)?;
        let row = tx.query_opt(
            "SELECT revision, ready_revision FROM decepticon_artifact_workspace WHERE installation_id=$1 AND engagement_id=$2 AND workspace_path=$3 FOR UPDATE",
            &[&key.installation_id, &key.engagement_id, &key.workspace_path],
        ).await.map_err(db_error)?.ok_or("Artifact workspace has not been inventoried and imported")?;
        let head: i64 = row.get(0);
        let ready: i64 = row.get(1);
        if revision != head || revision < ready {
            return Err("Stale artifact publication cannot advance ready revision".into());
        }
        let publication = tx.query_opt(
            "SELECT manifest_sha256, status FROM decepticon_artifact_publication WHERE installation_id=$1 AND engagement_id=$2 AND workspace_path=$3 AND revision=$4",
            &[&key.installation_id, &key.engagement_id, &key.workspace_path, &revision],
        ).await.map_err(db_error)?.ok_or("Artifact publication intent is missing")?;
        let stored_digest: String = publication.get(0);
        if stored_digest != manifest_sha256 {
            return Err("Artifact publication manifest digest mismatch".into());
        }
        let status: String = publication.get(1);
        if status == "ready" && ready == revision {
            tx.commit().await.map_err(db_error)?;
            return Ok(());
        }
        if status != "pending" || ready >= revision {
            return Err("Artifact publication is not pending".into());
        }
        tx.execute(
            "UPDATE decepticon_artifact_publication SET status='ready' WHERE installation_id=$1 AND engagement_id=$2 AND workspace_path=$3 AND revision=$4",
            &[&key.installation_id, &key.engagement_id, &key.workspace_path, &revision],
        ).await.map_err(db_error)?;
        tx.execute(
            "UPDATE decepticon_artifact_workspace SET ready_revision=$4 WHERE installation_id=$1 AND engagement_id=$2 AND workspace_path=$3",
            &[&key.installation_id, &key.engagement_id, &key.workspace_path, &revision],
        ).await.map_err(db_error)?;
        tx.commit().await.map_err(db_error)
    }

    pub async fn read_ready(&self, key: &WorkspaceKey) -> Result<Option<ReadyPublication>, String> {
        let row = self.client.query_opt(
            "SELECT ready_revision FROM decepticon_artifact_workspace WHERE installation_id=$1 AND engagement_id=$2 AND workspace_path=$3",
            &[&key.installation_id, &key.engagement_id, &key.workspace_path],
        ).await.map_err(db_error)?.ok_or("Artifact workspace has not been inventoried and imported")?;
        let revision: i64 = row.get(0);
        if revision == 0 {
            return Ok(None);
        }
        let row = self.client.query_one(
            "SELECT registry, manifest, manifest_sha256, status FROM decepticon_artifact_publication WHERE installation_id=$1 AND engagement_id=$2 AND workspace_path=$3 AND revision=$4",
            &[&key.installation_id, &key.engagement_id, &key.workspace_path, &revision],
        ).await.map_err(db_error)?;
        let status: String = row.get(3);
        if status != "ready" {
            return Err("Ready artifact publication record is invalid".into());
        }
        let raw: String = row.get(1);
        let views: Vec<ViewDigest> =
            serde_json::from_str(&raw).map_err(|error| error.to_string())?;
        let manifest = ViewManifest::new(views)?;
        let digest: String = row.get(2);
        if manifest.digest != digest {
            return Err("Ready artifact publication digest mismatch".into());
        }
        Ok(Some(ReadyPublication {
            snapshot: decode(revision, row.get(0))?,
            manifest,
        }))
    }

    pub async fn read_pending(
        &self,
        key: &WorkspaceKey,
    ) -> Result<Option<PendingPublication>, String> {
        let row = self.client.query_opt(
            "SELECT p.revision, p.registry, p.manifest, p.manifest_sha256, o.operation_key
             FROM decepticon_artifact_publication p
             JOIN decepticon_artifact_workspace w USING (installation_id, engagement_id, workspace_path)
             JOIN decepticon_artifact_operation o ON o.installation_id=p.installation_id
               AND o.engagement_id=p.engagement_id AND o.workspace_path=p.workspace_path AND o.revision=p.revision
             WHERE p.installation_id=$1 AND p.engagement_id=$2 AND p.workspace_path=$3
               AND p.status='pending' AND p.revision=w.revision",
            &[&key.installation_id, &key.engagement_id, &key.workspace_path],
        ).await.map_err(db_error)?;
        row.map(|row| {
            let revision: i64 = row.get(0);
            let raw: String = row.get(2);
            let views = serde_json::from_str(&raw)
                .map_err(|error| format!("Invalid pending artifact manifest: {error}"))?;
            let manifest = ViewManifest::new(views)?;
            let digest: String = row.get(3);
            if manifest.digest != digest {
                return Err("Pending artifact publication digest mismatch".into());
            }
            Ok(PendingPublication {
                snapshot: decode(revision, row.get(1))?,
                manifest,
                operation_key: row.get(4),
            })
        })
        .transpose()
    }
}

fn decode(revision: i64, value: String) -> Result<Snapshot, String> {
    if revision <= 0 {
        return Err("Invalid durable artifact revision".into());
    }
    let registry: ArtifactRegistry =
        serde_json::from_str(&value).map_err(|error| error.to_string())?;
    registry.validate().map_err(|error| error.to_string())?;
    Ok(Snapshot { revision, registry })
}

fn db_error(error: tokio_postgres::Error) -> String {
    format!("Artifact authority database failure: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::client::SessionRequest;
    use quantum_agent_harness::backends::Fut;
    use serde_json::{Value, json};
    use std::sync::Arc;

    struct EchoViews {
        corrupt: bool,
    }

    impl SessionRequest for EchoViews {
        fn request<'a>(
            &'a self,
            path: &'a str,
            body: Value,
            _timeout: f64,
        ) -> Fut<'a, Result<Value, String>> {
            Box::pin(async move {
                let requested = if path == "/put_immutable" {
                    body["path"].as_str().unwrap()
                } else {
                    body["paths"][0].as_str().unwrap()
                };
                match path {
                    "/put_immutable" => Ok(json!({"path":requested,"status":"created"})),
                    "/download_files" => Ok(
                        json!({"files":[{"path":requested,"data_b64":if self.corrupt {"YmFk"} else {"dmlldw=="}}]}),
                    ),
                    _ => Err("unexpected route".into()),
                }
            })
        }
    }

    fn registry() -> ArtifactRegistry {
        let fixture: Value =
            serde_json::from_str(include_str!("../../fixtures/artifact_registry_cases.json"))
                .unwrap();
        serde_json::from_value(fixture["created_registry"].clone()).unwrap()
    }

    #[test]
    fn workspace_identity_ignores_thread_and_normalizes_path() {
        let first = WorkspaceKey::new("install-a", "eng-a", "/workspace/eng-a/").unwrap();
        let same = WorkspaceKey::new("install-a", "eng-a", "/workspace/eng-a").unwrap();
        assert_eq!(first, same);
        assert_ne!(
            first,
            WorkspaceKey::new("install-b", "eng-a", "/workspace/eng-a").unwrap()
        );
        assert_ne!(
            first,
            WorkspaceKey::new("install-a", "eng-b", "/workspace/eng-a").unwrap()
        );
        assert!(WorkspaceKey::new("install-a", "eng-a", "/workspace").is_err());
        assert!(WorkspaceKey::new("install-a", "eng-a", "/workspace/../other").is_err());
        assert!(WorkspaceKey::new("", "eng-a", "/workspace/eng-a").is_err());
    }

    #[test]
    fn inventory_requires_identical_histories_and_unique_sources() {
        let base = registry();
        let candidate = |source: &str, registry| LegacyCandidate {
            source: source.into(),
            registry,
        };
        let inventory = Inventory::reconcile(vec![
            candidate("checkpoint:thread-a", base.clone()),
            candidate("checkpoint:thread-b", base.clone()),
            candidate("file:registry", base.clone()),
        ])
        .unwrap();
        assert_eq!(inventory.sources().len(), 3);
        assert!(Inventory::reconcile(vec![]).is_err());
        assert!(
            Inventory::reconcile(vec![
                candidate("checkpoint:thread-a", base.clone()),
                candidate("checkpoint:thread-a", base.clone()),
            ])
            .is_err()
        );
        let mut divergent = base.clone();
        divergent.materialized = !divergent.materialized;
        assert!(
            Inventory::reconcile(vec![
                candidate("checkpoint:thread-a", base),
                candidate("checkpoint:thread-b", divergent),
            ])
            .unwrap_err()
            .contains("Divergent")
        );
    }

    #[test]
    fn prepared_views_reject_unmanaged_paths_and_duplicate_views() {
        let view = |path: &str| PreparedView {
            relative_path: path.into(),
            content: b"view".to_vec(),
        };
        assert!(PreparedViews::new(vec![view("plan/roe.json")]).is_err());
        assert!(PreparedViews::new(vec![view("../findings/a.md")]).is_err());
        assert!(PreparedViews::new(vec![view("findings/line\nbreak.md")]).is_err());
        assert!(
            PreparedViews::new(vec![view(&format!("findings/{}.md", "a".repeat(129)))]).is_err()
        );
        assert!(PreparedViews::new(vec![view("findings/a.md"), view("findings/a.md")]).is_err());
        let prepared = PreparedViews::new(vec![
            view("plan/artifact-registry.json"),
            view("findings/a.md"),
        ])
        .unwrap();
        assert_eq!(prepared.manifest().views().len(), 2);
        let many = (0..129)
            .map(|index| view(&format!("findings/{index}.md")))
            .collect();
        assert_eq!(
            PreparedViews::new(many).unwrap().manifest().views().len(),
            129
        );
        assert!(
            PreparedViews::new(vec![view(
                "plan/artifacts/123e4567-e89b-12d3-a456-426614174000/000001.json"
            )])
            .is_ok()
        );
        assert!(
            ViewManifest::new(vec![ViewDigest {
                relative_path: "findings/a.md".into(),
                sha256: "wrong".into()
            }])
            .is_err()
        );
    }

    #[tokio::test]
    async fn immutable_view_adapter_verifies_downloaded_bytes() {
        let key = WorkspaceKey::new("install", "eng", "/workspace/eng").unwrap();
        let views = PreparedViews::new(vec![PreparedView {
            relative_path: "findings/a.md".into(),
            content: b"view".to_vec(),
        }])
        .unwrap();
        let good =
            SandboxDaemonClient::with_request_transport(Arc::new(EchoViews { corrupt: false }));
        views.publish_immutable(&good, &key, 2).await.unwrap();
        let bad =
            SandboxDaemonClient::with_request_transport(Arc::new(EchoViews { corrupt: true }));
        assert!(
            views
                .publish_immutable(&bad, &key, 2)
                .await
                .unwrap_err()
                .contains("verification")
        );
    }

    #[tokio::test]
    async fn postgres_publication_intent_ready_and_replay_are_monotonic() {
        let Ok(uri) = std::env::var("DECEPTICON_ARTIFACT_TEST_DATABASE_URI") else {
            return;
        };
        let mut first = Authority::connect(&uri).await.unwrap();
        let mut second = Authority::connect(&uri).await.unwrap();
        first.install_schema().await.unwrap();
        let key = WorkspaceKey::new(
            &format!("publish-{}", uuid::Uuid::new_v4()),
            "eng",
            "/workspace/eng",
        )
        .unwrap();
        let base = registry();
        let inventory = Inventory::reconcile(vec![LegacyCandidate {
            source: "checkpoint:thread-a".into(),
            registry: base.clone(),
        }])
        .unwrap();
        first.import(&key, &inventory).await.unwrap();
        assert!(first.read_ready(&key).await.unwrap().is_none());
        let views = PreparedViews::new(vec![PreparedView {
            relative_path: "plan/artifact-registry.json".into(),
            content: b"view".to_vec(),
        }])
        .unwrap();
        let mut next = base.clone();
        next.materialized = !next.materialized;
        let begin = first
            .begin_publication(&key, 1, "op-a", &next, views.manifest())
            .await
            .unwrap();
        assert!(matches!(
            begin,
            BeginPublication::Pending(snapshot) if snapshot.revision == 2
        ));
        let pending = second.read_pending(&key).await.unwrap().unwrap();
        assert_eq!(pending.snapshot.revision, 2);
        assert_eq!(pending.snapshot.registry, next);
        assert_eq!(pending.operation_key, "op-a");
        assert_eq!(&pending.manifest, views.manifest());
        assert!(
            second
                .begin_publication(&key, 2, "op-b", &base, views.manifest())
                .await
                .unwrap_err()
                .contains("pending")
        );
        assert!(matches!(
            second
                .begin_publication(&key, 1, "op-a", &next, views.manifest())
                .await
                .unwrap(),
            BeginPublication::Pending(snapshot) if snapshot.revision == 2
        ));
        assert!(
            first
                .mark_ready(&key, 2, &"0".repeat(64))
                .await
                .unwrap_err()
                .contains("digest")
        );
        let bad =
            SandboxDaemonClient::with_request_transport(Arc::new(EchoViews { corrupt: true }));
        assert!(
            first
                .publish_and_mark_ready(&key, 2, &views, &bad)
                .await
                .unwrap_err()
                .contains("verification")
        );
        assert!(first.read_ready(&key).await.unwrap().is_none());
        let good =
            SandboxDaemonClient::with_request_transport(Arc::new(EchoViews { corrupt: false }));
        first
            .publish_and_mark_ready(&key, 2, &views, &good)
            .await
            .unwrap();
        first
            .publish_and_mark_ready(&key, 2, &views, &good)
            .await
            .unwrap();
        let ready = second.read_ready(&key).await.unwrap().unwrap();
        assert!(second.read_pending(&key).await.unwrap().is_none());
        assert_eq!(ready.snapshot.revision, 2);
        assert_eq!(ready.snapshot.registry, next);
        assert_eq!(&ready.manifest, views.manifest());
        assert!(matches!(
            second
                .begin_publication(&key, 1, "op-a", &next, views.manifest())
                .await
                .unwrap(),
            BeginPublication::AlreadyReady(2)
        ));
        assert!(matches!(
            second
                .begin_publication(&key, 2, "op-b", &base, views.manifest())
                .await
                .unwrap(),
            BeginPublication::Pending(snapshot) if snapshot.revision == 3
        ));
        assert!(
            first
                .begin_publication(&key, 1, "op-a", &next, views.manifest())
                .await
                .unwrap_err()
                .contains("superseded")
        );
        assert!(
            first
                .mark_ready(&key, 2, views.manifest().digest())
                .await
                .unwrap_err()
                .contains("Stale")
        );
        assert_eq!(
            first
                .read_ready(&key)
                .await
                .unwrap()
                .unwrap()
                .snapshot
                .revision,
            2
        );
        second
            .publish_and_mark_ready(&key, 3, &views, &good)
            .await
            .unwrap();
        assert_eq!(
            first
                .read_ready(&key)
                .await
                .unwrap()
                .unwrap()
                .snapshot
                .revision,
            3
        );
        let (left, right) = tokio::join!(
            first.begin_publication(&key, 3, "op-c", &next, views.manifest()),
            second.begin_publication(&key, 3, "op-d", &base, views.manifest()),
        );
        match (left, right) {
            (Ok(BeginPublication::Pending(snapshot)), Err(error))
            | (Err(error), Ok(BeginPublication::Pending(snapshot))) => {
                assert_eq!(snapshot.revision, 4);
                assert!(error.contains("pending") || error.contains("conflict"));
            }
            other => panic!("expected one pending publication winner: {other:?}"),
        }
        assert_eq!(
            first
                .read_ready(&key)
                .await
                .unwrap()
                .unwrap()
                .snapshot
                .revision,
            3
        );
    }
}
