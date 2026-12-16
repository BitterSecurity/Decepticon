//! Work-owned OpenShell namespace and sandbox provisioning boundary.
//! This module is not connected to a run, daemon transport, or tool caller.

use std::collections::HashMap;

use chrono::Utc;
use openshell_sdk::{ListOptions, OpenShellClient, SandboxRef, WorkspaceRef};

use super::admission::{VerifiedRuntime, verify_live_runtime};
use super::policy::compiled_to_proto;
use super::provision::{RPC_TIMEOUT, await_ready, create_request, get_sandbox};
use super::roe::{PolicyOptions, read_workspace_policy, sandbox_binding_digest};
use crate::work_store::{WorkId, WorkSandboxIdentity, WorkStore};

const WORK_LABEL: &str = "decepticon-work-id";
const OWNER_LABEL: &str = "decepticon-owner-nonce";

fn require_pinned_image(image: &str) -> Result<(), String> {
    let Some((repository, digest)) = image.rsplit_once("@sha256:") else {
        return Err("Work sandbox image must be pinned by SHA-256 digest".into());
    };
    if repository.is_empty()
        || digest.len() != 64
        || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("Work sandbox image has an invalid SHA-256 digest".into());
    }
    Ok(())
}

pub struct WorkSandboxResolver {
    client: OpenShellClient,
    image: String,
    options: PolicyOptions,
}

#[derive(Clone, Debug)]
pub enum WorkSandboxInventory {
    MissingWorkspace,
    Empty,
    Existing(SandboxRef),
}

impl WorkSandboxResolver {
    pub fn new(
        client: OpenShellClient,
        image: String,
        options: PolicyOptions,
    ) -> Result<Self, String> {
        require_pinned_image(&image)?;
        Ok(Self {
            client,
            image,
            options,
        })
    }

    pub fn image(&self) -> &str {
        &self.image
    }

    /// Not wired to chat or tools. A future trusted run grant must gate calls
    /// to this method; its result is only an observed runtime, not a capability.
    pub(crate) async fn ensure_approved(
        &self,
        store: &WorkStore,
        id: &WorkId,
    ) -> Result<VerifiedRuntime, String> {
        let identity = store
            .sandbox_identity_at(id, Utc::now())
            .await
            .map_err(|_| "Work approval is unavailable".to_string())?;
        let local = identity
            .window
            .snapshot
            .canonical_workspace
            .to_str()
            .ok_or("Work workspace path is not UTF-8")?;
        let policy = read_workspace_policy(local, &self.options)?;
        if policy.approval_hash != identity.window.snapshot.roe_sha256
            || policy.compiled.canonical_hash != identity.window.snapshot.policy_sha256
        {
            return Err("Work policy does not match approved receipt".into());
        }
        let compiled = compiled_to_proto(&policy.compiled)?;
        let binding = sandbox_binding_digest(
            local,
            &policy.compiled.canonical_hash,
            &policy.approval_hash,
        )?;
        self.check_current(store, id, &identity).await?;
        if matches!(
            self.inspect(&identity).await?,
            WorkSandboxInventory::MissingWorkspace
        ) {
            self.check_current(store, id, &identity).await?;
            let result = tokio::time::timeout(
                RPC_TIMEOUT,
                self.client
                    .create_workspace(&identity.openshell_workspace, owner_labels(&identity)),
            )
            .await;
            // A timeout or conflict has an unknown outcome. Inventory decides.
            if !matches!(result, Ok(Ok(_))) {
                self.check_current(store, id, &identity).await?;
                if matches!(
                    self.inspect(&identity).await?,
                    WorkSandboxInventory::MissingWorkspace
                ) {
                    return Err("OpenShell work workspace creation outcome is unknown".into());
                }
            }
        }
        self.check_current(store, id, &identity).await?;
        let inventory = self.inspect(&identity).await?;
        if matches!(inventory, WorkSandboxInventory::MissingWorkspace) {
            return Err("OpenShell work workspace is missing".into());
        }
        if matches!(inventory, WorkSandboxInventory::Empty) {
            let mut request = create_request(
                &identity.sandbox_name,
                &identity.openshell_workspace,
                &binding,
                &self.image,
                compiled.clone(),
            )?;
            request.labels.extend(owner_labels(&identity));
            self.check_current(store, id, &identity).await?;
            let mut grpc =
                self.client.raw_grpc_fresh().await.map_err(|_| {
                    "OpenShell sandbox creation authentication unavailable".to_string()
                })?;
            let outcome = tokio::time::timeout(RPC_TIMEOUT, grpc.create_sandbox(request)).await;
            if !matches!(outcome, Ok(Ok(_))) {
                self.check_current(store, id, &identity).await?;
                if !matches!(
                    self.inspect(&identity).await?,
                    WorkSandboxInventory::Existing(_)
                ) {
                    return Err("OpenShell work sandbox creation outcome is unknown".into());
                }
            }
            await_ready(
                &self.client,
                &identity.sandbox_name,
                &identity.openshell_workspace,
            )
            .await?;
        }
        self.check_current(store, id, &identity).await?;
        if !matches!(
            self.inspect(&identity).await?,
            WorkSandboxInventory::Existing(_)
        ) {
            return Err("OpenShell work sandbox inventory changed".into());
        }
        self.check_image(&identity).await?;
        let runtime = verify_live_runtime(
            &self.client,
            &identity.sandbox_name,
            &identity.openshell_workspace,
            &binding,
            &compiled,
        )
        .await?;
        self.check_current(store, id, &identity).await?;
        self.check_image(&identity).await?;
        if !matches!(
            self.inspect(&identity).await?,
            WorkSandboxInventory::Existing(_)
        ) {
            return Err("OpenShell work sandbox inventory changed".into());
        }
        Ok(runtime)
    }

