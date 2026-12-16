//! Child-owned, nonblocking handoff from an approved work to one run.

use std::{collections::HashMap, sync::Arc, time::Duration};

use openshell_sdk::{ClientConfig, OpenShellClient, ServiceStatus};
use quantum_agent_harness::prelude::OpenAiConfig;
use serde::Serialize;
use tokio::{sync::Mutex, task::JoinHandle, time::timeout};

use crate::{
    execution_graph::{BudgetEnvironment, role_model, system_prompt},
    role_models::RoleModelCatalog,
    sandbox::{roe::PolicyOptions, work::WorkSandboxResolver},
    step_budget,
    work_execution_graph::WorkGraphConfig,
    work_run_owner::WorkRunOwner,
    work_store::{WorkId, WorkStore},
};

#[derive(Clone, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum StartStatus {
    Preparing {
        request_id: String,
    },
    Claimed {
        request_id: String,
        intent_id: String,
    },
    Rejected {
        request_id: String,
        code: &'static str,
    },
    Unknown {
        request_id: String,
    },
}

struct Entry {
    request_id: String,
    candidate_id: String,
    sha: String,
    selection_revision: i64,
    status: StartStatus,
}

#[derive(Clone)]
pub struct StartCoordinator {
    store: WorkStore,
    entries: Arc<Mutex<HashMap<WorkId, Entry>>>,
    tasks: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

fn required(name: &str) -> Result<String, &'static str> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or("model_unavailable")
}

async fn preflight() -> Result<(Arc<WorkSandboxResolver>, WorkGraphConfig), &'static str> {
    let base = required("DECEPTICON_QUANTUM_MODEL_BASE_URL")?;
    let key_file = required("DECEPTICON_QUANTUM_MODEL_KEY_FILE")?;
    if std::fs::read_to_string(&key_file)
        .ok()
        .is_none_or(|key| key.trim().is_empty())
    {
        return Err("model_unavailable");
    }
    if [
        "DECEPTICON_FORCED_MODEL",
        "DECEPTICON_DESKTOP_MODEL",
        "DECEPTICON_QUANTUM_MODEL",
    ]
    .iter()
    .all(|key| {
        std::env::var(key)
            .ok()
            .is_none_or(|value| value.trim().is_empty())
    }) && std::env::var("DECEPTICON_QUANTUM_MODEL_ROUTE_MODE").as_deref() != Ok("litellm")
    {
        return Err("model_unavailable");
    }
    let assignments = Arc::new(
        RoleModelCatalog::builtin()
            .resolve(&|key| std::env::var(key).ok())
            .map_err(|_| "model_unavailable")?,
    );
    if !assignments.contains_key("decepticon") {
        return Err("model_unavailable");
    }
    let budget = BudgetEnvironment::new(&base, &key_file).map_err(|_| "model_unavailable")?;
    let model_template = OpenAiConfig::new(base, "unused-template-model").api_key_file(key_file);
    let (_, _, _, coordinator) =
        role_model(&assignments, &model_template, "decepticon").map_err(|_| "model_unavailable")?;
    system_prompt(&coordinator.primary).map_err(|_| "model_unavailable")?;
    let endpoint = std::env::var("DECEPTICON_OPENSHELL_ENDPOINT")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or("openshell_unavailable")?;
    let gateway = if endpoint.contains("://") {
        endpoint
    } else {
        format!("http://{endpoint}")
    };
    let image = std::env::var("DECEPTICON_OPENSHELL_IMAGE")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or("openshell_image_unpinned")?;
    let options = PolicyOptions::from_environment().map_err(|_| "policy_unavailable")?;
    let client = timeout(
        Duration::from_secs(5),
        OpenShellClient::connect(ClientConfig::new(gateway)),
    )
    .await
    .map_err(|_| "openshell_unavailable")?
    .map_err(|_| "openshell_unavailable")?;
    let health = timeout(Duration::from_secs(5), client.health())
        .await
        .map_err(|_| "openshell_unavailable")?
        .map_err(|_| "openshell_unavailable")?;
    if health.status != ServiceStatus::Healthy {
        return Err("openshell_unavailable");
    }
    let resolver = Arc::new(
        WorkSandboxResolver::new(client, image, options).map_err(|_| "openshell_image_unpinned")?,
    );
    let config = WorkGraphConfig {
        assignments,
        model_template,
        language: std::env::var("DECEPTICON_LANGUAGE").unwrap_or_default(),
        step_limit: step_budget::configured_steps(
            std::env::var("DECEPTICON_RECURSION_LIMIT").ok().as_deref(),
        ),
        browser_provider: std::env::var("DECEPTICON_BROWSER_PROVIDER").ok(),
        budget,
    };
    Ok((resolver, config))
}

