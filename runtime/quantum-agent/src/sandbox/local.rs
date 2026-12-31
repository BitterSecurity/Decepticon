//! Trusted local RoE-to-OpenShell binding assembly.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use openshell_sdk::OpenShellClient;

use super::admission::LocalAdmissionSource;
use super::client::SandboxDaemonClient;
use super::daemon::start_managed_daemon;
use super::provision::ensure_policy_sandbox;
use super::roe::{PolicyOptions, WorkspacePolicy, engagement_digest, read_workspace_policy};
use super::transport::OpenShellTransport;

pub struct LocalBinding {
    pub source: Arc<LocalAdmissionSource>,
    pub transport: Arc<OpenShellTransport>,
    pub daemon: Arc<SandboxDaemonClient>,
}

#[derive(PartialEq, Eq)]
struct BindingKey {
    path: PathBuf,
    policy_hash: String,
    approval_hash: String,
}

/// An engagement's one admitted binding. Holding the lock while the sandbox
/// changes makes a concurrent resolve wait for the result.
type BindingSlot = Arc<tokio::sync::Mutex<Option<(BindingKey, Arc<LocalBinding>)>>>;

/// One cache per trusted local host. A changed approved document revokes the
/// engagement's binding before its sandbox takes the new policy.
pub struct LocalBindingResolver {
    client: OpenShellClient,
    openshell_workspace: String,
    image: Option<String>,
    options: PolicyOptions,
    bindings: tokio::sync::Mutex<HashMap<String, BindingSlot>>,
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
            bindings: tokio::sync::Mutex::new(HashMap::new()),
        })
    }

    pub async fn resolve(&self, workspace_path: &str) -> Result<Arc<LocalBinding>, String> {
        let engagement = engagement_digest(workspace_path)?;
        let slot = self
            .bindings
            .lock()
            .await
            .entry(engagement)
            .or_default()
            .clone();
        let mut held = slot.lock().await;
        // Read under the lock, so a waiter cannot reapply a replaced approval.
        let policy = read_workspace_policy(workspace_path, &self.options)?;
        let key = BindingKey {
            path: policy.workspace.clone(),
            policy_hash: policy.compiled.canonical_hash.clone(),
            approval_hash: policy.approval_hash.clone(),
        };
        let binding = match held.as_ref() {
            Some((current, binding)) if *current == key => binding.clone(),
            _ => {
                // Revoke first, so a failed change leaves nothing admitted.
                if let Some((_, old)) = held.take() {
                    old.transport.close();
                }
                let binding = Arc::new(
                    bind_policy(
                        self.client.clone(),
                        policy,
                        &self.openshell_workspace,
                        self.image.as_deref(),
                        None,
                    )
                    .await?,
                );
                *held = Some((key, binding.clone()));
                binding
            }
        };
        drop(held);
        binding.source.verify_current().await?;
        Ok(binding)
    }
}

/// Called by the trusted host for a materialized engagement, never from an
/// agent-provided tool argument. The sandbox is verified before daemon startup
/// and again before the transport becomes available.
pub async fn resolve_local_binding(
    client: OpenShellClient,
    workspace_path: &str,
    openshell_workspace: &str,
    image: Option<&str>,
    binding_id: Option<String>,
    options: &PolicyOptions,
) -> Result<LocalBinding, String> {
    let policy = read_workspace_policy(workspace_path, options)?;
    bind_policy(client, policy, openshell_workspace, image, binding_id).await
}

async fn bind_policy(
    client: OpenShellClient,
    policy: WorkspacePolicy,
    openshell_workspace: &str,
    image: Option<&str>,
    binding_id: Option<String>,
) -> Result<LocalBinding, String> {
    if openshell_workspace.is_empty() {
        return Err("OpenShell workspace name is missing".into());
    }
    ensure_policy_sandbox(&client, openshell_workspace, &policy, image).await?;
    start_managed_daemon(&client, openshell_workspace, &policy).await?;
    let source =
        LocalAdmissionSource::attach(client, openshell_workspace.into(), policy, binding_id)
            .await?;
    let transport = source.transport().await?;
    let daemon = Arc::new(SandboxDaemonClient::new(transport.clone()));
    Ok(LocalBinding {
        source,
        transport,
        daemon,
    })
}
