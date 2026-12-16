//! Read-only inventory boundary for one desktop work's OpenShell namespace.
//! Creating or running a sandbox requires a separate explicit execution grant.

use std::collections::HashMap;

use openshell_sdk::{ListOptions, OpenShellClient, SandboxRef, WorkspaceRef};

use crate::work_store::WorkSandboxIdentity;

const WORK_LABEL: &str = "decepticon-work-id";
const OWNER_LABEL: &str = "decepticon-owner-nonce";

pub struct WorkSandboxResolver {
    client: OpenShellClient,
    image: String,
}

#[derive(Clone, Debug)]
pub enum WorkSandboxInventory {
    MissingWorkspace,
    Empty,
    Existing(SandboxRef),
}

impl WorkSandboxResolver {
    pub fn new(client: OpenShellClient, image: String) -> Result<Self, String> {
        let Some((_, digest)) = image.rsplit_once("@sha256:") else {
            return Err("Work sandbox image must be pinned by SHA-256 digest".into());
        };
        if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("Work sandbox image has an invalid SHA-256 digest".into());
        }
        Ok(Self { client, image })
    }

    pub fn image(&self) -> &str {
        &self.image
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
