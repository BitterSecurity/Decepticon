//! Own setup and invocation for one already claimed desktop work run.

use std::sync::Arc;

use quantum_agent::runtime::RunControl;
use quantum_agent_harness::prelude::RunOpts;

use crate::{
    sandbox::{
        transport::OpenShellTransport,
        work::{WorkBinding, WorkSandboxResolver, WorkToolScope},
    },
    step_budget,
    work_execution_graph::{WorkGraphConfig, build_work_graph},
    work_store::{ClaimedWorkRun, WorkStore},
};

pub struct WorkRunOwner {
    store: WorkStore,
    resolver: Arc<WorkSandboxResolver>,
    graph_config: WorkGraphConfig,
}

struct ClaimGuard {
    store: WorkStore,
    claim: ClaimedWorkRun,
    transport: Option<Arc<OpenShellTransport>>,
    armed: bool,
}

impl ClaimGuard {
    fn close_transport(&self) {
        if let Some(transport) = &self.transport {
            transport.close();
        }
    }
}

impl Drop for ClaimGuard {
    fn drop(&mut self) {
        self.close_transport();
        if !self.armed {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let store = self.store.clone();
            let claim = self.claim.clone();
            runtime.spawn(async move {
                let _ = store
                    .mark_claim_attention(
                        &claim.intent.work_id,
                        &claim.intent.id,
                        &claim.generation,
                    )
                    .await;
            });
        }
    }
}

impl WorkRunOwner {
    pub fn new(
        store: WorkStore,
        resolver: Arc<WorkSandboxResolver>,
        graph_config: WorkGraphConfig,
    ) -> Self {
        Self {
            store,
            resolver,
            graph_config,
        }
    }

    /// Execute only the supplied claimed generation. A retry must inspect state.
    pub async fn execute(&self, claim: ClaimedWorkRun) -> Result<(), String> {
        let mut guard = ClaimGuard {
            store: self.store.clone(),
            claim: claim.clone(),
            transport: None,
            armed: true,
        };
        let result = async {
            let step_limit = self.graph_config.step_limit;
            if step_limit == 0 || step_limit > usize::MAX - step_budget::RECURSION_MARGIN {
                return Err("Invalid work graph step limit".to_owned());
            }
            let recursion_limit = i64::try_from(step_budget::effective_recursion_limit(step_limit))
                .map_err(|_| "Invalid work graph recursion limit".to_owned())?;
            let binding = Arc::new(
                WorkBinding::attach(self.store.clone(), self.resolver.clone(), claim.clone())
                    .await?,
            );
            guard.transport = Some(binding.transport.clone());
            let scope = WorkToolScope::new(binding);
            let selection = self
                .store
                .run_instrument_selection(&claim.intent.work_id, &claim.intent.id)
                .await
                .map_err(|error| error.to_string())?;
            let mut graph_config = self.graph_config.clone();
            if selection.browser_enabled {
                if graph_config.browser_provider.as_deref() != Some("obscura") {
                    return Err("Selected browser provider is unavailable".into());
                }
                let observed = scope
                    .daemon_for_workspace(WorkToolScope::GRAPH_WORKSPACE)?
                    .execute("command -v obscura >/dev/null 2>&1", Some(5))
                    .await?;
                if observed.exit_code != Some(0) || observed.truncated {
                    return Err(
                        "Selected Obscura browser is not installed in this work sandbox".into(),
                    );
                }
            } else {
                graph_config.browser_provider = None;
            }
            let input = self
                .store
                .prepare_claimed_run_input(&claim)
                .await
                .map_err(|error| error.to_string())?;
            let graph = Arc::new(
                build_work_graph(scope.clone(), graph_config).map_err(|error| error.to_string())?,
            );
            let checkpoint = self
                .store
                .open_checkpoint(&claim)
                .await
                .map_err(|error| error.to_string())?;
            let registry = checkpoint
                .invoke_observed(
                    &graph,
                    input,
                    RunOpts {
                        recursion_limit,
                        ..RunOpts::default()
                    },
                    Arc::new(RunControl::default()),
                    scope.clone(),
                )
                .await
                .map_err(|error| error.to_string())?;
            let captures = crate::work_store::evidence::capture(&registry, &scope)
                .await
                .map_err(|error| error.to_string())?;
            self.store
                .finish_claim_success_with_evidence(&claim, &registry, &captures)
                .await
                .map_err(|error| error.to_string())?;
            Ok(())
        }
        .await;
        if result.is_ok() {
            guard.armed = false;
        } else if self
            .store
            .mark_claim_attention(&claim.intent.work_id, &claim.intent.id, &claim.generation)
            .await
            .is_ok()
        {
            guard.armed = false;
        }
        result
    }
}
