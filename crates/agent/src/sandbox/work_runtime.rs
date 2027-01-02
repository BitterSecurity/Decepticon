//! Exact immutable Work binding attachment and process-local runtime ownership.

use std::sync::atomic::{AtomicBool, Ordering};
use std::{collections::HashMap, sync::Arc};

use futures::future::BoxFuture;
use openshell_sdk::OpenShellClient;

use super::client::SandboxDaemonClient;
use super::daemon::{
    ManagedDaemonIdentity, guarded_daemon_health, start_managed_daemon_in_sandbox,
};
use super::transport::{OpenShellAdmission, OpenShellTransport, WorkAdmissionReader};
use super::work_reconciliation::OpenShellWorkBoundary;
use crate::work_store::{
    BoundSandboxAuthorization, RuntimeAttachError, RuntimeConflict, RuntimeMissing, SandboxBinding,
    WorkId, WorkStore,
};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct WorkRuntimeKey {
    pub work_id: WorkId,
    pub intent_id: String,
    pub binding_digest: String,
    pub runtime_generation: String,
}

impl WorkRuntimeKey {
    fn from_authorization(authorization: &BoundSandboxAuthorization) -> Self {
        Self {
            work_id: authorization.intent.work_id.clone(),
            intent_id: authorization.intent.id.clone(),
            binding_digest: authorization.binding.binding_digest.clone(),
            runtime_generation: authorization.binding.runtime_generation.clone(),
        }
    }
}

struct WorkAdmissionSource {
    store: WorkStore,
    client: OpenShellClient,
    expected: BoundSandboxAuthorization,
    receipt: OpenShellAdmission,
    closed: AtomicBool,
}

impl WorkAdmissionSource {
    async fn attach(
        store: WorkStore,
        client: OpenShellClient,
        work_id: &WorkId,
        intent_id: &str,
    ) -> Result<Arc<Self>, RuntimeAttachError> {
        let expected = store
            .bound_sandbox_authorization(work_id, intent_id)
            .await?;
        let receipt = observe(&store, &client, &expected).await?;
        Ok(Arc::new(Self {
            store,
            client,
            expected,
            receipt,
            closed: AtomicBool::new(false),
        }))
    }

    fn key(&self) -> WorkRuntimeKey {
        WorkRuntimeKey::from_authorization(&self.expected)
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }

    async fn current(&self) -> Result<OpenShellAdmission, RuntimeAttachError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(RuntimeAttachError::AuthorizationNotLive);
        }
        let current = match observe(&self.store, &self.client, &self.expected).await {
            Ok(current) => current,
            Err(error) => {
                self.closed.store(true, Ordering::Release);
                return Err(error);
            }
        };
        if current != self.receipt {
            self.closed.store(true, Ordering::Release);
            return Err(RuntimeAttachError::Conflict(
                RuntimeConflict::BindingIdentity,
            ));
        }
        Ok(current)
    }

    fn reader(self: &Arc<Self>) -> WorkAdmissionReader {
        let source = self.clone();
        Arc::new(move || {
            let source = source.clone();
            Box::pin(async move { source.current().await })
                as BoxFuture<'static, Result<OpenShellAdmission, RuntimeAttachError>>
        })
    }
}

fn same_continuity(first: &BoundSandboxAuthorization, second: &BoundSandboxAuthorization) -> bool {
    first.intent == second.intent
        && first.binding == second.binding
        && first.canonical_workspace == second.canonical_workspace
        && first.roe_document == second.roe_document
        && first.authorized_from == second.authorized_from
        && first.expires_at == second.expires_at
        && second.sampled_at < second.expires_at
}

fn receipt(authorization: &BoundSandboxAuthorization) -> OpenShellAdmission {
    OpenShellAdmission {
        binding_id: authorization.binding.binding_digest.clone(),
        sandbox_id: authorization.binding.sandbox_id.clone(),
        workspace: authorization.binding.workspace_name.clone(),
        runtime_generation: authorization.binding.runtime_generation.clone(),
        approval_hash: authorization.intent.roe_sha256.clone(),
        effective_policy_hash: authorization.binding.effective_policy_sha256.clone(),
        expires_at: authorization.expires_at.timestamp_micros() as f64 / 1_000_000.0,
        ready: true,
    }
}

async fn observe(
    store: &WorkStore,
    client: &OpenShellClient,
    expected: &BoundSandboxAuthorization,
) -> Result<OpenShellAdmission, RuntimeAttachError> {
    let first = store
        .bound_sandbox_authorization(&expected.intent.work_id, &expected.intent.id)
        .await?;
    if !same_continuity(expected, &first) {
        return Err(RuntimeAttachError::Conflict(
            RuntimeConflict::BindingIdentity,
        ));
    }
    let mut boundary = OpenShellWorkBoundary::new(client);
    boundary.verify_bound_runtime(&first).await?;
    let second = store
        .bound_sandbox_authorization(&expected.intent.work_id, &expected.intent.id)
        .await?;
    if !same_continuity(&first, &second) || !same_continuity(expected, &second) {
        return Err(RuntimeAttachError::Conflict(RuntimeConflict::PathIntent));
    }
    Ok(receipt(&second))
}

