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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkSandboxObservation {
    pub identity: WorkSandboxIdentity,
    pub runtime: VerifiedRuntime,
}

impl WorkSandboxResolver {
    /// Observe an already provisioned work sandbox. This path never creates one.
    pub async fn observe_existing(
        &self,
        store: &WorkStore,
        id: &WorkId,
    ) -> Result<WorkSandboxObservation, String> {
        let identity = store
            .sandbox_identity_at(id, Utc::now())
            .await
            .map_err(|_| "Work approval or time window unavailable".to_string())?;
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
        if !matches!(
            self.inspect(&identity).await?,
            WorkSandboxInventory::Existing(_)
        ) {
            return Err("OpenShell work sandbox is not unique and ready".into());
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
        self.check_current(store, id, &identity).await?;
        Ok(WorkSandboxObservation { identity, runtime })
    }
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
        // The image and inventory reads above are asynchronous. The approval
        // or window can change while either read is in flight.
        self.check_current(store, id, &identity).await?;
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
        let mut matches = workspaces
            .iter()
            .filter(|entry| entry.name == identity.openshell_workspace);
        let workspace = matches.next();
        if matches.next().is_some() {
            return Err("OpenShell work workspace inventory is ambiguous".into());
        }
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
    let existing = classify_sandbox_metadata(
        sandboxes.iter().map(|sandbox| {
            (
                sandbox.name.as_str(),
                sandbox.workspace.as_str(),
                &sandbox.labels,
            )
        }),
        identity,
    )?;
    if existing {
        Ok(WorkSandboxInventory::Existing(
            sandboxes.pop().expect("one sandbox"),
        ))
    } else {
        Ok(WorkSandboxInventory::Empty)
    }
}

fn classify_sandbox_metadata<'a>(
    entries: impl Iterator<Item = (&'a str, &'a str, &'a HashMap<String, String>)>,
    identity: &WorkSandboxIdentity,
) -> Result<bool, String> {
    let mut found = false;
    let owner = owner_labels(identity);
    for (name, workspace, labels) in entries {
        if found {
            return Err("OpenShell work workspace contains multiple sandboxes".into());
        }
        found = true;
        if name != identity.sandbox_name
            || workspace != identity.openshell_workspace
            || !owner
                .iter()
                .all(|(key, value)| labels.get(key) == Some(value))
        {
            return Err("OpenShell work sandbox identity changed".into());
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::{classify_sandbox_metadata, owner_labels, require_pinned_image};
    use crate::work_store::{
        WorkAdmissionSnapshot, WorkId, WorkSandboxIdentity, WorkWindowObservation,
    };
    use chrono::{DateTime, Utc};
    use std::{collections::HashMap, path::PathBuf, str::FromStr};

    fn identity() -> WorkSandboxIdentity {
        let work_id = WorkId::from_str("work-123e4567-e89b-42d3-a456-426614174000").unwrap();
        WorkSandboxIdentity {
            window: WorkWindowObservation {
                snapshot: WorkAdmissionSnapshot {
                    work_id,
                    canonical_workspace: PathBuf::from("/owned/workspace"),
                    candidate_id: "candidate".into(),
                    roe_sha256: "roe".into(),
                    policy_sha256: "policy".into(),
                    context_turn_sequence: 1,
                },
                valid_until: DateTime::parse_from_rfc3339("2026-12-16T17:00:00Z")
                    .unwrap()
                    .with_timezone(&Utc),
            },
            owner_nonce: "123e4567-e89b-42d3-a456-426614174001".into(),
            openshell_workspace: "dcptw-123e4567-e89b-42d3-a456-426614174000".into(),
            sandbox_name: "dcpt-123e4567-e89b-42d3-a456-426614174000".into(),
        }
    }

    #[test]
    fn work_image_requires_a_complete_digest_pin() {
        let digest = "a".repeat(64);
        assert!(require_pinned_image(&format!("registry.example/sandbox@sha256:{digest}")).is_ok());
        assert!(require_pinned_image("registry.example/sandbox:latest").is_err());
        assert!(require_pinned_image(&format!("@sha256:{digest}")).is_err());
        assert!(require_pinned_image("registry.example/sandbox@sha256:abcd").is_err());
    }

    #[test]
    fn inventory_counts_every_entry_and_rejects_foreign_or_duplicate_sandboxes() {
        let identity = identity();
        let labels = owner_labels(&identity);
        let valid = || {
            (
                identity.sandbox_name.as_str(),
                identity.openshell_workspace.as_str(),
                &labels,
            )
        };
        assert!(!classify_sandbox_metadata(std::iter::empty(), &identity).unwrap());
        assert!(classify_sandbox_metadata(std::iter::once(valid()), &identity).unwrap());
        assert!(
            classify_sandbox_metadata([valid(), valid()].into_iter(), &identity,)
                .unwrap_err()
                .contains("multiple")
        );
        let foreign = HashMap::new();
        assert!(
            classify_sandbox_metadata(
                std::iter::once((
                    identity.sandbox_name.as_str(),
                    identity.openshell_workspace.as_str(),
                    &foreign,
                )),
                &identity,
            )
            .is_err()
        );
        assert!(
            classify_sandbox_metadata(
                std::iter::once((
                    "other-sandbox",
                    identity.openshell_workspace.as_str(),
                    &labels
                )),
                &identity,
            )
            .is_err()
        );
    }
}
