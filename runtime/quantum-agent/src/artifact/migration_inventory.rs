//! Read-only Quantum source discovery before a workspace artifact migration.

use crate::workspace::WorkspaceScope;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use tokio_postgres::{Client, IsolationLevel};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointHead {
    pub namespace: String,
    pub checkpoint_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadSource {
    pub thread_id: String,
    pub engagement: Option<String>,
    pub workspace: Option<String>,
    pub current_registry: bool,
    pub historical_registry: bool,
    pub heads: Vec<CheckpointHead>,
    pub blockers: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct QuantumSourceReport {
    pub threads: Vec<ThreadSource>,
    pub active_runs: Vec<(String, String)>,
    pub external_sources_required: Vec<&'static str>,
}

impl QuantumSourceReport {
    pub fn unresolved(&self) -> Vec<&ThreadSource> {
        self.threads
            .iter()
            .filter(|thread| !thread.blockers.is_empty())
            .collect()
    }
}

struct RawThread {
    id: String,
    data: Option<Value>,
    vals: Option<Value>,
    doc: Option<Value>,
    historical_registry: bool,
    checkpoints: Vec<(String, String, Option<String>)>,
}

pub async fn discover_quantum_sources(client: &mut Client) -> Result<QuantumSourceReport, String> {
    let transaction = client
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await
        .map_err(|error| error.to_string())?;
    let rows = transaction
        .query(
            "SELECT ids.thread_id, t.data::text, t.vals::text, t.doc::text, \
             (EXISTS (SELECT 1 FROM checkpoint_blobs b WHERE b.thread_id=ids.thread_id AND b.channel='artifact_registry') \
              OR EXISTS (SELECT 1 FROM checkpoint_writes w WHERE w.thread_id=ids.thread_id AND w.channel='artifact_registry')) \
             FROM (SELECT thread_id FROM lgs_thread \
                   UNION SELECT thread_id FROM checkpoint_blobs WHERE channel='artifact_registry' \
                   UNION SELECT thread_id FROM checkpoint_writes WHERE channel='artifact_registry') ids \
             LEFT JOIN lgs_thread t ON t.thread_id=ids.thread_id ORDER BY ids.thread_id",
            &[],
        )
        .await
        .map_err(|error| error.to_string())?;
    let mut raw = BTreeMap::new();
    for row in rows {
        let id: String = row.get(0);
        raw.insert(
            id.clone(),
            RawThread {
                id,
                data: parse_json(row.get(1))?,
                vals: parse_json(row.get(2))?,
                doc: parse_json(row.get(3))?,
                historical_registry: row.get(4),
                checkpoints: Vec::new(),
            },
        );
    }
    let checkpoints = transaction
        .query(
            "SELECT thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id FROM checkpoints ORDER BY thread_id, checkpoint_ns, checkpoint_id",
            &[],
        )
        .await
        .map_err(|error| error.to_string())?;
    for row in checkpoints {
        let id: String = row.get(0);
        if let Some(thread) = raw.get_mut(&id) {
            thread
                .checkpoints
                .push((row.get(1), row.get(2), row.get(3)));
        }
    }
    let active_runs = transaction
        .query(
            "SELECT run_id, thread_id FROM lgs_run WHERE status IN ('pending', 'running') ORDER BY run_id",
            &[],
        )
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    transaction
        .commit()
        .await
        .map_err(|error| error.to_string())?;
    Ok(QuantumSourceReport {
        threads: raw.into_values().map(classify).collect(),
        active_runs,
        external_sources_required: vec![
            "frozen Python checkpoint store and active-run inventory",
            "workspace plan/artifact-registry.json and immutable snapshots",
            "writer and old-sandbox revocation evidence",
        ],
    })
}

fn parse_json(raw: Option<String>) -> Result<Option<Value>, String> {
    raw.map(|text| serde_json::from_str(&text).map_err(|error| error.to_string()))
        .transpose()
}

fn identity(value: Option<&Value>, field: &str, blockers: &mut Vec<String>) -> Option<String> {
    match value {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if !text.trim().is_empty() => {
            if field == "workspace_path" {
                match WorkspaceScope::new(Some(text), false) {
                    Ok(scope) if scope.root() != "/workspace" => Some(scope.root().into()),
                    _ => {
                        blockers.push("Invalid workspace path evidence".into());
                        None
                    }
                }
            } else {
                Some(text.trim().into())
            }
        }
        _ => {
            blockers.push(format!("Invalid {field} evidence"));
            None
        }
    }
}

fn reconcile_identity<'a>(
    sources: impl IntoIterator<Item = Option<&'a Value>>,
    field: &str,
    blockers: &mut Vec<String>,
) -> Option<String> {
    let mut resolved = None;
    for source in sources {
        let value = identity(source.and_then(|value| value.get(field)), field, blockers);
        if let Some(value) = value {
            if resolved.as_ref().is_some_and(|prior| prior != &value) {
                blockers.push(format!("Conflicting {field} evidence"));
                return None;
            }
            resolved = Some(value);
        }
    }
    resolved
}

fn classify(thread: RawThread) -> ThreadSource {
    let mut blockers = Vec::new();
    let values = [
        thread.doc.as_ref().and_then(|doc| doc.get("values")),
        thread.vals.as_ref(),
        thread.data.as_ref().and_then(|data| data.get("values")),
    ];
    let metadata = [
        thread.doc.as_ref().and_then(|doc| doc.get("metadata")),
        thread.data.as_ref().and_then(|data| data.get("metadata")),
    ];
    let current_registry = values.iter().flatten().any(|value| {
        value
            .get("artifact_registry")
            .is_some_and(|registry| !registry.is_null())
    });
    let evidence = metadata.into_iter().chain(values);
    let engagement = reconcile_identity(evidence.clone(), "engagement_name", &mut blockers);
    let workspace = reconcile_identity(evidence, "workspace_path", &mut blockers);
    if current_registry || thread.historical_registry {
        if engagement.is_none() || workspace.is_none() {
            blockers.push("Artifact-bearing thread has no trusted workspace binding".into());
        }
        if thread.data.is_none() {
            blockers.push("Artifact checkpoint has no thread row".into());
        }
    }
    let parents: BTreeSet<_> = thread
        .checkpoints
        .iter()
        .filter_map(|(namespace, _, parent)| parent.as_ref().map(|id| (namespace, id)))
        .collect();
    let heads: Vec<_> = thread
        .checkpoints
        .iter()
        .filter(|(namespace, id, _)| !parents.contains(&(namespace, id)))
        .map(|(namespace, id, _)| CheckpointHead {
            namespace: namespace.clone(),
            checkpoint_id: id.clone(),
        })
        .collect();
    if thread.historical_registry && heads.is_empty() {
        blockers.push("Artifact blobs have no checkpoint head".into());
    }
    let checkpoint_ids: BTreeSet<_> = thread
        .checkpoints
        .iter()
        .map(|(namespace, id, _)| (namespace, id))
        .collect();
    if thread.checkpoints.iter().any(|(namespace, _, parent)| {
        parent
            .as_ref()
            .is_some_and(|id| !checkpoint_ids.contains(&(namespace, id)))
    }) {
        blockers.push("Checkpoint ancestry has a missing parent".into());
    }
    let mut head_counts = BTreeMap::new();
    for head in &heads {
        *head_counts.entry(&head.namespace).or_insert(0usize) += 1;
    }
    if head_counts.values().any(|count| *count > 1)
        && (current_registry || thread.historical_registry)
    {
        blockers.push("Multiple checkpoint heads require fork reconciliation".into());
    }
    ThreadSource {
        thread_id: thread.id,
        engagement,
        workspace,
        current_registry,
        historical_registry: thread.historical_registry,
        heads,
        blockers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn thread() -> RawThread {
        RawThread {
            id: "t1".into(),
            data: Some(
                json!({"metadata":{"engagement_name":"e", "workspace_path":"/workspace/e"}}),
            ),
            vals: Some(json!({"artifact_registry":"{}"})),
            doc: None,
            historical_registry: true,
            checkpoints: vec![
                ("".into(), "a".into(), None),
                ("".into(), "b".into(), Some("a".into())),
            ],
        }
    }

    #[test]
    fn ancestor_evolution_is_one_head() {
        let source = classify(thread());
        assert_eq!(source.heads.len(), 1);
        assert_eq!(source.heads[0].checkpoint_id, "b");
        assert!(source.blockers.is_empty());
    }

    #[test]
    fn fork_and_unbound_blob_are_unresolved() {
        let mut source = thread();
        source.data = None;
        source.vals = None;
        source
            .checkpoints
            .push(("".into(), "c".into(), Some("a".into())));
        let result = classify(source);
        assert!(result.blockers.iter().any(|b| b.contains("binding")));
        assert!(
            result
                .blockers
                .iter()
                .any(|b| b.contains("Multiple checkpoint heads"))
        );
    }

    #[test]
    fn conflicting_binding_is_unresolved() {
        let mut source = thread();
        source.vals = Some(json!({"workspace_path":"/workspace/other", "artifact_registry":"{}"}));
        let result = classify(source);
        assert!(
            result
                .blockers
                .iter()
                .any(|b| b.contains("Conflicting workspace_path"))
        );
    }

    #[test]
    fn legacy_doc_values_and_missing_parent_are_visible() {
        let mut source = thread();
        source.vals = None;
        source.doc = Some(json!({
            "metadata": {"engagement_name": "e", "workspace_path": "/workspace/e"},
            "values": {"artifact_registry": "{}"}
        }));
        source.checkpoints = vec![("".into(), "b".into(), Some("missing".into()))];
        let result = classify(source);
        assert!(result.current_registry);
        assert!(result.blockers.iter().any(|b| b.contains("missing parent")));
    }

    #[test]
    fn parallel_thread_shapes_cannot_hide_a_registry_or_conflicting_identity() {
        let mut source = thread();
        source.doc = Some(json!({
            "metadata": {"engagement_name": "e", "workspace_path": "/workspace/other"},
            "values": {}
        }));
        let result = classify(source);
        assert!(result.current_registry);
        assert!(
            result
                .blockers
                .iter()
                .any(|blocker| blocker.contains("Conflicting workspace_path"))
        );
    }

    #[tokio::test]
    async fn postgres_scan_includes_unbound_checkpoint_only_thread() {
        let Ok(uri) = std::env::var("DECEPTICON_ARTIFACT_TEST_DATABASE_URI") else {
            return;
        };
        let (mut client, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = connection.await;
        });
        client
            .batch_execute(
                "CREATE TEMP TABLE lgs_thread (thread_id text, data jsonb, vals jsonb, doc json); \
                 CREATE TEMP TABLE checkpoint_blobs (thread_id text, channel text); \
                 CREATE TEMP TABLE checkpoint_writes (thread_id text, channel text); \
                 CREATE TEMP TABLE checkpoints (thread_id text, checkpoint_ns text, checkpoint_id text, parent_checkpoint_id text); \
                 CREATE TEMP TABLE lgs_run (run_id text, thread_id text, status text); \
                 INSERT INTO lgs_thread VALUES ('bound', '{\"metadata\":{\"engagement_name\":\"e\",\"workspace_path\":\"/workspace/e\"}}', '{\"artifact_registry\":\"{}\"}', NULL); \
                 INSERT INTO checkpoints VALUES ('bound', '', 'a', NULL), ('bound', '', 'b', 'a'); \
                 INSERT INTO checkpoint_blobs VALUES ('orphan', 'artifact_registry'); \
                 INSERT INTO checkpoint_writes VALUES ('write-only', 'artifact_registry'); \
                 INSERT INTO lgs_run VALUES ('r1', 'bound', 'running');",
            )
            .await
            .unwrap();
        let report = discover_quantum_sources(&mut client).await.unwrap();
        assert_eq!(report.threads.len(), 3);
        assert_eq!(report.threads[0].thread_id, "bound");
        assert_eq!(report.threads[0].heads[0].checkpoint_id, "b");
        assert_eq!(report.active_runs, vec![("r1".into(), "bound".into())]);
        assert_eq!(report.unresolved().len(), 2);
    }
}