pub struct WorkRuntimeBinding {
    key: WorkRuntimeKey,
    source: Arc<WorkAdmissionSource>,
    transport: Arc<OpenShellTransport>,
    daemon: Arc<SandboxDaemonClient>,
    identity: ManagedDaemonIdentity,
    stored_binding: SandboxBinding,
}

impl WorkRuntimeBinding {
    pub fn key(&self) -> &WorkRuntimeKey {
        &self.key
    }

    pub(crate) fn approved_roe_sha256(&self) -> &str {
        &self.source.expected.intent.roe_sha256
    }

    pub fn daemon(&self) -> Arc<SandboxDaemonClient> {
        self.daemon.clone()
    }

    pub fn managed_identity(&self) -> &ManagedDaemonIdentity {
        &self.identity
    }

    async fn health(&self) -> Result<(), RuntimeAttachError> {
        self.source.current().await?;
        guarded_daemon_health(&self.transport, &self.identity).await
    }

    fn close(&self) {
        self.source.close();
        self.transport.close();
    }
}

type SharedCell<V, E> = tokio::sync::OnceCell<Result<Arc<V>, E>>;

struct SharedInitCells<K, V, E> {
    entries: tokio::sync::Mutex<HashMap<K, Arc<SharedCell<V, E>>>>,
}

impl<K, V, E> Default for SharedInitCells<K, V, E> {
    fn default() -> Self {
        Self {
            entries: tokio::sync::Mutex::new(HashMap::new()),
        }
    }
}

impl<K, V, E> SharedInitCells<K, V, E>
where
    K: Clone + Eq + std::hash::Hash,
{
    async fn cell(&self, key: &K) -> (Arc<SharedCell<V, E>>, bool) {
        let mut entries = self.entries.lock().await;
        if let Some(cell) = entries.get(key) {
            (cell.clone(), true)
        } else {
            let cell = Arc::new(SharedCell::new());
            entries.insert(key.clone(), cell.clone());
            (cell, false)
        }
    }

    async fn find(&self, predicate: impl Fn(&K) -> bool) -> Option<Arc<SharedCell<V, E>>> {
        self.entries
            .lock()
            .await
            .iter()
            .find(|(key, _)| predicate(key))
            .map(|(_, cell)| cell.clone())
    }

    async fn matching(&self, predicate: impl Fn(&K) -> bool) -> Vec<(K, Arc<SharedCell<V, E>>)> {
        self.entries
            .lock()
            .await
            .iter()
            .filter(|(key, _)| predicate(key))
            .map(|(key, cell)| (key.clone(), cell.clone()))
            .collect()
    }

    async fn remove_exact(&self, key: &K, cell: &Arc<SharedCell<V, E>>) {
        let mut entries = self.entries.lock().await;
        if entries
            .get(key)
            .is_some_and(|current| Arc::ptr_eq(current, cell))
        {
            entries.remove(key);
        }
    }
}

pub struct WorkRuntimeRegistry {
    store: WorkStore,
    client: OpenShellClient,
    entries: SharedInitCells<WorkRuntimeKey, WorkRuntimeBinding, RuntimeAttachError>,
}

impl WorkRuntimeRegistry {
    pub fn new(store: WorkStore, client: OpenShellClient) -> Arc<Self> {
        Arc::new(Self {
            store,
            client,
            entries: SharedInitCells::default(),
        })
    }

