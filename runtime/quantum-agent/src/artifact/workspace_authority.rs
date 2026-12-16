//! Workspace-wide artifact authority for an explicitly inventoried migration.

use super::ArtifactRegistry;
use crate::workspace::WorkspaceScope;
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

    pub async fn compare_and_swap(
        &mut self,
        key: &WorkspaceKey,
        expected_revision: i64,
        operation_key: &str,
        registry: &ArtifactRegistry,
    ) -> Result<Snapshot, String> {
        if operation_key.trim().is_empty() || operation_key.len() > 256 {
            return Err("Invalid artifact operation key".into());
        }
        registry.validate().map_err(|error| error.to_string())?;
        let value = serde_json::to_string(registry).map_err(|error| error.to_string())?;
        let digest = format!("{:x}", Sha256::digest(value.as_bytes()));
        let tx = self.client.transaction().await.map_err(db_error)?;
        let row = tx.query_opt(
            "SELECT revision, registry FROM decepticon_artifact_workspace WHERE installation_id=$1 AND engagement_id=$2 AND workspace_path=$3 FOR UPDATE",
            &[&key.installation_id, &key.engagement_id, &key.workspace_path],
        ).await.map_err(db_error)?.ok_or("Artifact workspace has not been inventoried and imported")?;
        let current = decode(row.get(0), row.get(1))?;
        if let Some(prior) = tx.query_opt(
            "SELECT payload_sha256, revision, registry FROM decepticon_artifact_operation WHERE installation_id=$1 AND engagement_id=$2 AND workspace_path=$3 AND operation_key=$4",
            &[&key.installation_id, &key.engagement_id, &key.workspace_path, &operation_key],
        ).await.map_err(db_error)? {
            let old_digest: String = prior.get(0);
            if old_digest != digest {
                return Err("Artifact operation key reused with different payload".into());
            }
            let committed = decode(prior.get(1), prior.get(2))?;
            tx.commit().await.map_err(db_error)?;
            return Ok(committed);
        }
        if current.revision != expected_revision {
            return Err(format!(
                "Artifact revision conflict: expected {expected_revision}, current {}",
                current.revision
            ));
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
        tx.commit().await.map_err(db_error)?;
        Ok(Snapshot {
            revision: next,
            registry: registry.clone(),
        })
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
    use serde_json::Value;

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

    #[tokio::test]
    async fn postgres_import_and_cas_across_connections() {
        let Ok(uri) = std::env::var("DECEPTICON_ARTIFACT_TEST_DATABASE_URI") else {
            return;
        };
        let mut first = Authority::connect(&uri).await.unwrap();
        let mut second = Authority::connect(&uri).await.unwrap();
        first.install_schema().await.unwrap();
        let key = WorkspaceKey::new(
            &format!("test-{}", uuid::Uuid::new_v4()),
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
        assert_eq!(first.import(&key, &inventory).await.unwrap().revision, 1);
        let mut next = base.clone();
        next.materialized = !next.materialized;
        let updated = first
            .compare_and_swap(&key, 1, "op-a", &next)
            .await
            .unwrap();
        assert_eq!(updated.revision, 2);
        assert_eq!(second.read(&key).await.unwrap().unwrap().registry, next);
        assert!(
            second
                .compare_and_swap(&key, 1, "op-b", &base)
                .await
                .unwrap_err()
                .contains("conflict")
        );
        let replay = second
            .compare_and_swap(&key, 1, "op-a", &next)
            .await
            .unwrap();
        assert_eq!(replay.revision, 2);
        assert_eq!(replay.registry, next);
        assert!(
            second
                .compare_and_swap(&key, 2, "op-a", &base)
                .await
                .unwrap_err()
                .contains("reused")
        );
        let (first_result, second_result) = tokio::join!(
            first.compare_and_swap(&key, 2, "op-c", &base),
            second.compare_and_swap(&key, 2, "op-d", &next),
        );
        let (expected_current, conflicting) = match (first_result, second_result) {
            (Ok(winner), Err(loser)) => {
                assert_eq!(winner.revision, 3);
                assert!(loser.contains("conflict"));
                (base.clone(), next.clone())
            }
            (Err(loser), Ok(winner)) => {
                assert_eq!(winner.revision, 3);
                assert!(loser.contains("conflict"));
                (next.clone(), base.clone())
            }
            other => panic!("expected exactly one CAS winner: {other:?}"),
        };
        let old_replay = second
            .compare_and_swap(&key, 1, "op-a", &next)
            .await
            .unwrap();
        assert_eq!(old_replay.revision, 2);
        assert_eq!(old_replay.registry, next);
        assert_eq!(
            second.read(&key).await.unwrap().unwrap().registry,
            expected_current
        );
        let conflicting_inventory = Inventory::reconcile(vec![LegacyCandidate {
            source: "checkpoint:thread-a".into(),
            registry: conflicting,
        }])
        .unwrap();
        assert!(
            second
                .import(&key, &conflicting_inventory)
                .await
                .unwrap_err()
                .contains("conflicts")
        );
        let different_sources = Inventory::reconcile(vec![LegacyCandidate {
            source: "checkpoint:thread-b".into(),
            registry: expected_current,
        }])
        .unwrap();
        assert!(
            second
                .import(&key, &different_sources)
                .await
                .unwrap_err()
                .contains("source list conflicts")
        );
    }
}
