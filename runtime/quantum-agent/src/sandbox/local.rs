//! Trusted local RoE-to-OpenShell binding assembly.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use openshell_sdk::OpenShellClient;

use super::admission::LocalAdmissionSource;
use super::client::SandboxDaemonClient;
use super::daemon::start_managed_daemon;
use super::provision::ensure_policy_sandbox;
use super::retirement::reconcile;
use super::roe::{
    PolicyOptions, WorkspacePolicy, read_workspace_policy, sandbox_binding_digest, sandbox_name,
    work_owner_digest,
};
use super::transport::OpenShellTransport;

pub struct LocalBinding {
    pub source: Arc<LocalAdmissionSource>,
    pub transport: Arc<OpenShellTransport>,
    pub daemon: Arc<SandboxDaemonClient>,
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct BindingKey {
    path: PathBuf,
    policy_hash: String,
    approval_hash: String,
}

type WorkCell = Arc<tokio::sync::Mutex<Option<(BindingKey, Arc<LocalBinding>)>>>;

/// One cache per trusted local host. Only complete RoE and policy identities
/// are cache keys; a changed approved document gets a fresh sandbox binding.
pub struct LocalBindingResolver {
    client: OpenShellClient,
    openshell_workspace: String,
    image: Option<String>,
    options: PolicyOptions,
    work_cells: tokio::sync::Mutex<HashMap<PathBuf, WorkCell>>,
}

impl LocalBindingResolver {
    pub fn new(
        client: OpenShellClient,
        openshell_workspace: String,
        image: Option<String>,
        options: PolicyOptions,
    ) -> Result<Self, String> {
        if openshell_workspace.is_empty() {
            return Err("OpenShell workspace name is missing".into());
        }
        Ok(Self {
            client,
            openshell_workspace,
            image,
            options,
            work_cells: tokio::sync::Mutex::new(HashMap::new()),
        })
    }

    pub async fn resolve(&self, workspace_path: &str) -> Result<Arc<LocalBinding>, String> {
        let initial = read_workspace_policy(workspace_path, &self.options)?;
        let cell = {
            let mut cells = self.work_cells.lock().await;
            cells
                .entry(initial.workspace.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None)))
                .clone()
        };
        let mut state = cell.lock().await;
        let policy = read_workspace_policy(workspace_path, &self.options)?;
        if policy.workspace != initial.workspace {
            return Err("OpenShell workspace changed while resolving its binding".into());
        }
        let key = BindingKey {
            path: policy.workspace.clone(),
            policy_hash: policy.compiled.canonical_hash.clone(),
            approval_hash: policy.approval_hash.clone(),
        };
        if state.as_ref().is_some_and(|(old, _)| old != &key) {
            if let Some((_, old)) = state.take() {
                old.transport.close();
            }
        }
        let path = policy
            .workspace
            .to_str()
            .ok_or("OpenShell workspace path is not UTF-8")?;
        let owner = work_owner_digest(path)?;
        let name = sandbox_name(path, &key.policy_hash, &key.approval_hash)?;
        let binding_digest = sandbox_binding_digest(path, &key.policy_hash, &key.approval_hash)?;
        let observed_id = match reconcile(
            &self.client,
            &self.openshell_workspace,
            &owner,
            &name,
            &binding_digest,
        )
        .await
        {
            Ok(id) => id,
            Err(error) => {
                if let Some((_, old)) = state.take() {
                    old.transport.close();
                }
                return Err(error);
            }
        };
        if let Some((_, current)) = state.as_ref() {
            if observed_id.as_deref()
                != Some(current.source.initial_receipt().await.sandbox_id.as_str())
            {
                if let Some((_, old)) = state.take() {
                    old.transport.close();
                }
            }
        }
        let binding = if let Some((old, current)) = state.as_ref() {
            if old == &key {
                current.clone()
            } else {
                unreachable!()
            }
        } else {
            let fresh = Arc::new(
                bind_policy(
                    self.client.clone(),
                    policy,
                    &self.openshell_workspace,
                    self.image.as_deref(),
                )
                .await?,
            );
            *state = Some((key.clone(), fresh.clone()));
            fresh
        };
        if let Err(error) = binding.source.verify_current().await {
            binding.transport.close();
            *state = None;
            return Err(error);
        }
        let final_policy = match read_workspace_policy(workspace_path, &self.options) {
            Ok(policy) => policy,
            Err(error) => {
                binding.transport.close();
                *state = None;
                return Err(error);
            }
        };
        if final_policy.workspace != key.path
            || final_policy.compiled.canonical_hash != key.policy_hash
            || final_policy.approval_hash != key.approval_hash
        {
            binding.transport.close();
            *state = None;
            return Err("OpenShell RoE changed while resolving its binding".into());
        }
        Ok(binding)
    }
}

async fn bind_policy(
    client: OpenShellClient,
    policy: WorkspacePolicy,
    openshell_workspace: &str,
    image: Option<&str>,
) -> Result<LocalBinding, String> {
    if openshell_workspace.is_empty() {
        return Err("OpenShell workspace name is missing".into());
    }
    ensure_policy_sandbox(&client, openshell_workspace, &policy, image).await?;
    start_managed_daemon(&client, openshell_workspace, &policy).await?;
    let source =
        LocalAdmissionSource::attach(client, openshell_workspace.into(), policy, None).await?;
    let transport = source.transport().await?;
    let daemon = Arc::new(SandboxDaemonClient::new(transport.clone()));
    Ok(LocalBinding {
        source,
        transport,
        daemon,
    })
}