    pub async fn attach(
        &self,
        work_id: &WorkId,
        intent_id: &str,
    ) -> Result<Arc<WorkRuntimeBinding>, RuntimeAttachError> {
        let authorization = match self
            .store
            .bound_sandbox_authorization(work_id, intent_id)
            .await
        {
            Ok(authorization) => authorization,
            Err(
                error @ (RuntimeAttachError::Missing(_)
                | RuntimeAttachError::Conflict(_)
                | RuntimeAttachError::AuthorizationNotLive),
            ) => {
                self.evict_identity(work_id, intent_id).await;
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        let key = WorkRuntimeKey::from_authorization(&authorization);
        let (cell, was_present) = self.entries.cell(&key).await;
        let result = cell
            .get_or_init(|| async {
                let source = WorkAdmissionSource::attach(
                    self.store.clone(),
                    self.client.clone(),
                    work_id,
                    intent_id,
                )
                .await?;
                let initial = source.receipt.clone();
                let transport = Arc::new(
                    OpenShellTransport::new_for_work(
                        self.client.clone(),
                        source.expected.binding.sandbox_name.clone(),
                        initial,
                        source.reader(),
                    )
                    .await?,
                );
                let identity = start_managed_daemon_in_sandbox(
                    &transport,
                    &source.expected.roe_document,
                    &source.expected.intent.roe_sha256,
                )
                .await?;
                let binding = Arc::new(WorkRuntimeBinding {
                    key: source.key(),
                    stored_binding: source.expected.binding.clone(),
                    source,
                    daemon: Arc::new(SandboxDaemonClient::new(transport.clone())),
                    transport,
                    identity,
                });
                Ok(binding)
            })
            .await
            .clone();
        let binding = match result {
            Ok(binding) => binding,
            Err(error) => {
                self.entries.remove_exact(&key, &cell).await;
                return Err(error);
            }
        };
        if was_present && let Err(error) = binding.health().await {
            self.entries.remove_exact(&key, &cell).await;
            binding.close();
            return Err(error);
        }
        Ok(binding)
    }

    pub async fn attached(
        &self,
        work_id: &WorkId,
        intent_id: &str,
    ) -> Result<Arc<WorkRuntimeBinding>, RuntimeAttachError> {
        let intent = self
            .store
            .execution_intent(work_id)
            .await
            .map_err(|_| RuntimeAttachError::StorageUnavailable)?
            .ok_or(RuntimeAttachError::Missing(RuntimeMissing::Intent))?;
        if intent.id != intent_id {
            return Err(RuntimeAttachError::Conflict(RuntimeConflict::PathIntent));
        }
        let stored = self
            .store
            .sandbox_binding(work_id)
            .await
            .map_err(|_| RuntimeAttachError::StorageUnavailable)?
            .ok_or(RuntimeAttachError::Missing(RuntimeMissing::Binding))?;
        let cell = self
            .entries
            .find(|key| {
                key.work_id == *work_id
                    && key.intent_id == intent_id
                    && key.binding_digest == stored.binding_digest
                    && key.runtime_generation == stored.runtime_generation
            })
            .await
            .ok_or(RuntimeAttachError::NotAttached)?;
        let binding = cell
            .get()
            .and_then(|result| result.as_ref().ok())
            .cloned()
            .ok_or(RuntimeAttachError::NotAttached)?;
        if binding.stored_binding != stored {
            return Err(RuntimeAttachError::Conflict(
                RuntimeConflict::BindingIdentity,
            ));
        }
        Ok(binding)
    }

    async fn evict_identity(&self, work_id: &WorkId, intent_id: &str) {
        let matching = self
            .entries
            .matching(|key| key.work_id == *work_id && key.intent_id == intent_id)
            .await;
        for (key, cell) in matching {
            self.entries.remove_exact(&key, &cell).await;
            if let Some(Ok(binding)) = cell.get() {
                binding.close();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn concurrent_callers_share_one_initializer_and_failed_cells_are_retryable() {
        let cells = Arc::new(SharedInitCells::<String, usize, &'static str>::default());
        let key = "exact".to_owned();
        let calls = Arc::new(AtomicUsize::new(0));
        let run = |cells: Arc<SharedInitCells<String, usize, &'static str>>,
                   calls: Arc<AtomicUsize>| {
            let key = key.clone();
            async move {
                let (cell, _) = cells.cell(&key).await;
                cell.get_or_init(|| async {
                    calls.fetch_add(1, Ordering::SeqCst);
                    tokio::task::yield_now().await;
                    Ok(Arc::new(7))
                })
                .await
                .clone()
            }
        };
        let (first, second) = tokio::join!(
            run(cells.clone(), calls.clone()),
            run(cells.clone(), calls.clone())
        );
        assert_eq!(*first.unwrap(), 7);
        assert_eq!(*second.unwrap(), 7);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let failed_key = "failed".to_owned();
        let (failed, _) = cells.cell(&failed_key).await;
        assert_eq!(
            failed.get_or_init(|| async { Err("gateway") }).await,
            &Err("gateway")
        );
        cells.remove_exact(&failed_key, &failed).await;
        let (retry, was_present) = cells.cell(&failed_key).await;
        assert!(!was_present);
        assert_eq!(
            retry
                .get_or_init(|| async { Ok(Arc::new(11)) })
                .await
                .as_deref(),
            Ok(&11)
        );
    }

    #[tokio::test]
    async fn exact_cell_removal_does_not_evict_a_replacement() {
        let cells = SharedInitCells::<String, usize, &'static str>::default();
        let key = "exact".to_owned();
        let (old, _) = cells.cell(&key).await;
        {
            let mut entries = cells.entries.lock().await;
            entries.insert(key.clone(), Arc::new(SharedCell::new()));
        }
        cells.remove_exact(&key, &old).await;
        assert!(cells.find(|candidate| candidate == &key).await.is_some());
    }
}