impl StartCoordinator {
    pub fn new(store: WorkStore) -> Self {
        Self {
            store,
            entries: Arc::new(Mutex::new(HashMap::new())),
            tasks: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub async fn start(
        &self,
        work_id: WorkId,
        request_id: String,
        candidate_id: String,
        sha: String,
    ) -> Result<StartStatus, &'static str> {
        self.start_with_selection(work_id, request_id, candidate_id, sha, 0)
            .await
    }

    pub async fn start_with_selection(
        &self,
        work_id: WorkId,
        request_id: String,
        candidate_id: String,
        sha: String,
        selection_revision: i64,
    ) -> Result<StartStatus, &'static str> {
        if uuid::Uuid::parse_str(&request_id)
            .ok()
            .is_none_or(|id| id.to_string() != request_id)
            || uuid::Uuid::parse_str(&candidate_id).is_err()
            || selection_revision < 0
            || sha.len() != 64
            || !sha
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err("invalid_input");
        }
        let latest = self
            .store
            .latest_run_snapshot(&work_id)
            .await
            .map_err(|_| "needs_attention")?;
        let mut entries = self.entries.lock().await;
        if let Some(existing) = entries.get(&work_id) {
            let completed = matches!((&existing.status, &latest),
                (StartStatus::Claimed { intent_id, .. }, Some(run)) if run.intent_id == intent_id.as_str() && run.state == "ended");
            if existing.request_id != request_id
                && (matches!(&existing.status, StartStatus::Rejected { .. }) || completed)
            {
                entries.remove(&work_id);
            } else {
                return if existing.request_id == request_id
                    && existing.candidate_id == candidate_id
                    && existing.sha == sha
                    && existing.selection_revision == selection_revision
                {
                    Ok(existing.status.clone())
                } else {
                    Err("request_conflict")
                };
            }
        }
        let status = StartStatus::Preparing {
            request_id: request_id.clone(),
        };
        entries.insert(
            work_id.clone(),
            Entry {
                request_id: request_id.clone(),
                candidate_id: candidate_id.clone(),
                sha: sha.clone(),
                selection_revision,
                status: status.clone(),
            },
        );
        drop(entries);
        let this = self.clone();
        let task = tokio::spawn(async move {
            this.run(work_id, request_id, candidate_id, sha, selection_revision)
                .await;
        });
        let mut tasks = self.tasks.lock().await;
        tasks.retain(|handle| !handle.is_finished());
        tasks.push(task);
        Ok(status)
    }

    pub async fn status(&self, work_id: &WorkId, request_id: &str) -> StartStatus {
        self.entries
            .lock()
            .await
            .get(work_id)
            .filter(|entry| entry.request_id == request_id)
            .map(|entry| entry.status.clone())
            .unwrap_or_else(|| StartStatus::Unknown {
                request_id: request_id.to_owned(),
            })
    }

    async fn set_status(&self, work_id: &WorkId, status: StartStatus) {
        if let Some(entry) = self.entries.lock().await.get_mut(work_id) {
            entry.status = status;
        }
    }

    async fn run(
        &self,
        work_id: WorkId,
        request_id: String,
        candidate_id: String,
        sha: String,
        selection_revision: i64,
    ) {
        let (resolver, config) = match preflight().await {
            Ok(value) => value,
            Err(code) => {
                self.set_status(&work_id, StartStatus::Rejected { request_id, code })
                    .await;
                return;
            }
        };
        match self.store.instrument_selection(&work_id).await {
            Ok(selection)
                if selection.revision == selection_revision
                    && selection.browser_enabled
                    && config.browser_provider.as_deref() != Some("obscura") =>
            {
                self.set_status(
                    &work_id,
                    StartStatus::Rejected {
                        request_id,
                        code: "browser_provider_unavailable",
                    },
                )
                .await;
                return;
            }
            _ => {}
        }
        let intent = match self
            .store
            .request_run_intent_with_selection(
                &work_id,
                &request_id,
                &candidate_id,
                &sha,
                Some(selection_revision),
            )
            .await
        {
            Ok(value) => value,
            Err(_) => {
                self.set_status(
                    &work_id,
                    StartStatus::Rejected {
                        request_id,
                        code: "approval_unavailable",
                    },
                )
                .await;
                return;
            }
        };
        let claim = match self.store.claim_run_intent(&work_id, &intent.id).await {
            Ok(value) => value,
            Err(_) => {
                let _ = self
                    .store
                    .mark_failed_claim_attention(&work_id, &intent.id)
                    .await;
                self.set_status(
                    &work_id,
                    StartStatus::Rejected {
                        request_id,
                        code: "needs_attention",
                    },
                )
                .await;
                return;
            }
        };
        self.set_status(
            &work_id,
            StartStatus::Claimed {
                request_id,
                intent_id: intent.id,
            },
        )
        .await;
        let owner = WorkRunOwner::new(self.store.clone(), resolver, config);
        let _ = owner.execute(claim).await;
    }

    pub async fn shutdown(&self) {
        let mut tasks = self.tasks.lock().await;
        for task in tasks.iter() {
            task.abort();
        }
        for task in tasks.drain(..) {
            let _ = task.await;
        }
        let _ = self.store.mark_interrupted_claims().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[tokio::test]
    async fn invalid_start_never_registers_a_preparation() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let starts = StartCoordinator::new(store);
        let id = WorkId::from_str("work-550e8400-e29b-41d4-a716-446655440000").unwrap();
        let request = uuid::Uuid::new_v4().to_string();
        assert!(
            starts
                .start(id.clone(), request.clone(), "bad".into(), "0".repeat(64))
                .await
                .is_err()
        );
        assert!(matches!(
            starts.status(&id, &request).await,
            StartStatus::Unknown { .. }
        ));
        starts.shutdown().await;
    }
}