    async fn check_image(&self, identity: &WorkSandboxIdentity) -> Result<(), String> {
        let sandbox = get_sandbox(
            &self.client,
            &identity.sandbox_name,
            &identity.openshell_workspace,
        )
        .await?
        .ok_or("OpenShell work sandbox disappeared")?;
        let image = sandbox
            .spec
            .as_ref()
            .and_then(|spec| spec.template.as_ref())
            .map(|template| template.image.as_str());
        if image != Some(self.image.as_str()) {
            return Err("OpenShell work sandbox image changed".into());
        }
        Ok(())
    }

    async fn check_current(
        &self,
        store: &WorkStore,
        id: &WorkId,
        expected: &WorkSandboxIdentity,
    ) -> Result<(), String> {
        let current = store
            .sandbox_identity_at(id, Utc::now())
            .await
            .map_err(|_| "Work approval or time window changed".to_string())?;
        if &current != expected || Utc::now() >= current.window.valid_until {
            return Err("Work approval or time window changed".into());
        }
        Ok(())
    }

    /// Read every workspace and every sandbox in the selected namespace. A
    /// foreign sandbox still counts; filtering by owner would hide duplicates.
    pub async fn inspect(
        &self,
        identity: &WorkSandboxIdentity,
    ) -> Result<WorkSandboxInventory, String> {
        let workspaces = self
            .client
            .list_all_workspaces(ListOptions::default())
            .await
            .map_err(|_| "OpenShell work workspace inventory unavailable".to_string())?;
        let workspace = workspaces
            .iter()
            .find(|entry| entry.name == identity.openshell_workspace);
        let Some(workspace) = workspace else {
            return Ok(WorkSandboxInventory::MissingWorkspace);
        };
        verify_workspace(workspace, identity)?;
        let sandboxes = self
            .client
            .workspace(&identity.openshell_workspace)
            .list_all_sandboxes(ListOptions::default())
            .await
            .map_err(|_| "OpenShell work sandbox inventory unavailable".to_string())?;
        classify_sandboxes(sandboxes, identity)
    }
}

pub fn owner_labels(identity: &WorkSandboxIdentity) -> HashMap<String, String> {
    HashMap::from([
        (
            WORK_LABEL.into(),
            identity.window.snapshot.work_id.as_str().into(),
        ),
        (OWNER_LABEL.into(), identity.owner_nonce.clone()),
    ])
}

fn verify_workspace(
    workspace: &WorkspaceRef,
    identity: &WorkSandboxIdentity,
) -> Result<(), String> {
    if workspace.name != identity.openshell_workspace
        || workspace.phase != "Active"
        || !owner_labels(identity)
            .iter()
            .all(|(key, value)| workspace.labels.get(key) == Some(value))
    {
        return Err("OpenShell work workspace identity changed".into());
    }
    Ok(())
}

fn classify_sandboxes(
    mut sandboxes: Vec<SandboxRef>,
    identity: &WorkSandboxIdentity,
) -> Result<WorkSandboxInventory, String> {
    match sandboxes.len() {
        0 => Ok(WorkSandboxInventory::Empty),
        1 => {
            let sandbox = sandboxes.pop().expect("one sandbox");
            if sandbox.name != identity.sandbox_name
                || sandbox.workspace != identity.openshell_workspace
                || !owner_labels(identity)
                    .iter()
                    .all(|(key, value)| sandbox.labels.get(key) == Some(value))
            {
                return Err("OpenShell work sandbox identity changed".into());
            }
            Ok(WorkSandboxInventory::Existing(sandbox))
        }
        _ => Err("OpenShell work workspace contains multiple sandboxes".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::require_pinned_image;

    #[test]
    fn work_image_requires_a_complete_digest_pin() {
        let digest = "a".repeat(64);
        assert!(require_pinned_image(&format!("registry.example/sandbox@sha256:{digest}")).is_ok());
        assert!(require_pinned_image("registry.example/sandbox:latest").is_err());
        assert!(require_pinned_image(&format!("@sha256:{digest}")).is_err());
        assert!(require_pinned_image("registry.example/sandbox@sha256:abcd").is_err());
    }
}
