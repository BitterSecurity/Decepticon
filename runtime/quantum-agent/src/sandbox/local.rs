//! Trusted local RoE-to-OpenShell binding assembly.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use openshell_sdk::OpenShellClient;

use super::admission::LocalAdmissionSource;
use super::client::SandboxDaemonClient;
use super::daemon::start_managed_daemon;
use super::provision::ensure_policy_sandbox;
use super::roe::{PolicyOptions, WorkspacePolicy, read_workspace_policy};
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

type BindingCell = Arc<tokio::sync::OnceCell<Arc<LocalBinding>>>;

/// One cache per trusted local host. Only complete RoE and policy identities
/// are cache keys; a changed approved document gets a fresh sandbox binding.
pub struct LocalBindingResolver {
    client: OpenShellClient,
    openshell_workspace: String,
    image: Option<String>,
    options: PolicyOptions,
    bindings: tokio::sync::Mutex<HashMap<BindingKey, BindingCell>>,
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
        let policy = read_workspace_policy(workspace_path, &self.options)?;
        let key = BindingKey {
            path: policy.workspace.clone(),
            policy_hash: policy.compiled.canonical_hash.clone(),
            approval_hash: policy.approval_hash.clone(),
        };
        let cell = {
            let mut bindings = self.bindings.lock().await;
            bindings.retain(|old, cell| {
                if old.path == key.path && old != &key {
                    if let Some(binding) = cell.get() {
                        binding.transport.close();
                    }
                    false
                } else {
                    true
                }
            });
            bindings
                .entry(key)
                .or_insert_with(|| Arc::new(tokio::sync::OnceCell::new()))
                .clone()
        };
        let binding = cell
            .get_or_try_init(|| async move {
                bind_policy(
                    self.client.clone(),
                    policy,
                    &self.openshell_workspace,
                    self.image.as_deref(),
                    None,
                )
                .await
                .map(Arc::new)
            })
            .await?;
        binding.source.verify_current().await?;
        Ok(binding.clone())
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
